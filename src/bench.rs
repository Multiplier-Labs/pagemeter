// SPDX-License-Identifier: MIT OR Apache-2.0

//! `pagemeter bench`: ingestion throughput and latency on synthetic traffic
//! (SPEC §7.3). Query benchmarks join in M2.
//!
//! The server runs in-process on its own Tokio runtime (one worker thread by
//! default, like the 1-vCPU reference machine) against a temporary database.
//! A separate client runtime sends realistic hits over HTTP: first at a
//! fixed rate (open loop) to measure latency under sustained load, then as
//! fast as `--concurrency` connections allow, to measure peak throughput.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clap::Args;

use crate::config::ServeConfig;
use crate::server::BoxError;

#[derive(Debug, Clone, Args)]
pub struct BenchArgs {
    /// Hits to send in each phase.
    #[arg(long, default_value_t = 50_000)]
    pub hits: u64,
    /// Offered load for the sustained phase, in hits per second.
    #[arg(long, default_value_t = 2_000)]
    pub rate: u64,
    /// Connections for the peak-throughput phase.
    #[arg(long, default_value_t = 16)]
    pub concurrency: usize,
    /// Tokio worker threads for the server.
    #[arg(long, default_value_t = 1)]
    pub server_threads: usize,
    /// Exit with an error if a §7.3 target is missed.
    #[arg(long)]
    pub check: bool,
    /// Which benchmarks to run.
    #[arg(long, value_enum, default_value = "all")]
    pub only: Only,
    /// Hits in the synthetic year of data for the query benchmark.
    #[arg(long, default_value_t = 10_000_000)]
    pub query_hits: u64,
    /// Keep (or reuse) the query benchmark database at this path.
    #[arg(long)]
    pub query_db: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Only {
    All,
    Ingest,
    Query,
}

/// Ingestion targets from §7.3.
const TARGET_RATE: f64 = 2_000.0;
const TARGET_P99_MS: f64 = 20.0;
const TARGET_BYTES_PER_HIT: f64 = 120.0;

/// SplitMix64: small, fast and deterministic.
#[derive(Debug, Clone)]
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    pub(crate) fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    /// Roughly Zipf-distributed index in `0..n`: popular pages dominate.
    pub(crate) fn zipf(&mut self, n: u64) -> u64 {
        let u = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        ((n as f64).powf(u) - 1.0).floor() as u64 % n.max(1)
    }
}

const USER_AGENTS: [&str; 8] = [
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
    "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36",
    "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
];
const LANGUAGES: [&str; 6] = ["en-US", "en-GB", "de-DE", "et-EE", "fr-FR", "es-ES"];
const WIDTHS: [u32; 6] = [390, 414, 768, 1280, 1440, 1920];
const SECTIONS: [&str; 6] = ["docs", "blog", "guides", "changelog", "pricing", "about"];

#[derive(Debug, Clone)]
struct Visitor {
    ip: String,
    ua: &'static str,
    lang: &'static str,
    width: u32,
}

/// Synthetic traffic generator.
#[derive(Debug)]
struct Traffic {
    rng: Rng,
    visitors: Vec<Visitor>,
}

impl Traffic {
    fn new(seed: u64, visitors: usize) -> Traffic {
        let mut rng = Rng(seed);
        let visitors = (0..visitors.max(1))
            .map(|_| {
                // Public unicast IPv4 space, avoiding 0/8, 10/8, 127/8 and
                // everything from 172.16/12 up (private, multicast, reserved).
                let a = 1 + rng.below(170);
                let a = if a == 10 || a == 127 || a == 100 {
                    a + 1
                } else {
                    a
                };
                Visitor {
                    ip: format!(
                        "{a}.{}.{}.{}",
                        rng.below(256),
                        rng.below(256),
                        1 + rng.below(254)
                    ),
                    ua: USER_AGENTS[rng.zipf(USER_AGENTS.len() as u64) as usize],
                    lang: LANGUAGES[rng.below(LANGUAGES.len() as u64) as usize],
                    width: WIDTHS[rng.below(WIDTHS.len() as u64) as usize],
                }
            })
            .collect();
        Traffic { rng, visitors }
    }

    /// One hit: (visitor, JSON body).
    fn hit(&mut self) -> (Visitor, String) {
        let r = &mut self.rng;
        let v = self.visitors[r.below(self.visitors.len() as u64) as usize].clone();
        let page = r.zipf(600);
        let mut url = format!(
            "https://bench.example/{}/page-{page}",
            SECTIONS[(page % SECTIONS.len() as u64) as usize]
        );
        if r.chance(5) {
            url.push_str(&format!(
                "?utm_source=newsletter&utm_medium=email&utm_campaign=issue-{}",
                r.below(20)
            ));
        } else if r.chance(3) {
            url.push_str(&format!("?q=term{}&fbclid=abc{}", r.below(50), r.next()));
        }
        let roll = r.below(100);
        let referrer = match roll {
            0..=54 => format!("https://bench.example/docs/page-{}", r.zipf(600)),
            55..=69 => String::new(),
            70..=79 => "https://www.google.com/".to_string(),
            80..=82 => "https://news.ycombinator.com/".to_string(),
            83..=84 => "https://t.co/abc".to_string(),
            85..=86 => "https://chatgpt.com/".to_string(),
            87..=88 => "https://www.reddit.com/r/rust/".to_string(),
            _ => format!(
                "https://blog{}.example.org/posts/{}",
                r.below(300),
                r.below(40)
            ),
        };
        let body = if r.chance(10) {
            serde_json::json!({
                "s": "bench", "k": "ev", "n": format!("signup-{}", r.below(8)),
                "u": url, "w": v.width, "l": v.lang,
            })
        } else {
            serde_json::json!({
                "s": "bench", "k": "pv", "u": url, "r": referrer,
                "t": format!("Page {page}"), "w": v.width, "l": v.lang,
            })
        };
        (v, body.to_string())
    }
}

#[derive(Debug, Default)]
struct Latencies(Vec<Duration>);

impl Latencies {
    fn percentile(&mut self, p: f64) -> Duration {
        if self.0.is_empty() {
            return Duration::ZERO;
        }
        self.0.sort_unstable();
        let i = ((self.0.len() as f64 * p).ceil() as usize).clamp(1, self.0.len()) - 1;
        self.0[i]
    }
}

async fn send(
    client: &reqwest::Client,
    url: &str,
    v: &Visitor,
    body: String,
) -> Result<Duration, reqwest::Error> {
    let started = Instant::now();
    let resp = client
        .post(url)
        .header("content-type", "text/plain")
        .header("user-agent", v.ua)
        .header("x-forwarded-for", &v.ip)
        .header("origin", "https://bench.example")
        .header("accept-language", v.lang)
        .body(body)
        .send()
        .await?;
    let status = resp.status();
    let _ = resp.bytes().await?;
    if status != reqwest::StatusCode::ACCEPTED {
        tracing::warn!(%status, "unexpected status");
    }
    Ok(started.elapsed())
}

#[derive(Debug)]
struct PhaseResult {
    sent: u64,
    errors: u64,
    elapsed: Duration,
    p50: Duration,
    p99: Duration,
    max: Duration,
}

impl PhaseResult {
    fn rate(&self) -> f64 {
        self.sent as f64 / self.elapsed.as_secs_f64()
    }
}

/// Open loop: start a request every 1/rate seconds regardless of responses.
async fn sustained(
    client: reqwest::Client,
    url: Arc<str>,
    traffic: &mut Traffic,
    hits: u64,
    rate: u64,
) -> PhaseResult {
    let interval = Duration::from_secs_f64(1.0 / rate.max(1) as f64);
    let errors = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let mut handles = Vec::with_capacity(hits as usize);
    for i in 0..hits {
        let due = started + interval.mul_f64(i as f64);
        let now = Instant::now();
        if due > now {
            tokio::time::sleep(due - now).await;
        }
        let (v, body) = traffic.hit();
        let (client, url, errors) = (client.clone(), url.clone(), errors.clone());
        handles.push(tokio::spawn(async move {
            match send(&client, &url, &v, body).await {
                Ok(d) => Some(d),
                Err(_) => {
                    errors.fetch_add(1, Ordering::Relaxed);
                    None
                }
            }
        }));
    }
    let mut lat = Latencies::default();
    for h in handles {
        if let Ok(Some(d)) = h.await {
            lat.0.push(d);
        }
    }
    let elapsed = started.elapsed();
    PhaseResult {
        sent: hits,
        errors: errors.load(Ordering::Relaxed),
        elapsed,
        p50: lat.percentile(0.50),
        p99: lat.percentile(0.99),
        max: lat.percentile(1.0),
    }
}

/// Closed loop: `concurrency` connections, each sending back to back.
async fn peak(
    client: reqwest::Client,
    url: Arc<str>,
    traffic: &mut Traffic,
    hits: u64,
    concurrency: usize,
) -> PhaseResult {
    let concurrency = concurrency.max(1);
    let per = hits / concurrency as u64;
    let mut jobs: Vec<Vec<(Visitor, String)>> = (0..concurrency)
        .map(|_| (0..per).map(|_| traffic.hit()).collect())
        .collect();
    let errors = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let mut handles = Vec::new();
    for job in jobs.drain(..) {
        let (client, url, errors) = (client.clone(), url.clone(), errors.clone());
        handles.push(tokio::spawn(async move {
            let mut lat = Vec::with_capacity(job.len());
            for (v, body) in job {
                match send(&client, &url, &v, body).await {
                    Ok(d) => lat.push(d),
                    Err(_) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            lat
        }));
    }
    let mut lat = Latencies::default();
    for h in handles {
        if let Ok(v) = h.await {
            lat.0.extend(v);
        }
    }
    let elapsed = started.elapsed();
    PhaseResult {
        sent: per * concurrency as u64,
        errors: errors.load(Ordering::Relaxed),
        elapsed,
        p50: lat.percentile(0.50),
        p99: lat.percentile(0.99),
        max: lat.percentile(1.0),
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

pub fn run(args: BenchArgs) -> Result<(), BoxError> {
    let mut failures = Vec::new();
    if args.only != Only::Query {
        failures.extend(run_ingest(&args)?);
    }
    if args.only != Only::Ingest {
        failures.extend(crate::bench_query::run(&args)?);
    }
    if failures.is_empty() {
        println!("all targets met");
        Ok(())
    } else {
        println!("targets MISSED: {}", failures.join("; "));
        if args.check {
            Err("benchmark targets missed".into())
        } else {
            Ok(())
        }
    }
}

fn run_ingest(args: &BenchArgs) -> Result<Vec<String>, BoxError> {
    let dir = tempfile::Builder::new()
        .prefix("pagemeter-bench")
        .tempdir()?;
    let db = dir.path().join("bench.db");
    {
        let mut conn = crate::db::open(&db)?;
        crate::sites::create(
            &mut conn,
            "bench",
            &crate::sites::SiteChanges {
                name: Some("Bench".into()),
                timezone: Some("Europe/Tallinn".into()),
                add_domains: vec!["bench.example".into()],
                ..Default::default()
            },
        )?;
    }
    let mut cfg = ServeConfig::new(db.clone());
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.trust_proxy = true;
    cfg.queue_size = crate::ingest::DEFAULT_QUEUE_SIZE;

    let server_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(args.server_threads.max(1))
        .thread_name("bench-server")
        .enable_all()
        .build()?;
    let running = server_rt.block_on(crate::server::start(cfg))?;
    let url: Arc<str> = format!("http://{}/api/event", running.addr).into();
    let client_rt = tokio::runtime::Builder::new_multi_thread()
        .thread_name("bench-client")
        .enable_all()
        .build()?;
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(1024)
        .build()?;

    // One visitor per ~5 hits, so visits have a few page views each.
    let mut traffic = Traffic::new(0x5eed, (args.hits / 5) as usize);
    println!(
        "pagemeter bench: {} hits per phase, server on {} worker thread(s)",
        args.hits, args.server_threads
    );

    // Warm up connections and caches.
    client_rt.block_on(peak(
        client.clone(),
        url.clone(),
        &mut traffic,
        500,
        args.concurrency,
    ));

    let s = client_rt.block_on(sustained(
        client.clone(),
        url.clone(),
        &mut traffic,
        args.hits,
        args.rate,
    ));
    println!(
        "sustained: offered {} hits/s, achieved {:.0} hits/s, p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms, errors {}",
        args.rate,
        s.rate(),
        ms(s.p50),
        ms(s.p99),
        ms(s.max),
        s.errors
    );
    let p = client_rt.block_on(peak(
        client.clone(),
        url.clone(),
        &mut traffic,
        args.hits,
        args.concurrency,
    ));
    println!(
        "peak: {:.0} hits/s with {} connections, p50 {:.2} ms, p99 {:.2} ms, errors {}",
        p.rate(),
        args.concurrency,
        ms(p.p50),
        ms(p.p99),
        p.errors
    );

    let metrics = running.metrics.clone();
    let drained = server_rt.block_on(running.stop());
    let accepted = metrics.accepted();
    let dropped: Vec<String> = crate::model::DropReason::ALL
        .iter()
        .filter(|r| metrics.dropped(**r) > 0)
        .map(|r| format!("{}={}", r.as_str(), metrics.dropped(*r)))
        .collect();

    let conn = crate::db::open(&db)?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let rows: i64 = conn.query_row("SELECT count(*) FROM hits", [], |r| r.get(0))?;
    let page_size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
    let pages: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let free: i64 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    let bytes = ((pages - free) * page_size) as f64;
    let per_hit = bytes / rows.max(1) as f64;
    println!(
        "stored: {rows} hits ({accepted} accepted; dropped: {}), {:.1} MB, {per_hit:.1} bytes/hit incl. indexes and dictionaries",
        if dropped.is_empty() {
            "none".into()
        } else {
            dropped.join(" ")
        },
        bytes / 1e6
    );

    let reloads = metrics.dropped(crate::model::DropReason::Reload) as i64;
    let mut failures = Vec::new();
    if !drained {
        failures.push("queue didn't drain within 10 s".to_string());
    }
    if rows + reloads != accepted as i64 {
        failures.push(format!(
            "{accepted} accepted but {rows} stored and {reloads} reloads"
        ));
    }
    if s.errors + p.errors > 0 {
        failures.push(format!("{} request errors", s.errors + p.errors));
    }
    if s.rate() < TARGET_RATE * 0.98 || p.rate() < TARGET_RATE {
        failures.push(format!("throughput below {TARGET_RATE} hits/s"));
    }
    if ms(s.p99) >= TARGET_P99_MS {
        failures.push(format!(
            "sustained p99 {:.2} ms ≥ {TARGET_P99_MS} ms",
            ms(s.p99)
        ));
    }
    if per_hit > TARGET_BYTES_PER_HIT && rows >= 50_000 {
        failures.push(format!("{per_hit:.1} bytes/hit > {TARGET_BYTES_PER_HIT}"));
    }
    if failures.is_empty() {
        println!(
            "ingestion targets: met (≥ {TARGET_RATE} hits/s, p99 < {TARGET_P99_MS} ms, ≤ {TARGET_BYTES_PER_HIT} bytes/hit)"
        );
    }
    Ok(failures)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_is_deterministic_and_valid() {
        let mut a = Traffic::new(1, 100);
        let mut b = Traffic::new(1, 100);
        for _ in 0..200 {
            let (va, ba) = a.hit();
            let (vb, bb) = b.hit();
            assert_eq!(ba, bb);
            assert_eq!(va.ip, vb.ip);
            let ip: std::net::IpAddr = va.ip.parse().unwrap();
            assert!(!crate::ingest::is_local_address(ip), "{ip}");
            let v: serde_json::Value = serde_json::from_str(&ba).unwrap();
            assert_eq!(v["s"], "bench");
        }
    }

    #[test]
    fn percentiles() {
        let mut l = Latencies((1..=100).map(Duration::from_millis).collect());
        assert_eq!(l.percentile(0.99), Duration::from_millis(99));
        assert_eq!(l.percentile(0.5), Duration::from_millis(50));
        assert_eq!(l.percentile(1.0), Duration::from_millis(100));
    }
}
