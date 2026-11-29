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
use rusqlite::{Connection, params_from_iter};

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

    /// Whether values come from visitors or imported files (and must be
    /// treated as untrusted text by clients). Browser and system names are
    /// recognised from user agents in live traffic, but an import can name
    /// any short phrase.
    pub fn is_untrusted(self) -> bool {
        matches!(
            self,
            Dimension::Browser
                | Dimension::System
                | Dimension::Page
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

/// Alternative values per filter, and their longest length in bytes
/// (`contains` values: [`MAX_CONTAINS_LEN`]).
pub const MAX_VALUES: usize = 100;
pub const MAX_VALUE_LEN: usize = 2000;
pub const MAX_CONTAINS_LEN: usize = 200;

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
        // `contains` is a substring scan of every stored value, whose cost
        // grows with the pattern's length, so its values are kept short.
        let max_len = if op == Op::Contains {
            MAX_CONTAINS_LEN
        } else {
            MAX_VALUE_LEN
        };
        if values.len() > MAX_VALUES || values.iter().any(|v| v.len() > max_len) {
            return Err(FilterError(format!(
                "a filter takes at most {MAX_VALUES} values of at most {max_len} bytes"
            )));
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
                Some(o) => {
                    o.values.extend(f.values);
                    if o.values.len() > MAX_VALUES {
                        return Err(FilterError(format!(
                            "a filter takes at most {MAX_VALUES} values (repeated filters on \
                             the same dimension and op are combined)"
                        )));
                    }
                }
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

/// A WHERE fragment with its positional parameters.
#[derive(Debug, Clone, Default)]
struct Sql {
    text: String,
    params: Vec<Value>,
}

impl Sql {
    fn push(&mut self, s: &str) {
        self.text.push_str(s);
    }
    fn param(&mut self, v: impl Into<Value>) {
        self.text.push('?');
        self.params.push(v.into());
    }
}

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

/// A predicate on a text expression for the filter's values (positive
/// form; negation is applied when evaluating).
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

/// A set of dictionary ids (or codes) as a bitset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdSet {
    words: Vec<u64>,
}

impl IdSet {
    pub fn insert(&mut self, id: u32) {
        let w = (id / 64) as usize;
        if w >= self.words.len() {
            self.words.resize(w + 1, 0);
        }
        self.words[w] |= 1 << (id % 64);
    }

    #[inline]
    pub fn contains(&self, id: u32) -> bool {
        self.words
            .get((id / 64) as usize)
            .is_some_and(|w| w & (1 << (id % 64)) != 0)
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|w| *w == 0)
    }
}

impl FromIterator<u32> for IdSet {
    fn from_iter<I: IntoIterator<Item = u32>>(iter: I) -> Self {
        let mut s = IdSet::default();
        for id in iter {
            s.insert(id);
        }
        s
    }
}

/// Which column of a day a resolved filter tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// Hit path (page).
    Path,
    /// Hit event name.
    Event,
    Entry,
    Exit,
    Channel,
    Source,
    Referrer,
    Campaign,
    Location,
    Browser,
    System,
    Device,
    Language,
}

/// A filter resolved to the ids or codes it matches.
#[derive(Debug, Clone)]
pub struct Pred {
    pub dim: Dimension,
    pub field: Field,
    pub negate: bool,
    pub set: IdSet,
}

fn ids(conn: &Connection, sql: &str, params: Vec<Value>) -> rusqlite::Result<IdSet> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params), |r| r.get::<_, u32>(0))?;
    rows.collect()
}

/// Resolve filters against the site's dictionaries.
pub fn resolve(conn: &Connection, site_id: i64, filters: &[Filter]) -> rusqlite::Result<Vec<Pred>> {
    filters
        .iter()
        .map(|f| {
            let dict =
                |table: &str, expr: &str, per_site: bool, ci: bool| -> rusqlite::Result<IdSet> {
                    let m = text_match(expr, f, ci);
                    let mut params = Vec::new();
                    let site = if per_site {
                        params.push(Value::from(site_id));
                        "site_id = ? AND "
                    } else {
                        ""
                    };
                    params.extend(m.params);
                    ids(
                        conn,
                        &format!("SELECT id FROM {table} WHERE {site}{}", m.text),
                        params,
                    )
                };
            let (field, set) = match f.dim {
                Dimension::Page => (Field::Path, dict("paths", "path", true, false)?),
                Dimension::EntryPage => (Field::Entry, dict("paths", "path", true, false)?),
                Dimension::ExitPage => (Field::Exit, dict("paths", "path", true, false)?),
                Dimension::Event => (Field::Event, dict("event_names", "name", true, false)?),
                Dimension::Source => (Field::Source, dict("sources", "name", false, false)?),
                Dimension::Referrer => (Field::Referrer, dict("referrers", "url", false, false)?),
                Dimension::UtmSource => {
                    (Field::Campaign, dict("campaigns", "source", false, false)?)
                }
                Dimension::UtmMedium => {
                    (Field::Campaign, dict("campaigns", "medium", false, false)?)
                }
                Dimension::UtmCampaign => (
                    Field::Campaign,
                    dict("campaigns", "campaign", false, false)?,
                ),
                Dimension::UtmContent => {
                    (Field::Campaign, dict("campaigns", "content", false, false)?)
                }
                Dimension::UtmTerm => (Field::Campaign, dict("campaigns", "term", false, false)?),
                Dimension::Country => (Field::Location, dict("locations", "country", false, true)?),
                Dimension::Region => (Field::Location, dict("locations", "region", false, true)?),
                Dimension::Browser => (Field::Browser, dict("browsers", "name", false, false)?),
                Dimension::BrowserVersion => (
                    Field::Browser,
                    dict("browsers", "trim(name || ' ' || version)", false, false)?,
                ),
                Dimension::System => (Field::System, dict("systems", "name", false, false)?),
                Dimension::SystemVersion => (
                    Field::System,
                    dict("systems", "trim(name || ' ' || version)", false, false)?,
                ),
                Dimension::Channel => (
                    Field::Channel,
                    codes(f, &channel_names())
                        .into_iter()
                        .map(u32::from)
                        .collect(),
                ),
                Dimension::Device => (
                    Field::Device,
                    codes(f, &device_names())
                        .into_iter()
                        .map(u32::from)
                        .collect(),
                ),
                Dimension::Language => {
                    let mut set = IdSet::default();
                    for a in b'a'..=b'z' {
                        for b in b'a'..=b'z' {
                            let code = String::from_utf8(vec![a, b]).unwrap();
                            let hit = f.values.iter().any(|v| match f.op {
                                Op::Contains => code.contains(&v.to_ascii_lowercase()),
                                _ => code.eq_ignore_ascii_case(v),
                            });
                            if hit {
                                set.insert(u32::from(crate::segment::pack_language(Some(&code))));
                            }
                        }
                    }
                    (Field::Language, set)
                }
            };
            Ok(Pred {
                dim: f.dim,
                field,
                negate: f.op == Op::IsNot,
                set,
            })
        })
        .collect()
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
        // Value limits, per filter and after combining repeats.
        let long = "a".repeat(MAX_CONTAINS_LEN + 1);
        assert!(Filter::parse(&format!("page:is:/{long}")).is_ok());
        assert!(Filter::parse(&format!("page:contains:{long}")).is_err());
        let many = (0..60)
            .map(|i| format!("/p{i}"))
            .collect::<Vec<_>>()
            .join("|");
        let twice = [format!("page:is:{many}"), format!("page:is:{many}")];
        assert!(Filter::parse_all(&twice[..1]).is_ok());
        assert!(Filter::parse_all(&twice).is_err());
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
