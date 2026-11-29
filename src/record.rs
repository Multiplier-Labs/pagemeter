// SPDX-License-Identifier: MIT OR Apache-2.0

//! Recording hits: visit assignment, reload deduplication, "first of the
//! day" flags, dictionary interning and the inserts themselves (SPEC §3, §6).
//!
//! The [`Recorder`] keeps per-visitor state in memory for the current salt
//! epoch (UTC day). Nothing in it is written to disk except the flags and
//! visit references described below; visitor IDs never are.
//!
//! # Flags
//!
//! Hits (`hits.flags`):
//! - [`HIT_VISIT_START`]: the hit starts its visit.
//! - [`HIT_FIRST_VISIT`]: the hit's visit is the visitor's first of the day.
//! - [`HIT_FIRST_PAGE`]: a page view of a path the visitor hadn't viewed yet
//!   that day.
//! - [`HIT_FIRST_EVENT`]: an event name the visitor hadn't sent yet that day.
//!
//! Visits (`visits.flags`): [`VISIT_FIRST`] (first visit of the visitor's
//! day) and, per visit-level dimension, whether it's the visitor's first
//! visit of the day with that value ([`VISIT_FIRST_CHANNEL`] …). Visitors in
//! a breakdown are counted with these flags, so a visitor counts once per
//! day and value. Browser, system, country and language are part of what the
//! visitor ID is derived from (or of the IP), so [`VISIT_FIRST`] covers them.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};

use crate::classify::Channel;
use crate::model::{Kind, PendingHit};
use crate::normalize::Campaign;

/// Visitors kept in memory per UTC day, at most (roughly 75 MB at the cap;
/// beyond it, new visitors' hits are recorded as visits of their own).
pub const MAX_VISITORS: usize = 150_000;
/// When the visitor table is full, it's pruned at most this often (in hit
/// time), so a full table doesn't cost a scan per hit.
const EVICT_INTERVAL: i64 = 10;
/// Under pressure, visitors whose visit so far is a single action, last
/// seen longer ago than this, are forgotten too (a flood of user agents
/// makes one such visitor per request). Should they come back, their next
/// action starts a new visit.
const SINGLE_ACTION_GRACE: i64 = 120;

/// A gap longer than this ends a visit (§3).
pub const VISIT_TIMEOUT: i64 = 30 * 60;
/// A repeat of the same page within this many seconds is a reload (§4.7).
pub const RELOAD_WINDOW: i64 = 10;

pub const HIT_VISIT_START: u8 = 1;
pub const HIT_FIRST_VISIT: u8 = 2;
pub const HIT_FIRST_PAGE: u8 = 4;
pub const HIT_FIRST_EVENT: u8 = 8;
pub const HIT_FIRST_PATH: u8 = 16;

pub const VISIT_FIRST: u8 = 1;
pub const VISIT_FIRST_CHANNEL: u8 = 2;
pub const VISIT_FIRST_SOURCE: u8 = 4;
pub const VISIT_FIRST_REFERRER: u8 = 8;
pub const VISIT_FIRST_CAMPAIGN: u8 = 16;
pub const VISIT_FIRST_ENTRY: u8 = 32;
pub const VISIT_FIRST_EXIT: u8 = 64;

#[derive(Debug, Clone)]
struct Visit {
    id: i64,
    site_id: i64,
    start_ts: i64,
    last_ts: i64,
    pageviews: i64,
    events: i64,
    entry: Option<i64>,
    exit: Option<i64>,
    /// VISIT_* flags except VISIT_FIRST_EXIT, which is computed on write.
    flags: u8,
    channel: Channel,
    source_id: i64,
    referrer_id: Option<i64>,
    campaign_id: Option<i64>,
    browser_id: i64,
    system_id: i64,
    device: u8,
    width: Option<u32>,
    location_id: i64,
    language: Option<String>,
    last_pageview: Option<(i64, i64)>,
}

/// What a visitor has already done today, for the first-of-the-day flags.
#[derive(Debug, Default)]
struct DaySeen {
    channels: Vec<u8>,
    sources: Vec<i64>,
    referrers: Vec<i64>,
    campaigns: Vec<i64>,
    entries: Vec<i64>,
    /// Exit pages of the visitor's finished visits.
    exits: Vec<i64>,
    paths: Vec<i64>,
    /// Paths with any hit (page view or event).
    any_paths: Vec<i64>,
    events: Vec<i64>,
}

/// Insert `v` into `list` if absent; true if it was absent.
fn first<T: PartialEq>(list: &mut Vec<T>, v: T) -> bool {
    if list.contains(&v) {
        false
    } else {
        list.push(v);
        true
    }
}

#[derive(Debug, Default)]
struct Visitor {
    visit: Option<Visit>,
    seen: DaySeen,
}

/// Bounded caches of dictionary ids.
#[derive(Debug, Default)]
pub(crate) struct Dicts {
    paths: HashMap<(i64, String), (i64, String)>,
    events: HashMap<(i64, String), i64>,
    sources: HashMap<String, i64>,
    referrers: HashMap<String, i64>,
    campaigns: HashMap<Campaign, i64>,
    browsers: HashMap<(String, String), i64>,
    systems: HashMap<(String, String), i64>,
    locations: HashMap<(String, String), i64>,
}

const DICT_CACHE_MAX: usize = 50_000;

impl Dicts {
    fn trim(&mut self) {
        fn t<K, V>(m: &mut HashMap<K, V>) {
            if m.len() > DICT_CACHE_MAX {
                m.clear();
            }
        }
        t(&mut self.paths);
        t(&mut self.events);
        t(&mut self.sources);
        t(&mut self.referrers);
        t(&mut self.campaigns);
        t(&mut self.browsers);
        t(&mut self.systems);
        t(&mut self.locations);
    }
}

/// Visit and dictionary state for recording hits.
#[derive(Debug, Default)]
pub struct Recorder {
    epoch: i64,
    visitors: HashMap<[u8; 16], Visitor>,
    dicts: Dicts,
    last_trim: i64,
    /// Hit time of the last eviction pass over a full visitor table.
    last_evict: Option<i64>,
    /// Keep page views a visitor repeats within 10 s (imports: history
    /// must match the source exactly).
    keep_reloads: bool,
    /// Override of [`MAX_VISITORS`] (tests).
    max_visitors: Option<usize>,
}

impl Recorder {
    pub fn new() -> Recorder {
        Recorder::default()
    }

    /// A recorder keeping at most `n` visitors in memory (tests).
    pub fn with_max_visitors(n: usize) -> Recorder {
        Recorder {
            max_visitors: Some(n),
            ..Recorder::default()
        }
    }

    /// A recorder that doesn't drop reloads, for importing history.
    pub fn for_import() -> Recorder {
        Recorder {
            keep_reloads: true,
            ..Recorder::default()
        }
    }

    /// Record a batch in one transaction. Returns how many hits were dropped
    /// as reloads. On error nothing is written and the in-memory state is
    /// reset, so later hits start fresh visits.
    pub fn record(&mut self, conn: &Connection, batch: &[PendingHit]) -> rusqlite::Result<usize> {
        let result = self.record_tx(conn, batch);
        if result.is_err() {
            self.visitors.clear();
            self.dicts = Dicts::default();
        }
        result
    }

    fn record_tx(&mut self, conn: &Connection, batch: &[PendingHit]) -> rusqlite::Result<usize> {
        // IMMEDIATE: take the write lock before reading max(id), so another
        // writer (an import next to the server) can't hand out the same ids.
        let tx = if conn.is_autocommit() {
            Some(rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Immediate,
            )?)
        } else {
            None
        };
        let tx_conn: &Connection = match &tx {
            Some(t) => t,
            None => conn,
        };
        let result = self.record_in(tx_conn, batch);
        match (result, tx) {
            (Ok(n), Some(t)) => {
                t.commit()?;
                Ok(n)
            }
            (r, _) => r,
        }
    }

    /// Record within the caller's transaction.
    fn record_in(&mut self, tx: &Connection, batch: &[PendingHit]) -> rusqlite::Result<usize> {
        let mut next_id: i64 =
            tx.query_row("SELECT coalesce(max(id), 0) + 1 FROM hits", [], |r| {
                r.get(0)
            })?;
        let mut reloads = 0;
        for hit in batch {
            if self.insert(tx, hit, next_id)? {
                next_id += 1;
            } else {
                reloads += 1;
            }
        }
        Ok(reloads)
    }

    /// Drop visit state that can't be continued and trim caches. `now` is
    /// the current time (or the latest hit time when backfilling).
    pub fn prune(&mut self, now: i64) {
        if now - self.last_trim < 60 {
            return;
        }
        self.last_trim = now;
        self.dicts.trim();
        for v in self.visitors.values_mut() {
            if let Some(visit) = &v.visit
                && now - visit.last_ts > VISIT_TIMEOUT
            {
                if let Some(exit) = visit.exit {
                    first(&mut v.seen.exits, exit);
                }
                v.visit = None;
            }
        }
    }

    /// End every visit in progress, keeping what visitors did today (so the
    /// first-of-the-day flags stay right). Used for past days, whose rows
    /// compaction may move at any time.
    pub fn end_visits(&mut self) {
        for v in self.visitors.values_mut() {
            if let Some(exit) = v.visit.as_ref().and_then(|visit| visit.exit) {
                first(&mut v.seen.exits, exit);
            }
            v.visit = None;
        }
    }

    /// Bound memory: forget visitors with no visit in progress (should they
    /// come back today, they count again) and, if that isn't enough, those
    /// whose visit is a single action seen a while ago.
    fn evict(&mut self, now: i64, max: usize) {
        self.visitors.retain(|_, v| {
            v.visit
                .as_ref()
                .is_some_and(|visit| now - visit.last_ts <= VISIT_TIMEOUT)
        });
        if self.visitors.len() >= max - max / 10 {
            self.visitors.retain(|_, v| {
                v.visit.as_ref().is_some_and(|visit| {
                    visit.pageviews + visit.events > 1 || now - visit.last_ts <= SINGLE_ACTION_GRACE
                })
            });
        }
    }

    /// Visitors with state in memory (for tests and diagnostics).
    pub fn visitors(&self) -> usize {
        self.visitors.len()
    }

    /// Insert one hit with id `id`. Returns false for a reload.
    fn insert(&mut self, conn: &Connection, hit: &PendingHit, id: i64) -> rusqlite::Result<bool> {
        if hit.epoch > self.epoch {
            // New salt day: visitor IDs changed, nothing carries over.
            self.epoch = hit.epoch;
            self.visitors.clear();
        }
        let max = self.max_visitors.unwrap_or(MAX_VISITORS);
        let new_visitor = !self.visitors.contains_key(&hit.visitor);
        if new_visitor
            && self.visitors.len() >= max
            && self
                .last_evict
                .is_none_or(|t| (hit.ts - t).abs() >= EVICT_INTERVAL)
        {
            self.last_evict = Some(hit.ts);
            self.evict(hit.ts, max);
        }
        // Still full: record the hit without keeping state (its own visit).
        let mut overflow = Visitor::default();
        let keep = !new_visitor || self.visitors.len() < max;
        let d = &mut self.dicts;
        let path_id = intern_path(conn, d, hit)?;
        let visitor = if keep {
            self.visitors.entry(hit.visitor).or_default()
        } else {
            &mut overflow
        };

        let continues = visitor.visit.as_ref().is_some_and(|v| {
            v.site_id == hit.site_id && (hit.ts - v.last_ts).abs() <= VISIT_TIMEOUT
        });
        if continues
            && !self.keep_reloads
            && hit.kind == Kind::Pageview
            && let Some(v) = &visitor.visit
            && let Some((p, t)) = v.last_pageview
            && p == path_id
            && (0..RELOAD_WINDOW).contains(&(hit.ts - t))
        {
            return Ok(false);
        }

        let starts = !continues;
        if starts {
            if let Some(exit) = visitor.visit.as_ref().and_then(|v| v.exit) {
                first(&mut visitor.seen.exits, exit);
            }
            let source_id = cached(&mut d.sources, hit.source.name.clone(), || {
                intern(
                    conn,
                    "SELECT id FROM sources WHERE name = ?1",
                    "INSERT INTO sources (name) VALUES (?1)",
                    &[&hit.source.name],
                )
            })?;
            let referrer_id = match &hit.referrer {
                Some(r) => Some(cached(&mut d.referrers, r.clone(), || {
                    intern(
                        conn,
                        "SELECT id FROM referrers WHERE url = ?1",
                        "INSERT INTO referrers (url) VALUES (?1)",
                        &[r],
                    )
                })?),
                None => None,
            };
            let campaign_id = if hit.campaign.is_empty() {
                None
            } else {
                let c = &hit.campaign;
                let f = |v: &Option<String>| v.clone().unwrap_or_default();
                let vals = [
                    f(&c.source),
                    f(&c.medium),
                    f(&c.campaign),
                    f(&c.content),
                    f(&c.term),
                ];
                Some(cached(&mut d.campaigns, c.clone(), || {
                    intern(
                        conn,
                        "SELECT id FROM campaigns WHERE source = ?1 AND medium = ?2 AND campaign = ?3
                         AND content = ?4 AND term = ?5",
                        "INSERT INTO campaigns (source, medium, campaign, content, term)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        &[&vals[0], &vals[1], &vals[2], &vals[3], &vals[4]],
                    )
                })?)
            };
            let browser = (
                hit.ua.browser.clone(),
                hit.ua.browser_version.clone().unwrap_or_default(),
            );
            let browser_id = cached(&mut d.browsers, browser.clone(), || {
                intern(
                    conn,
                    "SELECT id FROM browsers WHERE name = ?1 AND version = ?2",
                    "INSERT INTO browsers (name, version) VALUES (?1, ?2)",
                    &[&browser.0, &browser.1],
                )
            })?;
            let system = (
                hit.ua.system.clone(),
                hit.ua.system_version.clone().unwrap_or_default(),
            );
            let system_id = cached(&mut d.systems, system.clone(), || {
                intern(
                    conn,
                    "SELECT id FROM systems WHERE name = ?1 AND version = ?2",
                    "INSERT INTO systems (name, version) VALUES (?1, ?2)",
                    &[&system.0, &system.1],
                )
            })?;
            let location = (
                hit.country.clone().unwrap_or_default(),
                hit.region.clone().unwrap_or_default(),
            );
            let location_id = cached(&mut d.locations, location.clone(), || {
                intern(
                    conn,
                    "SELECT id FROM locations WHERE country = ?1 AND region = ?2",
                    "INSERT INTO locations (country, region) VALUES (?1, ?2)",
                    &[&location.0, &location.1],
                )
            })?;
            let s = &mut visitor.seen;
            let mut flags = 0;
            if new_visitor {
                flags |= VISIT_FIRST;
            }
            if first(&mut s.channels, hit.source.channel as u8) {
                flags |= VISIT_FIRST_CHANNEL;
            }
            if first(&mut s.sources, source_id) {
                flags |= VISIT_FIRST_SOURCE;
            }
            if first(&mut s.referrers, referrer_id.unwrap_or(0)) {
                flags |= VISIT_FIRST_REFERRER;
            }
            if first(&mut s.campaigns, campaign_id.unwrap_or(0)) {
                flags |= VISIT_FIRST_CAMPAIGN;
            }
            visitor.visit = Some(Visit {
                id,
                site_id: hit.site_id,
                start_ts: hit.ts,
                last_ts: hit.ts,
                pageviews: 0,
                events: 0,
                entry: None,
                exit: None,
                flags,
                channel: hit.source.channel,
                source_id,
                referrer_id,
                campaign_id,
                browser_id,
                system_id,
                device: hit.device as u8,
                width: hit.width,
                location_id,
                language: hit.language.clone(),
                last_pageview: None,
            });
        }
        let Visitor { visit, seen } = visitor;
        let visit = visit.as_mut().expect("visit assigned above");

        let event_id = match &hit.event {
            Some(name) => Some(cached(&mut d.events, (hit.site_id, name.clone()), || {
                intern(
                    conn,
                    "SELECT id FROM event_names WHERE site_id = ?1 AND name = ?2",
                    "INSERT INTO event_names (site_id, name) VALUES (?1, ?2)",
                    &[&hit.site_id, name],
                )
            })?),
            None => None,
        };

        let mut flags = 0u8;
        if starts {
            flags |= HIT_VISIT_START;
        }
        if visit.flags & VISIT_FIRST != 0 {
            flags |= HIT_FIRST_VISIT;
        }
        if first(&mut seen.any_paths, path_id) {
            flags |= HIT_FIRST_PATH;
        }
        match hit.kind {
            Kind::Pageview => {
                if first(&mut seen.paths, path_id) {
                    flags |= HIT_FIRST_PAGE;
                }
                visit.pageviews += 1;
                if visit.entry.is_none() {
                    visit.entry = Some(path_id);
                    if first(&mut seen.entries, path_id) {
                        visit.flags |= VISIT_FIRST_ENTRY;
                    }
                }
                visit.exit = Some(path_id);
                visit.last_pageview = Some((path_id, hit.ts));
            }
            Kind::Event => {
                if let Some(e) = event_id
                    && first(&mut seen.events, e)
                {
                    flags |= HIT_FIRST_EVENT;
                }
                visit.events += 1;
            }
        }
        visit.last_ts = visit.last_ts.max(hit.ts);

        conn.prepare_cached(
            "INSERT INTO hits (id, site_id, ts, kind, path_id, event_id, visit_id, flags, channel,
                               source_id, referrer_id, campaign_id, browser_id, system_id, device,
                               width, location_id, language)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        )?
        .execute(params![
            id,
            hit.site_id,
            hit.ts,
            hit.kind as u8,
            path_id,
            event_id,
            visit.id,
            flags,
            visit.channel as u8,
            visit.source_id,
            visit.referrer_id,
            visit.campaign_id,
            visit.browser_id,
            visit.system_id,
            hit.device as u8,
            hit.width,
            visit.location_id,
            hit.language,
        ])?;

        let exit_first = visit.exit.is_some_and(|e| !seen.exits.contains(&e));
        let vflags = visit.flags | if exit_first { VISIT_FIRST_EXIT } else { 0 };
        conn.prepare_cached(
            "INSERT INTO visits (id, site_id, start_ts, end_ts, pageviews, events, entry_path_id,
                                 exit_path_id, flags, channel, source_id, referrer_id, campaign_id,
                                 browser_id, system_id, device, width, location_id, language)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT (id) DO UPDATE SET
                 end_ts = excluded.end_ts, pageviews = excluded.pageviews, events = excluded.events,
                 entry_path_id = excluded.entry_path_id, exit_path_id = excluded.exit_path_id,
                 flags = excluded.flags",
        )?
        .execute(params![
            visit.id,
            visit.site_id,
            visit.start_ts,
            visit.last_ts,
            visit.pageviews,
            visit.events,
            visit.entry,
            visit.exit,
            vflags,
            visit.channel as u8,
            visit.source_id,
            visit.referrer_id,
            visit.campaign_id,
            visit.browser_id,
            visit.system_id,
            visit.device,
            visit.width,
            visit.location_id,
            visit.language,
        ])?;
        Ok(true)
    }
}

pub(crate) fn intern(
    conn: &Connection,
    select: &str,
    insert: &str,
    args: &[&dyn rusqlite::ToSql],
) -> rusqlite::Result<i64> {
    if let Some(id) = conn
        .prepare_cached(select)?
        .query_row(args, |r| r.get(0))
        .optional()?
    {
        return Ok(id);
    }
    conn.prepare_cached(insert)?.execute(args)?;
    Ok(conn.last_insert_rowid())
}

pub(crate) fn cached<K: std::hash::Hash + Eq>(
    cache: &mut HashMap<K, i64>,
    key: K,
    load: impl FnOnce() -> rusqlite::Result<i64>,
) -> rusqlite::Result<i64> {
    if let Some(id) = cache.get(&key) {
        return Ok(*id);
    }
    let id = load()?;
    cache.insert(key, id);
    Ok(id)
}

/// Intern the path, updating its title when a page view brings a new one.
pub(crate) fn intern_path(
    conn: &Connection,
    d: &mut Dicts,
    hit: &PendingHit,
) -> rusqlite::Result<i64> {
    let key = (hit.site_id, hit.path.clone());
    let new_title = match hit.kind {
        Kind::Pageview => hit.title.as_deref(),
        Kind::Event => None,
    };
    if let Some((id, title)) = d.paths.get_mut(&key) {
        if let Some(t) = new_title
            && t != title
        {
            conn.prepare_cached("UPDATE paths SET title = ?1 WHERE id = ?2")?
                .execute(params![t, *id])?;
            *title = t.to_string();
        }
        return Ok(*id);
    }
    let row: Option<(i64, String)> = conn
        .prepare_cached("SELECT id, title FROM paths WHERE site_id = ?1 AND path = ?2")?
        .query_row(params![hit.site_id, hit.path], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let (id, title) = match row {
        Some((id, title)) => match new_title {
            Some(t) if t != title => {
                conn.prepare_cached("UPDATE paths SET title = ?1 WHERE id = ?2")?
                    .execute(params![t, id])?;
                (id, t.to_string())
            }
            _ => (id, title),
        },
        None => {
            let t = new_title.unwrap_or("");
            conn.prepare_cached("INSERT INTO paths (site_id, path, title) VALUES (?1, ?2, ?3)")?
                .execute(params![hit.site_id, hit.path, t])?;
            (conn.last_insert_rowid(), t.to_string())
        }
    };
    d.paths.insert(key, (id, title));
    Ok(id)
}
