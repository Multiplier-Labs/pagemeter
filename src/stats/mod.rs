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

use std::rc::Rc;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::classify::Channel;
use crate::record::{
    HIT_FIRST_EVENT, HIT_FIRST_PAGE, HIT_FIRST_PATH, VISIT_FIRST, VISIT_FIRST_CAMPAIGN,
    VISIT_FIRST_CHANNEL, VISIT_FIRST_ENTRY, VISIT_FIRST_EXIT, VISIT_FIRST_REFERRER,
    VISIT_FIRST_SOURCE,
};
use crate::segment::{self, DAY, Day};
use filter::{Dimension, Field, Filter, Op, Pred};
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

impl From<segment::Error> for StatsError {
    fn from(e: segment::Error) -> Self {
        match e {
            segment::Error::Db(e) => StatsError::Db(e),
            segment::Error::Decode(e) => StatsError::Invalid(e.to_string()),
        }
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

// ---------------------------------------------------------------------------
// Scanning

/// Visits and hits of one day that fall in the range and pass the filters.
struct Selected {
    visits: Vec<bool>,
    hits: Vec<bool>,
}

#[inline]
fn visit_attr(p: &Pred, d: &Day, v: usize) -> bool {
    let id = match p.field {
        Field::Entry => d.v_entry[v],
        Field::Exit => d.v_exit[v],
        Field::Channel => u32::from(d.v_channel[v]),
        Field::Source => d.v_source[v],
        Field::Referrer => d.v_referrer[v],
        Field::Campaign => d.v_campaign[v],
        Field::Location => d.v_location[v],
        Field::Browser => d.v_browser[v],
        Field::System => d.v_system[v],
        Field::Device => u32::from(d.v_device[v]),
        Field::Language => u32::from(d.v_language[v]),
        Field::Path | Field::Event => unreachable!("hit fields"),
    };
    p.set.contains(id)
}

fn select(d: &Day, r: &Range, preds: &[Pred]) -> Selected {
    // Visits that include a hit matching each page/event predicate.
    let includes: Vec<Option<Vec<bool>>> = preds
        .iter()
        .map(|p| {
            let field = p.field;
            if !matches!(field, Field::Path | Field::Event) {
                return None;
            }
            let mut has = vec![false; d.visits()];
            for h in 0..d.hits() {
                let m = match field {
                    Field::Path => p.set.contains(d.h_path[h]),
                    _ => d.h_kind[h] == 1 && p.set.contains(d.h_event[h]),
                };
                if m {
                    has[d.h_visit[h] as usize] = true;
                }
            }
            Some(has)
        })
        .collect();
    let visits = (0..d.visits())
        .map(|v| {
            (r.start..r.end).contains(&d.v_start[v])
                && preds.iter().zip(&includes).all(|(p, inc)| {
                    let m = match inc {
                        Some(has) => has[v],
                        None => visit_attr(p, d, v),
                    };
                    m != p.negate
                })
        })
        .collect();
    let hits = (0..d.hits())
        .map(|h| {
            (r.start..r.end).contains(&d.h_ts[h])
                && preds.iter().zip(&includes).all(|(p, inc)| {
                    let v = d.h_visit[h] as usize;
                    let m = match p.field {
                        Field::Path => p.set.contains(d.h_path[h]),
                        Field::Event if d.h_kind[h] == 1 => p.set.contains(d.h_event[h]),
                        Field::Event => inc.as_ref().is_some_and(|has| has[v]),
                        _ => visit_attr(p, d, v),
                    };
                    m != p.negate
                })
        })
        .collect();
    Selected { visits, hits }
}

/// Run `f` over every day touching the range, with the selected rows.
fn scan(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    preds: &[Pred],
    mut f: impl FnMut(&Day, &Selected),
) -> Result<()> {
    if r.end <= r.start {
        return Ok(());
    }
    let from = r.start.div_euclid(DAY);
    let to = (r.end - 1).div_euclid(DAY);
    segment::for_each_day(conn, site.id, from, to, |d| {
        let sel = select(d, r, preds);
        f(d, &sel);
    })?;
    Ok(())
}

/// A read transaction, so segments and raw rows are seen consistently
/// while compaction runs.
fn snapshot(conn: &Connection) -> Result<crate::db::Atomic<'_>> {
    // A savepoint, so a caller's own transaction can enclose it.
    Ok(crate::db::begin(conn)?)
}

fn add_visit(a: &mut Agg, d: &Day, v: usize, vflag: u8) {
    a.visits += 1;
    let (pv, ev) = (d.v_pageviews[v], d.v_events[v]);
    if pv == 1 && ev == 0 {
        a.bounces += 1;
    }
    if pv + ev > 1 {
        a.duration_sum += d.v_end[v] - d.v_start[v];
        a.duration_n += 1;
    }
    if d.v_flags[v] & vflag != 0 {
        a.visit_visitors += 1;
    }
}

fn add_hit(a: &mut Agg, d: &Day, h: usize) {
    if d.h_kind[h] == 0 {
        a.pageviews += 1;
    } else {
        a.events += 1;
        if d.h_flags[h] & HIT_FIRST_EVENT != 0 {
            a.first_events += 1;
        }
    }
    if d.h_flags[h] & HIT_FIRST_PATH != 0 {
        a.first_pages += 1;
    }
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
#[derive(Debug, Clone, Copy, PartialEq, Serialize, utoipa::ToSchema)]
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

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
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
    preds: &[Pred],
    src: VisitorSource,
) -> Result<Agg> {
    let vflag = vflag_of(src);
    let mut a = Agg::default();
    scan(conn, site, r, preds, |d, sel| {
        for (v, ok) in sel.visits.iter().enumerate() {
            if *ok {
                add_visit(&mut a, d, v, vflag);
            }
        }
        for (h, ok) in sel.hits.iter().enumerate() {
            if *ok {
                add_hit(&mut a, d, h);
            }
        }
    })?;
    Ok(a)
}

pub fn summary(conn: &Connection, site: &SiteRef, q: &Query) -> Result<Summary> {
    let tx = snapshot(conn)?;
    let conn = &*tx;
    let preds = filter::resolve(conn, site.id, &q.filters)?;
    let src = visitor_source(&q.filters);
    let cur = total(conn, site, &q.range, &preds, src)?;
    let prev = match &q.compare {
        Some(c) => Some(total(conn, site, c, &preds, src)?),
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

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Point {
    /// Local start of the bucket (RFC 3339, or a date for day/week/month).
    pub label: String,
    pub start: i64,
    pub end: i64,
    #[schema(value_type = HashMap<String, Option<f64>>)]
    pub values: HashMap<&'static str, Option<f64>>,
    /// The aligned comparison bucket, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<HashMap<String, Option<f64>>>)]
    pub previous: Option<HashMap<&'static str, Option<f64>>>,
    /// The bucket includes imported days reconstructed from aggregates:
    /// visitors, bounce rate and duration are approximate there.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TimeSeries {
    pub granularity: &'static str,
    pub metrics: Vec<&'static str>,
    pub points: Vec<Point>,
}

fn bucketed(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    preds: &[Pred],
    src: VisitorSource,
    buckets: &[Bucket],
) -> Result<Vec<Agg>> {
    let vflag = vflag_of(src);
    let mut out = vec![Agg::default(); buckets.len()];
    let find = |t: i64| {
        let i = buckets.partition_point(|b| b.start <= t);
        (i > 0 && t < buckets[i - 1].end).then(|| i - 1)
    };
    scan(conn, site, r, preds, |d, sel| {
        for (v, ok) in sel.visits.iter().enumerate() {
            if *ok && let Some(i) = find(d.v_start[v]) {
                add_visit(&mut out[i], d, v, vflag);
            }
        }
        for (h, ok) in sel.hits.iter().enumerate() {
            if *ok && let Some(i) = find(d.h_ts[h]) {
                add_hit(&mut out[i], d, h);
            }
        }
    })?;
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
    let tx = snapshot(conn)?;
    let conn = &*tx;
    let preds = filter::resolve(conn, site.id, &q.filters)?;
    let src = visitor_source(&q.filters);
    let buckets = period::buckets(&q.range, g, &site.tz)?;
    let cur = bucketed(conn, site, &q.range, &preds, src, &buckets)?;
    let approx = approximate_days(conn, site.id, &q.range)?;
    let prev = match &q.compare {
        Some(c) => {
            let pb = period::buckets(c, g, &site.tz)?;
            let pa = bucketed(conn, site, c, &preds, src, &pb)?;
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
                approximate: approx
                    .iter()
                    .any(|d| d * DAY < b.end && (d + 1) * DAY > b.start),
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
    /// Add each item's visitors per bucket (the period's default
    /// granularity).
    pub sparkline: bool,
}

impl Default for BreakdownOptions {
    fn default() -> Self {
        BreakdownOptions {
            limit: 10,
            offset: 0,
            search: None,
            sort: Sort::Visitors,
            sparkline: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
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
    /// Visitors per bucket of the period (with `sparkline`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sparkline: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Breakdown {
    pub dimension: &'static str,
    /// Number of distinct values (for pagination).
    pub total: i64,
    pub visitors: Option<f64>,
    pub items: Vec<Item>,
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
/// (stored key, counts, page title, group id).
type Row = (String, Counts, Option<String>, u32);

/// Counts for one value: visitors, page views (events for the event
/// dimension), visits.
#[derive(Debug, Clone, Copy, Default)]
struct Counts {
    visitors: i64,
    count: i64,
    visits: i64,
}

/// Marks a value to leave out of a breakdown (no referrer, empty UTM value).
const SKIP: u32 = u32::MAX;

/// How a dimension's raw id maps to a breakdown group.
enum Grouping {
    /// The raw id or code is the group.
    Direct,
    /// Several ids share a name (browser name across versions, country
    /// across regions, UTM values): id → index into `names`.
    Named { map: Vec<u32>, names: Vec<String> },
}

impl Grouping {
    #[inline]
    fn group(&self, raw: u32) -> u32 {
        match self {
            Grouping::Direct => raw,
            Grouping::Named { map, .. } => map.get(raw as usize).copied().unwrap_or(SKIP),
        }
    }
}

fn named(conn: &Connection, sql: &str, skip_empty: bool) -> Result<Grouping> {
    let mut map = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut index: HashMap<String, u32> = HashMap::new();
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let id: u32 = r.get(0)?;
        let name: String = r.get(1)?;
        let g = if skip_empty && name.is_empty() {
            SKIP
        } else {
            *index.entry(name.clone()).or_insert_with(|| {
                names.push(name);
                (names.len() - 1) as u32
            })
        };
        if map.len() <= id as usize {
            map.resize(id as usize + 1, SKIP);
        }
        map[id as usize] = g;
    }
    Ok(Grouping::Named { map, names })
}

fn grouping(conn: &Connection, d: Dimension) -> Result<Grouping> {
    let campaign = |col: &str| named(conn, &format!("SELECT id, {col} FROM campaigns"), true);
    Ok(match d {
        Dimension::UtmSource => campaign("source")?,
        Dimension::UtmMedium => campaign("medium")?,
        Dimension::UtmCampaign => campaign("campaign")?,
        Dimension::UtmContent => campaign("content")?,
        Dimension::UtmTerm => campaign("term")?,
        Dimension::Country => named(conn, "SELECT id, country FROM locations", false)?,
        Dimension::Region => named(conn, "SELECT id, region FROM locations", true)?,
        Dimension::Browser => named(conn, "SELECT id, name FROM browsers", false)?,
        Dimension::System => named(conn, "SELECT id, name FROM systems", false)?,
        _ => Grouping::Direct,
    })
}

/// The raw id or code of a visit for a visit-level dimension (`SKIP` when
/// it has none).
#[inline]
fn visit_raw(dim: Dimension, d: &Day, v: usize) -> u32 {
    let nonzero = |x: u32| if x == 0 { SKIP } else { x };
    match dim {
        Dimension::EntryPage => nonzero(d.v_entry[v]),
        Dimension::ExitPage => nonzero(d.v_exit[v]),
        Dimension::Channel => u32::from(d.v_channel[v]),
        Dimension::Device => u32::from(d.v_device[v]),
        Dimension::Language => u32::from(d.v_language[v]),
        Dimension::Source => d.v_source[v],
        Dimension::Referrer => nonzero(d.v_referrer[v]),
        Dimension::UtmSource
        | Dimension::UtmMedium
        | Dimension::UtmCampaign
        | Dimension::UtmContent
        | Dimension::UtmTerm => nonzero(d.v_campaign[v]),
        Dimension::Country | Dimension::Region => d.v_location[v],
        Dimension::Browser | Dimension::BrowserVersion => d.v_browser[v],
        Dimension::System | Dimension::SystemVersion => d.v_system[v],
        Dimension::Page | Dimension::Event => unreachable!("hit-level"),
    }
}

/// Group counts for a dimension over a range, plus the period's visitors.
fn group_counts(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    preds: &[Pred],
    filters: &[Filter],
    dim: Dimension,
    g: &Grouping,
) -> Result<(HashMap<u32, Counts>, f64)> {
    let src = visitor_source(filters);
    let vflag = vflag_of(src);
    let dflag = dimension_flag(dim);
    let mut groups: HashMap<u32, Counts> = HashMap::new();
    let mut all = Agg::default();
    scan(conn, site, r, preds, |d, sel| {
        for (v, ok) in sel.visits.iter().enumerate() {
            if !*ok {
                continue;
            }
            add_visit(&mut all, d, v, vflag);
            if dim.is_hit_level() {
                continue;
            }
            let key = g.group(visit_raw(dim, d, v));
            if key == SKIP {
                continue;
            }
            let c = groups.entry(key).or_default();
            c.visits += 1;
            if d.v_flags[v] & dflag != 0 {
                c.visitors += 1;
            }
            if matches!(dim, Dimension::EntryPage | Dimension::ExitPage) {
                c.count += i64::from(d.v_pageviews[v]);
            }
        }
        for (h, ok) in sel.hits.iter().enumerate() {
            if !*ok {
                continue;
            }
            add_hit(&mut all, d, h);
            let kind = d.h_kind[h];
            match dim {
                Dimension::Page if kind == 0 => {
                    let c = groups.entry(d.h_path[h]).or_default();
                    c.count += 1;
                    if d.h_flags[h] & HIT_FIRST_PAGE != 0 {
                        c.visitors += 1;
                    }
                }
                Dimension::Event if kind == 1 => {
                    let c = groups.entry(d.h_event[h]).or_default();
                    c.count += 1;
                    if d.h_flags[h] & HIT_FIRST_EVENT != 0 {
                        c.visitors += 1;
                    }
                }
                Dimension::Page | Dimension::Event | Dimension::EntryPage | Dimension::ExitPage => {
                }
                _ if kind == 0 => {
                    let key = g.group(visit_raw(dim, d, d.h_visit[h] as usize));
                    if key != SKIP {
                        groups.entry(key).or_default().count += 1;
                    }
                }
                _ => {}
            }
        }
    })?;
    Ok((groups, all.visitors(src) as f64))
}

/// Stored keys (and page titles) for groups.
fn labels(
    conn: &Connection,
    site: &SiteRef,
    dim: Dimension,
    g: &Grouping,
    keys: &[u32],
) -> Result<HashMap<u32, (String, Option<String>)>> {
    let mut out = HashMap::with_capacity(keys.len());
    if let Grouping::Named { names, .. } = g {
        for &k in keys {
            if let Some(n) = names.get(k as usize) {
                out.insert(k, (n.clone(), None));
            }
        }
        return Ok(out);
    }
    let sql = match dim {
        Dimension::Page | Dimension::EntryPage | Dimension::ExitPage => {
            "SELECT id, path, title FROM paths WHERE site_id = ?1 AND id IN rarray(?2)"
        }
        Dimension::Event => {
            "SELECT id, name, NULL FROM event_names WHERE site_id = ?1 AND id IN rarray(?2)"
        }
        Dimension::Source => {
            "SELECT id, name, NULL FROM sources WHERE ?1 IS NOT NULL AND id IN rarray(?2)"
        }
        Dimension::Referrer => {
            "SELECT id, url, NULL FROM referrers WHERE ?1 IS NOT NULL AND id IN rarray(?2)"
        }
        Dimension::BrowserVersion => {
            "SELECT id, trim(name || ' ' || version), NULL FROM browsers WHERE ?1 IS NOT NULL AND id IN rarray(?2)"
        }
        Dimension::SystemVersion => {
            "SELECT id, trim(name || ' ' || version), NULL FROM systems WHERE ?1 IS NOT NULL AND id IN rarray(?2)"
        }
        Dimension::Channel | Dimension::Device => {
            for &k in keys {
                out.insert(k, (k.to_string(), None));
            }
            return Ok(out);
        }
        Dimension::Language => {
            for &k in keys {
                out.insert(
                    k,
                    (segment::unpack_language(k as u16).unwrap_or_default(), None),
                );
            }
            return Ok(out);
        }
        _ => unreachable!("named dimensions"),
    };
    let ids: Rc<Vec<Value>> = Rc::new(keys.iter().map(|k| Value::from(i64::from(*k))).collect());
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query(rusqlite::params![site.id, ids])?;
    while let Some(r) = rows.next()? {
        let id: u32 = r.get(0)?;
        let title: Option<String> = r.get(2)?;
        out.insert(id, (r.get(1)?, title.filter(|t| !t.is_empty())));
    }
    Ok(out)
}

/// Grouped rows for a dimension: sorted and paginated, or (with `keys`)
/// just those keys. Also returns the number of values and the visitors.
#[allow(clippy::too_many_arguments)]
fn breakdown_rows(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    preds: &[Pred],
    filters: &[Filter],
    dim: Dimension,
    g: &Grouping,
    keys: Option<&[String]>,
    opts: &BreakdownOptions,
) -> Result<(Vec<Row>, i64, f64)> {
    let (groups, visitors) = group_counts(conn, site, r, preds, filters, dim, g)?;
    let ids: Vec<u32> = groups.keys().copied().collect();
    let names = labels(conn, site, dim, g, &ids)?;
    let search = opts
        .search
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let mut rows: Vec<Row> = groups
        .into_iter()
        .filter_map(|(k, c)| {
            let (key, title) = names.get(&k)?.clone();
            if let Some(s) = &search
                && !key.to_lowercase().contains(s.as_str())
            {
                return None;
            }
            if let Some(keys) = keys
                && !keys.contains(&key)
            {
                return None;
            }
            Some((key, c, title, k))
        })
        .collect();
    let total = rows.len() as i64;
    match opts.sort {
        Sort::Visitors => rows.sort_by(|a, b| {
            (b.1.visitors, b.1.visits, b.1.count)
                .cmp(&(a.1.visitors, a.1.visits, a.1.count))
                .then_with(|| a.0.cmp(&b.0))
        }),
        Sort::Pageviews => rows.sort_by(|a, b| {
            (b.1.count, b.1.visitors)
                .cmp(&(a.1.count, a.1.visitors))
                .then_with(|| a.0.cmp(&b.0))
        }),
    }
    if keys.is_none() {
        rows = rows
            .into_iter()
            .skip(opts.offset)
            .take(opts.limit)
            .collect();
    }
    Ok((rows, total, visitors))
}

/// Visitors per bucket for the wanted groups (group id → row index).
#[allow(clippy::too_many_arguments)]
fn sparklines(
    conn: &Connection,
    site: &SiteRef,
    r: &Range,
    preds: &[Pred],
    dim: Dimension,
    g: &Grouping,
    wanted: &HashMap<u32, usize>,
    buckets: &[Bucket],
) -> Result<Vec<Vec<i64>>> {
    let mut out = vec![vec![0i64; buckets.len()]; wanted.len()];
    let find = |t: i64| {
        let i = buckets.partition_point(|b| b.start <= t);
        (i > 0 && t < buckets[i - 1].end).then(|| i - 1)
    };
    let dflag = dimension_flag(dim);
    scan(conn, site, r, preds, |d, sel| {
        if dim.is_hit_level() {
            for (h, ok) in sel.hits.iter().enumerate() {
                let (kind, key, flag) = match dim {
                    Dimension::Page => (0, d.h_path[h], HIT_FIRST_PAGE),
                    _ => (1, d.h_event[h], HIT_FIRST_EVENT),
                };
                if *ok
                    && d.h_kind[h] == kind
                    && d.h_flags[h] & flag != 0
                    && let Some(row) = wanted.get(&key)
                    && let Some(b) = find(d.h_ts[h])
                {
                    out[*row][b] += 1;
                }
            }
        } else {
            for (v, ok) in sel.visits.iter().enumerate() {
                if *ok
                    && d.v_flags[v] & dflag != 0
                    && let Some(row) = wanted.get(&g.group(visit_raw(dim, d, v)))
                    && let Some(b) = find(d.v_start[v])
                {
                    out[*row][b] += 1;
                }
            }
        }
    })?;
    Ok(out)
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
    let tx = snapshot(conn)?;
    let conn = &*tx;
    let preds = filter::resolve(conn, site.id, &q.filters)?;
    let g = grouping(conn, d)?;
    let (rows, total, all_visitors) =
        breakdown_rows(conn, site, &q.range, &preds, &q.filters, d, &g, None, opts)?;
    let prev: Option<HashMap<String, Counts>> = match &q.compare {
        Some(c) => {
            let keys: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
            let (p, _, _) =
                breakdown_rows(conn, site, c, &preds, &q.filters, d, &g, Some(&keys), opts)?;
            Some(p.into_iter().map(|(k, c, _, _)| (k, c)).collect())
        }
        None => None,
    };
    let sparks = if opts.sparkline && !rows.is_empty() {
        let wanted: HashMap<u32, usize> = rows.iter().enumerate().map(|(i, r)| (r.3, i)).collect();
        let buckets = period::buckets(&q.range, period::default_granularity(&q.range), &site.tz)?;
        Some(sparklines(
            conn, site, &q.range, &preds, d, &g, &wanted, &buckets,
        )?)
    } else {
        None
    };
    let items = rows
        .into_iter()
        .enumerate()
        .map(|(i, (key, c, title, _))| {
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
                sparkline: sparks.as_ref().map(|s| s[i].clone()),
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

// ---------------------------------------------------------------------------
// Trending (§8.5)

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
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

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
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
    let tx = snapshot(conn)?;
    let conn = &*tx;
    let preds = filter::resolve(conn, site.id, &q.filters)?;
    let g = grouping(conn, d)?;
    let (cur, _, total) =
        breakdown_rows(conn, site, &q.range, &preds, &q.filters, d, &g, None, &opts)?;
    let (prev, _, _) = breakdown_rows(conn, site, compare, &preds, &q.filters, d, &g, None, &opts)?;
    let min_visitors = ((total * 0.005).ceil() as i64).max(3);
    let mut map: HashMap<String, (i64, i64, Option<String>)> = HashMap::new();
    for (k, c, t, _) in cur {
        map.entry(k).or_insert((0, 0, t)).0 = c.visitors;
    }
    for (k, c, t, _) in prev {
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
// Goal conversions

/// Visits of the period and, per goal, how many of them reached it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversions {
    /// Visits counted as in the summary (same period and filters).
    pub visits: i64,
    /// For each goal, in order: visits with at least one matching hit.
    pub converted: Vec<i64>,
}

/// Count goal conversions. The denominator is the summary's visit count
/// for the query. A visit converts on a goal when it includes a hit that
/// matches it: an event with the exact name, or a page view of the exact
/// path. Each visit counts at most once per goal however often it matches.
/// The visit is judged as a whole (like bounce and duration), so a page
/// filter selects the visits but doesn't hide their other hits from the
/// goal.
pub fn conversions(
    conn: &Connection,
    site: &SiteRef,
    q: &Query,
    goals: &[(crate::goals::GoalKind, &str)],
) -> Result<Conversions> {
    use crate::goals::GoalKind;
    if goals.len() > 32 {
        return Err(StatsError::Invalid("at most 32 goals per query".into()));
    }
    let tx = snapshot(conn)?;
    let conn = &*tx;
    let preds = filter::resolve(conn, site.id, &q.filters)?;
    // Each goal as (kind, dictionary id); a value never recorded matches
    // nothing.
    let mut targets: Vec<Option<(u8, u32)>> = Vec::with_capacity(goals.len());
    for (kind, value) in goals {
        let (sql, k) = match kind {
            GoalKind::Event => (
                "SELECT id FROM event_names WHERE site_id = ? AND name = ?",
                1,
            ),
            GoalKind::Page => ("SELECT id FROM paths WHERE site_id = ? AND path = ?", 0),
        };
        let id: Option<u32> = conn
            .prepare_cached(sql)?
            .query_row(rusqlite::params![site.id, value], |r| r.get(0))
            .optional()?;
        targets.push(id.map(|id| (k, id)));
    }
    let mut out = Conversions {
        visits: 0,
        converted: vec![0; goals.len()],
    };
    let mut reached: Vec<u32> = Vec::new();
    scan(conn, site, &q.range, &preds, |d, sel| {
        reached.clear();
        reached.resize(d.visits(), 0);
        for h in 0..d.hits() {
            let v = d.h_visit[h] as usize;
            if !sel.visits[v] {
                continue;
            }
            let key = if d.h_kind[h] == 1 {
                d.h_event[h]
            } else {
                d.h_path[h]
            };
            for (i, t) in targets.iter().enumerate() {
                if *t == Some((d.h_kind[h], key)) {
                    reached[v] |= 1 << i;
                }
            }
        }
        for (v, ok) in sel.visits.iter().enumerate() {
            if !*ok {
                continue;
            }
            out.visits += 1;
            for (i, c) in out.converted.iter_mut().enumerate() {
                if reached[v] & (1 << i) != 0 {
                    *c += 1;
                }
            }
        }
    })?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Realtime (§8.6)

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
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

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Realtime {
    pub live_visitors: i64,
    /// Page views per minute for the last 30 minutes, oldest first; the
    /// last entry is the current (partial) minute.
    pub pageviews_per_minute: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feed: Option<Vec<FeedItem>>,
}

pub const LIVE_WINDOW: i64 = 5 * 60;

/// A recent hit, from raw rows or a segment.
struct Recent {
    ts: i64,
    kind: u8,
    path: u32,
    event: u32,
    /// Distinct per visit: raw visit id, or a segment's (day, index).
    visit: (i64, i64),
    source: u32,
    channel: u8,
    location: u32,
    device: u8,
}

/// Hits in `(from, to]`: raw rows plus any compacted day in the window.
fn recent(conn: &Connection, site_id: i64, from: i64, to: i64) -> Result<Vec<Recent>> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT h.ts, h.kind, h.path_id, coalesce(h.event_id, 0), h.visit_id, h.source_id, h.channel,
                h.location_id, coalesce(v.device, h.device)
         FROM hits h LEFT JOIN visits v ON v.id = h.visit_id
         WHERE h.site_id = ? AND h.ts > ? AND h.ts <= ?",
    )?;
    let mut rows = stmt.query([site_id, from, to])?;
    while let Some(r) = rows.next()? {
        out.push(Recent {
            ts: r.get(0)?,
            kind: r.get(1)?,
            path: r.get(2)?,
            event: r.get(3)?,
            visit: (i64::MIN, r.get(4)?),
            source: r.get(5)?,
            channel: r.get(6)?,
            location: r.get(7)?,
            device: r.get(8)?,
        });
    }
    let seg_days: Vec<i64> = conn
        .prepare_cached("SELECT day FROM segments WHERE site_id = ? AND day >= ? AND day <= ?")?
        .query_map([site_id, from.div_euclid(DAY), to.div_euclid(DAY)], |r| {
            r.get(0)
        })?
        .collect::<rusqlite::Result<_>>()?;
    for day in seg_days {
        // Only the segment: raw rows of the day were read above.
        segment::for_each_segment_day(conn, site_id, day, |d| {
            for h in 0..d.hits() {
                if d.h_ts[h] > from && d.h_ts[h] <= to {
                    let v = d.h_visit[h] as usize;
                    out.push(Recent {
                        ts: d.h_ts[h],
                        kind: d.h_kind[h],
                        path: d.h_path[h],
                        event: d.h_event[h],
                        visit: (day, v as i64),
                        source: d.v_source[v],
                        channel: d.v_channel[v],
                        location: d.v_location[v],
                        device: d.v_device[v],
                    });
                }
            }
        })?;
    }
    out.sort_by_key(|h| std::cmp::Reverse(h.ts));
    Ok(out)
}

pub fn live_visitors(conn: &Connection, site_id: i64, now: i64) -> Result<i64> {
    let tx = snapshot(conn)?;
    let hits = recent(&tx, site_id, now - LIVE_WINDOW, now)?;
    let visits: std::collections::HashSet<(i64, i64)> = hits.iter().map(|h| h.visit).collect();
    Ok(visits.len() as i64)
}

/// Live numbers. `feed` limits the recent-activity list (0 for none).
pub fn realtime(conn: &Connection, site_id: i64, now: i64, feed: usize) -> Result<Realtime> {
    let tx = snapshot(conn)?;
    let conn = &*tx;
    let current_minute = now.div_euclid(60);
    let window_start = (current_minute - 29) * 60 - 1;
    let hits = recent(conn, site_id, window_start.min(now - LIVE_WINDOW), now)?;
    let live: std::collections::HashSet<(i64, i64)> = hits
        .iter()
        .filter(|h| h.ts > now - LIVE_WINDOW)
        .map(|h| h.visit)
        .collect();
    let mut per_minute = vec![0i64; 30];
    for h in hits.iter().filter(|h| h.kind == 0) {
        let i = h.ts.div_euclid(60) - (current_minute - 29);
        if (0..30).contains(&i) {
            per_minute[i as usize] += 1;
        }
    }
    let feed = if feed == 0 {
        None
    } else {
        let items: Vec<&Recent> = hits
            .iter()
            .filter(|h| h.ts > now - 30 * 60)
            .take(feed)
            .collect();
        let name = |sql: &str, id: u32| -> Result<String> {
            Ok(conn
                .prepare_cached(sql)?
                .query_row([id], |r| r.get::<_, String>(0))
                .optional()?
                .unwrap_or_default())
        };
        let devices = filter::device_names();
        let mut out = Vec::with_capacity(items.len());
        for h in items {
            let country = name("SELECT country FROM locations WHERE id = ?", h.location)?;
            out.push(FeedItem {
                kind: if h.kind == 1 { "event" } else { "pageview" },
                path: name("SELECT path FROM paths WHERE id = ?", h.path)?,
                event: if h.kind == 1 {
                    Some(name("SELECT name FROM event_names WHERE id = ?", h.event)?)
                } else {
                    None
                },
                source: name("SELECT name FROM sources WHERE id = ?", h.source)?,
                channel: Channel::from_code(h.channel).map_or("direct", |c| c.as_str()),
                country: (!country.is_empty()).then_some(country),
                device: devices
                    .iter()
                    .find(|(c, _)| *c == h.device)
                    .map_or("unknown", |(_, n)| n),
                seconds_ago: now - h.ts,
            });
        }
        Some(out)
    };
    Ok(Realtime {
        live_visitors: live.len() as i64,
        pageviews_per_minute: per_minute,
        feed,
    })
}

/// UTC days in the range with approximate imported data (§13.2).
pub fn approximate_days(conn: &Connection, site_id: i64, r: &Range) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT day FROM approx_days WHERE site_id = ? AND day >= ? AND day <= ?",
    )?;
    let days = stmt
        .query_map(
            [
                site_id,
                r.start.div_euclid(DAY),
                (r.end - 1).div_euclid(DAY),
            ],
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(days)
}

/// First and last hit timestamps of a site (raw rows and segments).
pub fn data_bounds(conn: &Connection, site_id: i64) -> Result<Option<(i64, i64)>> {
    let tx = snapshot(conn)?;
    let conn = &*tx;
    let raw: (Option<i64>, Option<i64>) = conn
        .prepare_cached("SELECT min(ts), max(ts) FROM hits WHERE site_id = ?")?
        .query_row([site_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let days: (Option<i64>, Option<i64>) = conn
        .prepare_cached("SELECT min(day), max(day) FROM segments WHERE site_id = ?")?
        .query_row([site_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut first = raw.0;
    let mut last = raw.1;
    if let (Some(a), Some(b)) = days {
        segment::for_each_segment_day(conn, site_id, a, |d| {
            if let Some(t) = d.h_ts.first() {
                first = Some(first.map_or(*t, |f| f.min(*t)));
            }
        })?;
        segment::for_each_segment_day(conn, site_id, b, |d| {
            if let Some(t) = d.h_ts.last() {
                last = Some(last.map_or(*t, |l| l.max(*t)));
            }
        })?;
    }
    Ok(first.zip(last))
}

/// The first local date with data, for the `all` period.
pub fn first_date(conn: &Connection, site: &SiteRef) -> Result<Option<jiff::civil::Date>> {
    match data_bounds(conn, site.id)? {
        Some((first, _)) => Ok(Some(period::local_date(first, &site.tz)?)),
        None => Ok(None),
    }
}
