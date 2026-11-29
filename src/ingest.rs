// SPDX-License-Identifier: MIT OR Apache-2.0

//! The ingestion pipeline (SPEC §4.4, §4.7, §5, §6, §7.1).
//!
//! Request handlers call [`Ingestor::submit`], which filters, normalises and
//! classifies a hit and derives its visitor ID, then hands a [`PendingHit`]
//! to a bounded queue without blocking. A single writer thread batches hits
//! (every second or every 1,000 hits), assigns them to visits, deduplicates
//! reloads and inserts them in one transaction per batch.
//!
//! Visitor IDs, the daily salt and visit state live only in memory.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};

use crate::record::Recorder;

use crate::bots;
use crate::classify::Classifier;
use crate::geo::Geo;
use crate::metrics::Metrics;
use crate::model::{Device, DropReason, Kind, PendingHit, width_bucket};
use crate::normalize;
use crate::sites::{Registry, canonical_ip};
use crate::ua::{self, ClientHints};

/// Flush a batch after this long, or when it reaches [`BATCH_SIZE`].
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
pub const BATCH_SIZE: usize = 1000;
/// Default capacity of the ingestion queue.
pub const DEFAULT_QUEUE_SIZE: usize = 20_000;
/// Per-IP hits allowed per minute (§4.7).
pub const RATE_LIMIT_PER_MINUTE: u32 = 300;

/// Field limits from §4.4, in characters.
pub const MAX_URL: usize = 2000;
pub const MAX_TITLE: usize = 300;
pub const MAX_REFERRER: usize = 2000;

/// A hit as received, before any processing.
#[derive(Debug, Clone, Default)]
pub struct RawHit {
    pub site: String,
    pub kind: Option<Kind>,
    pub url: Option<String>,
    pub referrer: Option<String>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub width: Option<u32>,
    pub language: Option<String>,
    /// The tracker saw `navigator.globalPrivacyControl`.
    pub gpc: bool,
}

/// What the request carried besides the payload. The IP and user agent are
/// used only to derive the visitor ID, rate-limit and locate; never stored.
#[derive(Debug, Clone, Default)]
pub struct RequestMeta {
    pub ip: Option<IpAddr>,
    pub user_agent: String,
    pub origin: Option<String>,
    /// `Sec-Purpose`, `Purpose` or `X-Moz` mentioned prefetch/prerender.
    pub prefetch: bool,
    /// `Sec-GPC: 1`.
    pub gpc: bool,
    pub accept_language: Option<String>,
    pub ch_ua: Option<String>,
    pub ch_mobile: Option<String>,
    pub ch_platform: Option<String>,
    /// A CDN country header, already filtered by proxy trust.
    pub cdn_country: Option<String>,
}

/// Truncate to at most `max` characters.
pub fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Loopback, private, link-local, unique-local and unspecified addresses.
pub fn is_local_address(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

/// The daily secret salt. Lives only in memory, rotates at 00:00 UTC, and is
/// lost on restart.
#[derive(Debug)]
struct Salt {
    /// (epoch, key) for the current UTC day and up to two days before it,
    /// for server-side events with past timestamps (§4.5: up to 48 h).
    inner: RwLock<Vec<(i64, [u8; 32])>>,
}

/// How many past UTC days keep a salt.
pub const PAST_EPOCHS: i64 = 2;

fn random_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).expect("the OS random number generator failed");
    key
}

impl Salt {
    fn new() -> Salt {
        Salt {
            inner: RwLock::new(Vec::new()),
        }
    }

    /// The salt for a UTC day (epoch), creating it (and rotating) as
    /// needed. `None` for days older than the kept window.
    fn for_epoch(&self, epoch: i64) -> Option<[u8; 32]> {
        {
            let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
            if let Some((_, k)) = g.iter().find(|(e, _)| *e == epoch) {
                return Some(*k);
            }
            if g.iter().any(|(e, _)| epoch < e - PAST_EPOCHS) {
                return None;
            }
        }
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some((_, k)) = g.iter().find(|(e, _)| *e == epoch) {
            return Some(*k);
        }
        let newest = g.iter().map(|(e, _)| *e).max().unwrap_or(epoch).max(epoch);
        if epoch < newest - PAST_EPOCHS {
            return None;
        }
        let key = random_key();
        g.push((epoch, key));
        g.retain(|(e, _)| *e >= newest - PAST_EPOCHS);
        Some(key)
    }
}

fn visitor_id(salt: &[u8; 32], site_id: i64, ip: Option<IpAddr>, ua: &str) -> [u8; 16] {
    let mut h = blake3::Hasher::new_keyed(salt);
    h.update(&site_id.to_le_bytes());
    let ip16 = match ip.map(canonical_ip) {
        Some(IpAddr::V4(v4)) => v4.to_ipv6_mapped().octets(),
        Some(IpAddr::V6(v6)) => v6.octets(),
        None => [0; 16],
    };
    h.update(&ip16);
    h.update(ua.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

/// Fixed one-minute windows per IP, kept only in memory.
#[derive(Debug, Default)]
struct RateLimiter {
    inner: Mutex<(i64, HashMap<IpAddr, u32>)>,
}

impl RateLimiter {
    fn allow(&self, ip: IpAddr, now: i64) -> bool {
        // IPv6 by /64: one subscriber usually holds a whole /64.
        let ip = match canonical_ip(ip) {
            IpAddr::V6(v6) => {
                let mut o = v6.octets();
                o[8..].fill(0);
                IpAddr::V6(std::net::Ipv6Addr::from(o))
            }
            v4 => v4,
        };
        let minute = now.div_euclid(60);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 != minute {
            g.0 = minute;
            g.1.clear();
        }
        let n = g.1.entry(ip).or_insert(0);
        *n = n.saturating_add(1);
        *n <= RATE_LIMIT_PER_MINUTE
    }
}

enum Msg {
    Hit(Box<PendingHit>),
    Flush(mpsc::Sender<()>),
}

/// The front half of the pipeline, shared by all request handlers.
pub struct Ingestor {
    pub sites: Arc<Registry>,
    pub metrics: Arc<Metrics>,
    geo: Arc<Geo>,
    salt: Salt,
    rate: RateLimiter,
    tx: RwLock<Option<SyncSender<Msg>>>,
    capacity: usize,
    writer_ok: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for Ingestor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ingestor")
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

/// Handle to the writer thread.
#[derive(Debug)]
pub struct WriterHandle {
    thread: Option<JoinHandle<()>>,
    done: mpsc::Receiver<()>,
}

impl WriterHandle {
    /// Wait for the writer to drain the queue and exit, up to `budget`.
    /// Returns false if it didn't finish in time.
    pub fn join(mut self, budget: Duration) -> bool {
        match self.done.recv_timeout(budget) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(t) = self.thread.take() {
                    let _ = t.join();
                }
                true
            }
            Err(RecvTimeoutError::Timeout) => false,
        }
    }
}

impl Ingestor {
    /// Start the writer thread on its own connection to `db_path`.
    pub fn start(
        db_path: PathBuf,
        sites: Arc<Registry>,
        geo: Arc<Geo>,
        metrics: Arc<Metrics>,
        capacity: usize,
    ) -> crate::db::Result<(Arc<Ingestor>, WriterHandle)> {
        let conn = crate::db::open_existing(&db_path)?;
        let (tx, rx) = mpsc::sync_channel(capacity);
        metrics
            .queue_capacity
            .store(capacity, std::sync::atomic::Ordering::Relaxed);
        let writer_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (done_tx, done) = mpsc::channel();
        let writer = Writer::new(conn, metrics.clone(), writer_ok.clone());
        let thread = std::thread::Builder::new()
            .name("pagemeter-writer".into())
            .spawn(move || {
                writer.run(rx);
                let _ = done_tx.send(());
            })?;
        let ingestor = Arc::new(Ingestor {
            sites,
            metrics,
            geo,
            salt: Salt::new(),
            rate: RateLimiter::default(),
            tx: RwLock::new(Some(tx)),
            capacity,
            writer_ok,
        });
        Ok((
            ingestor,
            WriterHandle {
                thread: Some(thread),
                done,
            },
        ))
    }

    /// Process one hit. Dropped hits are counted in the metrics; the caller
    /// responds the same way either way.
    pub fn submit(&self, raw: RawHit, meta: &RequestMeta) -> Result<(), DropReason> {
        let now = jiff::Timestamp::now().as_second();
        let result = self
            .prepare(raw, meta, now, false)
            .and_then(|hit| self.enqueue(hit));
        match result {
            Ok(()) => {
                self.metrics
                    .accepted
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err(reason) => self.metrics.drop_hit(reason),
        }
        result
    }

    /// Process a server-side event (§4.5) with its own timestamp, IP and
    /// user agent. Skips the browser-only checks (prefetch, rate limit,
    /// origin); an empty user agent isn't treated as a bot.
    pub fn submit_server(
        &self,
        raw: RawHit,
        meta: &RequestMeta,
        ts: i64,
    ) -> Result<(), DropReason> {
        let result = self
            .prepare(raw, meta, ts, true)
            .and_then(|hit| self.enqueue(hit));
        match result {
            Ok(()) => {
                self.metrics
                    .accepted
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err(reason) => self.metrics.drop_hit(reason),
        }
        result
    }

    fn enqueue(&self, hit: PendingHit) -> Result<(), DropReason> {
        let guard = self.tx.read().unwrap_or_else(|e| e.into_inner());
        let Some(tx) = guard.as_ref() else {
            return Err(DropReason::QueueFull);
        };
        // Count before sending so the writer's decrement can't underflow.
        self.metrics
            .queue_depth
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match tx.try_send(Msg::Hit(Box::new(hit))) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.metrics
                    .queue_depth
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                Err(DropReason::QueueFull)
            }
        }
    }

    /// Filter, normalise and classify. Pure apart from rate limiting and the
    /// salt, so it's easy to test.
    pub fn prepare(
        &self,
        raw: RawHit,
        meta: &RequestMeta,
        now: i64,
        server: bool,
    ) -> Result<PendingHit, DropReason> {
        let site = self.sites.get(&raw.site).ok_or(DropReason::UnknownSite)?;
        if !site.enabled {
            return Err(DropReason::UnknownSite);
        }
        if !server && meta.prefetch {
            return Err(DropReason::Prefetch);
        }
        // Server-side events may come without a user agent.
        if (!server || !meta.user_agent.is_empty()) && bots::is_bot(&meta.user_agent) {
            return Err(DropReason::Bot);
        }
        if let Some(ip) = meta.ip {
            if !site.allow_local && is_local_address(ip) {
                return Err(DropReason::LocalAddress);
            }
            if site.is_ignored_ip(ip) {
                return Err(DropReason::IgnoredIp);
            }
            if !server && !self.rate.allow(canonical_ip(ip), now) {
                return Err(DropReason::RateLimit);
            }
        }
        if site.honour_gpc && (meta.gpc || raw.gpc) {
            return Err(DropReason::Gpc);
        }
        if let Some(origin) = meta.origin.as_deref() {
            let host = url::Url::parse(origin)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
            match host {
                Some(h) if site.owns_host(&h) => {}
                _ => return Err(DropReason::RejectedDomain),
            }
        }
        let kind = raw.kind.ok_or(DropReason::Invalid)?;
        let url = raw.url.as_deref().ok_or(DropReason::Invalid)?;
        let page = normalize::normalize_page_url(truncate(url, MAX_URL), &site.query)
            .ok_or(DropReason::Invalid)?;
        if !page.host.is_empty() && !site.owns_host(&page.host) {
            return Err(DropReason::RejectedDomain);
        }
        if site.is_excluded_path(&page.pathname) {
            return Err(DropReason::ExcludedPath);
        }
        let event = match kind {
            Kind::Pageview => None,
            Kind::Event => Some(
                raw.name
                    .as_deref()
                    .and_then(normalize::normalize_event_name)
                    .ok_or(DropReason::Invalid)?,
            ),
        };

        let referrer = raw
            .referrer
            .as_deref()
            .map(|r| truncate(r, MAX_REFERRER))
            .and_then(normalize::normalize_referrer)
            .filter(|r| r.android_app || !site.owns_host(&r.host));
        let campaign = page.campaign.clone();
        let source = Classifier::builtin().classify(referrer.as_ref(), &campaign);

        let hints = ClientHints {
            ua: meta.ch_ua.as_deref(),
            mobile: meta.ch_mobile.as_deref(),
            platform: meta.ch_platform.as_deref(),
        };
        let ua_info = ua::parse(&meta.user_agent, &hints);
        let width = raw.width.filter(|w| *w > 0 && *w < 100_000);
        let location = match meta.ip {
            Some(ip) => self
                .geo
                .locate(canonical_ip(ip), meta.cdn_country.as_deref()),
            None => Default::default(),
        };
        let language = raw
            .language
            .as_deref()
            .and_then(language_code)
            .or_else(|| meta.accept_language.as_deref().and_then(accept_language));

        let epoch = now.div_euclid(86_400);
        let salt = self.salt.for_epoch(epoch).ok_or(DropReason::Invalid)?;
        let visitor = visitor_id(&salt, site.id, meta.ip, &meta.user_agent);

        Ok(PendingHit {
            site_id: site.id,
            ts: now,
            epoch,
            visitor,
            kind,
            path: page.path,
            title: raw
                .title
                .map(|t| truncate(t.trim(), MAX_TITLE).to_string())
                .filter(|t| !t.is_empty()),
            event,
            source,
            referrer: referrer.map(|r| r.url),
            campaign,
            ua: ua_info,
            device: Device::from_width(width),
            width: width_bucket(width),
            country: location.country,
            region: location.region,
            language,
        })
    }

    /// Ask the writer to write everything queued so far, and wait for it.
    pub fn flush(&self, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = mpsc::channel();
        let sent = {
            let guard = self.tx.read().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(tx) => tx.send(Msg::Flush(ack_tx)).is_ok(),
                None => false,
            }
        };
        sent && ack_rx.recv_timeout(timeout).is_ok()
    }

    /// Stop accepting hits. The writer drains the queue and exits.
    pub fn close(&self) {
        self.tx.write().unwrap_or_else(|e| e.into_inner()).take();
    }

    pub fn queue_fill(&self) -> f64 {
        self.metrics
            .queue_depth
            .load(std::sync::atomic::Ordering::Relaxed) as f64
            / self.capacity as f64
    }

    /// Ready: the last write succeeded and the queue is below 90% (§12.2).
    pub fn ready(&self) -> bool {
        self.writer_ok.load(std::sync::atomic::Ordering::Relaxed) && self.queue_fill() < 0.9
    }
}

/// ISO 639-1 from a BCP 47 tag's primary subtag.
pub fn language_code(tag: &str) -> Option<String> {
    let primary = tag.trim().split(['-', '_']).next()?;
    (primary.len() == 2 && primary.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| primary.to_ascii_lowercase())
}

/// The first entry of an `Accept-Language` header.
pub fn accept_language(header: &str) -> Option<String> {
    let first = header.split(',').next()?.split(';').next()?;
    language_code(first)
}

// ---------------------------------------------------------------------------
// Writer

struct Writer {
    conn: Connection,
    metrics: Arc<Metrics>,
    ok: Arc<std::sync::atomic::AtomicBool>,
    /// One recorder per UTC day: today's for live traffic, and earlier days'
    /// for server-side events with past timestamps.
    recorders: std::collections::BTreeMap<i64, Recorder>,
}

impl Writer {
    fn new(
        conn: Connection,
        metrics: Arc<Metrics>,
        ok: Arc<std::sync::atomic::AtomicBool>,
    ) -> Writer {
        Writer {
            conn,
            metrics,
            ok,
            recorders: Default::default(),
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        let mut batch: Vec<PendingHit> = Vec::with_capacity(BATCH_SIZE);
        let mut acks: Vec<mpsc::Sender<()>> = Vec::new();
        let mut disconnected = false;
        while !disconnected {
            match rx.recv() {
                Ok(msg) => self.take(msg, &mut batch, &mut acks),
                Err(_) => break,
            }
            let deadline = Instant::now() + FLUSH_INTERVAL;
            while batch.len() < BATCH_SIZE && acks.is_empty() {
                let left = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(left) {
                    Ok(msg) => self.take(msg, &mut batch, &mut acks),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if !batch.is_empty() {
                self.write(&mut batch);
            }
            for ack in acks.drain(..) {
                let _ = ack.send(());
            }
        }
        if !batch.is_empty() {
            self.write(&mut batch);
        }
        let _ = self.conn.execute_batch("PRAGMA optimize;");
    }

    fn take(&self, msg: Msg, batch: &mut Vec<PendingHit>, acks: &mut Vec<mpsc::Sender<()>>) {
        match msg {
            Msg::Hit(hit) => {
                self.metrics
                    .queue_depth
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                batch.push(*hit);
            }
            Msg::Flush(ack) => acks.push(ack),
        }
    }

    fn write(&mut self, batch: &mut Vec<PendingHit>) {
        let started = Instant::now();
        let newest = batch.iter().map(|h| h.epoch).max().unwrap_or(0);
        let newest = newest.max(self.recorders.keys().next_back().copied().unwrap_or(newest));
        let mut by_epoch: std::collections::BTreeMap<i64, Vec<PendingHit>> = Default::default();
        for hit in batch.drain(..) {
            by_epoch.entry(hit.epoch).or_default().push(hit);
        }
        let mut ok = true;
        for (epoch, hits) in by_epoch {
            let rec = self.recorders.entry(epoch).or_default();
            match rec.record(&self.conn, &hits) {
                Ok(reloads) => {
                    for _ in 0..reloads {
                        self.metrics.drop_hit(DropReason::Reload);
                    }
                }
                Err(e) => {
                    tracing::error!(error = %e, hits = hits.len(), "writing batch failed");
                    for _ in 0..hits.len() {
                        self.metrics.drop_hit(DropReason::WriteError);
                    }
                    ok = false;
                }
            }
            if epoch < newest {
                // Past days may be compacted at any time, so their visits
                // don't continue across batches.
                rec.end_visits();
            }
        }
        self.metrics.batch_write.observe(started.elapsed());
        self.ok.store(ok, std::sync::atomic::Ordering::Relaxed);
        self.recorders.retain(|e, _| *e >= newest - PAST_EPOCHS);
        let now = jiff::Timestamp::now().as_second();
        for r in self.recorders.values_mut() {
            r.prune(now);
        }
    }
}

// ---------------------------------------------------------------------------
// Retention (§6)

/// Delete hits older than each site's retention, in small transactions so
/// ingestion isn't blocked, then reclaim free pages incrementally.
pub fn apply_retention(
    conn: &Connection,
    sites: &[Arc<crate::sites::Site>],
    now: jiff::Timestamp,
) -> rusqlite::Result<u64> {
    let mut deleted = 0u64;
    for site in sites {
        let Some(months) = site.retention_months else {
            continue;
        };
        let cutoff = now
            .in_tz(&site.timezone)
            .ok()
            .and_then(|z| {
                z.date()
                    .checked_sub(jiff::Span::new().months(i64::from(months)))
                    .ok()
            })
            .and_then(|d| d.in_tz(&site.timezone).ok())
            .map(|z| z.timestamp().as_second());
        let Some(cutoff) = cutoff else { continue };
        for table in ["hits", "visits"] {
            let col = if table == "hits" { "ts" } else { "start_ts" };
            let sql = format!(
                "DELETE FROM {table} WHERE id IN
                   (SELECT id FROM {table} WHERE site_id = ?1 AND {col} < ?2 LIMIT 5000)"
            );
            loop {
                let n = conn.execute(&sql, params![site.id, cutoff])?;
                deleted += n as u64;
                if n < 5000 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // Whole UTC days before the cutoff.
        let day = cutoff.div_euclid(crate::segment::DAY);
        deleted += crate::segment::delete_before(conn, site.id, day)? as u64;
    }
    if deleted > 0 {
        conn.execute_batch("PRAGMA incremental_vacuum(2000);")?;
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.0.1",
            "0.0.0.0",
        ] {
            assert!(is_local_address(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "2001:4860::8888", "::ffff:1.1.1.1"] {
            assert!(!is_local_address(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn languages() {
        assert_eq!(language_code("en-US").as_deref(), Some("en"));
        assert_eq!(language_code("ET").as_deref(), Some("et"));
        assert_eq!(language_code("zh_Hant_TW").as_deref(), Some("zh"));
        assert_eq!(language_code("fil"), None);
        assert_eq!(language_code(""), None);
        assert_eq!(
            accept_language("de-CH,de;q=0.9,en;q=0.8").as_deref(),
            Some("de")
        );
        assert_eq!(accept_language("*"), None);
    }

    #[test]
    fn truncation_is_by_characters() {
        assert_eq!(truncate("héllo", 2), "hé");
        assert_eq!(truncate("abc", 10), "abc");
    }

    #[test]
    fn rate_limit_windows() {
        let r = RateLimiter::default();
        let ip: IpAddr = "198.51.100.7".parse().unwrap();
        for _ in 0..RATE_LIMIT_PER_MINUTE {
            assert!(r.allow(ip, 120));
        }
        assert!(!r.allow(ip, 179));
        assert!(r.allow("198.51.100.8".parse().unwrap(), 179));
        assert!(r.allow(ip, 180), "new minute");
    }

    #[test]
    fn salt_rotates_per_day_and_ids_differ() {
        let s = Salt::new();
        let a = s.for_epoch(100).unwrap();
        assert_eq!(a, s.for_epoch(100).unwrap());
        let b = s.for_epoch(101).unwrap();
        assert_ne!(a, b);
        // Past days within the window keep their own salt.
        assert_eq!(s.for_epoch(100), Some(a));
        let c = s.for_epoch(103).unwrap();
        assert_eq!(s.for_epoch(101), Some(b), "two days back");
        assert_eq!(s.for_epoch(100), None, "three days back is gone");
        assert!(
            s.for_epoch(102).is_some_and(|k| k != c),
            "a missing past day gets a fresh salt"
        );
        let ip = Some("198.51.100.7".parse().unwrap());
        assert_ne!(visitor_id(&a, 1, ip, "ua"), visitor_id(&b, 1, ip, "ua"));
        assert_ne!(visitor_id(&a, 1, ip, "ua"), visitor_id(&a, 2, ip, "ua"));
        assert_eq!(visitor_id(&a, 1, ip, "ua"), visitor_id(&a, 1, ip, "ua"));
        let mapped = Some("::ffff:198.51.100.7".parse().unwrap());
        assert_eq!(visitor_id(&a, 1, ip, "ua"), visitor_id(&a, 1, mapped, "ua"));
    }
}
