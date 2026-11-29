// SPDX-License-Identifier: MIT OR Apache-2.0

//! Export (SPEC §13.1): CSV or NDJSON, one row per stored page view or event
//! with every §6 field. The format is versioned (docs/data-format.md): the
//! first NDJSON line is a header object with `format_version`, and the CSV
//! file name carries the version.

use std::collections::HashMap;
use std::io::Write;

use rusqlite::Connection;
use serde::Serialize;

use crate::classify::Channel;
use crate::record::{HIT_FIRST_VISIT, HIT_VISIT_START};
use crate::segment::{self, DAY, Day};
use crate::sites::Site;

pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Ndjson,
}

impl std::str::FromStr for Format {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "csv" => Ok(Format::Csv),
            "ndjson" | "jsonl" => Ok(Format::Ndjson),
            _ => Err(format!("unknown format {s:?} (csv or ndjson)")),
        }
    }
}

impl Format {
    pub fn content_type(self) -> &'static str {
        match self {
            Format::Csv => "text/csv; charset=utf-8",
            Format::Ndjson => "application/x-ndjson",
        }
    }

    /// e.g. `pagemeter-blog-v1.csv`.
    pub fn file_name(self, site: &str) -> String {
        match self {
            Format::Csv => format!("pagemeter-{site}-v{FORMAT_VERSION}.csv"),
            Format::Ndjson => format!("pagemeter-{site}-v{FORMAT_VERSION}.ndjson"),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Db(rusqlite::Error),
    Segment(segment::Error),
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Db(e) => write!(f, "database error: {e}"),
            Error::Segment(e) => write!(f, "{e}"),
            Error::Io(e) => write!(f, "write error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Db(e)
    }
}
impl From<segment::Error> for Error {
    fn from(e: segment::Error) -> Self {
        Error::Segment(e)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// The first NDJSON line.
#[derive(Debug, Serialize)]
struct Header<'a> {
    format_version: u32,
    kind: &'static str,
    site: &'a str,
    timezone: &'a str,
    exported_at: String,
    start: Option<String>,
    end: Option<String>,
}

/// One exported page view or event (docs/data-format.md).
#[derive(Debug, Serialize)]
pub struct Row<'a> {
    /// RFC 3339, UTC.
    pub ts: String,
    /// `pageview` or `event`.
    pub kind: &'static str,
    pub path: &'a str,
    pub title: &'a str,
    pub name: &'a str,
    /// Groups the rows of one visit; unique within the export only.
    pub visit: String,
    /// The row starts its visit.
    pub visit_start: bool,
    /// The visit is its visitor's first of the day.
    pub first_visit: bool,
    /// The hit's "first time today" bits (record::HIT_*), for an exact
    /// re-import.
    pub hit_flags: u8,
    /// The visit's bits (record::VISIT_*).
    pub visit_flags: u8,
    pub channel: &'static str,
    pub source: &'a str,
    pub referrer: &'a str,
    pub utm_source: &'a str,
    pub utm_medium: &'a str,
    pub utm_campaign: &'a str,
    pub utm_content: &'a str,
    pub utm_term: &'a str,
    pub browser: &'a str,
    pub browser_version: &'a str,
    pub system: &'a str,
    pub system_version: &'a str,
    pub device: &'static str,
    /// Viewport width bucket in px (multiple of 50); empty if unknown.
    pub width: Option<u32>,
    pub country: &'a str,
    pub region: &'a str,
    pub language: String,
}

pub const CSV_COLUMNS: [&str; 27] = [
    "ts",
    "kind",
    "path",
    "title",
    "name",
    "visit",
    "visit_start",
    "first_visit",
    "hit_flags",
    "visit_flags",
    "channel",
    "source",
    "referrer",
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_content",
    "utm_term",
    "browser",
    "browser_version",
    "system",
    "system_version",
    "device",
    "width",
    "country",
    "region",
    "language",
];

/// A CSV cell; text that a spreadsheet would treat as a formula is prefixed
/// with `'` (§10: exports neutralise formulas in untrusted fields).
pub fn csv_cell(s: &str) -> String {
    // Leading whitespace is skipped by some spreadsheets, and full-width
    // signs are read as their ASCII forms.
    let first = s.trim_start_matches([' ', '\n']).chars().next();
    let s = if first.is_some_and(|c| "=+-@\t\r＝＋－＠".contains(c)) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

/// Dictionary names by id, loaded once per export.
struct Names {
    paths: HashMap<u32, (String, String)>,
    events: HashMap<u32, String>,
    sources: HashMap<u32, String>,
    referrers: HashMap<u32, String>,
    campaigns: HashMap<u32, [String; 5]>,
    browsers: HashMap<u32, (String, String)>,
    systems: HashMap<u32, (String, String)>,
    locations: HashMap<u32, (String, String)>,
}

fn pairs(
    conn: &Connection,
    sql: &str,
    site_id: Option<i64>,
) -> rusqlite::Result<HashMap<u32, (String, String)>> {
    let mut stmt = conn.prepare(sql)?;
    let map: HashMap<u32, (String, String)> = match site_id {
        Some(id) => stmt
            .query_map([id], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?,
        None => stmt
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?,
    };
    Ok(map)
}

impl Names {
    fn load(conn: &Connection, site_id: i64) -> rusqlite::Result<Names> {
        let single = |sql: &str, per_site: bool| -> rusqlite::Result<HashMap<u32, String>> {
            Ok(pairs(conn, sql, per_site.then_some(site_id))?
                .into_iter()
                .map(|(k, (v, _))| (k, v))
                .collect())
        };
        let mut campaigns = HashMap::new();
        let mut stmt =
            conn.prepare("SELECT id, source, medium, campaign, content, term FROM campaigns")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            campaigns.insert(
                r.get(0)?,
                [r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?],
            );
        }
        Ok(Names {
            paths: pairs(
                conn,
                "SELECT id, path, title FROM paths WHERE site_id = ?",
                Some(site_id),
            )?,
            events: single(
                "SELECT id, name, '' FROM event_names WHERE site_id = ?",
                true,
            )?,
            sources: single("SELECT id, name, '' FROM sources", false)?,
            referrers: single("SELECT id, url, '' FROM referrers", false)?,
            campaigns,
            browsers: pairs(conn, "SELECT id, name, version FROM browsers", None)?,
            systems: pairs(conn, "SELECT id, name, version FROM systems", None)?,
            locations: pairs(conn, "SELECT id, country, region FROM locations", None)?,
        })
    }
}

fn device_name(code: u8) -> &'static str {
    crate::stats::filter::device_names()
        .into_iter()
        .find(|(c, _)| *c == code)
        .map_or("unknown", |(_, n)| n)
}

/// Write the site's hits in `[start, end)` (unix seconds; `None` for no
/// bound). Returns the number of rows.
pub fn export(
    conn: &Connection,
    site: &Site,
    start: Option<i64>,
    end: Option<i64>,
    format: Format,
    out: &mut dyn Write,
) -> Result<u64, Error> {
    let tx = crate::db::begin(conn)?;
    let names = Names::load(&tx, site.id)?;
    match format {
        Format::Ndjson => {
            let fmt_ts = |t: Option<i64>| {
                t.and_then(|t| jiff::Timestamp::from_second(t).ok())
                    .map(|t| t.to_string())
            };
            let header = Header {
                format_version: FORMAT_VERSION,
                kind: "pagemeter-export",
                site: &site.code,
                timezone: &site.timezone,
                exported_at: jiff::Timestamp::now().to_string(),
                start: fmt_ts(start),
                end: fmt_ts(end),
            };
            serde_json::to_writer(&mut *out, &header).map_err(std::io::Error::from)?;
            out.write_all(b"\n")?;
        }
        Format::Csv => {
            out.write_all(CSV_COLUMNS.join(",").as_bytes())?;
            out.write_all(b"\r\n")?;
        }
    }
    let bounds = crate::stats::data_bounds(&tx, site.id).map_err(|e| match e {
        crate::stats::StatsError::Db(e) => Error::Db(e),
        crate::stats::StatsError::Invalid(m) => Error::Io(std::io::Error::other(m)),
    })?;
    let Some((first, last)) = bounds else {
        return Ok(0);
    };
    let from = start.unwrap_or(first).max(first).div_euclid(DAY);
    let to = end.map_or(last, |e| (e - 1).min(last)).div_euclid(DAY);
    let mut n = 0u64;
    let mut err: Option<Error> = None;
    let empty = (String::new(), String::new());
    let no_campaign: [String; 5] = Default::default();
    segment::for_each_day(&tx, site.id, from, to, |d: &Day| {
        if err.is_some() {
            return;
        }
        for h in 0..d.hits() {
            let ts = d.h_ts[h];
            if start.is_some_and(|s| ts < s) || end.is_some_and(|e| ts >= e) {
                continue;
            }
            let v = d.h_visit[h] as usize;
            let (path, title) = names.paths.get(&d.h_path[h]).unwrap_or(&empty);
            let event = d.h_kind[h] == 1;
            let c = names
                .campaigns
                .get(&d.v_campaign[v])
                .unwrap_or(&no_campaign);
            let (browser, browser_version) = names.browsers.get(&d.v_browser[v]).unwrap_or(&empty);
            let (system, system_version) = names.systems.get(&d.v_system[v]).unwrap_or(&empty);
            let (country, region) = names.locations.get(&d.v_location[v]).unwrap_or(&empty);
            let row = Row {
                ts: jiff::Timestamp::from_second(ts)
                    .map(|t| t.to_string())
                    .unwrap_or_default(),
                kind: if event { "event" } else { "pageview" },
                path,
                title: if event { "" } else { title },
                name: if event {
                    names.events.get(&d.h_event[h]).map_or("", |s| s.as_str())
                } else {
                    ""
                },
                visit: format!("{}-{}", d.day, v),
                visit_start: d.h_flags[h] & HIT_VISIT_START != 0,
                first_visit: d.h_flags[h] & HIT_FIRST_VISIT != 0,
                hit_flags: d.h_flags[h],
                visit_flags: d.v_flags[v],
                channel: Channel::from_code(d.v_channel[v]).map_or("direct", |c| c.as_str()),
                source: names.sources.get(&d.v_source[v]).map_or("", |s| s.as_str()),
                referrer: names
                    .referrers
                    .get(&d.v_referrer[v])
                    .map_or("", |s| s.as_str()),
                utm_source: &c[0],
                utm_medium: &c[1],
                utm_campaign: &c[2],
                utm_content: &c[3],
                utm_term: &c[4],
                browser,
                browser_version,
                system,
                system_version,
                device: device_name(d.v_device[v]),
                width: (d.v_width[v] > 0).then_some(d.v_width[v]),
                country,
                region,
                language: segment::unpack_language(d.v_language[v]).unwrap_or_default(),
            };
            let written = match format {
                Format::Ndjson => serde_json::to_writer(&mut *out, &row)
                    .map_err(std::io::Error::from)
                    .and_then(|()| out.write_all(b"\n")),
                Format::Csv => {
                    let width = row.width.map(|w| w.to_string()).unwrap_or_default();
                    let (hf, vf) = (row.hit_flags.to_string(), row.visit_flags.to_string());
                    let cells = [
                        row.ts.as_str(),
                        row.kind,
                        row.path,
                        row.title,
                        row.name,
                        row.visit.as_str(),
                        if row.visit_start { "1" } else { "0" },
                        if row.first_visit { "1" } else { "0" },
                        hf.as_str(),
                        vf.as_str(),
                        row.channel,
                        row.source,
                        row.referrer,
                        row.utm_source,
                        row.utm_medium,
                        row.utm_campaign,
                        row.utm_content,
                        row.utm_term,
                        row.browser,
                        row.browser_version,
                        row.system,
                        row.system_version,
                        row.device,
                        width.as_str(),
                        row.country,
                        row.region,
                        row.language.as_str(),
                    ];
                    let line: Vec<String> = cells.iter().map(|c| csv_cell(c)).collect();
                    out.write_all(line.join(",").as_bytes())
                        .and_then(|()| out.write_all(b"\r\n"))
                }
            };
            if let Err(e) = written {
                err = Some(e.into());
                return;
            }
            n += 1;
        }
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    out.flush()?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cells_are_neutralised_and_quoted() {
        assert_eq!(csv_cell("/docs"), "/docs");
        assert_eq!(csv_cell("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
        assert_eq!(csv_cell("+1"), "'+1");
        assert_eq!(csv_cell("-cmd"), "'-cmd");
        assert_eq!(csv_cell("@sum"), "'@sum");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("line\nbreak"), "\"line\nbreak\"");
    }

    #[test]
    fn formats() {
        assert_eq!("csv".parse::<Format>().unwrap(), Format::Csv);
        assert_eq!("ndjson".parse::<Format>().unwrap(), Format::Ndjson);
        assert!("xml".parse::<Format>().is_err());
        assert_eq!(Format::Csv.file_name("blog"), "pagemeter-blog-v1.csv");
    }
}
