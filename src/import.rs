// SPDX-License-Identifier: MIT OR Apache-2.0

//! `pagemeter import` (SPEC §13.2): Pagemeter's NDJSON format, either
//! *complete* rows as written by `pagemeter export`, or *raw* rows carrying
//! only what any analytics history has, plus *user* rows for carrying over
//! accounts. See docs/data-format.md.
//!
//! - Imports are idempotent per file and site (content hash), run in
//!   batches inside transactions, resume after the last committed batch, and
//!   report page views and events per day.
//! - Imported rows never pass through bot filtering, rate limits or reload
//!   deduplication: they're history, not traffic.
//! - Rows are expected in timestamp order (exports are).

use std::collections::{BTreeMap, HashMap};
use std::io::BufRead;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;

use crate::accounts::{self, Role};
use crate::classify::{Channel, Classifier, Source};
use crate::model::{Device, Kind, PendingHit, width_bucket};
use crate::normalize::{self, Campaign, QueryPolicy};
use crate::record::Recorder;
use crate::segment::DAY;
use crate::sites::Site;
use crate::ua::UaInfo;

/// The newest format this binary reads.
pub const FORMAT_VERSION: u32 = crate::export::FORMAT_VERSION;
const BATCH: usize = 5000;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Db(rusqlite::Error),
    /// A line that can't be imported, with its 1-based number.
    Line(usize, String),
    Format(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "reading the file: {e}"),
            Error::Db(e) => write!(f, "database error: {e}"),
            Error::Line(n, m) => write!(f, "line {n}: {m}"),
            Error::Format(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Db(e)
    }
}
impl From<accounts::AccountError> for Error {
    fn from(e: accounts::AccountError) -> Self {
        Error::Format(e.to_string())
    }
}

/// Campaign fields, nested (`"campaign": {"source": …}`) or flat
/// (`utm_source`, as exports write them).
#[derive(Debug, Default, Deserialize)]
struct CampaignIn {
    source: Option<String>,
    medium: Option<String>,
    campaign: Option<String>,
    content: Option<String>,
    term: Option<String>,
}

/// One input line. Unknown fields are ignored.
#[derive(Debug, Default, Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind_of_line: Option<String>,
    // Header.
    format_version: Option<u32>,
    // Users.
    email: Option<String>,
    role: Option<String>,
    sites: Option<Vec<String>>,
    // Hits.
    ts: Option<String>,
    kind: Option<String>,
    path: Option<String>,
    name: Option<String>,
    title: Option<String>,
    referrer: Option<String>,
    campaign: Option<CampaignIn>,
    utm_source: Option<String>,
    utm_medium: Option<String>,
    utm_campaign: Option<String>,
    utm_content: Option<String>,
    utm_term: Option<String>,
    width: Option<u32>,
    country: Option<String>,
    region: Option<String>,
    language: Option<String>,
    browser: Option<String>,
    browser_version: Option<String>,
    system: Option<String>,
    system_version: Option<String>,
    device: Option<String>,
    channel: Option<String>,
    source: Option<String>,
    group: Option<String>,
    approx: Option<bool>,
    // Complete rows.
    visit: Option<String>,
    hit_flags: Option<u8>,
    visit_flags: Option<u8>,
}

/// What an import did.
#[derive(Debug, Default)]
pub struct Report {
    /// True when this file had already been imported for the site.
    pub already_imported: bool,
    /// Lines skipped because an earlier run had committed them.
    pub resumed_after: usize,
    pub rows: u64,
    /// Local date → (page views, events) imported.
    pub per_day: BTreeMap<String, (u64, u64)>,
    /// Users created (email, one-time password link token).
    pub users: Vec<(String, String)>,
    pub users_existing: Vec<String>,
}

fn nonempty(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
}

fn channel_from(name: &str) -> Option<Channel> {
    (0..=6)
        .filter_map(Channel::from_code)
        .find(|c| c.as_str() == name)
}

fn device_from(name: &str) -> Option<Device> {
    [
        Device::Unknown,
        Device::Phone,
        Device::Tablet,
        Device::Laptop,
        Device::Desktop,
    ]
    .into_iter()
    .find(|d| d.as_str() == name)
}

/// "Firefox 133" or ("Firefox", "133").
fn name_version(name: Option<String>, version: Option<String>) -> (String, Option<String>) {
    match (name, version) {
        (Some(n), Some(v)) => (n, Some(v)),
        (Some(n), None) => match n.rsplit_once(' ') {
            Some((a, b)) if b.chars().all(|c| c.is_ascii_digit() || c == '.') => {
                (a.to_string(), Some(b.to_string()))
            }
            _ => (n, None),
        },
        (None, _) => ("Other".into(), None),
    }
}

/// The earliest timestamp accepted (1991-01-01, the first web page).
const EARLIEST_TS: i64 = 662_688_000;

/// Browser and system names as live traffic has them: short names of
/// letters, digits and a little punctuation. Anything else becomes "Other".
/// They can still be any short phrase, so MCP results put them under
/// `untrusted` (`Dimension::is_untrusted`).
fn ua_name(s: &str) -> Option<String> {
    (s.chars().count() <= 40
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '+' | '(' | ')')))
    .then(|| s.to_string())
}

/// Versions: digits and dots.
fn ua_version(s: &str) -> Option<String> {
    (s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')).then(|| s.to_string())
}

/// An ISO 3166-2 subdivision code such as `EE-37`.
fn region_code(s: &str) -> Option<String> {
    let s = s.to_ascii_uppercase();
    (s.len() <= 6 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then_some(s)
}

/// Build the hit a line describes (shared by complete and raw rows).
fn to_hit(site: &Site, l: &Line, n: usize) -> Result<PendingHit, Error> {
    let ts: jiff::Timestamp =
        l.ts.as_deref()
            .ok_or_else(|| Error::Line(n, "missing ts".into()))?
            .parse()
            .map_err(|e| Error::Line(n, format!("ts isn't RFC 3339: {e}")))?;
    let ts = ts.as_second();
    // History can't predate the web or lie in the future; such a row would
    // also stretch the "all time" period to millennia.
    if !(EARLIEST_TS..=accounts::now() + DAY).contains(&ts) {
        return Err(Error::Line(n, "ts must be between 1991 and now".into()));
    }
    let kind = match l.kind.as_deref() {
        Some("pageview") | None => Kind::Pageview,
        Some("event") => Kind::Event,
        Some(k) => return Err(Error::Line(n, format!("unknown kind {k:?}"))),
    };
    let path = match (nonempty(&l.path), kind) {
        (Some(p), _) => p,
        (None, Kind::Event) => "/".into(),
        (None, Kind::Pageview) => return Err(Error::Line(n, "a page view needs a path".into())),
    };
    // Paths are normalised like live traffic, but the query handling of the
    // site applies only to campaign extraction already done by the source.
    // Complete rows hold stored, already encoded values: those keep their
    // length (the storage limits still apply, and a longer row is refused
    // rather than cut), while raw input is cut like live traffic.
    let complete = l.visit.is_some() && l.hit_flags.is_some() && l.visit_flags.is_some();
    let cut = |s: &str, max: usize| -> String {
        if complete {
            s.to_string()
        } else {
            crate::ingest::truncate(s, max).to_string()
        }
    };
    let path = cut(&path, crate::ingest::MAX_URL);
    let path = path.as_str();
    let page = normalize::normalize_page_url(path, &QueryPolicy::default())
        .ok_or_else(|| Error::Line(n, format!("invalid path {path:?}")))?;
    let event = match kind {
        Kind::Event => Some(
            l.name
                .as_deref()
                .and_then(normalize::normalize_event_name)
                .ok_or_else(|| Error::Line(n, "an event needs a name".into()))?,
        ),
        Kind::Pageview => None,
    };
    let c = l.campaign.as_ref();
    let pick = |nested: Option<&Option<String>>, flat: &Option<String>| {
        nonempty(nested.unwrap_or(&None)).or_else(|| nonempty(flat))
    };
    let mut campaign = Campaign {
        source: pick(c.map(|c| &c.source), &l.utm_source),
        medium: pick(c.map(|c| &c.medium), &l.utm_medium),
        campaign: pick(c.map(|c| &c.campaign), &l.utm_campaign),
        content: pick(c.map(|c| &c.content), &l.utm_content),
        term: pick(c.map(|c| &c.term), &l.utm_term),
    };
    if campaign.is_empty() {
        campaign = page.campaign.clone();
    }
    let referrer = nonempty(&l.referrer)
        .and_then(|r| normalize::normalize_referrer(&cut(&r, crate::ingest::MAX_REFERRER)))
        .filter(|r| r.android_app || !site.owns_host(&r.host));
    let source = match (
        nonempty(&l.channel).and_then(|c| channel_from(&c)),
        nonempty(&l.source),
    ) {
        (Some(channel), Some(name)) => Source { channel, name },
        _ => Classifier::builtin().classify(referrer.as_ref(), &campaign),
    };
    let (browser, browser_version) = name_version(
        nonempty(&l.browser).and_then(|b| ua_name(&b)),
        nonempty(&l.browser_version).and_then(|v| ua_version(&v)),
    );
    let (system, system_version) = name_version(
        nonempty(&l.system).and_then(|s| ua_name(&s)),
        nonempty(&l.system_version).and_then(|v| ua_version(&v)),
    );
    let width = l.width.filter(|w| *w > 0);
    let device = nonempty(&l.device)
        .and_then(|d| device_from(&d))
        .unwrap_or(Device::from_width(width));
    Ok(PendingHit {
        site_id: site.id,
        ts,
        epoch: ts.div_euclid(DAY),
        visitor: [0; 16],
        kind,
        path: page.path,
        title: nonempty(&l.title)
            .map(|t| crate::ingest::truncate(&t, crate::ingest::MAX_TITLE).to_string()),
        event,
        source,
        referrer: referrer.map(|r| r.url),
        campaign,
        ua: UaInfo {
            browser,
            browser_version,
            system,
            system_version,
        },
        device,
        width: width_bucket(width),
        country: nonempty(&l.country).and_then(|c| crate::geo::country_code(&c)),
        region: nonempty(&l.region).and_then(|r| region_code(&r)),
        language: nonempty(&l.language).and_then(|l| crate::ingest::language_code(&l)),
    })
}

/// A visitor ID for a raw row: from its `group` key and day, or random
/// (each page view its own visit) without one.
fn raw_visitor(group: Option<&str>, epoch: i64) -> [u8; 16] {
    let mut out = [0u8; 16];
    match group {
        Some(g) => {
            let mut h = blake3::Hasher::new();
            h.update(b"pagemeter-import-group\0");
            h.update(g.as_bytes());
            h.update(&epoch.to_le_bytes());
            out.copy_from_slice(&h.finalize().as_bytes()[..16]);
        }
        None => getrandom::fill(&mut out).expect("the OS random number generator failed"),
    }
    out
}

/// Complete rows keep their visits and flags: each export `visit` key gets
/// a visitor ID of its own, so the recorder makes exactly that visit, and
/// the exported flags then overwrite the recorder's.
struct CompleteVisits {
    keys: HashMap<String, [u8; 16]>,
}

impl CompleteVisits {
    fn visitor(&mut self, key: &str) -> [u8; 16] {
        *self.keys.entry(key.to_string()).or_insert_with(|| {
            let mut out = [0u8; 16];
            getrandom::fill(&mut out).expect("the OS random number generator failed");
            out
        })
    }
}

/// A row on its way in: line number, hit, and exported flags (complete
/// rows).
type Pending = (usize, PendingHit, Option<(u8, u8)>);

/// Import `file` into `site`. `progress` is called after each batch with
/// the number of rows so far.
/// Import options.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Allow user lines with the `owner` role (refused otherwise, so a file
    /// can't silently add owners).
    pub allow_owner: bool,
}

/// Parse every line of `file` as [`import`] would, without writing.
fn validate(conn: &Connection, site: &Site, file: &Path, opts: &Options) -> Result<(), Error> {
    let reader = std::io::BufReader::new(std::fs::File::open(file)?);
    for (i, line) in reader.lines().enumerate() {
        let n = i + 1;
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let l: Line = serde_json::from_str(&line)
            .map_err(|e| Error::Line(n, format!("invalid JSON: {e}")))?;
        if let Some(v) = l.format_version {
            if v > FORMAT_VERSION {
                return Err(Error::Format(format!(
                    "the file is format version {v}; this Pagemeter reads up to {FORMAT_VERSION}"
                )));
            }
        } else if l.kind_of_line.as_deref() == Some("user") {
            user_line(&l, n, opts)?;
            for code in l.sites.iter().flatten() {
                if crate::sites::find(conn, code)?.is_none() {
                    return Err(Error::Line(n, format!("no site {code:?}")));
                }
            }
        } else {
            to_hit(site, &l, n)?;
        }
    }
    Ok(())
}

/// The email and role of a user line.
fn user_line(l: &Line, n: usize, opts: &Options) -> Result<(String, Role), Error> {
    let email = nonempty(&l.email).ok_or_else(|| Error::Line(n, "a user needs an email".into()))?;
    if !accounts::valid_email(&email) {
        return Err(Error::Line(n, format!("invalid email address {email:?}")));
    }
    let role: Role = l
        .role
        .as_deref()
        .unwrap_or("viewer")
        .parse()
        .map_err(|e: accounts::AccountError| Error::Line(n, e.to_string()))?;
    if role == Role::Owner && !opts.allow_owner {
        return Err(Error::Line(
            n,
            format!("{email} would become an owner; pass --allow-owner to allow owner accounts"),
        ));
    }
    Ok((email, role))
}

pub fn import(
    conn: &Connection,
    site: &Site,
    file: &Path,
    opts: &Options,
    mut progress: impl FnMut(u64),
) -> Result<Report, Error> {
    let hash = {
        let mut h = blake3::Hasher::new();
        h.update_reader(std::fs::File::open(file)?)?;
        h.finalize().to_hex().to_string()
    };
    let now = accounts::now();
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let existing: Option<(i64, i64, Option<i64>)> = conn
        .query_row(
            "SELECT id, lines_done, finished_at FROM imports WHERE site_id = ? AND file_hash = ?",
            params![site.id, hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let mut report = Report::default();
    let import_id = match existing {
        Some((_, _, Some(_))) => {
            report.already_imported = true;
            return Ok(report);
        }
        Some((id, done, None)) => {
            report.resumed_after = done as usize;
            conn.execute(
                "UPDATE imports SET heartbeat_at = ? WHERE id = ?",
                [now, id],
            )?;
            id
        }
        None => {
            // Check every line before writing anything, so a bad line can't
            // leave part of the file imported: once the file is corrected
            // its hash changes, and the import would start over.
            validate(conn, site, file, opts)?;
            conn.execute(
                "INSERT INTO imports (site_id, file_hash, file_name, started_at, heartbeat_at) VALUES (?, ?, ?, ?, ?)",
                params![site.id, hash, name, now, now],
            )?;
            conn.last_insert_rowid()
        }
    };

    let tz = jiff::tz::TimeZone::get(&site.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
    let reader = std::io::BufReader::new(std::fs::File::open(file)?);
    let mut recorders: BTreeMap<i64, Recorder> = BTreeMap::new();
    let mut complete = CompleteVisits {
        keys: HashMap::new(),
    };
    let mut approx_days: Vec<i64> = Vec::new();
    // (line number, hit, exported flags for complete rows).
    let mut batch: Vec<Pending> = Vec::with_capacity(BATCH);
    let mut last_line = report.resumed_after;
    let mut rows = 0u64;

    let flush = |conn: &Connection,
                 batch: &mut Vec<Pending>,
                 recorders: &mut BTreeMap<i64, Recorder>,
                 approx_days: &mut Vec<i64>,
                 last_line: usize,
                 report: &mut Report|
     -> Result<(), Error> {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        for (_, hit, flags) in batch.iter() {
            let rec = recorders
                .entry(hit.epoch)
                .or_insert_with(Recorder::for_import);
            rec.record(&tx, std::slice::from_ref(hit))?;
            if let Some((hf, vf)) = flags {
                // The row just written is the newest hit.
                tx.execute(
                    "UPDATE hits SET flags = ?1 WHERE id = (SELECT max(id) FROM hits)",
                    params![hf],
                )?;
                tx.execute(
                    "UPDATE visits SET flags = ?1 WHERE id = (SELECT visit_id FROM hits WHERE id = (SELECT max(id) FROM hits))",
                    params![vf],
                )?;
            }
            let date = jiff::Timestamp::from_second(hit.ts)
                .map(|t| t.to_zoned_datetime(tz.clone()).date().to_string())
                .unwrap_or_default();
            let e = report.per_day.entry(date).or_default();
            match hit.kind {
                Kind::Pageview => e.0 += 1,
                Kind::Event => e.1 += 1,
            }
        }
        for d in approx_days.drain(..) {
            tx.execute(
                "INSERT OR IGNORE INTO approx_days (site_id, day) VALUES (?, ?)",
                params![site.id, d],
            )?;
        }
        tx.execute(
            "UPDATE imports SET lines_done = ?, rows = rows + ?, heartbeat_at = ? WHERE id = ?",
            params![
                last_line as i64,
                batch.len() as i64,
                accounts::now(),
                import_id
            ],
        )?;
        tx.commit()?;
        batch.clear();
        // Visits of days the file has moved past are complete.
        if let Some(newest) = recorders.keys().next_back().copied() {
            recorders.retain(|e, _| *e >= newest);
        }
        Ok(())
    };

    for (i, line) in reader.lines().enumerate() {
        let n = i + 1;
        let line = line?;
        if n <= report.resumed_after || line.trim().is_empty() {
            continue;
        }
        let l: Line = serde_json::from_str(&line)
            .map_err(|e| Error::Line(n, format!("invalid JSON: {e}")))?;
        if let Some(v) = l.format_version {
            if v > FORMAT_VERSION {
                return Err(Error::Format(format!(
                    "the file is format version {v}; this Pagemeter reads up to {FORMAT_VERSION}"
                )));
            }
            last_line = n;
            continue;
        }
        if l.kind_of_line.as_deref() == Some("user") {
            let (email, role) = user_line(&l, n, opts)?;
            if accounts::find_user(conn, &email)?.is_some() {
                report.users_existing.push(email);
            } else {
                let sites = l.sites.clone().unwrap_or_default();
                let id = accounts::create_user(
                    conn,
                    &email,
                    l.name.as_deref().unwrap_or(""),
                    role,
                    None,
                    &sites,
                )?;
                let token = accounts::create_password_link(conn, id, None, accounts::now())?;
                report.users.push((email, token));
            }
            last_line = n;
            continue;
        }
        let mut hit = to_hit(site, &l, n)?;
        let flags = match (&l.visit, l.hit_flags, l.visit_flags) {
            (Some(key), Some(hf), Some(vf)) => {
                hit.visitor = complete.visitor(key);
                Some((hf, vf))
            }
            _ => {
                let group = nonempty(&l.group);
                if group.is_none() || l.approx == Some(true) {
                    approx_days.push(hit.epoch);
                }
                hit.visitor = raw_visitor(group.as_deref(), hit.epoch);
                None
            }
        };
        batch.push((n, hit, flags));
        last_line = n;
        rows += 1;
        if batch.len() >= BATCH {
            flush(
                conn,
                &mut batch,
                &mut recorders,
                &mut approx_days,
                last_line,
                &mut report,
            )?;
            progress(rows);
        }
    }
    flush(
        conn,
        &mut batch,
        &mut recorders,
        &mut approx_days,
        last_line,
        &mut report,
    )?;
    progress(rows);
    conn.execute(
        "UPDATE imports SET finished_at = ? WHERE id = ?",
        params![accounts::now(), import_id],
    )?;
    report.rows = rows;
    // Compact the imported days that are closed (most of them).
    let today = crate::server::compactable_before(accounts::now());
    crate::segment::compact(conn, today).map_err(|e| Error::Format(e.to_string()))?;
    Ok(report)
}
