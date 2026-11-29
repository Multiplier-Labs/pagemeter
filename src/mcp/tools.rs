// SPDX-License-Identifier: MIT OR Apache-2.0

//! The MCP tools (SPEC §11.2). Each returns compact JSON plus a short text
//! summary that contains counts and names chosen by site owners only.

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{DEFAULT_ROWS, MAX_ROWS};
use crate::accounts::Principal;
use crate::api::stats::{Params, PeriodInfo, breakdown_options, resolve_query, series_options};
use crate::sites::{self, Site};
use crate::stats::filter::{Dimension, Filter};
use crate::stats::period::Range;
use crate::stats::{self, BreakdownOptions, Item, Metric, Query, SiteRef, Sort};

/// A tool's result before definitions are added.
pub struct Output {
    pub value: Value,
    pub summary: String,
    /// Metrics the result reports, with their definitions.
    pub metrics: Vec<(&'static str, &'static str)>,
}

const LIVE_DEFINITION: &str = "Distinct visitors with a page view or event in the last 5 minutes.";

fn metric_defs(ms: &[Metric]) -> Vec<(&'static str, &'static str)> {
    ms.iter().map(|m| (m.as_str(), m.definition())).collect()
}

// ---------------------------------------------------------------------------
// Schemas

fn schema(properties: Value, required: &[&str]) -> Arc<JsonObject> {
    let mut o = Map::new();
    o.insert("type".into(), json!("object"));
    o.insert("properties".into(), properties);
    if !required.is_empty() {
        o.insert("required".into(), json!(required));
    }
    o.insert("additionalProperties".into(), json!(false));
    Arc::new(o)
}

const DIMENSIONS: [&str; 20] = [
    "page",
    "entry_page",
    "exit_page",
    "channel",
    "source",
    "referrer",
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_content",
    "utm_term",
    "country",
    "region",
    "language",
    "browser",
    "browser_version",
    "system",
    "system_version",
    "device",
    "event",
];

fn common() -> Map<String, Value> {
    let v = json!({
        "site": {"type": "string", "description": "Site code from list_sites. Optional when only one site is available."},
        "period": {"type": "string", "enum": ["today", "yesterday", "7d", "28d", "30d", "90d", "mtd", "last_month", "ytd", "12mo", "all"],
                   "description": "Period ending today (default 30d). Or give start and end instead."},
        "start": {"type": "string", "format": "date", "description": "First day (YYYY-MM-DD, in the site's time zone), with end."},
        "end": {"type": "string", "format": "date", "description": "Last day, inclusive."},
        "compare": {"type": "string", "enum": ["previous", "year", "none"],
                    "description": "Comparison: the previous period of the same length (default), the same dates a year earlier, or none."},
        "filters": {"type": "array", "items": {"type": "string"},
                    "description": "Filters as `<dimension>:<op>:<value>`, op is/is_not/contains, `|` for alternatives, e.g. [\"country:is:DE\", \"page:is:/docs/*\"]. All must match."}
    });
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

fn props(extra: Value) -> Value {
    let mut m = common();
    if let Value::Object(e) = extra {
        m.extend(e);
    }
    Value::Object(m)
}

fn read_only(title: &str) -> ToolAnnotations {
    ToolAnnotations::with_title(title)
        .read_only(true)
        .destructive(false)
        .idempotent(true)
        .open_world(false)
}

pub fn definitions() -> Vec<Tool> {
    let metrics_enum = json!([
        "visitors",
        "visits",
        "pageviews",
        "views_per_visit",
        "bounce_rate",
        "visit_duration",
        "events"
    ]);
    vec![
        Tool::new(
            "list_sites",
            "List the sites this connection can read: code, name, domains, time zone, and the first and last dates with data. Call this first if you don't know a site's code.",
            schema(json!({}), &[]),
        )
        .annotate(read_only("List sites")),
        Tool::new(
            "get_summary",
            "Headline metrics for a period (visitors, visits, page views, views per visit, bounce rate, visit duration, events) with the comparison period's values and relative change, plus the top 5 pages, sources, countries and events.",
            schema(props(json!({})), &[]),
        )
        .annotate(read_only("Traffic summary")),
        Tool::new(
            "get_timeseries",
            "One or more metrics over time, bucketed by hour, day, week or month in the site's time zone, with the comparison period aligned bucket for bucket. At most 200 buckets: choose a coarser granularity for long periods.",
            schema(
                props(json!({
                    "metrics": {"type": "array", "items": {"type": "string", "enum": metrics_enum},
                                "description": "Metrics to include (default visitors and pageviews)."},
                    "granularity": {"type": "string", "enum": ["hour", "day", "week", "month"],
                                    "description": "Bucket size; defaults to one suited to the period."}
                })),
                &[],
            ),
        )
        .annotate(read_only("Metrics over time")),
        Tool::new(
            "get_breakdown",
            "Rank the values of a dimension (pages, entry/exit pages, channels, sources, referrers, campaign fields, countries, regions, languages, browsers, systems, devices or events) by visitors, with page views, share and change versus the comparison period.",
            schema(
                props(json!({
                    "dimension": {"type": "string", "enum": DIMENSIONS, "description": "What to rank."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_ROWS, "description": "Rows to return (default 25, max 200)."},
                    "offset": {"type": "integer", "minimum": 0, "description": "Rows to skip, for paging."},
                    "search": {"type": "string", "description": "Only values containing this text (case-insensitive)."},
                    "sort": {"type": "string", "enum": ["visitors", "pageviews"], "description": "Ranking (default visitors)."}
                })),
                &["dimension"],
            ),
        )
        .annotate(read_only("Breakdown by dimension")),
        Tool::new(
            "get_trending",
            "The biggest risers, fallers and newcomers (absent in the comparison period) of a dimension, by visitors, versus the comparison period. Items with very few visitors are left out.",
            schema(
                props(json!({
                    "dimension": {"type": "string", "enum": DIMENSIONS, "description": "What to compare (default page)."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_ROWS, "description": "Items per list (default 10)."}
                })),
                &[],
            ),
        )
        .annotate(read_only("Trending items")),
        Tool::new(
            "compare_periods",
            "Compare any two date ranges side by side: the headline metrics, or a dimension's top values with their visitors in both ranges.",
            schema(
                json!({
                    "site": common()["site"].clone(),
                    "a_start": {"type": "string", "format": "date", "description": "First range: first day (YYYY-MM-DD)."},
                    "a_end": {"type": "string", "format": "date", "description": "First range: last day, inclusive."},
                    "b_start": {"type": "string", "format": "date", "description": "Second range: first day."},
                    "b_end": {"type": "string", "format": "date", "description": "Second range: last day, inclusive."},
                    "dimension": {"type": "string", "enum": DIMENSIONS, "description": "Compare a dimension's values instead of the headline metrics."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_ROWS, "description": "Rows for a dimension (default 25)."},
                    "filters": common()["filters"].clone()
                }),
                &["a_start", "a_end", "b_start", "b_end"],
            ),
        )
        .annotate(read_only("Compare two periods")),
        Tool::new(
            "get_realtime",
            "Live visitors (last 5 minutes), page views per minute for the last N minutes, and optionally the most recent page views and events. Nothing identifies a visitor.",
            schema(
                json!({
                    "site": common()["site"].clone(),
                    "minutes": {"type": "integer", "minimum": 1, "maximum": 30, "description": "Minutes of per-minute page views (default 30)."},
                    "recent": {"type": "integer", "minimum": 0, "maximum": 50, "description": "Recent page views and events to list (default 10, max 50)."}
                }),
                &[],
            ),
        )
        .annotate(read_only("Realtime")),
    ]
}

// ---------------------------------------------------------------------------
// Arguments

#[derive(Debug, Default, Deserialize)]
struct CommonArgs {
    site: Option<String>,
    period: Option<String>,
    start: Option<String>,
    end: Option<String>,
    compare: Option<String>,
    filters: Option<Vec<String>>,
}

impl CommonArgs {
    fn params(&self, extra: &[(&str, String)]) -> Params {
        let mut pairs = Vec::new();
        for (k, v) in [
            ("period", &self.period),
            ("start", &self.start),
            ("end", &self.end),
            ("compare", &self.compare),
        ] {
            if let Some(v) = v {
                pairs.push((k.to_string(), v.clone()));
            }
        }
        for f in self.filters.iter().flatten() {
            pairs.push(("filter".to_string(), f.clone()));
        }
        for (k, v) in extra {
            pairs.push(((*k).to_string(), v.clone()));
        }
        Params::from_pairs(pairs)
    }
}

fn parse<T: for<'de> Deserialize<'de>>(args: &JsonObject) -> Result<T, String> {
    serde_json::from_value(Value::Object(args.clone()))
        .map_err(|e| format!("invalid arguments: {e}"))
}

fn err(e: crate::api::ApiError) -> String {
    super::api_error_text(e)
}

/// Client-facing messages for engine errors: validation messages as they
/// are; database errors logged, not shown to the (remote) client.
fn stats_err(e: stats::StatsError) -> String {
    match e {
        stats::StatsError::Invalid(m) => m,
        stats::StatsError::Db(e) => db_err(e),
    }
}

fn db_err(e: rusqlite::Error) -> String {
    if crate::api::interrupted(&e) {
        return "the query took too long; try a shorter period or fewer filters".into();
    }
    tracing::error!(error = %e, "MCP tool failed");
    "something went wrong".into()
}

/// Sites the caller can read (`None`: the whole instance).
fn readable(conn: &Connection, p: Option<&Principal>) -> Result<Vec<Site>, String> {
    let all = sites::load_all(conn).map_err(db_err)?;
    Ok(all
        .into_iter()
        .filter(|s| p.is_none_or(|p| p.can_read(s.id)))
        .collect())
}

fn pick_site(conn: &Connection, p: Option<&Principal>, code: Option<&str>) -> Result<Site, String> {
    let list = readable(conn, p)?;
    match code {
        Some(c) => list
            .into_iter()
            .find(|s| s.code == c)
            .ok_or_else(|| format!("no site {c:?} is available; call list_sites")),
        None => match list.len() {
            0 => Err("no sites are available to this connection".into()),
            1 => Ok(list.into_iter().next().unwrap()),
            _ => Err(format!(
                "several sites are available; pass `site` (one of: {})",
                list.iter()
                    .map(|s| s.code.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        },
    }
}

fn site_ref(site: &Site) -> Result<SiteRef, String> {
    SiteRef::new(site.id, &site.timezone).map_err(stats_err)
}

// ---------------------------------------------------------------------------
// Output helpers

fn num(v: f64) -> String {
    let neg = v < 0.0;
    let s = format!("{:.0}", v.abs());
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if neg { format!("-{out}") } else { out }
}

fn change_text(c: Option<f64>) -> String {
    match c {
        Some(c) => format!(
            " ({}{:.1}% vs comparison)",
            if c >= 0.0 { "+" } else { "" },
            c * 100.0
        ),
        None => String::new(),
    }
}

/// A breakdown row. Values supplied by visitors go under `untrusted`.
fn item_json(d: Dimension, it: &Item) -> Value {
    let mut m = Map::new();
    let mut ident = Map::new();
    ident.insert("value".into(), json!(it.value));
    if let Some(l) = &it.label {
        ident.insert(
            if matches!(
                d,
                Dimension::Page | Dimension::EntryPage | Dimension::ExitPage
            ) {
                "title"
            } else {
                "label"
            }
            .into(),
            json!(l),
        );
    }
    if d.is_untrusted() {
        m.insert("untrusted".into(), Value::Object(ident));
    } else {
        m.extend(ident);
    }
    m.insert("visitors".into(), json!(it.visitors));
    m.insert(
        if d == Dimension::Event {
            "events"
        } else {
            "pageviews"
        }
        .into(),
        json!(it.pageviews),
    );
    if let Some(v) = it.visits {
        m.insert("visits".into(), json!(v));
    }
    if let Some(s) = it.share {
        m.insert("share".into(), json!((s * 1000.0).round() / 1000.0));
    }
    if let Some(p) = it.previous_visitors {
        m.insert("previous_visitors".into(), json!(p));
    }
    if let Some(c) = it.change {
        m.insert("change".into(), json!((c * 1000.0).round() / 1000.0));
    }
    Value::Object(m)
}

fn dim(name: &str) -> Result<Dimension, String> {
    name.parse::<Dimension>().map_err(|e| e.0)
}

fn period_json(info: &PeriodInfo) -> Value {
    serde_json::to_value(info).unwrap_or(Value::Null)
}

/// Resolve site, period and filters for the common arguments.
fn query(
    conn: &Connection,
    p: Option<&Principal>,
    a: &CommonArgs,
    extra: &[(&str, String)],
) -> Result<(Site, SiteRef, Query, PeriodInfo, Params), String> {
    let site = pick_site(conn, p, a.site.as_deref())?;
    let sref = site_ref(&site)?;
    let params = a.params(extra);
    let (q, info) = resolve_query(conn, &sref, &site.timezone, &params).map_err(err)?;
    Ok((site, sref, q, info, params))
}

// ---------------------------------------------------------------------------
// Tools

pub fn call(
    conn: &Connection,
    p: Option<&Principal>,
    name: &str,
    args: &JsonObject,
) -> Result<Output, String> {
    match name {
        "list_sites" => list_sites(conn, p),
        "get_summary" => get_summary(conn, p, args),
        "get_timeseries" => get_timeseries(conn, p, args),
        "get_breakdown" => get_breakdown(conn, p, args),
        "get_trending" => get_trending(conn, p, args),
        "compare_periods" => compare_periods(conn, p, args),
        "get_realtime" => get_realtime(conn, p, args),
        other => Err(format!("unknown tool {other:?}")),
    }
}

fn list_sites(conn: &Connection, p: Option<&Principal>) -> Result<Output, String> {
    let list = readable(conn, p)?;
    let mut sites_json = Vec::new();
    for s in &list {
        let tz = jiff::tz::TimeZone::get(&s.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
        let bounds = stats::data_bounds(conn, s.id).map_err(stats_err)?;
        let date = |t: i64| {
            stats::period::local_date(t, &tz)
                .ok()
                .map(|d| d.to_string())
        };
        sites_json.push(json!({
            "code": s.code,
            "name": s.name,
            "domains": s.domains,
            "timezone": s.timezone,
            "first_data": bounds.and_then(|b| date(b.0)),
            "last_data": bounds.and_then(|b| date(b.1)),
        }));
    }
    let summary = match list.len() {
        0 => "No sites are available to this connection.".to_string(),
        n => format!(
            "{n} site{} available: {}.",
            if n == 1 { "" } else { "s" },
            list.iter()
                .map(|s| s.code.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    Ok(Output {
        value: json!({ "sites": sites_json }),
        summary,
        metrics: Vec::new(),
    })
}

fn summary_json(s: &stats::Summary) -> Value {
    let mut m = Map::new();
    for metric in Metric::ALL {
        let v = s.get(metric);
        m.insert(
            metric.as_str().into(),
            json!({"value": v.value, "previous": v.previous, "change": v.change}),
        );
    }
    Value::Object(m)
}

fn get_summary(
    conn: &Connection,
    p: Option<&Principal>,
    args: &JsonObject,
) -> Result<Output, String> {
    let a: CommonArgs = parse(args)?;
    let (site, sref, q, info, _) = query(conn, p, &a, &[])?;
    let s = stats::summary(conn, &sref, &q).map_err(stats_err)?;
    let top_opts = BreakdownOptions {
        limit: 5,
        ..Default::default()
    };
    let mut top = Map::new();
    for (key, d) in [
        ("pages", Dimension::Page),
        ("sources", Dimension::Source),
        ("countries", Dimension::Country),
        ("events", Dimension::Event),
    ] {
        let b = stats::breakdown(conn, &sref, &q, d, &top_opts).map_err(stats_err)?;
        top.insert(
            key.into(),
            Value::Array(b.items.iter().map(|it| item_json(d, it)).collect()),
        );
    }
    let v = |m: Metric| s.get(m);
    let summary = format!(
        "Site {}, {} to {}{}: {} visitors{}, {} visits, {} page views{}, bounce rate {}, {} events. \
         The top pages, sources, countries and events are in the structured result; values supplied \
         by visitors are under `untrusted`.",
        site.code,
        info.start,
        info.end,
        if info.in_progress { " (so far)" } else { "" },
        num(v(Metric::Visitors).value.unwrap_or(0.0)),
        change_text(v(Metric::Visitors).change),
        num(v(Metric::Visits).value.unwrap_or(0.0)),
        num(v(Metric::Pageviews).value.unwrap_or(0.0)),
        change_text(v(Metric::Pageviews).change),
        v(Metric::BounceRate)
            .value
            .map_or("n/a".into(), |b| format!("{:.1}%", b * 100.0)),
        num(v(Metric::Events).value.unwrap_or(0.0)),
    );
    Ok(Output {
        value: json!({
            "site": site.code,
            "period": period_json(&info),
            "filters": q.filters.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
            "metrics": summary_json(&s),
            "top": top,
        }),
        summary,
        metrics: metric_defs(&Metric::ALL),
    })
}

#[derive(Deserialize)]
struct SeriesArgs {
    #[serde(flatten)]
    common: CommonArgs,
    metrics: Option<Vec<String>>,
    granularity: Option<String>,
}

const MAX_POINTS: usize = 200;

fn get_timeseries(
    conn: &Connection,
    p: Option<&Principal>,
    args: &JsonObject,
) -> Result<Output, String> {
    let a: SeriesArgs = parse(args)?;
    let mut extra = Vec::new();
    if let Some(m) = &a.metrics {
        extra.push(("metric", m.join(",")));
    }
    if let Some(g) = &a.granularity {
        if g == "minute" {
            return Err(
                "minute granularity is for get_realtime; use hour, day, week or month".into(),
            );
        }
        extra.push(("granularity", g.clone()));
    }
    let (site, sref, q, info, params) = query(conn, p, &a.common, &extra)?;
    let (metrics, g) = series_options(&params, &q).map_err(err)?;
    let buckets = stats::period::buckets(&q.range, g, &sref.tz).map_err(|e| e.0)?;
    if buckets.len() > MAX_POINTS {
        return Err(format!(
            "{} {} buckets is more than {MAX_POINTS}; choose a coarser granularity or a shorter period",
            buckets.len(),
            g.as_str()
        ));
    }
    let ts = stats::timeseries(conn, &sref, &q, &metrics, g).map_err(stats_err)?;
    let points: Vec<Value> = ts
        .points
        .iter()
        .map(|pt| {
            let mut o = json!({"bucket": pt.label, "values": pt.values});
            if let (Some(l), Some(prev)) = (&pt.previous_label, &pt.previous) {
                o["previous_bucket"] = json!(l);
                o["previous"] = json!(prev);
            }
            o
        })
        .collect();
    let names: Vec<&str> = metrics.iter().map(|m| m.as_str()).collect();
    let summary = format!(
        "Site {}, {} to {}: {} {} buckets of {} (with the comparison aligned where requested).",
        site.code,
        info.start,
        info.end,
        points.len(),
        ts.granularity,
        names.join(", ")
    );
    Ok(Output {
        value: json!({
            "site": site.code,
            "period": period_json(&info),
            "filters": q.filters.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
            "granularity": ts.granularity,
            "metrics": names,
            "points": points,
        }),
        summary,
        metrics: metric_defs(&metrics),
    })
}

#[derive(Deserialize)]
struct BreakdownArgs {
    #[serde(flatten)]
    common: CommonArgs,
    dimension: String,
    limit: Option<usize>,
    offset: Option<usize>,
    search: Option<String>,
    sort: Option<String>,
}

fn rows_limit(limit: Option<usize>, default: usize) -> Result<usize, String> {
    match limit {
        None => Ok(default),
        Some(0) => Err("limit must be at least 1".into()),
        Some(l) => Ok(l.min(MAX_ROWS)),
    }
}

fn get_breakdown(
    conn: &Connection,
    p: Option<&Principal>,
    args: &JsonObject,
) -> Result<Output, String> {
    let a: BreakdownArgs = parse(args)?;
    let d = dim(&a.dimension)?;
    let mut extra = vec![("limit", rows_limit(a.limit, DEFAULT_ROWS)?.to_string())];
    if let Some(o) = a.offset {
        extra.push(("offset", o.to_string()));
    }
    if let Some(s) = &a.search {
        extra.push(("search", s.clone()));
    }
    if let Some(s) = &a.sort {
        extra.push(("sort", s.clone()));
    }
    let (site, sref, q, info, params) = query(conn, p, &a.common, &extra)?;
    let opts = breakdown_options(&params).map_err(err)?;
    let b = stats::breakdown(conn, &sref, &q, d, &opts).map_err(stats_err)?;
    let summary = format!(
        "Site {}, {} to {}: {} of {} {} values, ranked by {}{}.",
        site.code,
        info.start,
        info.end,
        b.items.len(),
        b.total,
        d.as_str(),
        if opts.sort == Sort::Pageviews {
            "page views"
        } else {
            "visitors"
        },
        b.items.first().map_or(String::new(), |it| format!(
            "; the first has {} visitors",
            num(it.visitors as f64)
        )),
    );
    let mut metrics = vec![Metric::Visitors];
    metrics.push(if d == Dimension::Event {
        Metric::Events
    } else {
        Metric::Pageviews
    });
    if !d.is_hit_level() {
        metrics.push(Metric::Visits);
    }
    Ok(Output {
        value: json!({
            "site": site.code,
            "period": period_json(&info),
            "filters": q.filters.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
            "dimension": d.as_str(),
            "total": b.total,
            "period_visitors": b.visitors,
            "items": b.items.iter().map(|it| item_json(d, it)).collect::<Vec<_>>(),
        }),
        summary,
        metrics: metric_defs(&metrics),
    })
}

#[derive(Deserialize)]
struct TrendingArgs {
    #[serde(flatten)]
    common: CommonArgs,
    dimension: Option<String>,
    limit: Option<usize>,
}

fn trend_json(d: Dimension, it: &stats::TrendItem) -> Value {
    let mut m = Map::new();
    let mut ident = Map::new();
    ident.insert("value".into(), json!(it.value));
    if let Some(l) = &it.label {
        ident.insert("label".into(), json!(l));
    }
    if d.is_untrusted() {
        m.insert("untrusted".into(), Value::Object(ident));
    } else {
        m.extend(ident);
    }
    m.insert("visitors".into(), json!(it.visitors));
    m.insert("previous_visitors".into(), json!(it.previous_visitors));
    m.insert("change".into(), json!(it.change));
    if let Some(r) = it.relative_change {
        m.insert(
            "relative_change".into(),
            json!((r * 1000.0).round() / 1000.0),
        );
    }
    Value::Object(m)
}

fn get_trending(
    conn: &Connection,
    p: Option<&Principal>,
    args: &JsonObject,
) -> Result<Output, String> {
    let a: TrendingArgs = parse(args)?;
    if a.common.compare.as_deref() == Some("none") {
        return Err("trending needs a comparison; use compare previous or year".into());
    }
    let d = dim(a.dimension.as_deref().unwrap_or("page"))?;
    let limit = rows_limit(a.limit, 10)?;
    let (site, sref, q, info, _) = query(conn, p, &a.common, &[])?;
    let t = stats::trending(conn, &sref, &q, d, limit).map_err(stats_err)?;
    let list = |v: &[stats::TrendItem]| v.iter().map(|it| trend_json(d, it)).collect::<Vec<_>>();
    let summary = format!(
        "Site {}, {} to {} versus {} to {}: {} risers, {} fallers and {} newcomers by {} (items under {} visitors left out).",
        site.code,
        info.start,
        info.end,
        info.compare_start.as_deref().unwrap_or("?"),
        info.compare_end.as_deref().unwrap_or("?"),
        t.risers.len(),
        t.fallers.len(),
        t.newcomers.len(),
        d.as_str(),
        t.min_visitors,
    );
    Ok(Output {
        value: json!({
            "site": site.code,
            "period": period_json(&info),
            "filters": q.filters.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
            "dimension": d.as_str(),
            "min_visitors": t.min_visitors,
            "risers": list(&t.risers),
            "fallers": list(&t.fallers),
            "newcomers": list(&t.newcomers),
        }),
        summary,
        metrics: metric_defs(&[Metric::Visitors]),
    })
}

#[derive(Deserialize)]
struct CompareArgs {
    site: Option<String>,
    a_start: String,
    a_end: String,
    b_start: String,
    b_end: String,
    dimension: Option<String>,
    limit: Option<usize>,
    filters: Option<Vec<String>>,
}

fn range(start: &str, end: &str, tz: &jiff::tz::TimeZone) -> Result<Range, String> {
    let s: jiff::civil::Date = start
        .parse()
        .map_err(|_| format!("invalid date {start:?} (use YYYY-MM-DD)"))?;
    let e: jiff::civil::Date = end
        .parse()
        .map_err(|_| format!("invalid date {end:?} (use YYYY-MM-DD)"))?;
    if e < s {
        return Err(format!("{end} is before {start}"));
    }
    Range::for_dates(s, e, tz, jiff::Timestamp::now().as_second() + 1).map_err(|e| e.0)
}

fn compare_periods(
    conn: &Connection,
    p: Option<&Principal>,
    args: &JsonObject,
) -> Result<Output, String> {
    let a: CompareArgs = parse(args)?;
    let site = pick_site(conn, p, a.site.as_deref())?;
    let sref = site_ref(&site)?;
    let ra = range(&a.a_start, &a.a_end, &sref.tz)?;
    let rb = range(&a.b_start, &a.b_end, &sref.tz)?;
    let filters = Filter::parse_all(a.filters.as_deref().unwrap_or(&[])).map_err(|e| e.0)?;
    let q = Query {
        range: ra,
        compare: Some(rb),
        filters,
    };
    let ranges = json!({
        "a": {"start": a.a_start, "end": a.a_end},
        "b": {"start": a.b_start, "end": a.b_end},
    });
    let filters_json: Vec<String> = q.filters.iter().map(|f| f.to_string()).collect();
    match a.dimension.as_deref() {
        None => {
            let s = stats::summary(conn, &sref, &q).map_err(stats_err)?;
            let mut m = Map::new();
            for metric in Metric::ALL {
                let v = s.get(metric);
                m.insert(
                    metric.as_str().into(),
                    json!({"a": v.value, "b": v.previous, "change": v.change}),
                );
            }
            let vis = s.get(Metric::Visitors);
            let summary = format!(
                "Site {}: {} visitors from {} to {} versus {} from {} to {}{}.",
                site.code,
                num(vis.value.unwrap_or(0.0)),
                a.a_start,
                a.a_end,
                num(vis.previous.unwrap_or(0.0)),
                a.b_start,
                a.b_end,
                change_text(vis.change),
            );
            Ok(Output {
                value: json!({"site": site.code, "ranges": ranges, "filters": filters_json, "metrics": Value::Object(m)}),
                summary,
                metrics: metric_defs(&Metric::ALL),
            })
        }
        Some(name) => {
            let d = dim(name)?;
            let opts = BreakdownOptions {
                limit: rows_limit(a.limit, DEFAULT_ROWS)?,
                ..Default::default()
            };
            let b = stats::breakdown(conn, &sref, &q, d, &opts).map_err(stats_err)?;
            let items: Vec<Value> = b
                .items
                .iter()
                .map(|it| {
                    let mut v = item_json(d, it);
                    if let Some(o) = v.as_object_mut() {
                        // Name the sides after the ranges.
                        if let Some(x) = o.remove("visitors") {
                            o.insert("a_visitors".into(), x);
                        }
                        if let Some(x) = o.remove("previous_visitors") {
                            o.insert("b_visitors".into(), x);
                        }
                    }
                    v
                })
                .collect();
            let summary = format!(
                "Site {}: the top {} {} values from {} to {}, with their visitors from {} to {}.",
                site.code,
                items.len(),
                d.as_str(),
                a.a_start,
                a.a_end,
                a.b_start,
                a.b_end
            );
            Ok(Output {
                value: json!({"site": site.code, "ranges": ranges, "filters": filters_json, "dimension": d.as_str(), "items": items}),
                summary,
                metrics: metric_defs(&[Metric::Visitors]),
            })
        }
    }
}

#[derive(Deserialize)]
struct RealtimeArgs {
    site: Option<String>,
    minutes: Option<usize>,
    recent: Option<usize>,
}

fn get_realtime(
    conn: &Connection,
    p: Option<&Principal>,
    args: &JsonObject,
) -> Result<Output, String> {
    let a: RealtimeArgs = parse(args)?;
    let site = pick_site(conn, p, a.site.as_deref())?;
    let minutes = a.minutes.unwrap_or(30).clamp(1, 30);
    let recent = a.recent.unwrap_or(10).min(50);
    let rt = stats::realtime(conn, site.id, jiff::Timestamp::now().as_second(), recent)
        .map_err(stats_err)?;
    let per_minute = &rt.pageviews_per_minute[30 - minutes..];
    let feed: Vec<Value> = rt
        .feed
        .unwrap_or_default()
        .into_iter()
        .map(|f| {
            json!({
                "kind": f.kind,
                "untrusted": {"path": f.path, "event": f.event, "source": f.source},
                "channel": f.channel,
                "country": f.country,
                "device": f.device,
                "seconds_ago": f.seconds_ago,
            })
        })
        .collect();
    let summary = format!(
        "Site {}: {} live visitors (last 5 minutes); {} page views in the last {} minutes.",
        site.code,
        num(rt.live_visitors as f64),
        num(per_minute.iter().sum::<i64>() as f64),
        minutes
    );
    let mut metrics = metric_defs(&[Metric::Pageviews]);
    metrics.push(("live_visitors", LIVE_DEFINITION));
    Ok(Output {
        value: json!({
            "site": site.code,
            "live_visitors": rt.live_visitors,
            "pageviews_per_minute": per_minute,
            "recent": feed,
        }),
        summary,
        metrics,
    })
}
