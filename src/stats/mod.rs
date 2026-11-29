// SPDX-License-Identifier: MIT OR Apache-2.0

//! The statistics engine (SPEC §3, §8).
//!
//! # Definitions
//!
//! - **Page views** and **events** count hits whose timestamp is in the
//!   period.
//! - **Visits** count visits that *start* in the period; a visit's metrics
//!   (bounce, duration, entry and exit page) belong to it as a whole.
//! - **Visitors** count, per salt day (UTC), each visitor once: it's the
//!   number of visits flagged as their visitor's first of the day. Over
//!   several days it's the sum of daily visitors, because visitors can't be
//!   linked across days. In a breakdown, a visitor counts once per day and
//!   value (once per page for pages, per source for sources, …). Under a
//!   filter the count uses the flag of the most specific filtered dimension,
//!   so it's exact for one filter value; when a filter matches several pages
//!   or events (alternatives, `contains`, globs), a visitor who matched more
//!   than one counts once per match. Under a page filter, a visitor counts
//!   if they had any hit on the page (a page view or an event).
//! - **Bounce rate** = visits with exactly one page view and no events ÷
//!   visits.
//! - **Visit duration** = average time from first to last action, over
//!   visits with more than one action (single-action visits have no
//!   measurable duration).
//! - **Live visitors** = distinct visits with a hit in the last 5 minutes
//!   (a visitor can't have two visits within 30 minutes, so this equals
//!   distinct visitor IDs).

pub mod filter;
pub mod period;

use std::collections::HashMap;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde::Serialize;

use crate::classify::Channel;
use crate::record::{
    HIT_FIRST_EVENT, HIT_FIRST_PAGE, HIT_FIRST_PATH, VISIT_FIRST, VISIT_FIRST_CAMPAIGN,
    VISIT_FIRST_CHANNEL, VISIT_FIRST_ENTRY, VISIT_FIRST_EXIT, VISIT_FIRST_REFERRER,
    VISIT_FIRST_SOURCE,
};
use filter::{Dimension, Filter, Op, Scope, Sql, Table, compile_all};
use period::{Bucket, Granularity, Range};

#[derive(Debug)]
pub enum StatsError {
    Invalid(String),
    Db(rusqlite::Error),
}

impl std::fmt::Display for StatsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StatsError::Invalid(m) => f.write_str(m),
            StatsError::Db(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for StatsError {}

impl From<rusqlite::Error> for StatsError {
    fn from(e: rusqlite::Error) -> Self {
        StatsError::Db(e)
    }
}

impl From<filter::FilterError> for StatsError {
    fn from(e: filter::FilterError) -> Self {
        StatsError::Invalid(e.0)
    }
}

impl From<period::PeriodError> for StatsError {
    fn from(e: period::PeriodError) -> Self {
        StatsError::Invalid(e.0)
    }
}

pub type Result<T> = std::result::Result<T, StatsError>;

/// The site a query runs against.
#[derive(Debug, Clone)]
pub struct SiteRef {
    pub id: i64,
    pub tz: jiff::tz::TimeZone,
}

impl SiteRef {
    pub fn new(id: i64, timezone: &str) -> Result<SiteRef> {
        let tz = jiff::tz::TimeZone::get(timezone)
            .map_err(|e| StatsError::Invalid(format!("time zone {timezone:?}: {e}")))?;
        Ok(SiteRef { id, tz })
    }
}

/// A period with its optional comparison and filters.
#[derive(Debug, Clone)]
pub struct Query {
    pub range: Range,
    pub compare: Option<Range>,
    pub filters: Vec<Filter>,
}

// ---------------------------------------------------------------------------
// Aggregates

/// Additive aggregates from which every metric is derived.
#[derive(Debug, Clone, Copy, Default)]
struct Agg {
    visits: i64,
    bounces: i64,
    duration_sum: i64,
    duration_n: i64,
    visit_visitors: i64,
    pageviews: i64,
    events: i64,
    first_pages: i64,
    first_events: i64,
}

impl Agg {
    fn add(&mut self, o: &Agg) {
        self.visits += o.visits;
        self.bounces += o.bounces;
        self.duration_sum += o.duration_sum;
        self.duration_n += o.duration_n;
        self.visit_visitors += o.visit_visitors;
        self.pageviews += o.pageviews;
        self.events += o.events;
        self.first_pages += o.first_pages;
        self.first_events += o.first_events;
    }

    fn visitors(&self, src: VisitorSource) -> i64 {
        match src {
            VisitorSource::Visits(_) => self.visit_visitors,
            VisitorSource::FirstPage => self.first_pages,
            VisitorSource::FirstEvent => self.first_events,
        }
    }

    fn metric(&self, m: Metric, src: VisitorSource) -> Option<f64> {
        let ratio = |a: i64, b: i64| (b > 0).then(|| a as f64 / b as f64);
        match m {
            Metric::Visitors => Some(self.visitors(src) as f64),
            Metric::Visits => Some(self.visits as f64),
            Metric::Pageviews => Some(self.pageviews as f64),
            Metric::Events => Some(self.events as f64),
            Metric::ViewsPerVisit => ratio(self.pageviews, self.visits),
            Metric::BounceRate => ratio(self.bounces, self.visits),
            Metric::VisitDuration => ratio(self.duration_sum, self.duration_n),
        }
    }
}

/// Which flag counts visitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitorSource {
    Visits(u8),
    FirstPage,
    FirstEvent,
}

/// The visitor flag for the most specific positively filtered dimension.
fn visitor_source(filters: &[Filter]) -> VisitorSource {
    let has = |d: Dimension| filters.iter().any(|f| f.dim == d && f.op != Op::IsNot);
    if has(Dimension::Page) {
        return VisitorSource::FirstPage;
    }
    if has(Dimension::Event) {
        return VisitorSource::FirstEvent;
    }
    for (d, flag) in [
        (Dimension::EntryPage, VISIT_FIRST_ENTRY),
        (Dimension::ExitPage, VISIT_FIRST_EXIT),
        (Dimension::Referrer, VISIT_FIRST_REFERRER),
        (Dimension::UtmSource, VISIT_FIRST_CAMPAIGN),
        (Dimension::UtmMedium, VISIT_FIRST_CAMPAIGN),
        (Dimension::UtmCampaign, VISIT_FIRST_CAMPAIGN),
        (Dimension::UtmContent, VISIT_FIRST_CAMPAIGN),
        (Dimension::UtmTerm, VISIT_FIRST_CAMPAIGN),
        (Dimension::Source, VISIT_FIRST_SOURCE),
        (Dimension::Channel, VISIT_FIRST_CHANNEL),
    ] {
        if has(d) {
            return VisitorSource::Visits(flag);
        }
    }
    VisitorSource::Visits(VISIT_FIRST)
}

/// The visit flag that counts visitors for a visit-level dimension.
fn dimension_flag(d: Dimension) -> u8 {
    match d {
        Dimension::EntryPage => VISIT_FIRST_ENTRY,
        Dimension::ExitPage => VISIT_FIRST_EXIT,
        Dimension::Channel => VISIT_FIRST_CHANNEL,
        Dimension::Source => VISIT_FIRST_SOURCE,
        Dimension::Referrer => VISIT_FIRST_REFERRER,
        Dimension::UtmSource
        | Dimension::UtmMedium
        | Dimension::UtmCampaign
        | Dimension::UtmContent
        | Dimension::UtmTerm => VISIT_FIRST_CAMPAIGN,
        _ => VISIT_FIRST,
    }
}

fn scope(site: &SiteRef, r: &Range) -> Scope {
    Scope {
        site_id: site.id,
        start: r.start,
        end: r.end,
    }
}

/// Aggregates for `[r.start, r.end)`, grouped into slots of `slot` seconds
/// (or one group when `slot` is 0).
fn aggregate(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    filters: &[Filter],
    vflag: u8,
    slot: i64,
) -> Result<HashMap<i64, Agg>> {
    let sc = scope(site, r);
    let mut out: HashMap<i64, Agg> = HashMap::new();
    let group = |col: &str| {
        if slot > 0 {
            (
                format!("{col} / {slot}"),
                format!(" GROUP BY {col} / {slot}"),
            )
        } else {
            ("0".to_string(), String::new())
        }
    };

    let (key, grp) = group("v.start_ts");
    let f = compile_all(Table::Visits, filters, &sc);
    let sql = format!(
        "SELECT {key}, count(*), sum(v.pageviews = 1 AND v.events = 0),
                sum(CASE WHEN v.pageviews + v.events > 1 THEN v.end_ts - v.start_ts ELSE 0 END),
                sum(v.pageviews + v.events > 1), sum((v.flags & {vflag}) != 0)
         FROM visits v
         WHERE v.site_id = ? AND v.start_ts >= ? AND v.start_ts < ?{}{grp}",
        f.text
    );
    let mut params: Vec<Value> = vec![site.id.into(), r.start.into(), r.end.into()];
    params.extend(f.params);
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params_from_iter(params))?;
    while let Some(row) = rows.next()? {
        let a = out.entry(row.get(0)?).or_default();
        a.visits += row.get::<_, Option<i64>>(1)?.unwrap_or(0);
        a.bounces += row.get::<_, Option<i64>>(2)?.unwrap_or(0);
        a.duration_sum += row.get::<_, Option<i64>>(3)?.unwrap_or(0);
        a.duration_n += row.get::<_, Option<i64>>(4)?.unwrap_or(0);
        a.visit_visitors += row.get::<_, Option<i64>>(5)?.unwrap_or(0);
    }

    let (key, grp) = group("h.ts");
    let f = compile_all(Table::Hits, filters, &sc);
    let sql = format!(
        "SELECT {key}, sum(h.kind = 0), sum(h.kind = 1),
                sum((h.flags & {HIT_FIRST_PATH}) != 0),
                sum(h.kind = 1 AND (h.flags & {HIT_FIRST_EVENT}) != 0)
         FROM hits h
         WHERE h.site_id = ? AND h.ts >= ? AND h.ts < ?{}{grp}",
        f.text
    );
    let mut params: Vec<Value> = vec![site.id.into(), r.start.into(), r.end.into()];
    params.extend(f.params);
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params_from_iter(params))?;
    while let Some(row) = rows.next()? {
        let a = out.entry(row.get(0)?).or_default();
        a.pageviews += row.get::<_, Option<i64>>(1)?.unwrap_or(0);
        a.events += row.get::<_, Option<i64>>(2)?.unwrap_or(0);
        a.first_pages += row.get::<_, Option<i64>>(3)?.unwrap_or(0);
        a.first_events += row.get::<_, Option<i64>>(4)?.unwrap_or(0);
    }
    Ok(out)
}

fn vflag_of(src: VisitorSource) -> u8 {
    match src {
        VisitorSource::Visits(f) => f,
        _ => VISIT_FIRST,
    }
}

// ---------------------------------------------------------------------------
// Summary

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    Visitors,
    Visits,
    Pageviews,
    ViewsPerVisit,
    BounceRate,
    VisitDuration,
    Events,
}

impl Metric {
    pub const ALL: [Metric; 7] = [
        Metric::Visitors,
        Metric::Visits,
        Metric::Pageviews,
        Metric::ViewsPerVisit,
        Metric::BounceRate,
        Metric::VisitDuration,
        Metric::Events,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Metric::Visitors => "visitors",
            Metric::Visits => "visits",
            Metric::Pageviews => "pageviews",
            Metric::ViewsPerVisit => "views_per_visit",
            Metric::BounceRate => "bounce_rate",
            Metric::VisitDuration => "visit_duration",
            Metric::Events => "events",
        }
    }

    /// The normative definition (§3), for API and MCP descriptions.
    pub fn definition(self) -> &'static str {
        match self {
            Metric::Visitors => {
                "Distinct visitors per day, summed over the days of the period (visitors can't be linked across days)."
            }
            Metric::Visits => {
                "Runs of activity by one visitor with no gap over 30 minutes, counted by start time."
            }
            Metric::Pageviews => "Page loads and navigations recorded by the tracker.",
            Metric::ViewsPerVisit => "Page views ÷ visits.",
            Metric::BounceRate => "Visits with exactly one page view and no events ÷ visits (0–1).",
            Metric::VisitDuration => {
                "Average seconds from a visit's first to last action, over visits with more than one action."
            }
            Metric::Events => "Named actions such as sign-ups, downloads and outbound clicks.",
        }
    }
}

impl std::str::FromStr for Metric {
    type Err = StatsError;
    fn from_str(s: &str) -> Result<Self> {
        Metric::ALL
            .into_iter()
            .find(|m| m.as_str() == s)
            .ok_or_else(|| StatsError::Invalid(format!("unknown metric {s:?}")))
    }
}

/// A value with its comparison.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Value2 {
    pub value: Option<f64>,
    pub previous: Option<f64>,
    /// Relative change, e.g. 0.25 for +25%; None without a comparison or
    /// when the previous value is zero or undefined.
    pub change: Option<f64>,
}

fn change(cur: Option<f64>, prev: Option<f64>) -> Option<f64> {
    match (cur, prev) {
        (Some(c), Some(p)) if p != 0.0 => Some((c - p) / p),
        _ => None,
    }
}

fn value2(cur: Option<f64>, prev: Option<f64>) -> Value2 {
    Value2 {
        value: cur,
        previous: prev,
        change: change(cur, prev),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub visitors: Value2,
    pub visits: Value2,
    pub pageviews: Value2,
    pub views_per_visit: Value2,
    pub bounce_rate: Value2,
    pub visit_duration: Value2,
    pub events: Value2,
}

impl Summary {
    pub fn get(&self, m: Metric) -> Value2 {
        match m {
            Metric::Visitors => self.visitors,
            Metric::Visits => self.visits,
            Metric::Pageviews => self.pageviews,
            Metric::ViewsPerVisit => self.views_per_visit,
            Metric::BounceRate => self.bounce_rate,
            Metric::VisitDuration => self.visit_duration,
            Metric::Events => self.events,
        }
    }
}

fn total(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    filters: &[Filter],
    src: VisitorSource,
) -> Result<Agg> {
    let groups = aggregate(conn, site, r, filters, vflag_of(src), 0)?;
    Ok(groups.into_values().fold(Agg::default(), |mut a, b| {
        a.add(&b);
        a
    }))
}

pub fn summary(conn: &Connection, site: &SiteRef, q: &Query) -> Result<Summary> {
    let src = visitor_source(&q.filters);
    let cur = total(conn, site, &q.range, &q.filters, src)?;
    let prev = match &q.compare {
        Some(c) => Some(total(conn, site, c, &q.filters, src)?),
        None => None,
    };
    let v = |m: Metric| value2(cur.metric(m, src), prev.and_then(|p| p.metric(m, src)));
    Ok(Summary {
        visitors: v(Metric::Visitors),
        visits: v(Metric::Visits),
        pageviews: v(Metric::Pageviews),
        views_per_visit: v(Metric::ViewsPerVisit),
        bounce_rate: v(Metric::BounceRate),
        visit_duration: v(Metric::VisitDuration),
        events: v(Metric::Events),
    })
}

// ---------------------------------------------------------------------------
// Time series

#[derive(Debug, Clone, Serialize)]
pub struct Point {
    /// Local start of the bucket (RFC 3339, or a date for day/week/month).
    pub label: String,
    pub start: i64,
    pub end: i64,
    pub values: HashMap<&'static str, Option<f64>>,
    /// The aligned comparison bucket, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<HashMap<&'static str, Option<f64>>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimeSeries {
    pub granularity: &'static str,
    pub metrics: Vec<&'static str>,
    pub points: Vec<Point>,
}

fn bucketed(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    filters: &[Filter],
    src: VisitorSource,
    buckets: &[Bucket],
    g: Granularity,
) -> Result<Vec<Agg>> {
    // Local hour boundaries fall on UTC quarter hours in every zone in use,
    // so 15-minute slots map exactly onto buckets.
    let slot = if g == Granularity::Minute { 60 } else { 900 };
    let groups = aggregate(conn, site, r, filters, vflag_of(src), slot)?;
    let mut out = vec![Agg::default(); buckets.len()];
    for (k, a) in groups {
        let t = k * slot;
        let i = buckets.partition_point(|b| b.start <= t);
        if i > 0 && t < buckets[i - 1].end {
            out[i - 1].add(&a);
        }
    }
    Ok(out)
}

pub fn timeseries(
    conn: &Connection,
    site: &SiteRef,
    q: &Query,
    metrics: &[Metric],
    g: Granularity,
) -> Result<TimeSeries> {
    if metrics.is_empty() {
        return Err(StatsError::Invalid("no metrics requested".into()));
    }
    let src = visitor_source(&q.filters);
    let buckets = period::buckets(&q.range, g, &site.tz)?;
    let cur = bucketed(conn, site, &q.range, &q.filters, src, &buckets, g)?;
    let prev = match &q.compare {
        Some(c) => {
            let pb = period::buckets(c, g, &site.tz)?;
            let pa = bucketed(conn, site, c, &q.filters, src, &pb, g)?;
            Some((pb, pa))
        }
        None => None,
    };
    let values = |a: &Agg, bucket: &Bucket, cutoff: i64| -> HashMap<&'static str, Option<f64>> {
        metrics
            .iter()
            .map(|m| {
                // Buckets that start after the data cutoff (later today) have
                // no data yet: null, not zero.
                let v = if bucket.start >= cutoff {
                    None
                } else {
                    a.metric(*m, src).or(Some(0.0))
                };
                let v = match m {
                    Metric::ViewsPerVisit | Metric::BounceRate | Metric::VisitDuration
                        if a.visits == 0 =>
                    {
                        None
                    }
                    _ => v,
                };
                (m.as_str(), v)
            })
            .collect()
    };
    let points = buckets
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let (previous_label, previous) = match &prev {
                Some((pb, pa)) if i < pb.len() => (
                    Some(pb[i].label.clone()),
                    Some(values(
                        &pa[i],
                        &pb[i],
                        q.compare.as_ref().map_or(i64::MAX, |c| c.end),
                    )),
                ),
                _ => (None, None),
            };
            Point {
                label: b.label.clone(),
                start: b.start,
                end: b.end,
                values: values(&cur[i], b, q.range.end),
                previous_label,
                previous,
            }
        })
        .collect();
    Ok(TimeSeries {
        granularity: g.as_str(),
        metrics: metrics.iter().map(|m| m.as_str()).collect(),
        points,
    })
}

// ---------------------------------------------------------------------------
// Breakdowns

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Visitors,
    Pageviews,
}

impl std::str::FromStr for Sort {
    type Err = StatsError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "visitors" => Ok(Sort::Visitors),
            "pageviews" | "count" => Ok(Sort::Pageviews),
            _ => Err(StatsError::Invalid(format!(
                "unknown sort {s:?} (use visitors or pageviews)"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BreakdownOptions {
    pub limit: usize,
    pub offset: usize,
    pub search: Option<String>,
    pub sort: Sort,
}

impl Default for BreakdownOptions {
    fn default() -> Self {
        BreakdownOptions {
            limit: 10,
            offset: 0,
            search: None,
            sort: Sort::Visitors,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    /// The value as stored (and as used in filters), e.g. a path, a country
    /// code or `search` for a channel. Empty for "unknown".
    pub value: String,
    /// A display name where it differs from `value` (channel and device
    /// names, page titles).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub visitors: i64,
    /// Page views; for the event dimension, the number of events.
    pub pageviews: i64,
    /// Visits, for visit-level dimensions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visits: Option<i64>,
    /// Share of the period's visitors (0–1).
    pub share: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_visitors: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_pageviews: Option<i64>,
    /// Relative change in visitors.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Breakdown {
    pub dimension: &'static str,
    /// Number of distinct values (for pagination).
    pub total: i64,
    pub visitors: Option<f64>,
    pub items: Vec<Item>,
}

/// How a dimension is grouped: the SQL key expression on alias `a` and the
/// join it needs (`{a}` is substituted).
struct DimSql {
    key: &'static str,
    join: &'static str,
    /// Exclude rows whose key is empty (no referrer, no campaign value…).
    skip_empty: bool,
}

fn dim_sql(d: Dimension) -> DimSql {
    let j = |key, join, skip_empty| DimSql {
        key,
        join,
        skip_empty,
    };
    match d {
        Dimension::Page => j("d.path", "JOIN paths d ON d.id = {a}.path_id", false),
        Dimension::Event => j("d.name", "JOIN event_names d ON d.id = {a}.event_id", false),
        Dimension::EntryPage => j("d.path", "JOIN paths d ON d.id = {a}.entry_path_id", false),
        Dimension::ExitPage => j("d.path", "JOIN paths d ON d.id = {a}.exit_path_id", false),
        Dimension::Channel => j("CAST({a}.channel AS TEXT)", "", false),
        Dimension::Device => j("CAST({a}.device AS TEXT)", "", false),
        Dimension::Language => j("coalesce({a}.language, '')", "", false),
        Dimension::Source => j("d.name", "JOIN sources d ON d.id = {a}.source_id", false),
        Dimension::Referrer => j("d.url", "JOIN referrers d ON d.id = {a}.referrer_id", true),
        Dimension::UtmSource => j(
            "d.source",
            "JOIN campaigns d ON d.id = {a}.campaign_id",
            true,
        ),
        Dimension::UtmMedium => j(
            "d.medium",
            "JOIN campaigns d ON d.id = {a}.campaign_id",
            true,
        ),
        Dimension::UtmCampaign => j(
            "d.campaign",
            "JOIN campaigns d ON d.id = {a}.campaign_id",
            true,
        ),
        Dimension::UtmContent => j(
            "d.content",
            "JOIN campaigns d ON d.id = {a}.campaign_id",
            true,
        ),
        Dimension::UtmTerm => j("d.term", "JOIN campaigns d ON d.id = {a}.campaign_id", true),
        Dimension::Country => j(
            "d.country",
            "JOIN locations d ON d.id = {a}.location_id",
            false,
        ),
        Dimension::Region => j(
            "d.region",
            "JOIN locations d ON d.id = {a}.location_id",
            true,
        ),
        Dimension::Browser => j("d.name", "JOIN browsers d ON d.id = {a}.browser_id", false),
        Dimension::BrowserVersion => j(
            "trim(d.name || ' ' || d.version)",
            "JOIN browsers d ON d.id = {a}.browser_id",
            false,
        ),
        Dimension::System => j("d.name", "JOIN systems d ON d.id = {a}.system_id", false),
        Dimension::SystemVersion => j(
            "trim(d.name || ' ' || d.version)",
            "JOIN systems d ON d.id = {a}.system_id",
            false,
        ),
    }
}

pub fn channel_label(c: Channel) -> &'static str {
    match c {
        Channel::Direct => "Direct",
        Channel::Website => "Website",
        Channel::Search => "Search",
        Channel::Social => "Social",
        Channel::Email => "Email",
        Channel::Ai => "AI assistant",
        Channel::Campaign => "Campaign",
    }
}

/// Translate stored keys of coded dimensions into values and labels.
fn present(d: Dimension, key: String) -> (String, Option<String>) {
    match d {
        Dimension::Channel => match key.parse().ok().and_then(Channel::from_code) {
            Some(c) => (c.as_str().to_string(), Some(channel_label(c).to_string())),
            None => (key, None),
        },
        Dimension::Device => {
            let names = filter::device_names();
            match names.iter().find(|(c, _)| c.to_string() == key) {
                Some((_, n)) => {
                    let mut label = n.to_string();
                    label[..1].make_ascii_uppercase();
                    (n.to_string(), Some(label))
                }
                None => (key, None),
            }
        }
        _ => (key, None),
    }
}

/// A grouped row: stored key, counts and page title (for page dimensions).
type Row = (String, Counts, Option<String>);

/// One grouped row: key → (visitors, pageviews-or-events, visits).
#[derive(Debug, Clone, Copy, Default)]
struct Counts {
    visitors: i64,
    count: i64,
    visits: i64,
}

/// Group rows of `table` by the dimension key. With `keys`, only those keys
/// (for comparison and secondary metrics); otherwise sorted and paginated.
#[allow(clippy::too_many_arguments)]
fn group(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    filters: &[Filter],
    d: Dimension,
    table: Table,
    keys: Option<&[String]>,
    opts: &BreakdownOptions,
) -> Result<(Vec<Row>, i64)> {
    let ds = dim_sql(d);
    let sc = scope(site, r);
    let (alias, from, time, metrics) = match table {
        Table::Hits => {
            let (kind, flag) = if d == Dimension::Event {
                (1, HIT_FIRST_EVENT)
            } else {
                (0, HIT_FIRST_PAGE)
            };
            // Page views per value of a visit-level dimension count all page
            // views; visitors there come from visits instead.
            let visitors = if d.is_hit_level() {
                format!("sum((h.flags & {flag}) != 0)")
            } else {
                "0".to_string()
            };
            (
                "h",
                "hits h",
                format!("h.ts >= ? AND h.ts < ? AND h.kind = {kind}"),
                format!("{visitors}, count(*), 0"),
            )
        }
        Table::Visits => (
            "v",
            "visits v",
            "v.start_ts >= ? AND v.start_ts < ?".to_string(),
            format!(
                "sum((v.flags & {}) != 0), sum(v.pageviews), count(*)",
                dimension_flag(d)
            ),
        ),
    };
    let key = ds.key.replace("{a}", alias);
    let join = ds.join.replace("{a}", alias);
    let title = if matches!(
        d,
        Dimension::Page | Dimension::EntryPage | Dimension::ExitPage
    ) {
        "max(d.title)"
    } else {
        "NULL"
    };
    let f = compile_all(table, filters, &sc);
    let mut where_extra = Sql::default();
    if ds.skip_empty {
        where_extra.text.push_str(&format!(" AND {key} != ''"));
    }
    if let Some(s) = opts.search.as_deref().filter(|s| !s.is_empty()) {
        where_extra
            .text
            .push_str(&format!(" AND {key} LIKE ? ESCAPE '\\'"));
        let esc: String = s
            .chars()
            .flat_map(|c| {
                if matches!(c, '%' | '_' | '\\') {
                    vec!['\\', c]
                } else {
                    vec![c]
                }
            })
            .collect();
        where_extra.params.push(format!("%{esc}%").into());
    }
    if let Some(keys) = keys {
        if keys.is_empty() {
            return Ok((Vec::new(), 0));
        }
        where_extra.text.push_str(&format!(
            " AND {key} IN ({})",
            vec!["?"; keys.len()].join(",")
        ));
        where_extra
            .params
            .extend(keys.iter().map(|k| Value::from(k.clone())));
    }
    let order = match (opts.sort, table) {
        (Sort::Visitors, Table::Visits) => "3 DESC, 5 DESC, 1",
        (Sort::Visitors, Table::Hits) => "3 DESC, 4 DESC, 1",
        (Sort::Pageviews, _) => "4 DESC, 3 DESC, 1",
    };
    let page = if keys.is_some() {
        String::new()
    } else {
        format!(
            " ORDER BY {order} LIMIT {} OFFSET {}",
            opts.limit, opts.offset
        )
    };
    let sql = format!(
        "SELECT {key}, {title}, {metrics}, count(*) OVER ()
         FROM {from} {join}
         WHERE {alias}.site_id = ? AND {time}{}{}
         GROUP BY 1{page}",
        f.text, where_extra.text
    );
    let mut params: Vec<Value> = vec![site.id.into(), r.start.into(), r.end.into()];
    params.extend(f.params);
    params.extend(where_extra.params);
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params_from_iter(params))?;
    let mut out = Vec::new();
    let mut total = 0;
    while let Some(row) = rows.next()? {
        let key: Option<String> = row.get(0)?;
        let title: Option<String> = row.get(1)?;
        let c = Counts {
            visitors: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
            count: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
            visits: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
        };
        total = row.get(5)?;
        out.push((key.unwrap_or_default(), c, title.filter(|t| !t.is_empty())));
    }
    Ok((out, total))
}

fn breakdown_counts(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    filters: &[Filter],
    d: Dimension,
    keys: Option<&[String]>,
    opts: &BreakdownOptions,
) -> Result<(Vec<Row>, i64)> {
    if d.is_hit_level() {
        return group(conn, site, r, filters, d, Table::Hits, keys, opts);
    }
    // Visit-level: visitors and visits from visits; page views from hits,
    // so they agree with the summary. Entry and exit pages exist only on
    // visits, so their page views are the visits' page views.
    let primary_visits =
        opts.sort == Sort::Visitors || matches!(d, Dimension::EntryPage | Dimension::ExitPage);
    if primary_visits {
        let (mut rows, total) = group(conn, site, r, filters, d, Table::Visits, keys, opts)?;
        if !matches!(d, Dimension::EntryPage | Dimension::ExitPage) {
            let ks: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
            let (pv, _) = group(conn, site, r, filters, d, Table::Hits, Some(&ks), opts)?;
            let pv: HashMap<String, i64> = pv.into_iter().map(|(k, c, _)| (k, c.count)).collect();
            for row in &mut rows {
                row.1.count = pv.get(&row.0).copied().unwrap_or(0);
            }
        }
        Ok((rows, total))
    } else {
        let (mut rows, total) = group(conn, site, r, filters, d, Table::Hits, keys, opts)?;
        let ks: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        let (vs, _) = group(conn, site, r, filters, d, Table::Visits, Some(&ks), opts)?;
        let vs: HashMap<String, Counts> = vs.into_iter().map(|(k, c, _)| (k, c)).collect();
        for row in &mut rows {
            if let Some(c) = vs.get(&row.0) {
                row.1.visitors = c.visitors;
                row.1.visits = c.visits;
            }
        }
        Ok((rows, total))
    }
}

pub fn breakdown(
    conn: &Connection,
    site: &SiteRef,
    q: &Query,
    d: Dimension,
    opts: &BreakdownOptions,
) -> Result<Breakdown> {
    if opts.limit == 0 || opts.limit > 1000 {
        return Err(StatsError::Invalid("limit must be 1–1000".into()));
    }
    let (rows, total) = breakdown_counts(conn, site, &q.range, &q.filters, d, None, opts)?;
    let all_visitors = summary_visitors(conn, site, &q.range, &q.filters)?;
    let prev: Option<HashMap<String, Counts>> = match &q.compare {
        Some(c) => {
            let keys: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
            let (p, _) = breakdown_counts(conn, site, c, &q.filters, d, Some(&keys), opts)?;
            Some(p.into_iter().map(|(k, c, _)| (k, c)).collect())
        }
        None => None,
    };
    let items = rows
        .into_iter()
        .map(|(key, c, title)| {
            let p = prev
                .as_ref()
                .map(|m| m.get(&key).copied().unwrap_or_default());
            let (value, label) = present(d, key);
            Item {
                value,
                label: label.or(title),
                visitors: c.visitors,
                pageviews: c.count,
                visits: (!d.is_hit_level()).then_some(c.visits),
                share: (all_visitors > 0.0).then(|| c.visitors as f64 / all_visitors),
                previous_visitors: p.map(|p| p.visitors),
                previous_pageviews: p.map(|p| p.count),
                change: p.and_then(|p| change(Some(c.visitors as f64), Some(p.visitors as f64))),
            }
        })
        .collect();
    Ok(Breakdown {
        dimension: d.as_str(),
        total,
        visitors: Some(all_visitors),
        items,
    })
}

fn summary_visitors(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    filters: &[Filter],
) -> Result<f64> {
    let src = visitor_source(filters);
    Ok(total(conn, site, r, filters, src)?.visitors(src) as f64)
}

// ---------------------------------------------------------------------------
// Trending (§8.5)

#[derive(Debug, Clone, Serialize)]
pub struct TrendItem {
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub visitors: i64,
    pub previous_visitors: i64,
    pub change: i64,
    /// Relative change; None for newcomers.
    pub relative_change: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Trending {
    pub dimension: &'static str,
    /// Items with fewer visitors than this in both periods are left out.
    pub min_visitors: i64,
    pub risers: Vec<TrendItem>,
    pub fallers: Vec<TrendItem>,
    pub newcomers: Vec<TrendItem>,
}

pub fn trending(
    conn: &Connection,
    site: &SiteRef,
    q: &Query,
    d: Dimension,
    limit: usize,
) -> Result<Trending> {
    let compare = q
        .compare
        .as_ref()
        .ok_or_else(|| StatsError::Invalid("trending needs a comparison period".into()))?;
    let opts = BreakdownOptions {
        limit: 2000,
        ..Default::default()
    };
    let (cur, _) = breakdown_counts(conn, site, &q.range, &q.filters, d, None, &opts)?;
    let (prev, _) = breakdown_counts(conn, site, compare, &q.filters, d, None, &opts)?;
    let total = summary_visitors(conn, site, &q.range, &q.filters)?;
    let min_visitors = ((total * 0.005).ceil() as i64).max(3);
    let mut map: HashMap<String, (i64, i64, Option<String>)> = HashMap::new();
    for (k, c, t) in cur {
        map.entry(k).or_insert((0, 0, t)).0 = c.visitors;
    }
    for (k, c, t) in prev {
        let e = map.entry(k).or_insert((0, 0, t));
        e.1 = c.visitors;
    }
    let mut risers = Vec::new();
    let mut fallers = Vec::new();
    let mut newcomers = Vec::new();
    for (key, (c, p, title)) in map {
        if c.max(p) < min_visitors {
            continue;
        }
        let (value, label) = present(d, key);
        let item = TrendItem {
            value,
            label: label.or(title),
            visitors: c,
            previous_visitors: p,
            change: c - p,
            relative_change: (p > 0).then(|| (c - p) as f64 / p as f64),
        };
        if p == 0 {
            newcomers.push(item);
        } else if c > p {
            risers.push(item);
        } else if c < p {
            fallers.push(item);
        }
    }
    let by = |a: &TrendItem, b: &TrendItem| {
        b.change
            .abs()
            .cmp(&a.change.abs())
            .then_with(|| a.value.cmp(&b.value))
    };
    risers.sort_by(by);
    fallers.sort_by(by);
    newcomers.sort_by(|a, b| {
        b.visitors
            .cmp(&a.visitors)
            .then_with(|| a.value.cmp(&b.value))
    });
    risers.truncate(limit);
    fallers.truncate(limit);
    newcomers.truncate(limit);
    Ok(Trending {
        dimension: d.as_str(),
        min_visitors,
        risers,
        fallers,
        newcomers,
    })
}

// ---------------------------------------------------------------------------
// Realtime (§8.6)

#[derive(Debug, Clone, Serialize)]
pub struct FeedItem {
    pub kind: &'static str,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    pub source: String,
    pub channel: &'static str,
    pub country: Option<String>,
    pub device: &'static str,
    /// Seconds before now.
    pub seconds_ago: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Realtime {
    pub live_visitors: i64,
    /// Page views per minute for the last 30 minutes, oldest first; the
    /// last entry is the current (partial) minute.
    pub pageviews_per_minute: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feed: Option<Vec<FeedItem>>,
}

pub const LIVE_WINDOW: i64 = 5 * 60;

pub fn live_visitors(conn: &Connection, site_id: i64, now: i64) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "SELECT count(DISTINCT visit_id) FROM hits WHERE site_id = ? AND ts > ? AND ts <= ?",
        )?
        .query_row([site_id, now - LIVE_WINDOW, now], |r| r.get(0))?)
}

/// Live numbers. `feed` limits the recent-activity list (0 for none).
pub fn realtime(conn: &Connection, site_id: i64, now: i64, feed: usize) -> Result<Realtime> {
    let live = live_visitors(conn, site_id, now)?;
    let current_minute = now.div_euclid(60);
    let mut per_minute = vec![0i64; 30];
    let mut stmt = conn.prepare_cached(
        "SELECT ts / 60, count(*) FROM hits WHERE site_id = ? AND kind = 0 AND ts >= ? AND ts <= ? GROUP BY 1",
    )?;
    let mut rows = stmt.query([site_id, (current_minute - 29) * 60, now])?;
    while let Some(row) = rows.next()? {
        let m: i64 = row.get(0)?;
        let i = m - (current_minute - 29);
        if (0..30).contains(&i) {
            per_minute[i as usize] = row.get(1)?;
        }
    }
    let feed = if feed == 0 {
        None
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT h.kind, p.path, e.name, s.name, h.channel, l.country, h.device, h.ts
             FROM hits h JOIN paths p ON p.id = h.path_id LEFT JOIN event_names e ON e.id = h.event_id
             JOIN sources s ON s.id = h.source_id JOIN locations l ON l.id = h.location_id
             WHERE h.site_id = ? AND h.ts > ? AND h.ts <= ?
             ORDER BY h.ts DESC, h.id DESC LIMIT ?",
        )?;
        let devices = filter::device_names();
        let items = stmt
            .query_map(
                rusqlite::params![site_id, now - 30 * 60, now, feed as i64],
                |r| {
                    let kind: i64 = r.get(0)?;
                    let channel: i64 = r.get(4)?;
                    let device: i64 = r.get(6)?;
                    let country: String = r.get(5)?;
                    Ok(FeedItem {
                        kind: if kind == 1 { "event" } else { "pageview" },
                        path: r.get(1)?,
                        event: r.get(2)?,
                        source: r.get(3)?,
                        channel: Channel::from_code(channel as u8).map_or("direct", |c| c.as_str()),
                        country: (!country.is_empty()).then_some(country),
                        device: devices
                            .iter()
                            .find(|(c, _)| i64::from(*c) == device)
                            .map_or("unknown", |(_, n)| n),
                        seconds_ago: now - r.get::<_, i64>(7)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Some(items)
    };
    Ok(Realtime {
        live_visitors: live,
        pageviews_per_minute: per_minute,
        feed,
    })
}

/// First and last hit timestamps of a site.
pub fn data_bounds(conn: &Connection, site_id: i64) -> Result<Option<(i64, i64)>> {
    Ok(conn
        .prepare_cached("SELECT min(ts), max(ts) FROM hits WHERE site_id = ?")?
        .query_row([site_id], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?))
        })
        .optional()?
        .and_then(|(a, b)| Some((a?, b?))))
}

/// The first local date with data, for the `all` period.
pub fn first_date(conn: &Connection, site: &SiteRef) -> Result<Option<jiff::civil::Date>> {
    match data_bounds(conn, site.id)? {
        Some((first, _)) => Ok(Some(period::local_date(first, &site.tz)?)),
        None => Ok(None),
    }
}
