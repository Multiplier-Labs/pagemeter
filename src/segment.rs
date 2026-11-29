// SPDX-License-Identifier: MIT OR Apache-2.0

//! Columnar day segments (SPEC §7.1, §7.3).
//!
//! The writer appends rows to `hits` and `visits`. Once a UTC day is closed
//! (the visitor salt has rotated, so no visit can continue), [`compact`]
//! moves its rows into one segment: every column of the day's visits and
//! hits is stored as a varint-encoded blob in `segment_columns`, and the raw
//! rows are deleted. [`load_days`] returns the same in-memory [`Day`] for a
//! day whether its data is in a segment, in raw rows, or both (hits that
//! arrive late for a compacted day), and the statistics engine scans those
//! columns.
//!
//! Per-hit device, width and language are not kept in segments; the
//! statistics use the visit's (its first hit's) values, as for every other
//! visit-level attribute.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};

pub const DAY: i64 = 86_400;

/// One UTC day of a site's visits and hits, column by column. Visits are
/// sorted by start time and hits by timestamp; `h_visit` indexes visits.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Day {
    pub day: i64,
    pub v_start: Vec<i64>,
    pub v_end: Vec<i64>,
    pub v_pageviews: Vec<u32>,
    pub v_events: Vec<u32>,
    /// Path ids; 0 when the visit has no page view.
    pub v_entry: Vec<u32>,
    pub v_exit: Vec<u32>,
    pub v_flags: Vec<u8>,
    pub v_channel: Vec<u8>,
    pub v_source: Vec<u32>,
    /// 0 for none.
    pub v_referrer: Vec<u32>,
    /// 0 for none.
    pub v_campaign: Vec<u32>,
    pub v_browser: Vec<u32>,
    pub v_system: Vec<u32>,
    pub v_device: Vec<u8>,
    /// Width bucket; 0 for none.
    pub v_width: Vec<u32>,
    pub v_location: Vec<u32>,
    /// [`pack_language`]; 0 for none.
    pub v_language: Vec<u16>,
    pub h_ts: Vec<i64>,
    pub h_kind: Vec<u8>,
    pub h_flags: Vec<u8>,
    pub h_path: Vec<u32>,
    /// 0 for page views.
    pub h_event: Vec<u32>,
    pub h_visit: Vec<u32>,
}

impl Day {
    pub fn visits(&self) -> usize {
        self.v_start.len()
    }

    pub fn hits(&self) -> usize {
        self.h_ts.len()
    }

    /// Sort visits by start and hits by time, remapping `h_visit`.
    fn sort(&mut self) {
        let mut order: Vec<usize> = (0..self.visits()).collect();
        order.sort_by_key(|&i| self.v_start[i]);
        if order.iter().enumerate().any(|(a, &b)| a != b) {
            let mut new_index = vec![0u32; order.len()];
            for (new, &old) in order.iter().enumerate() {
                new_index[old] = new as u32;
            }
            fn permute<T: Copy>(v: &mut Vec<T>, order: &[usize]) {
                *v = order.iter().map(|&i| v[i]).collect();
            }
            permute(&mut self.v_start, &order);
            permute(&mut self.v_end, &order);
            permute(&mut self.v_pageviews, &order);
            permute(&mut self.v_events, &order);
            permute(&mut self.v_entry, &order);
            permute(&mut self.v_exit, &order);
            permute(&mut self.v_flags, &order);
            permute(&mut self.v_channel, &order);
            permute(&mut self.v_source, &order);
            permute(&mut self.v_referrer, &order);
            permute(&mut self.v_campaign, &order);
            permute(&mut self.v_browser, &order);
            permute(&mut self.v_system, &order);
            permute(&mut self.v_device, &order);
            permute(&mut self.v_width, &order);
            permute(&mut self.v_location, &order);
            permute(&mut self.v_language, &order);
            for v in &mut self.h_visit {
                *v = new_index[*v as usize];
            }
        }
        let mut order: Vec<usize> = (0..self.hits()).collect();
        order.sort_by_key(|&i| self.h_ts[i]);
        if order.iter().enumerate().any(|(a, &b)| a != b) {
            fn permute<T: Copy>(v: &mut Vec<T>, order: &[usize]) {
                *v = order.iter().map(|&i| v[i]).collect();
            }
            permute(&mut self.h_ts, &order);
            permute(&mut self.h_kind, &order);
            permute(&mut self.h_flags, &order);
            permute(&mut self.h_path, &order);
            permute(&mut self.h_event, &order);
            permute(&mut self.h_visit, &order);
        }
    }

    /// Append another day's data (same day), e.g. late raw rows.
    fn extend(&mut self, o: Day) {
        let base = self.visits() as u32;
        self.v_start.extend(o.v_start);
        self.v_end.extend(o.v_end);
        self.v_pageviews.extend(o.v_pageviews);
        self.v_events.extend(o.v_events);
        self.v_entry.extend(o.v_entry);
        self.v_exit.extend(o.v_exit);
        self.v_flags.extend(o.v_flags);
        self.v_channel.extend(o.v_channel);
        self.v_source.extend(o.v_source);
        self.v_referrer.extend(o.v_referrer);
        self.v_campaign.extend(o.v_campaign);
        self.v_browser.extend(o.v_browser);
        self.v_system.extend(o.v_system);
        self.v_device.extend(o.v_device);
        self.v_width.extend(o.v_width);
        self.v_location.extend(o.v_location);
        self.v_language.extend(o.v_language);
        self.h_ts.extend(o.h_ts);
        self.h_kind.extend(o.h_kind);
        self.h_flags.extend(o.h_flags);
        self.h_path.extend(o.h_path);
        self.h_event.extend(o.h_event);
        self.h_visit.extend(o.h_visit.into_iter().map(|v| v + base));
    }
}

/// `"en"` → a non-zero u16; anything that isn't two ASCII letters → 0.
pub fn pack_language(s: Option<&str>) -> u16 {
    match s.map(str::as_bytes) {
        Some([a, b]) if a.is_ascii_lowercase() && b.is_ascii_lowercase() => {
            u16::from(a - b'a') * 26 + u16::from(b - b'a') + 1
        }
        _ => 0,
    }
}

pub fn unpack_language(v: u16) -> Option<String> {
    if v == 0 || v > 26 * 26 {
        return None;
    }
    let v = v - 1;
    Some(String::from_utf8(vec![b'a' + (v / 26) as u8, b'a' + (v % 26) as u8]).unwrap())
}

// ---------------------------------------------------------------------------
// Encoding: unsigned LEB128 varints; sorted columns are delta-encoded.

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[derive(Debug)]
pub struct DecodeError;

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("corrupt segment column")
    }
}

impl std::error::Error for DecodeError {}

fn decode_varints(data: &[u8], n: usize, out: &mut Vec<u64>) -> Result<(), DecodeError> {
    // Every value takes at least one byte: a larger count is corrupt (and
    // mustn't size an allocation).
    if n > data.len() {
        return Err(DecodeError);
    }
    out.clear();
    out.reserve(n);
    let mut i = 0;
    while out.len() < n {
        let mut v: u64 = 0;
        let mut shift = 0;
        loop {
            let b = *data.get(i).ok_or(DecodeError)?;
            i += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                break;
            }
            shift += 7;
            if shift > 63 {
                return Err(DecodeError);
            }
        }
        out.push(v);
    }
    if i != data.len() {
        return Err(DecodeError);
    }
    Ok(())
}

fn enc<T: Copy + Into<u64>>(v: &[T]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 2);
    for &x in v {
        put_varint(&mut out, x.into());
    }
    out
}

/// Timestamps as deltas from the previous value (the first from the day
/// start). Input must be sorted and within the day.
fn enc_ts(v: &[i64], day: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 2);
    let mut prev = day * DAY;
    for &x in v {
        put_varint(&mut out, (x - prev).max(0) as u64);
        prev = x;
    }
    out
}

/// Visit ends as offsets from the visit's start.
fn enc_end(end: &[i64], start: &[i64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(end.len() * 2);
    for (e, s) in end.iter().zip(start) {
        put_varint(&mut out, (e - s).max(0) as u64);
    }
    out
}

const COLUMNS: [&str; 23] = [
    "v_start",
    "v_end",
    "v_pageviews",
    "v_events",
    "v_entry",
    "v_exit",
    "v_flags",
    "v_channel",
    "v_source",
    "v_referrer",
    "v_campaign",
    "v_browser",
    "v_system",
    "v_device",
    "v_width",
    "v_location",
    "v_language",
    "h_ts",
    "h_kind",
    "h_flags",
    "h_path",
    "h_event",
    "h_visit",
];

fn encode(d: &Day) -> Vec<(&'static str, Vec<u8>)> {
    COLUMNS
        .iter()
        .map(|&name| {
            let data = match name {
                "v_start" => enc_ts(&d.v_start, d.day),
                "v_end" => enc_end(&d.v_end, &d.v_start),
                "v_pageviews" => enc(&d.v_pageviews),
                "v_events" => enc(&d.v_events),
                "v_entry" => enc(&d.v_entry),
                "v_exit" => enc(&d.v_exit),
                "v_flags" => enc(&d.v_flags),
                "v_channel" => enc(&d.v_channel),
                "v_source" => enc(&d.v_source),
                "v_referrer" => enc(&d.v_referrer),
                "v_campaign" => enc(&d.v_campaign),
                "v_browser" => enc(&d.v_browser),
                "v_system" => enc(&d.v_system),
                "v_device" => enc(&d.v_device),
                "v_width" => enc(&d.v_width),
                "v_location" => enc(&d.v_location),
                "v_language" => enc(&d.v_language),
                "h_ts" => enc_ts(&d.h_ts, d.day),
                "h_kind" => enc(&d.h_kind),
                "h_flags" => enc(&d.h_flags),
                "h_path" => enc(&d.h_path),
                "h_event" => enc(&d.h_event),
                "h_visit" => enc(&d.h_visit),
                _ => unreachable!(),
            };
            (name, data)
        })
        .collect()
}

fn decode(
    day: i64,
    visits: usize,
    hits: usize,
    cols: &HashMap<String, Vec<u8>>,
) -> Result<Day, DecodeError> {
    let mut buf = Vec::new();
    let mut get = |name: &str, n: usize| -> Result<Vec<u64>, DecodeError> {
        let data = cols.get(name).ok_or(DecodeError)?;
        decode_varints(data, n, &mut buf)?;
        Ok(std::mem::take(&mut buf))
    };
    let narrow32 = |v: Vec<u64>| -> Result<Vec<u32>, DecodeError> {
        v.into_iter()
            .map(|x| u32::try_from(x).map_err(|_| DecodeError))
            .collect()
    };
    let narrow16 = |v: Vec<u64>| -> Result<Vec<u16>, DecodeError> {
        v.into_iter()
            .map(|x| u16::try_from(x).map_err(|_| DecodeError))
            .collect()
    };
    let narrow8 = |v: Vec<u64>| -> Result<Vec<u8>, DecodeError> {
        v.into_iter()
            .map(|x| u8::try_from(x).map_err(|_| DecodeError))
            .collect()
    };
    let ts = |v: Vec<u64>| -> Vec<i64> {
        let mut prev = day * DAY;
        v.into_iter()
            .map(|d| {
                prev += d as i64;
                prev
            })
            .collect()
    };
    let v_start = ts(get("v_start", visits)?);
    let v_end = get("v_end", visits)?
        .into_iter()
        .zip(&v_start)
        .map(|(d, s)| s + d as i64)
        .collect();
    let h_visit = narrow32(get("h_visit", hits)?)?;
    if h_visit.iter().any(|&v| v as usize >= visits) {
        return Err(DecodeError);
    }
    Ok(Day {
        day,
        v_start,
        v_end,
        v_pageviews: narrow32(get("v_pageviews", visits)?)?,
        v_events: narrow32(get("v_events", visits)?)?,
        v_entry: narrow32(get("v_entry", visits)?)?,
        v_exit: narrow32(get("v_exit", visits)?)?,
        v_flags: narrow8(get("v_flags", visits)?)?,
        v_channel: narrow8(get("v_channel", visits)?)?,
        v_source: narrow32(get("v_source", visits)?)?,
        v_referrer: narrow32(get("v_referrer", visits)?)?,
        v_campaign: narrow32(get("v_campaign", visits)?)?,
        v_browser: narrow32(get("v_browser", visits)?)?,
        v_system: narrow32(get("v_system", visits)?)?,
        v_device: narrow8(get("v_device", visits)?)?,
        v_width: narrow32(get("v_width", visits)?)?,
        v_location: narrow32(get("v_location", visits)?)?,
        v_language: narrow16(get("v_language", visits)?)?,
        h_ts: ts(get("h_ts", hits)?),
        h_kind: narrow8(get("h_kind", hits)?)?,
        h_flags: narrow8(get("h_flags", hits)?)?,
        h_path: narrow32(get("h_path", hits)?)?,
        h_event: narrow32(get("h_event", hits)?)?,
        h_visit,
    })
}

// ---------------------------------------------------------------------------
// Loading

#[derive(Debug)]
pub enum Error {
    Db(rusqlite::Error),
    Decode(DecodeError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Db(e) => write!(f, "database error: {e}"),
            Error::Decode(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Db(e)
    }
}

impl From<DecodeError> for Error {
    fn from(e: DecodeError) -> Self {
        Error::Decode(e)
    }
}

/// Raw rows of days `from..=to` (UTC day numbers) grouped by day.
fn load_raw(
    conn: &Connection,
    site_id: i64,
    from: i64,
    to: i64,
) -> rusqlite::Result<HashMap<i64, Day>> {
    let mut days: HashMap<i64, Day> = HashMap::new();
    let mut index: HashMap<i64, (i64, u32)> = HashMap::new();
    let mut stmt = conn.prepare_cached(
        "SELECT id, start_ts, end_ts, pageviews, events, entry_path_id, exit_path_id, flags, channel,
                source_id, referrer_id, campaign_id, browser_id, system_id, device, width, location_id,
                language
         FROM visits WHERE site_id = ? AND start_ts >= ? AND start_ts < ? ORDER BY start_ts, id",
    )?;
    let mut rows = stmt.query(params![site_id, from * DAY, (to + 1) * DAY])?;
    while let Some(r) = rows.next()? {
        let start: i64 = r.get(1)?;
        let day = start.div_euclid(DAY);
        let d = days.entry(day).or_insert_with(|| Day {
            day,
            ..Default::default()
        });
        index.insert(r.get(0)?, (day, d.visits() as u32));
        d.v_start.push(start);
        d.v_end.push(r.get(2)?);
        d.v_pageviews.push(r.get(3)?);
        d.v_events.push(r.get(4)?);
        d.v_entry.push(r.get::<_, Option<u32>>(5)?.unwrap_or(0));
        d.v_exit.push(r.get::<_, Option<u32>>(6)?.unwrap_or(0));
        d.v_flags.push(r.get(7)?);
        d.v_channel.push(r.get(8)?);
        d.v_source.push(r.get(9)?);
        d.v_referrer.push(r.get::<_, Option<u32>>(10)?.unwrap_or(0));
        d.v_campaign.push(r.get::<_, Option<u32>>(11)?.unwrap_or(0));
        d.v_browser.push(r.get(12)?);
        d.v_system.push(r.get(13)?);
        d.v_device.push(r.get(14)?);
        d.v_width.push(r.get::<_, Option<u32>>(15)?.unwrap_or(0));
        d.v_location.push(r.get(16)?);
        d.v_language
            .push(pack_language(r.get::<_, Option<String>>(17)?.as_deref()));
    }
    // Hits of these visits may be in a later day only if a visit crossed UTC
    // midnight, which the salt rotation prevents; read a day of slack anyway.
    let mut stmt = conn.prepare_cached(
        "SELECT ts, kind, flags, path_id, event_id, visit_id
         FROM hits WHERE site_id = ? AND ts >= ? AND ts < ? ORDER BY ts, id",
    )?;
    let mut rows = stmt.query(params![site_id, from * DAY, (to + 2) * DAY])?;
    while let Some(r) = rows.next()? {
        let visit: i64 = r.get(5)?;
        let Some(&(day, vi)) = index.get(&visit) else {
            continue;
        };
        let d = days.get_mut(&day).expect("day of an indexed visit");
        d.h_ts.push(r.get(0)?);
        d.h_kind.push(r.get(1)?);
        d.h_flags.push(r.get(2)?);
        d.h_path.push(r.get(3)?);
        d.h_event.push(r.get::<_, Option<u32>>(4)?.unwrap_or(0));
        d.h_visit.push(vi);
    }
    Ok(days)
}

fn load_segment(conn: &Connection, site_id: i64, day: i64) -> Result<Option<Day>, Error> {
    let counts: Option<(i64, i64)> = conn
        .prepare_cached("SELECT visits, hits FROM segments WHERE site_id = ? AND day = ?")?
        .query_row(params![site_id, day], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((visits, hits)) = counts else {
        return Ok(None);
    };
    let (visits, hits) = (visits as usize, hits as usize);
    let mut cols = HashMap::new();
    let mut stmt = conn
        .prepare_cached("SELECT name, data FROM segment_columns WHERE site_id = ? AND day = ?")?;
    let mut rows = stmt.query(params![site_id, day])?;
    while let Some(r) = rows.next()? {
        cols.insert(r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?);
    }
    Ok(Some(decode(day, visits, hits, &cols)?))
}

/// Call `f` with every day of data for days `from..=to` (UTC day numbers),
/// in order. Call inside a read transaction for a consistent snapshot.
pub fn for_each_day(
    conn: &Connection,
    site_id: i64,
    from: i64,
    to: i64,
    mut f: impl FnMut(&Day),
) -> Result<(), Error> {
    let mut raw = load_raw(conn, site_id, from, to)?;
    let seg_days: Vec<i64> = conn
        .prepare_cached(
            "SELECT day FROM segments WHERE site_id = ? AND day >= ? AND day <= ? ORDER BY day",
        )?
        .query_map(params![site_id, from, to], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut days: Vec<i64> = seg_days
        .iter()
        .copied()
        .chain(raw.keys().copied())
        .collect();
    days.sort_unstable();
    days.dedup();
    for day in days {
        let seg = if seg_days.binary_search(&day).is_ok() {
            load_segment(conn, site_id, day)?
        } else {
            None
        };
        match (seg, raw.remove(&day)) {
            (Some(mut s), Some(r)) => {
                s.extend(r);
                s.sort();
                f(&s);
            }
            (Some(s), None) => f(&s),
            (None, Some(r)) => f(&r),
            (None, None) => {}
        }
    }
    Ok(())
}

/// Call `f` with a day's segment only (not its raw rows), if there is one.
pub fn for_each_segment_day(
    conn: &Connection,
    site_id: i64,
    day: i64,
    f: impl FnOnce(&Day),
) -> Result<(), Error> {
    if let Some(d) = load_segment(conn, site_id, day)? {
        f(&d);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Compaction

/// Compact every closed UTC day (before `today`, a UTC day number) that has
/// raw rows into its segment. Returns the number of days compacted.
pub fn compact(conn: &Connection, today: i64) -> Result<usize, Error> {
    let pending: Vec<(i64, i64)> = conn
        .prepare(
            "SELECT DISTINCT site_id, start_ts / 86400 FROM visits WHERE start_ts < ?1
             UNION SELECT DISTINCT site_id, ts / 86400 FROM hits WHERE ts < ?1",
        )?
        .query_map([today * DAY], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // Sites with an import in progress are left alone: the import is still
    // writing their visits.
    let busy: Vec<i64> = conn
        .prepare(
            "SELECT site_id FROM imports WHERE finished_at IS NULL AND heartbeat_at > strftime('%s', 'now') - 600",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut n = 0;
    let mut first_error = None;
    for (site_id, day) in pending.into_iter().filter(|(s, _)| !busy.contains(s)) {
        // One day failing (a lock timeout, say) mustn't hold up the others;
        // it's retried on the next pass.
        match compact_day(conn, site_id, day) {
            Ok(()) => n += 1,
            Err(e) => {
                tracing::warn!(site_id, day, error = %e, "compacting a day failed; will retry");
                first_error.get_or_insert(e);
            }
        }
    }
    match first_error {
        Some(e) if n == 0 => Err(e),
        _ => Ok(n),
    }
}

/// Merge a day's raw rows into its segment and delete them, atomically.
pub fn compact_day(conn: &Connection, site_id: i64, day: i64) -> Result<(), Error> {
    // IMMEDIATE: take the write lock before reading. A deferred transaction
    // that reads and then writes fails at once (busy handler or not) when
    // the ingestion writer commits in between, which on a busy day it
    // always does.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let mut data = load_segment(&tx, site_id, day)?.unwrap_or(Day {
        day,
        ..Default::default()
    });
    if let Some(raw) = load_raw(&tx, site_id, day, day)?.remove(&day) {
        data.extend(raw);
    }
    data.sort();
    tx.execute(
        "DELETE FROM segments WHERE site_id = ? AND day = ?",
        params![site_id, day],
    )?;
    if data.visits() > 0 {
        tx.execute(
            "INSERT INTO segments (site_id, day, hits, visits) VALUES (?, ?, ?, ?)",
            params![site_id, day, data.hits() as i64, data.visits() as i64],
        )?;
        let mut stmt = tx.prepare_cached(
            "INSERT INTO segment_columns (site_id, day, name, data) VALUES (?, ?, ?, ?)",
        )?;
        for (name, blob) in encode(&data) {
            stmt.execute(params![site_id, day, name, blob])?;
        }
    }
    // Hits are deleted by their visit, so a hit just after midnight that
    // belongs to a visit of this day goes with it.
    tx.execute(
        "DELETE FROM hits WHERE site_id = ?1 AND visit_id IN
           (SELECT id FROM visits WHERE site_id = ?1 AND start_ts >= ?2 AND start_ts < ?3)",
        params![site_id, day * DAY, (day + 1) * DAY],
    )?;
    tx.execute(
        "DELETE FROM visits WHERE site_id = ?1 AND start_ts >= ?2 AND start_ts < ?3",
        params![site_id, day * DAY, (day + 1) * DAY],
    )?;
    // Orphaned hits of the day (their visit row is gone) can't be used.
    tx.execute(
        "DELETE FROM hits WHERE site_id = ?1 AND ts >= ?2 AND ts < ?3
           AND visit_id NOT IN (SELECT id FROM visits WHERE site_id = ?1)",
        params![site_id, day * DAY, (day + 1) * DAY],
    )?;
    tx.commit()?;
    Ok(())
}

/// Delete segments of days before `day` (retention).
pub fn delete_before(conn: &Connection, site_id: i64, day: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM segments WHERE site_id = ? AND day < ?",
        params![site_id, day],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip() {
        let vals = [
            0u64,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            u32::MAX as u64,
            u64::MAX,
        ];
        let mut buf = Vec::new();
        for v in vals {
            put_varint(&mut buf, v);
        }
        let mut out = Vec::new();
        decode_varints(&buf, vals.len(), &mut out).unwrap();
        assert_eq!(out, vals);
        assert!(decode_varints(&buf, vals.len() + 1, &mut out).is_err());
        assert!(decode_varints(&buf[..buf.len() - 1], vals.len(), &mut out).is_err());
        assert!(
            decode_varints(&buf, vals.len() - 1, &mut out).is_err(),
            "trailing bytes"
        );
    }

    #[test]
    fn languages_pack() {
        assert_eq!(
            unpack_language(pack_language(Some("en"))).as_deref(),
            Some("en")
        );
        assert_eq!(
            unpack_language(pack_language(Some("zz"))).as_deref(),
            Some("zz")
        );
        assert_eq!(pack_language(Some("EN")), 0);
        assert_eq!(pack_language(None), 0);
        assert_eq!(unpack_language(0), None);
    }

    #[test]
    fn day_round_trips_and_sorts() {
        let day = 20_000;
        let t = day * DAY;
        let mut d = Day {
            day,
            v_start: vec![t + 500, t + 100],
            v_end: vec![t + 900, t + 100],
            v_pageviews: vec![2, 1],
            v_events: vec![1, 0],
            v_entry: vec![7, 8],
            v_exit: vec![9, 8],
            v_flags: vec![1, 3],
            v_channel: vec![2, 0],
            v_source: vec![4, 5],
            v_referrer: vec![6, 0],
            v_campaign: vec![0, 1],
            v_browser: vec![1, 2],
            v_system: vec![3, 4],
            v_device: vec![4, 1],
            v_width: vec![1400, 0],
            v_location: vec![1, 2],
            v_language: vec![pack_language(Some("et")), 0],
            h_ts: vec![t + 500, t + 100, t + 900, t + 600],
            h_kind: vec![0, 0, 0, 1],
            h_flags: vec![7, 7, 4, 8],
            h_path: vec![7, 8, 9, 7],
            h_event: vec![0, 0, 0, 3],
            h_visit: vec![0, 1, 0, 0],
        };
        d.sort();
        assert_eq!(d.v_start, vec![t + 100, t + 500]);
        assert_eq!(d.v_entry, vec![8, 7]);
        assert_eq!(d.h_ts, vec![t + 100, t + 500, t + 600, t + 900]);
        assert_eq!(d.h_visit, vec![0, 1, 1, 1]);
        assert_eq!(d.h_event, vec![0, 0, 3, 0]);
        let cols: HashMap<String, Vec<u8>> = encode(&d)
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let back = decode(day, 2, 4, &cols).unwrap();
        assert_eq!(back, d);
        let mut bad = cols.clone();
        bad.insert("h_visit".into(), enc(&[0u32, 1, 5, 1]));
        assert!(decode(day, 2, 4, &bad).is_err(), "visit index out of range");
    }

    fn hit(site_id: i64, ts: i64, visitor: u8, path: &str) -> crate::model::PendingHit {
        crate::model::PendingHit {
            site_id,
            ts,
            epoch: ts.div_euclid(DAY),
            visitor: [visitor; 16],
            kind: crate::model::Kind::Pageview,
            path: path.into(),
            title: None,
            event: None,
            source: crate::classify::Source {
                channel: crate::classify::Channel::Direct,
                name: "Direct".into(),
            },
            referrer: None,
            campaign: Default::default(),
            ua: crate::ua::UaInfo {
                browser: "Firefox".into(),
                browser_version: Some("133".into()),
                system: "Linux".into(),
                system_version: None,
            },
            device: crate::model::Device::Desktop,
            width: Some(1400),
            country: Some("EE".into()),
            region: None,
            language: Some("et".into()),
        }
    }

    fn days(conn: &Connection, site: i64, from: i64, to: i64) -> Vec<Day> {
        let mut out = Vec::new();
        for_each_day(conn, site, from, to, |d| out.push(d.clone())).unwrap();
        out
    }

    #[test]
    fn compaction_preserves_days_and_merges_late_rows() {
        let conn = crate::db::open_in_memory().unwrap();
        let site = crate::sites::create(
            &conn,
            "seg",
            &crate::sites::SiteChanges {
                add_domains: vec!["seg.example".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let d0 = 20_454;
        let t = d0 * DAY;
        let mut rec = crate::record::Recorder::new();
        rec.record(
            &conn,
            &[
                hit(site, t + 10, 1, "/"),
                hit(site, t + 70, 1, "/docs"),
                hit(site, t + 4000, 2, "/"),
                hit(site, t + DAY + 5, 1, "/next-day"),
            ],
        )
        .unwrap();
        let before = days(&conn, site, d0, d0 + 1);
        assert_eq!(before.len(), 2);
        assert_eq!((before[0].visits(), before[0].hits()), (2, 3));

        // Only closed days (before d0 + 1) are compacted.
        assert_eq!(compact(&conn, d0 + 1).unwrap(), 1);
        let raw: i64 = conn
            .query_row("SELECT count(*) FROM hits WHERE ts < ?", [t + DAY], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(raw, 0);
        assert_eq!(
            days(&conn, site, d0, d0 + 1),
            before,
            "same data after compaction"
        );

        // A late visit for the compacted day lands in raw rows and is merged.
        let mut late = crate::record::Recorder::new();
        late.record(&conn, &[hit(site, t + 50, 3, "/late")])
            .unwrap();
        let merged = days(&conn, site, d0, d0);
        assert_eq!((merged[0].visits(), merged[0].hits()), (3, 4));
        assert_eq!(
            merged[0].h_ts,
            vec![t + 10, t + 50, t + 70, t + 4000],
            "sorted"
        );
        let late_visit = merged[0].h_visit[1] as usize;
        assert_eq!(merged[0].v_start[late_visit], t + 50);
        compact(&conn, d0 + 1).unwrap();
        assert_eq!(days(&conn, site, d0, d0), merged, "recompacted");

        // Site deletion removes segments.
        crate::sites::delete(&conn, "seg").unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM segments) + (SELECT count(*) FROM segment_columns)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn recorder_bounds_visitor_state() {
        let conn = crate::db::open_in_memory().unwrap();
        let site = crate::sites::create(
            &conn,
            "cap",
            &crate::sites::SiteChanges {
                add_domains: vec!["cap.example".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let t = 20_454 * DAY;
        let mut rec = crate::record::Recorder::with_max_visitors(3);
        // Five visitors at once: three are kept, two are recorded without
        // state; every hit is still stored.
        let hits: Vec<_> = (1..=5u8)
            .map(|v| hit(site, t + i64::from(v), v, "/"))
            .collect();
        rec.record(&conn, &hits).unwrap();
        assert_eq!(rec.visitors(), 3);
        let n: i64 = conn
            .query_row("SELECT count(*) FROM hits", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 5);
        // An hour later their visits are over: new visitors evict them.
        rec.record(&conn, &[hit(site, t + 3600, 9, "/")]).unwrap();
        assert_eq!(rec.visitors(), 1);
    }

    #[test]
    fn full_visitor_table_forgets_old_single_action_visitors() {
        let conn = crate::db::open_in_memory().unwrap();
        let site = crate::sites::create(
            &conn,
            "flood",
            &crate::sites::SiteChanges {
                add_domains: vec!["flood.example".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let t = 20_454 * DAY;
        let mut rec = crate::record::Recorder::with_max_visitors(10);
        // Visitor 1 views two pages; visitors 2–10 one page each (a flood).
        rec.record(&conn, &[hit(site, t, 1, "/"), hit(site, t + 30, 1, "/b")])
            .unwrap();
        let flood: Vec<_> = (2..=10u8).map(|v| hit(site, t + 40, v, "/")).collect();
        rec.record(&conn, &flood).unwrap();
        assert_eq!(rec.visitors(), 10);
        // Five minutes later the table is full and every visit is still in
        // progress: the single-action visitors make room for a new one, the
        // two-page visitor keeps their visit.
        rec.record(&conn, &[hit(site, t + 300, 11, "/")]).unwrap();
        assert_eq!(rec.visitors(), 2);
        rec.record(&conn, &[hit(site, t + 310, 1, "/c")]).unwrap();
        let visits: i64 = conn
            .query_row("SELECT count(*) FROM visits WHERE pageviews = 3", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(visits, 1, "visitor 1's visit continued");
    }
}
