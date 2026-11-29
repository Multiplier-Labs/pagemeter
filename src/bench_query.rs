// SPDX-License-Identifier: MIT OR Apache-2.0

//! The query half of `pagemeter bench` (SPEC §7.3): a synthetic year of
//! traffic recorded straight into a database, then the dashboard's widget
//! queries timed against the targets.

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::bench::{BenchArgs, Rng};
use crate::classify::{Channel, Source};
use crate::model::{Device, Kind, PendingHit, width_bucket};
use crate::normalize::Campaign;
use crate::record::Recorder;
use crate::server::BoxError;
use crate::stats::filter::{Dimension, Filter};
use crate::stats::period::Range;
use crate::stats::{self, BreakdownOptions, Metric, Query, SiteRef};
use crate::ua::{ClientHints, UaInfo};

const TARGET_30D_P95_MS: f64 = 300.0;
const TARGET_12MO_FILTERED_P95_MS: f64 = 1500.0;
const TARGET_LIVE_MS: f64 = 50.0;
const TARGET_BYTES_PER_HIT: f64 = 120.0;
const TZ: &str = "Europe/Tallinn";

const COUNTRIES: [(&str, &str, u64); 8] = [
    ("US", "US-CA", 30),
    ("DE", "DE-BE", 14),
    ("GB", "GB-ENG", 10),
    ("EE", "EE-37", 8),
    ("FR", "FR-IDF", 8),
    ("IN", "IN-KA", 10),
    ("BR", "BR-SP", 8),
    ("JP", "JP-13", 12),
];

const UAS: [&str; 6] = [
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
    "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
];

fn pick<T: Copy>(rng: &mut Rng, items: &[(T, u64)]) -> T {
    let total: u64 = items.iter().map(|i| i.1).sum();
    let mut x = rng.below(total);
    for (v, w) in items {
        if x < *w {
            return *v;
        }
        x -= w;
    }
    items[0].0
}

fn source(rng: &mut Rng) -> (Source, Option<String>, Campaign) {
    let s = |channel, name: &str| Source {
        channel,
        name: name.to_string(),
    };
    match rng.below(100) {
        0..=34 => (s(Channel::Direct, "Direct"), None, Campaign::default()),
        35..=59 => (
            s(Channel::Search, "Google"),
            Some("https://www.google.com/".into()),
            Campaign::default(),
        ),
        60..=64 => (
            s(Channel::Search, "Bing"),
            Some("https://www.bing.com/".into()),
            Campaign::default(),
        ),
        65..=69 => (
            s(Channel::Search, "DuckDuckGo"),
            Some("https://duckduckgo.com/".into()),
            Campaign::default(),
        ),
        70..=74 => (
            s(Channel::Social, "Hacker News"),
            Some("https://news.ycombinator.com/".into()),
            Campaign::default(),
        ),
        75..=77 => (
            s(Channel::Social, "Reddit"),
            Some("https://www.reddit.com/r/rust".into()),
            Campaign::default(),
        ),
        78..=80 => (
            s(Channel::Ai, "ChatGPT"),
            Some("https://chatgpt.com/".into()),
            Campaign::default(),
        ),
        81..=82 => (
            s(Channel::Ai, "Claude"),
            Some("https://claude.ai/".into()),
            Campaign::default(),
        ),
        83..=87 => {
            let c = Campaign {
                source: Some("newsletter".into()),
                medium: Some("email".into()),
                campaign: Some(format!("issue-{}", rng.below(30))),
                ..Default::default()
            };
            (s(Channel::Email, "newsletter"), None, c)
        }
        88..=89 => {
            let c = Campaign {
                source: Some("partner".into()),
                medium: Some("cpc".into()),
                campaign: Some("spring".into()),
                ..Default::default()
            };
            (s(Channel::Campaign, "partner"), None, c)
        }
        _ => {
            let host = format!("blog{}.example.org", rng.zipf(2000));
            (
                s(Channel::Website, &host),
                Some(format!("https://{host}/posts/{}", rng.below(50))),
                Campaign::default(),
            )
        }
    }
}

/// Record `hits` hits spread over the 365 days ending at `end_day` (UTC day
/// number) into site `site_id`.
fn generate(conn: &Connection, site_id: i64, hits: u64, end_day: i64) -> Result<u64, BoxError> {
    let mut rng = Rng::new(0xbe7c);
    let uas: Vec<UaInfo> = UAS
        .iter()
        .map(|u| crate::ua::parse(u, &ClientHints::default()))
        .collect();
    let per_day = (hits / 365).max(1);
    let mut recorder = Recorder::new();
    let mut written = 0u64;
    let started = Instant::now();
    for day in (end_day - 364)..=end_day {
        // Weekly seasonality and a slow upward trend.
        let weekday = day.rem_euclid(7);
        let factor = if weekday >= 5 { 0.7 } else { 1.1 }
            * (0.8 + 0.4 * (day - end_day + 365) as f64 / 365.0);
        let target = (per_day as f64 * factor) as u64;
        let mut day_hits: Vec<PendingHit> = Vec::with_capacity(target as usize + 64);
        while (day_hits.len() as u64) < target {
            let mut visitor = [0u8; 16];
            visitor[..8].copy_from_slice(&rng.next().to_le_bytes());
            visitor[8..].copy_from_slice(&rng.next().to_le_bytes());
            let ua = &uas[rng.zipf(uas.len() as u64) as usize];
            let (country, region) = pick(&mut rng, &COUNTRIES.map(|(c, r, w)| ((c, r), w)));
            let width = [390u32, 414, 768, 1280, 1440, 1920][rng.below(6) as usize];
            let lang = ["en", "en", "de", "et", "fr", "ja", "pt"][rng.below(7) as usize];
            let visits = 1 + u64::from(rng.chance(20));
            let mut t = day * 86_400 + 3_600 + rng.below(78_000) as i64;
            for _ in 0..visits {
                let (src, referrer, campaign) = source(&mut rng);
                let pages = 1 + rng.zipf(8);
                for p in 0..pages {
                    let page = rng.zipf(3000);
                    let section = ["docs", "blog", "guides", "changelog", "pricing", "about"]
                        [(page % 6) as usize];
                    day_hits.push(PendingHit {
                        site_id,
                        ts: t,
                        epoch: day,
                        visitor,
                        kind: Kind::Pageview,
                        path: if page == 0 {
                            "/".into()
                        } else {
                            format!("/{section}/page-{page}")
                        },
                        title: Some(format!("Page {page}")),
                        event: None,
                        source: src.clone(),
                        referrer: if p == 0 { referrer.clone() } else { None },
                        campaign: if p == 0 {
                            campaign.clone()
                        } else {
                            Campaign::default()
                        },
                        ua: ua.clone(),
                        device: Device::from_width(Some(width)),
                        width: width_bucket(Some(width)),
                        country: Some(country.into()),
                        region: Some(region.into()),
                        language: Some(lang.into()),
                    });
                    if rng.chance(8) {
                        let mut ev = day_hits.last().unwrap().clone();
                        ev.kind = Kind::Event;
                        ev.event = Some(
                            [
                                "signup",
                                "download-mac",
                                "download-linux",
                                "outbound:github.com",
                            ][rng.below(4) as usize]
                                .into(),
                        );
                        ev.ts += 5;
                        day_hits.push(ev);
                    }
                    t += 20 + rng.below(240) as i64;
                }
                t += 3_600 + rng.below(7_200) as i64;
            }
        }
        day_hits.retain(|h| h.ts < (day + 1) * 86_400);
        day_hits.sort_by_key(|h| h.ts);
        for chunk in day_hits.chunks(5000) {
            recorder.record(conn, chunk)?;
        }
        recorder.prune((day + 1) * 86_400);
        // Compact the previous day, as the server does once a day closes.
        crate::segment::compact(conn, day)?;
        written += day_hits.len() as u64;
        if day.rem_euclid(30) == 0 {
            eprint!(
                "\rgenerating: {written} hits ({:.0} s)",
                started.elapsed().as_secs_f64()
            );
        }
    }
    eprintln!(
        "\rgenerated {written} hits in {:.0} s            ",
        started.elapsed().as_secs_f64()
    );
    Ok(written)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn p95(mut v: Vec<Duration>) -> Duration {
    v.sort_unstable();
    let i = ((v.len() as f64 * 0.95).ceil() as usize).clamp(1, v.len()) - 1;
    v[i]
}

/// The widget queries of one dashboard load. Returns (name, duration).
fn dashboard(
    conn: &Connection,
    site: &SiteRef,
    q: &Query,
) -> Result<Vec<(String, Duration)>, BoxError> {
    let mut out = Vec::new();
    let mut time =
        |name: &str, f: &mut dyn FnMut() -> Result<(), BoxError>| -> Result<(), BoxError> {
            let t = Instant::now();
            f()?;
            out.push((name.to_string(), t.elapsed()));
            Ok(())
        };
    time("summary", &mut || {
        stats::summary(conn, site, q)?;
        Ok(())
    })?;
    let g = stats::period::default_granularity(&q.range);
    time("timeseries", &mut || {
        stats::timeseries(conn, site, q, &[Metric::Visitors, Metric::Pageviews], g)?;
        Ok(())
    })?;
    for d in [
        Dimension::Page,
        Dimension::EntryPage,
        Dimension::ExitPage,
        Dimension::Channel,
        Dimension::Source,
        Dimension::UtmCampaign,
        Dimension::Country,
        Dimension::Region,
        Dimension::Browser,
        Dimension::System,
        Dimension::Device,
        Dimension::Language,
        Dimension::Event,
    ] {
        time(d.as_str(), &mut || {
            stats::breakdown(conn, site, q, d, &BreakdownOptions::default())?;
            Ok(())
        })?;
    }
    Ok(out)
}

pub fn run(args: &BenchArgs) -> Result<Vec<String>, BoxError> {
    let tmp = tempfile::Builder::new()
        .prefix("pagemeter-qbench")
        .tempdir()?;
    let path = args
        .query_db
        .clone()
        .unwrap_or_else(|| tmp.path().join("query.db"));
    let reuse = path.exists();
    let mut conn = crate::db::open(&path)?;
    let site_id = match crate::sites::find(&conn, "qbench")? {
        Some(s) => s.id,
        None => crate::sites::create(
            &mut conn,
            "qbench",
            &crate::sites::SiteChanges {
                timezone: Some(TZ.into()),
                add_domains: vec!["qbench.example".into()],
                ..Default::default()
            },
        )?,
    };
    let now = jiff::Timestamp::now().as_second();
    let end_day = now.div_euclid(86_400) - 1;
    let rows: i64 = conn.query_row(
        "SELECT count(*) FROM hits WHERE site_id = ?",
        [site_id],
        |r| r.get(0),
    )?;
    let rows = if reuse && rows > 0 {
        println!("query bench: reusing {} with {rows} hits", path.display());
        rows as u64
    } else {
        conn.execute_batch("PRAGMA synchronous = OFF;")?;
        let n = generate(&conn, site_id, args.query_hits, end_day)?;
        crate::segment::compact(&conn, end_day + 1)?;
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL; PRAGMA wal_checkpoint(TRUNCATE); ANALYZE;",
        )?;
        n
    };
    let (last_ts,): (i64,) = conn.query_row(
        "SELECT max(ts) FROM hits WHERE site_id = ?",
        [site_id],
        |r| Ok((r.get(0)?,)),
    )?;

    let page_size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
    let pages: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let free: i64 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    let per_hit = ((pages - free) * page_size) as f64 / rows.max(1) as f64;
    println!(
        "query bench: {rows} hits, {:.0} MB, {per_hit:.1} bytes/hit",
        ((pages - free) * page_size) as f64 / 1e6
    );
    drop(conn);
    let conn = crate::db::open_existing(&path)?;

    let site = SiteRef::new(site_id, TZ)?;
    let tz = site.tz.clone();
    let end_date = stats::period::local_date(last_ts, &tz)?;
    let range = |days: i64| -> Result<Range, BoxError> {
        let start = end_date.checked_sub(jiff::Span::new().days(days - 1))?;
        Ok(Range::for_dates(start, end_date, &tz, i64::MAX)?)
    };
    let prev = |r: &Range| -> Result<Range, BoxError> {
        let days = r.days();
        let end = r.start_date.yesterday()?;
        let start = end.checked_sub(jiff::Span::new().days(days - 1))?;
        Ok(Range::for_dates(start, end, &tz, i64::MAX)?)
    };

    let runs = 5;
    let mut failures = Vec::new();
    let scenarios: Vec<(&str, Range, Vec<Filter>, f64)> = vec![
        ("30 days, unfiltered", range(30)?, vec![], TARGET_30D_P95_MS),
        (
            "12 months, country + channel",
            range(365)?,
            Filter::parse_all(&["country:is:DE", "channel:is:search"])?,
            TARGET_12MO_FILTERED_P95_MS,
        ),
        (
            "12 months, page + device",
            range(365)?,
            Filter::parse_all(&["page:is:/docs/page-6", "device:is:phone"])?,
            TARGET_12MO_FILTERED_P95_MS,
        ),
        (
            "12 months, source is_not + page glob",
            range(365)?,
            Filter::parse_all(&["source:is_not:Google", "page:is:/blog/*"])?,
            TARGET_12MO_FILTERED_P95_MS,
        ),
    ];
    for (name, r, filters, target) in scenarios {
        let q = Query {
            compare: Some(prev(&r)?),
            range: r,
            filters,
        };
        let mut samples = Vec::new();
        let mut slowest: Option<(String, Duration)> = None;
        for _ in 0..runs {
            for (w, d) in dashboard(&conn, &site, &q)? {
                if slowest.as_ref().is_none_or(|s| d > s.1) {
                    slowest = Some((w.clone(), d));
                }
                samples.push(d);
            }
        }
        let p = ms(p95(samples));
        let (sw, sd) = slowest.unwrap();
        println!(
            "{name}: widget p95 {p:.0} ms (target {target:.0} ms), slowest {sw} {:.0} ms",
            ms(sd)
        );
        if p >= target && rows >= 10_000_000 {
            failures.push(format!("{name}: p95 {p:.0} ms ≥ {target:.0} ms"));
        }
    }

    let mut live = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        stats::realtime(&conn, site_id, last_ts, 50)?;
        live.push(t.elapsed());
    }
    let live_p95 = ms(p95(live));
    println!("live view refresh: p95 {live_p95:.1} ms (target {TARGET_LIVE_MS:.0} ms)");
    if live_p95 >= TARGET_LIVE_MS {
        failures.push(format!("live view p95 {live_p95:.1} ms"));
    }
    if per_hit > TARGET_BYTES_PER_HIT && rows >= 1_000_000 {
        failures.push(format!("{per_hit:.1} bytes/hit"));
    }
    if args.query_db.is_none() {
        let _ = std::fs::remove_file(Path::new(&path));
    }
    Ok(failures)
}
