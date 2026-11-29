// SPDX-License-Identifier: MIT OR Apache-2.0

//! Statistics endpoints (SPEC §8, §11.1), read scope.

use axum::Json;
use axum::extract::{Path, RawQuery, State};
use serde::Serialize;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::sites::readable_site;
use super::{ApiError, ApiResult, ApiState, Auth};
use crate::accounts::Principal;
use crate::stats::filter::{Dimension, Filter};
use crate::stats::period::{self, CompareMode, Granularity, PeriodSpec, Range};
use crate::stats::{self, BreakdownOptions, Metric, Query, SiteRef, Sort};

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(summary))
        .routes(routes!(timeseries))
        .routes(routes!(breakdown))
        .routes(routes!(trending))
        .routes(routes!(realtime))
}

/// Parameters shared by the statistics endpoints.
#[derive(Debug, IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub struct PeriodParams {
    /// `today`, `yesterday`, `7d`, `28d`, `30d` (default), `90d`, `mtd`,
    /// `last_month`, `ytd`, `12mo` or `all`; or use `start` and `end`.
    period: Option<String>,
    /// First day (YYYY-MM-DD, site time zone), with `end`.
    start: Option<String>,
    /// Last day, inclusive.
    end: Option<String>,
    /// `previous` (default), `year` or `none`.
    compare: Option<String>,
    /// `<dimension>:<op>:<value>`, repeatable; op is `is`, `is_not` or
    /// `contains`; `|` separates alternative values.
    filter: Option<Vec<String>>,
}

#[derive(Debug, IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub struct SeriesParams {
    /// Comma-separated metrics (default `visitors,pageviews`).
    metric: Option<String>,
    /// `minute` (periods of one day), `hour`, `day`, `week` or `month`;
    /// defaults to the period's length.
    granularity: Option<String>,
}

#[derive(Debug, IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub struct BreakdownParams {
    /// 1–1000, default 10.
    limit: Option<usize>,
    offset: Option<usize>,
    /// Case-insensitive substring of the value.
    search: Option<String>,
    /// `visitors` (default) or `pageviews`.
    sort: Option<String>,
    /// `true` adds each item's visitors per day (or hour) as `sparkline`.
    sparkline: Option<bool>,
}

#[derive(Debug, IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub struct TrendingParams {
    /// Dimension to rank (default `page`).
    dimension: Option<String>,
    /// Items per list, default 10.
    limit: Option<usize>,
}

#[derive(Debug, IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub struct RealtimeParams {
    /// Recent page views and events to list (0–50, default 50).
    feed: Option<usize>,
}

/// Query string pairs, keeping repeated keys.
pub struct Params(Vec<(String, String)>);

impl Params {
    /// From key/value pairs (repeated keys allowed), e.g. for MCP tools.
    pub fn from_pairs(pairs: Vec<(String, String)>) -> Params {
        Params(pairs)
    }

    pub fn parse(raw: Option<String>) -> Params {
        Params(
            raw.map(|q| {
                url::form_urlencoded::parse(q.as_bytes())
                    .into_owned()
                    .collect()
            })
            .unwrap_or_default(),
        )
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
    pub fn all(&self, k: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    pub fn usize(&self, k: &str) -> ApiResult<Option<usize>> {
        self.get(k)
            .map(|v| {
                v.parse()
                    .map_err(|_| ApiError::bad_request(format!("{k} must be a number")))
            })
            .transpose()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PeriodInfo {
    /// First and last day (inclusive, site time zone).
    pub start: String,
    pub end: String,
    /// The period isn't over yet ("today so far").
    pub in_progress: bool,
    pub compare_start: Option<String>,
    pub compare_end: Option<String>,
    pub timezone: String,
}

/// Resolve the period, comparison and filters for a site.
pub fn resolve_query(
    conn: &rusqlite::Connection,
    site: &SiteRef,
    tz_name: &str,
    p: &Params,
) -> ApiResult<(Query, PeriodInfo)> {
    let spec = match (p.get("start"), p.get("end"), p.get("period")) {
        (Some(s), Some(e), _) => PeriodSpec::custom(s, e)?,
        (Some(_), None, _) | (None, Some(_), _) => {
            return Err(ApiError::bad_request("give both start and end"));
        }
        (None, None, Some(name)) => name.parse()?,
        (None, None, None) => PeriodSpec::Days(30),
    };
    let compare: CompareMode = match p.get("compare") {
        Some(c) => c.parse()?,
        None => CompareMode::Previous,
    };
    let first = if matches!(spec, PeriodSpec::All) {
        stats::first_date(conn, site)?
    } else {
        None
    };
    let resolved = period::resolve(&spec, compare, &site.tz, jiff::Timestamp::now(), first)?;
    let filters = Filter::parse_all(&p.all("filter")).map_err(|e| ApiError::bad_request(e.0))?;
    let info = PeriodInfo {
        start: resolved.current.start_date.to_string(),
        end: resolved.current.end_date.to_string(),
        in_progress: resolved.current.in_progress(),
        compare_start: resolved.compare.map(|c: Range| c.start_date.to_string()),
        compare_end: resolved.compare.map(|c| c.end_date.to_string()),
        timezone: tz_name.to_string(),
    };
    Ok((
        Query {
            range: resolved.current,
            compare: resolved.compare,
            filters,
        },
        info,
    ))
}

/// Breakdown options from query parameters.
pub fn breakdown_options(params: &Params) -> ApiResult<BreakdownOptions> {
    Ok(BreakdownOptions {
        limit: params.usize("limit")?.unwrap_or(10),
        offset: params.usize("offset")?.unwrap_or(0),
        search: params.get("search").map(String::from),
        sort: match params.get("sort") {
            Some(v) => v.parse::<Sort>()?,
            None => Sort::Visitors,
        },
        sparkline: matches!(params.get("sparkline"), Some("true" | "1")),
    })
}

/// Metrics and granularity for a time series.
pub fn series_options(params: &Params, q: &Query) -> ApiResult<(Vec<Metric>, Granularity)> {
    let metrics: Vec<Metric> = params
        .get("metric")
        .unwrap_or("visitors,pageviews")
        .split(',')
        .map(|m| m.trim().parse())
        .collect::<Result<_, _>>()?;
    let g: Granularity = match params.get("granularity") {
        Some(g) => g.parse()?,
        None => period::default_granularity(&q.range),
    };
    Ok((metrics, g))
}

impl From<period::PeriodError> for ApiError {
    fn from(e: period::PeriodError) -> Self {
        ApiError::bad_request(e.0)
    }
}

/// Run a statistics call for a readable site.
pub(super) async fn with_query<T, F>(
    s: &ApiState,
    p: Principal,
    code: String,
    raw: Option<String>,
    f: F,
) -> ApiResult<T>
where
    T: Send + 'static,
    F: FnOnce(&rusqlite::Connection, &SiteRef, Query, PeriodInfo, &Params) -> ApiResult<T>
        + Send
        + 'static,
{
    let params = Params::parse(raw);
    s.pool
        .query(super::QUERY_DEADLINE, move |conn| {
            let site = readable_site(conn, &p, &code)?;
            if !p.can_read(site.id) {
                return Err(ApiError::forbidden());
            }
            let sref = SiteRef::new(site.id, &site.timezone)?;
            let (q, info) = resolve_query(conn, &sref, &site.timezone, &params)?;
            f(conn, &sref, q, info, &params)
        })
        .await
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SummaryResponse {
    pub site: String,
    pub period: PeriodInfo,
    pub filters: Vec<String>,
    /// Each metric with its comparison value and relative change. Visitors
    /// are distinct per day, summed over the period's days; bounce rate is
    /// 0–1; visit duration is in seconds.
    pub summary: stats::Summary,
}

/// The §8.1 metrics for a period, with comparison.
#[utoipa::path(get, path = "/sites/{code}/summary", tag = "stats", params(("code" = String, Path), PeriodParams),
    responses((status = 200, body = SummaryResponse), (status = 400, body = super::Problem), (status = 404, body = super::Problem)),
    security(("bearer" = []), ("session" = [])))]
async fn summary(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<SummaryResponse>> {
    let site = code.clone();
    Ok(Json(
        with_query(&s, p, code, raw, move |conn, sref, q, info, _| {
            Ok(SummaryResponse {
                site,
                filters: q.filters.iter().map(|f| f.to_string()).collect(),
                summary: stats::summary(conn, sref, &q)?,
                period: info,
            })
        })
        .await?,
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SeriesResponse {
    pub site: String,
    pub period: PeriodInfo,
    pub filters: Vec<String>,
    /// Buckets in the site's time zone; empty buckets are zero, buckets
    /// after "now" are null. The comparison is aligned bucket for bucket.
    pub series: stats::TimeSeries,
}

/// Metrics over time.
#[utoipa::path(get, path = "/sites/{code}/timeseries", tag = "stats", params(("code" = String, Path), PeriodParams, SeriesParams),
    responses((status = 200, body = SeriesResponse), (status = 400, body = super::Problem)), security(("bearer" = []), ("session" = [])))]
async fn timeseries(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<SeriesResponse>> {
    let site = code.clone();
    Ok(Json(
        with_query(&s, p, code, raw, move |conn, sref, q, info, params| {
            let (metrics, g) = series_options(params, &q)?;
            Ok(SeriesResponse {
                site,
                filters: q.filters.iter().map(|f| f.to_string()).collect(),
                series: stats::timeseries(conn, sref, &q, &metrics, g)?,
                period: info,
            })
        })
        .await?,
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BreakdownResponse {
    pub site: String,
    pub period: PeriodInfo,
    pub filters: Vec<String>,
    pub breakdown: stats::Breakdown,
}

/// A ranked list of a dimension's values (§8.4).
#[utoipa::path(get, path = "/sites/{code}/breakdown/{dimension}", tag = "stats",
    params(("code" = String, Path), ("dimension" = String, Path, description = "page, entry_page, exit_page, channel, source, referrer, utm_source, utm_medium, utm_campaign, utm_content, utm_term, country, region, language, browser, browser_version, system, system_version, device or event"), PeriodParams, BreakdownParams),
    responses((status = 200, body = BreakdownResponse), (status = 400, body = super::Problem)), security(("bearer" = []), ("session" = [])))]
async fn breakdown(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path((code, dimension)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<BreakdownResponse>> {
    let d: Dimension = dimension
        .parse()
        .map_err(|e: crate::stats::filter::FilterError| ApiError::bad_request(e.0))?;
    let site = code.clone();
    Ok(Json(
        with_query(&s, p, code, raw, move |conn, sref, q, info, params| {
            let opts = breakdown_options(params)?;
            Ok(BreakdownResponse {
                site,
                filters: q.filters.iter().map(|f| f.to_string()).collect(),
                breakdown: stats::breakdown(conn, sref, &q, d, &opts)?,
                period: info,
            })
        })
        .await?,
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TrendingResponse {
    pub site: String,
    pub period: PeriodInfo,
    pub filters: Vec<String>,
    pub trending: stats::Trending,
}

/// Biggest risers, fallers and newcomers versus the comparison period.
#[utoipa::path(get, path = "/sites/{code}/trending", tag = "stats", params(("code" = String, Path), PeriodParams, TrendingParams),
    responses((status = 200, body = TrendingResponse), (status = 400, body = super::Problem)), security(("bearer" = []), ("session" = [])))]
async fn trending(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<TrendingResponse>> {
    let site = code.clone();
    Ok(Json(
        with_query(&s, p, code, raw, move |conn, sref, q, info, params| {
            let d: Dimension = params
                .get("dimension")
                .unwrap_or("page")
                .parse()
                .map_err(|e: crate::stats::filter::FilterError| ApiError::bad_request(e.0))?;
            let limit = params.usize("limit")?.unwrap_or(10).clamp(1, 100);
            Ok(TrendingResponse {
                site,
                filters: q.filters.iter().map(|f| f.to_string()).collect(),
                trending: stats::trending(conn, sref, &q, d, limit)?,
                period: info,
            })
        })
        .await?,
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RealtimeResponse {
    pub site: String,
    pub realtime: stats::Realtime,
}

/// Live visitors (last 5 minutes), page views per minute for the last 30
/// minutes and recent activity. Nothing identifies a visitor.
#[utoipa::path(get, path = "/sites/{code}/realtime", tag = "stats", params(("code" = String, Path), RealtimeParams),
    responses((status = 200, body = RealtimeResponse)), security(("bearer" = []), ("session" = [])))]
async fn realtime(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<RealtimeResponse>> {
    let params = Params::parse(raw);
    let feed = params.usize("feed")?.unwrap_or(50).min(50);
    let rt = s
        .pool
        .query(super::QUERY_DEADLINE, move |conn| {
            let site = readable_site(conn, &p, &code)?;
            if !p.can_read(site.id) {
                return Err(ApiError::forbidden());
            }
            Ok(RealtimeResponse {
                realtime: stats::realtime(conn, site.id, jiff::Timestamp::now().as_second(), feed)?,
                site: site.code,
            })
        })
        .await?;
    Ok(Json(rt))
}
