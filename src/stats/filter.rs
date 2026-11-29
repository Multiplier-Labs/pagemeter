// SPDX-License-Identifier: MIT OR Apache-2.0

//! Dimensions and filters (SPEC §8.4).
//!
//! A filter is written `<dimension>:<op>:<value>`, with op `is`, `is_not`
//! or `contains`. Values can list alternatives separated by `|`, and
//! repeating a dimension and op also adds alternatives: alternatives combine
//! with OR, different filters with AND. `page`, `entry_page` and `exit_page`
//! values may use `*` globs with `is` / `is_not`. `contains` is
//! case-insensitive; `is` is exact (except country, region, language,
//! channel and device, which ignore case).
//!
//! **Where a filter applies.** `page` and `event` are properties of single
//! hits; every other dimension is a property of a visit (taken from its
//! first hit). Counts of page views and events keep the hits that match:
//! with `page`, the hits on that page (an event on a page counts too); with
//! `event`, the events of that name and the page views of visits that sent
//! it. Visit-level numbers (visitors, visits, bounces, duration, entry and
//! exit pages) keep the visits that match: with `page` or `event`, the
//! visits that include a matching hit.

use std::fmt;

use rusqlite::types::Value;

use crate::classify::Channel;
use crate::model::Device;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dimension {
    Page,
    EntryPage,
    ExitPage,
    Channel,
    Source,
    Referrer,
    UtmSource,
    UtmMedium,
    UtmCampaign,
    UtmContent,
    UtmTerm,
    Country,
    Region,
    Language,
    Browser,
    BrowserVersion,
    System,
    SystemVersion,
    Device,
    Event,
}

impl Dimension {
    pub const ALL: [Dimension; 20] = [
        Dimension::Page,
        Dimension::EntryPage,
        Dimension::ExitPage,
        Dimension::Channel,
        Dimension::Source,
        Dimension::Referrer,
        Dimension::UtmSource,
        Dimension::UtmMedium,
        Dimension::UtmCampaign,
        Dimension::UtmContent,
        Dimension::UtmTerm,
        Dimension::Country,
        Dimension::Region,
        Dimension::Language,
        Dimension::Browser,
        Dimension::BrowserVersion,
        Dimension::System,
        Dimension::SystemVersion,
        Dimension::Device,
        Dimension::Event,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Dimension::Page => "page",
            Dimension::EntryPage => "entry_page",
            Dimension::ExitPage => "exit_page",
            Dimension::Channel => "channel",
            Dimension::Source => "source",
            Dimension::Referrer => "referrer",
            Dimension::UtmSource => "utm_source",
            Dimension::UtmMedium => "utm_medium",
            Dimension::UtmCampaign => "utm_campaign",
            Dimension::UtmContent => "utm_content",
            Dimension::UtmTerm => "utm_term",
            Dimension::Country => "country",
            Dimension::Region => "region",
            Dimension::Language => "language",
            Dimension::Browser => "browser",
            Dimension::BrowserVersion => "browser_version",
            Dimension::System => "system",
            Dimension::SystemVersion => "system_version",
            Dimension::Device => "device",
            Dimension::Event => "event",
        }
    }

    /// Properties of single hits rather than of visits.
    pub fn is_hit_level(self) -> bool {
        matches!(self, Dimension::Page | Dimension::Event)
    }

    /// Whether values come from visitors (and must be treated as untrusted
    /// text by clients).
    pub fn is_untrusted(self) -> bool {
        matches!(
            self,
            Dimension::Page
                | Dimension::EntryPage
                | Dimension::ExitPage
                | Dimension::Referrer
                | Dimension::Source
                | Dimension::UtmSource
                | Dimension::UtmMedium
                | Dimension::UtmCampaign
                | Dimension::UtmContent
                | Dimension::UtmTerm
                | Dimension::Event
        )
    }

    fn is_path(self) -> bool {
        matches!(
            self,
            Dimension::Page | Dimension::EntryPage | Dimension::ExitPage
        )
    }
}

impl fmt::Display for Dimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Dimension {
    type Err = FilterError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Dimension::ALL
            .into_iter()
            .find(|d| d.as_str() == s)
            .ok_or_else(|| FilterError(format!("unknown dimension {s:?}")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    Is,
    IsNot,
    Contains,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Is => "is",
            Op::IsNot => "is_not",
            Op::Contains => "contains",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError(pub String);

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FilterError {}

/// One filter: a dimension, an op and one or more alternative values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub dim: Dimension,
    pub op: Op,
    pub values: Vec<String>,
}

impl Filter {
    /// Parse `dim:op:value[|value…]`. The value may itself contain `:`.
    pub fn parse(s: &str) -> Result<Filter, FilterError> {
        let mut parts = s.splitn(3, ':');
        let (Some(dim), Some(op), Some(value)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(FilterError(format!(
                "filter {s:?} isn't <dimension>:<op>:<value>"
            )));
        };
        let dim: Dimension = dim.trim().parse()?;
        let op = match op.trim() {
            "is" => Op::Is,
            "is_not" | "isnot" | "not" => Op::IsNot,
            "contains" => Op::Contains,
            other => {
                return Err(FilterError(format!(
                    "unknown filter op {other:?} (use is, is_not or contains)"
                )));
            }
        };
        let values: Vec<String> = value
            .split('|')
            .map(|v| v.to_string())
            .filter(|v| !v.is_empty())
            .collect();
        if values.is_empty() {
            return Err(FilterError(format!("filter {s:?} has no value")));
        }
        if values.len() > 100 || values.iter().any(|v| v.len() > 2000) {
            return Err(FilterError("filter has too many or too long values".into()));
        }
        Ok(Filter { dim, op, values })
    }

    /// Parse several filters, merging repeats of the same dimension and op.
    pub fn parse_all<S: AsRef<str>>(items: &[S]) -> Result<Vec<Filter>, FilterError> {
        if items.len() > 20 {
            return Err(FilterError("at most 20 filters".into()));
        }
        let mut out: Vec<Filter> = Vec::new();
        for item in items {
            let f = Filter::parse(item.as_ref())?;
            match out.iter_mut().find(|o| o.dim == f.dim && o.op == f.op) {
                Some(o) => o.values.extend(f.values),
                None => out.push(f),
            }
        }
        Ok(out)
    }
}

impl fmt::Display for Filter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}",
            self.dim,
            self.op.as_str(),
            self.values.join("|")
        )
    }
}

/// The rows a query reads: hits (`h`) or visits (`v`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    Hits,
    Visits,
}

/// A WHERE fragment with its positional parameters.
#[derive(Debug, Clone, Default)]
pub struct Sql {
    pub text: String,
    pub params: Vec<Value>,
}

impl Sql {
    fn push(&mut self, s: &str) {
        self.text.push_str(s);
    }
    fn param(&mut self, v: impl Into<Value>) {
        self.text.push('?');
        self.params.push(v.into());
    }
    fn append(&mut self, other: Sql) {
        self.text.push_str(&other.text);
        self.params.extend(other.params);
    }
}

/// Context for compiling filters: the site and the time window of the
/// visits being considered.
#[derive(Debug, Clone, Copy)]
pub struct Scope {
    pub site_id: i64,
    pub start: i64,
    pub end: i64,
}

/// Visits can't span a UTC day (the salt rotates), so their hits fall
/// within a day of the visit's start.
const VISIT_SPAN: i64 = 86_400;

fn escape_glob(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '?' => out.push_str("[?]"),
            '[' => out.push_str("[[]"),
            ']' => out.push_str("[]]"),
            c => out.push(c),
        }
    }
    out
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A predicate on a text expression for one op and value list (positive
/// form; `IsNot` is handled by the caller).
fn text_match(expr: &str, f: &Filter, case_insensitive: bool) -> Sql {
    let mut s = Sql::default();
    s.push("(");
    for (i, v) in f.values.iter().enumerate() {
        if i > 0 {
            s.push(" OR ");
        }
        match f.op {
            Op::Contains => {
                s.push(&format!("{expr} LIKE "));
                s.param(format!("%{}%", escape_like(v)));
                s.push(" ESCAPE '\\'");
            }
            Op::Is | Op::IsNot => {
                if f.dim.is_path() && v.contains('*') {
                    s.push(&format!("{expr} GLOB "));
                    s.param(escape_glob(v));
                } else if case_insensitive {
                    s.push(&format!("{expr} = "));
                    s.param(v.clone());
                    s.push(" COLLATE NOCASE");
                } else {
                    s.push(&format!("{expr} = "));
                    s.param(v.clone());
                }
            }
        }
    }
    s.push(")");
    s
}

/// Codes of an enum-valued dimension matching the filter.
fn codes(f: &Filter, all: &[(u8, &str)]) -> Vec<u8> {
    all.iter()
        .filter(|(_, name)| {
            f.values.iter().any(|v| match f.op {
                Op::Contains => name.contains(&v.to_ascii_lowercase()),
                _ => name.eq_ignore_ascii_case(v),
            })
        })
        .map(|(c, _)| *c)
        .collect()
}

pub fn channel_names() -> Vec<(u8, &'static str)> {
    (0..=6)
        .filter_map(Channel::from_code)
        .map(|c| (c as u8, c.as_str()))
        .collect()
}

pub fn device_names() -> Vec<(u8, &'static str)> {
    [
        Device::Unknown,
        Device::Phone,
        Device::Tablet,
        Device::Laptop,
        Device::Desktop,
    ]
    .into_iter()
    .map(|d| (d as u8, d.as_str()))
    .collect()
}

/// `column IN (…)` for a code list.
fn code_list(col: &str, list: &[u8]) -> Sql {
    let mut s = Sql::default();
    if list.is_empty() {
        s.push("0");
    } else {
        let items: Vec<String> = list.iter().map(|c| c.to_string()).collect();
        s.push(&format!("{col} IN ({})", items.join(",")));
    }
    s
}

/// The positive predicate "this row's `dim` matches" for a column of table
/// alias `a` holding the dimension's id or code.
fn column_match(a: &str, f: &Filter, scope: &Scope) -> Sql {
    let mut s = Sql::default();
    let sub = |s: &mut Sql, col: &str, select: &str, expr: &str, ci: bool| {
        s.push(&format!("{a}.{col} IN ({select} WHERE "));
        s.append(text_match(expr, f, ci));
        s.push(")");
    };
    let per_site = |s: &mut Sql, col: &str, table: &str, expr: &str| {
        s.push(&format!(
            "{a}.{col} IN (SELECT id FROM {table} WHERE site_id = "
        ));
        s.param(scope.site_id);
        s.push(" AND ");
        s.append(text_match(expr, f, false));
        s.push(")");
    };
    match f.dim {
        Dimension::Page => per_site(&mut s, "path_id", "paths", "path"),
        Dimension::EntryPage => per_site(&mut s, "entry_path_id", "paths", "path"),
        Dimension::ExitPage => per_site(&mut s, "exit_path_id", "paths", "path"),
        Dimension::Event => per_site(&mut s, "event_id", "event_names", "name"),
        Dimension::Source => sub(&mut s, "source_id", "SELECT id FROM sources", "name", false),
        Dimension::Referrer => sub(
            &mut s,
            "referrer_id",
            "SELECT id FROM referrers",
            "url",
            false,
        ),
        Dimension::UtmSource => sub(
            &mut s,
            "campaign_id",
            "SELECT id FROM campaigns",
            "source",
            false,
        ),
        Dimension::UtmMedium => sub(
            &mut s,
            "campaign_id",
            "SELECT id FROM campaigns",
            "medium",
            false,
        ),
        Dimension::UtmCampaign => sub(
            &mut s,
            "campaign_id",
            "SELECT id FROM campaigns",
            "campaign",
            false,
        ),
        Dimension::UtmContent => sub(
            &mut s,
            "campaign_id",
            "SELECT id FROM campaigns",
            "content",
            false,
        ),
        Dimension::UtmTerm => sub(
            &mut s,
            "campaign_id",
            "SELECT id FROM campaigns",
            "term",
            false,
        ),
        Dimension::Country => sub(
            &mut s,
            "location_id",
            "SELECT id FROM locations",
            "country",
            true,
        ),
        Dimension::Region => sub(
            &mut s,
            "location_id",
            "SELECT id FROM locations",
            "region",
            true,
        ),
        Dimension::Browser => sub(
            &mut s,
            "browser_id",
            "SELECT id FROM browsers",
            "name",
            false,
        ),
        Dimension::BrowserVersion => sub(
            &mut s,
            "browser_id",
            "SELECT id FROM browsers",
            "trim(name || ' ' || version)",
            false,
        ),
        Dimension::System => sub(&mut s, "system_id", "SELECT id FROM systems", "name", false),
        Dimension::SystemVersion => sub(
            &mut s,
            "system_id",
            "SELECT id FROM systems",
            "trim(name || ' ' || version)",
            false,
        ),
        Dimension::Language => s.append(text_match(&format!("{a}.language"), f, true)),
        Dimension::Channel => s.append(code_list(
            &format!("{a}.channel"),
            &codes(f, &channel_names()),
        )),
        Dimension::Device => s.append(code_list(
            &format!("{a}.device"),
            &codes(f, &device_names()),
        )),
    }
    s
}

/// The nullable column a dimension is stored in, for `is_not` (rows with
/// no value don't match the value, so they're kept).
fn nullable_column(dim: Dimension) -> Option<&'static str> {
    match dim {
        Dimension::Referrer
        | Dimension::UtmSource
        | Dimension::UtmMedium
        | Dimension::UtmCampaign
        | Dimension::UtmContent
        | Dimension::UtmTerm => Some(if dim == Dimension::Referrer {
            "referrer_id"
        } else {
            "campaign_id"
        }),
        Dimension::Language => Some("language"),
        Dimension::Event => Some("event_id"),
        Dimension::EntryPage => Some("entry_path_id"),
        Dimension::ExitPage => Some("exit_path_id"),
        _ => None,
    }
}

/// "The visit includes a hit matching `f`", for visits aliased `v` (or a
/// hit's visit via `h.visit_id`).
fn visit_includes(visit_col: &str, f: &Filter, scope: &Scope) -> Sql {
    let mut s = Sql::default();
    s.push(&format!(
        "{visit_col} IN (SELECT x.visit_id FROM hits x WHERE x.site_id = "
    ));
    s.param(scope.site_id);
    s.push(" AND x.ts >= ");
    s.param(scope.start);
    s.push(" AND x.ts < ");
    s.param(scope.end + VISIT_SPAN);
    s.push(" AND ");
    s.append(column_match("x", f, scope));
    s.push(")");
    s
}

/// "The hit's visit matches `f`" for entry and exit pages, which only
/// visits have.
fn hit_visit_matches(f: &Filter, scope: &Scope) -> Sql {
    let mut s = Sql::default();
    s.push("h.visit_id IN (SELECT y.id FROM visits y WHERE y.site_id = ");
    s.param(scope.site_id);
    s.push(" AND y.start_ts >= ");
    s.param(scope.start - VISIT_SPAN);
    s.push(" AND y.start_ts < ");
    s.param(scope.end);
    s.push(" AND ");
    s.append(column_match(
        "y",
        &Filter {
            op: positive(f.op),
            ..f.clone()
        },
        scope,
    ));
    s.push(")");
    s
}

fn positive(op: Op) -> Op {
    if op == Op::IsNot { Op::Is } else { op }
}

/// Compile one filter into a predicate on `table`.
pub fn compile(table: Table, f: &Filter, scope: &Scope) -> Sql {
    let pos = Filter {
        op: positive(f.op),
        ..f.clone()
    };
    let negate = f.op == Op::IsNot;
    let (alias, mut pred) = match (table, f.dim) {
        (Table::Visits, Dimension::Page | Dimension::Event) => {
            ("v", visit_includes("v.id", &pos, scope))
        }
        (Table::Hits, Dimension::EntryPage | Dimension::ExitPage) => {
            ("h", hit_visit_matches(&pos, scope))
        }
        (Table::Hits, Dimension::Event) => {
            // Events match by name; page views by their visit.
            let mut s = Sql::default();
            s.push("(CASE h.kind WHEN 1 THEN ");
            s.append(column_match("h", &pos, scope));
            s.push(" ELSE ");
            s.append(visit_includes("h.visit_id", &pos, scope));
            s.push(" END)");
            ("h", s)
        }
        (Table::Hits, _) => ("h", column_match("h", &pos, scope)),
        (Table::Visits, _) => ("v", column_match("v", &pos, scope)),
    };
    if negate {
        let mut s = Sql::default();
        let direct_column = !matches!(
            (table, f.dim),
            (Table::Visits, Dimension::Page | Dimension::Event)
                | (
                    Table::Hits,
                    Dimension::EntryPage | Dimension::ExitPage | Dimension::Event
                )
        );
        match nullable_column(f.dim).filter(|_| direct_column) {
            Some(col) => {
                s.push(&format!("({alias}.{col} IS NULL OR NOT "));
                s.append(pred);
                s.push(")");
            }
            None => {
                s.push("NOT ");
                s.append(pred);
            }
        }
        pred = s;
    }
    pred
}

/// AND of all filters, prefixed with " AND " (empty if none).
pub fn compile_all(table: Table, filters: &[Filter], scope: &Scope) -> Sql {
    let mut s = Sql::default();
    for f in filters {
        s.push(" AND ");
        s.append(compile(table, f, scope));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_filters() {
        let f = Filter::parse("page:is:/docs/*").unwrap();
        assert_eq!(
            (f.dim, f.op, f.values.clone()),
            (Dimension::Page, Op::Is, vec!["/docs/*".to_string()])
        );
        let f = Filter::parse("referrer:contains:https://a.example/x:y").unwrap();
        assert_eq!(f.values, vec!["https://a.example/x:y"]);
        let f = Filter::parse("country:is_not:EE|FI").unwrap();
        assert_eq!(f.values, vec!["EE", "FI"]);
        assert!(Filter::parse("nope:is:x").is_err());
        assert!(Filter::parse("page:like:x").is_err());
        assert!(Filter::parse("page:is:").is_err());
        assert!(Filter::parse("page").is_err());
        let all = Filter::parse_all(&["country:is:EE", "country:is:FI", "page:is:/"]).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].values, vec!["EE", "FI"]);
        assert_eq!(all[0].to_string(), "country:is:EE|FI");
        for d in Dimension::ALL {
            assert_eq!(d.as_str().parse::<Dimension>().unwrap(), d);
        }
    }

    #[test]
    fn escapes() {
        assert_eq!(escape_glob("/a?[b]*"), "/a[?][[]b[]]*");
        assert_eq!(escape_like("50%_off\\"), "50\\%\\_off\\\\");
    }

    #[test]
    fn codes_match_names() {
        let f = Filter::parse("channel:is:Search|ai").unwrap();
        assert_eq!(codes(&f, &channel_names()), vec![2, 5]);
        let f = Filter::parse("device:contains:top").unwrap();
        assert_eq!(codes(&f, &device_names()), vec![3, 4], "laptop, desktop");
    }
}
