// SPDX-License-Identifier: MIT OR Apache-2.0

//! Public dashboards (SPEC §9.4): read-only statistics at
//! `/api/v1/share/{slug}/…` without authentication. The referrer-URL
//! dimension and the live feed are hidden unless the owner enables them.

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, Path, RawQuery, State};
use axum::http::HeaderMap;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::stats::{
    BreakdownParams, BreakdownResponse, Params, PeriodParams, RealtimeParams, RealtimeResponse,
    SeriesParams, SeriesResponse, SummaryResponse, TrendingParams, TrendingResponse,
    breakdown_options, resolve_query, series_options,
};
use super::{ApiError, ApiResult, ApiState};
use crate::sites::Site;
use crate::stats::filter::{Dimension, Filter};
use crate::stats::{self, SiteRef};

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(shared_site))
        .routes(routes!(summary))
        .routes(routes!(timeseries))
        .routes(routes!(breakdown))
        .routes(routes!(trending))
        .routes(routes!(realtime))
}

/// Requests per minute per IP (IPv6: per /64) to public dashboards.
const PUBLIC_PER_MINUTE: u32 = 240;
/// Rows per breakdown request on public dashboards.
const PUBLIC_MAX_LIMIT: usize = 100;
/// Longest period a public dashboard query may span, in days.
const PUBLIC_MAX_DAYS: i64 = 3 * 366;

#[derive(Debug, Serialize, ToSchema)]
pub struct SharedSite {
    pub name: String,
    pub timezone: String,
    pub first_data: Option<String>,
    pub last_data: Option<String>,
    /// The live feed is shown (otherwise only the live count).
    pub feed: bool,
    /// The referrer-URL dimension is available.
    pub referrers: bool,
}

/// Find the public site, rate-limiting by client IP.
async fn public_site(
    s: &ApiState,
    slug: String,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> ApiResult<Site> {
    let ip = super::client_ip(s, headers, peer);
    let now = jiff::Timestamp::now().as_second();
    if !s.limits.hit(
        format!("share:{}", super::ip_key(ip)),
        PUBLIC_PER_MINUTE,
        60,
        now,
    ) {
        return Err(ApiError::too_many(60));
    }
    let site = s
        .ingestor
        .sites
        .all()
        .into_iter()
        .find(|site| site.enabled && site.public_slug.as_deref() == Some(slug.as_str()))
        .ok_or_else(|| ApiError::not_found("dashboard"))?;
    Ok((*site).clone())
}

fn guard_referrers(site: &Site, p: &Params, dim: Option<Dimension>) -> ApiResult<()> {
    if site.public_referrers {
        return Ok(());
    }
    // Parse the filters the way the query will (which trims the dimension
    // name), rather than matching the raw text. Unparseable filters are
    // rejected by the query.
    let filtered = Filter::parse_all(&p.all("filter"))
        .is_ok_and(|fs| fs.iter().any(|f| f.dim == Dimension::Referrer));
    if filtered || dim == Some(Dimension::Referrer) {
        return Err(ApiError::not_found("dimension"));
    }
    Ok(())
}

/// A public dashboard's site.
#[utoipa::path(get, path = "/share/{slug}", tag = "public", params(("slug" = String, Path)),
    responses((status = 200, body = SharedSite), (status = 404, body = super::Problem)))]
async fn shared_site(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> ApiResult<Json<SharedSite>> {
    let site = public_site(&s, slug, &headers, peer).await?;
    let info = s
        .pool
        .query(super::PUBLIC_QUERY_DEADLINE, move |conn| {
            let tz = jiff::tz::TimeZone::get(&site.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
            let bounds = stats::data_bounds(conn, site.id)?;
            let date = |t: i64| {
                stats::period::local_date(t, &tz)
                    .ok()
                    .map(|d| d.to_string())
            };
            Ok(SharedSite {
                name: site.name.clone(),
                timezone: site.timezone.clone(),
                first_data: bounds.and_then(|b| date(b.0)),
                last_data: bounds.and_then(|b| date(b.1)),
                feed: site.public_feed,
                referrers: site.public_referrers,
            })
        })
        .await?;
    Ok(Json(info))
}

/// Resolve the query for a public site and run `f`.
async fn run<T, F>(
    s: &ApiState,
    slug: String,
    headers: &HeaderMap,
    peer: SocketAddr,
    raw: Option<String>,
    dim: Option<Dimension>,
    f: F,
) -> ApiResult<T>
where
    T: Send + 'static,
    F: FnOnce(
            &rusqlite::Connection,
            &Site,
            &SiteRef,
            stats::Query,
            super::stats::PeriodInfo,
            &Params,
        ) -> ApiResult<T>
        + Send
        + 'static,
{
    let site = public_site(s, slug, headers, peer).await?;
    let params = Params::parse(raw);
    guard_referrers(&site, &params, dim)?;
    s.pool
        .query(super::PUBLIC_QUERY_DEADLINE, move |conn| {
            let sref = SiteRef::new(site.id, &site.timezone)?;
            let (q, info) = resolve_query(conn, &sref, &site.timezone, &params)?;
            if q.range.days() > PUBLIC_MAX_DAYS {
                return Err(ApiError::bad_request(
                    "public dashboards show at most three years at a time",
                ));
            }
            f(conn, &site, &sref, q, info, &params)
        })
        .await
}

/// Summary metrics of a public dashboard.
#[utoipa::path(get, path = "/share/{slug}/summary", tag = "public", params(("slug" = String, Path), PeriodParams),
    responses((status = 200, body = SummaryResponse), (status = 404, body = super::Problem)))]
async fn summary(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<SummaryResponse>> {
    Ok(Json(
        run(
            &s,
            slug,
            &headers,
            peer,
            raw,
            None,
            |conn, site, sref, q, info, _| {
                Ok(SummaryResponse {
                    site: site.code.clone(),
                    filters: q.filters.iter().map(|f| f.to_string()).collect(),
                    summary: stats::summary(conn, sref, &q)?,
                    period: info,
                })
            },
        )
        .await?,
    ))
}

/// Time series of a public dashboard.
#[utoipa::path(get, path = "/share/{slug}/timeseries", tag = "public", params(("slug" = String, Path), PeriodParams, SeriesParams),
    responses((status = 200, body = SeriesResponse), (status = 404, body = super::Problem)))]
async fn timeseries(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<SeriesResponse>> {
    Ok(Json(
        run(
            &s,
            slug,
            &headers,
            peer,
            raw,
            None,
            |conn, site, sref, q, info, params| {
                let (metrics, g) = series_options(params, &q)?;
                Ok(SeriesResponse {
                    site: site.code.clone(),
                    filters: q.filters.iter().map(|f| f.to_string()).collect(),
                    series: stats::timeseries(conn, sref, &q, &metrics, g)?,
                    period: info,
                })
            },
        )
        .await?,
    ))
}

/// A breakdown on a public dashboard (no referrer URLs unless enabled).
#[utoipa::path(get, path = "/share/{slug}/breakdown/{dimension}", tag = "public",
    params(("slug" = String, Path), ("dimension" = String, Path), PeriodParams, BreakdownParams),
    responses((status = 200, body = BreakdownResponse), (status = 404, body = super::Problem)))]
async fn breakdown(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((slug, dimension)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<BreakdownResponse>> {
    let d: Dimension = dimension
        .parse()
        .map_err(|e: crate::stats::filter::FilterError| ApiError::bad_request(e.0))?;
    Ok(Json(
        run(
            &s,
            slug,
            &headers,
            peer,
            raw,
            Some(d),
            move |conn, site, sref, q, info, params| {
                let mut opts = breakdown_options(params)?;
                // Public dashboards are unauthenticated: keep queries cheap.
                opts.limit = opts.limit.min(PUBLIC_MAX_LIMIT);
                opts.sparkline &= q.range.days() <= 92;
                Ok(BreakdownResponse {
                    site: site.code.clone(),
                    filters: q.filters.iter().map(|f| f.to_string()).collect(),
                    breakdown: stats::breakdown(conn, sref, &q, d, &opts)?,
                    period: info,
                })
            },
        )
        .await?,
    ))
}

/// Trending items on a public dashboard.
#[utoipa::path(get, path = "/share/{slug}/trending", tag = "public", params(("slug" = String, Path), PeriodParams, TrendingParams),
    responses((status = 200, body = TrendingResponse), (status = 404, body = super::Problem)))]
async fn trending(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<TrendingResponse>> {
    let params = Params::parse(raw.clone());
    let d: Dimension = params
        .get("dimension")
        .unwrap_or("page")
        .parse()
        .map_err(|e: crate::stats::filter::FilterError| ApiError::bad_request(e.0))?;
    Ok(Json(
        run(
            &s,
            slug,
            &headers,
            peer,
            raw,
            Some(d),
            move |conn, site, sref, q, info, params| {
                let limit = params.usize("limit")?.unwrap_or(10).clamp(1, 100);
                Ok(TrendingResponse {
                    site: site.code.clone(),
                    filters: q.filters.iter().map(|f| f.to_string()).collect(),
                    trending: stats::trending(conn, sref, &q, d, limit)?,
                    period: info,
                })
            },
        )
        .await?,
    ))
}

/// Live numbers of a public dashboard; the feed only if enabled.
#[utoipa::path(get, path = "/share/{slug}/realtime", tag = "public", params(("slug" = String, Path), RealtimeParams),
    responses((status = 200, body = RealtimeResponse), (status = 404, body = super::Problem)))]
async fn realtime(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<RealtimeResponse>> {
    let site = public_site(&s, slug, &headers, peer).await?;
    let params = Params::parse(raw);
    let feed = if site.public_feed {
        params.usize("feed")?.unwrap_or(50).min(50)
    } else {
        0
    };
    let rt = s
        .pool
        .query(super::PUBLIC_QUERY_DEADLINE, move |conn| {
            Ok(RealtimeResponse {
                realtime: stats::realtime(conn, site.id, jiff::Timestamp::now().as_second(), feed)?,
                site: site.code.clone(),
            })
        })
        .await?;
    Ok(Json(rt))
}
