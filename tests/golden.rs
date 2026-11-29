// SPDX-License-Identifier: MIT OR Apache-2.0

//! Golden tests for the §3 definitions (SPEC §14).
//!
//! A fixed synthetic event log is recorded through the real [`Recorder`],
//! and every statistic is compared with a value computed **by hand** from
//! the definitions in SPEC §3 and §8 and in the module docs of `stats`,
//! `stats::filter` and `record`. The computation is written next to each
//! expected literal. Mismatches are collected and reported together, so one
//! run lists every disagreement.
//!
//! # The site
//!
//! `golden`, time zone Europe/Tallinn, which is UTC+2 in January: local day
//! D runs from D-1 22:00Z to D 22:00Z. The salt (and so the visitor ID)
//! rotates at 00:00Z, i.e. 02:00 local, inside a local day.
//!
//! # The event log (all times UTC, 2026-01)
//!
//! Visits are named by letter; `pv` is a page view, `ev` an event. Only a
//! visit's first hit carries its external source; later hits are internal
//! navigation (source Direct, no referrer), as the ingestion pipeline would
//! deliver them. Chrome visitors have width 1500 (desktop), Firefox 1280
//! (laptop), Bob 400 (phone).
//!
//! Comparison day, local Jan 13 (UTC Jan 13):
//!
//! | visit | visitor | src  | cc | browser | hits |
//! |-------|---------|------|----|---------|------|
//! | P20 | [20] | Direct | EE | Chrome | 10:00 pv `/`, 10:05 pv `/docs` (dur 300) |
//! | P21 | [21] | Google | FI | Firefox | 11:00 pv `/docs` (bounce) |
//! | P22 | [22] | Google | EE | Chrome | 12:00 pv `/pricing` (bounce) |
//! | P23 | [23] | Hacker News | FI | Chrome | 13:00 pv `/blog/launch`, 13:02 pv `/` (dur 120) |
//! | P24 | [24] | Hacker News | EE | Firefox | 14:00 pv `/blog/launch` (bounce) |
//! | P25 | [25] | Hacker News | EE | Chrome | 15:00 pv `/blog/launch` (bounce) |
//!
//! Local Jan 14 (UTC Jan 13 22:00 – Jan 14 22:00):
//!
//! | visit | visitor | src | cc | browser | hits |
//! |-------|---------|-----|----|---------|------|
//! | A1 | Alice [1] | Direct | EE | Chrome | 08:00:00 pv `/`; 08:00:05 pv `/` (reload, dropped); 08:00:15 pv `/docs`; 08:00:25 pv `/docs` (exactly 10 s: kept); 08:10:00 pv `/docs/install`; 08:12:00 ev download on `/docs/install`; 08:42:00 pv `/pricing` (gap exactly 30 min: same visit). 5 pv, 1 ev, dur 2520, entry `/`, exit `/pricing` |
//! | A2 | Alice [1] | Google | EE | Chrome | 09:12:01 pv `/docs` (gap 30 min 1 s: new visit, own source). Bounce |
//! | B1 | Bob [2] | Google | FI | Firefox | 10:00 pv `/docs/api`. Bounce |
//! | C1 | Carol [3] | Hacker News | EE | Chrome | 11:00:00 pv `/blog/launch`, 11:00:40 ev signup. Not a bounce, dur 40 |
//! | D1 | Dave [4] | newsletter (utm) | FI | Chrome | 12:00 pv `/pricing`, 12:01 pv `/docs`, 12:03 pv `/docs/install`. dur 180 |
//! | E1 | Eve [5] | Direct | EE | Firefox | 13:00 ev download on `/` only. Event-only: no bounce, no duration, no entry/exit page |
//! | F1 | Frank [6] | blog.example.org | EE | Chrome | 21:50 pv `/` (local Jan 14 23:50), 22:05 pv `/blog/launch` (local Jan 15 00:05). Same UTC day, one visit starting Jan 14; dur 900 |
//!
//! Local Jan 15 (UTC Jan 14 22:00 – Jan 15 22:00):
//!
//! | visit | visitor | src | cc | browser | hits |
//! |-------|---------|-----|----|---------|------|
//! | G1 | Grace [7] (salt day Jan 14) | Direct | FI | Firefox | Jan 14 23:50 pv `/docs`. Bounce |
//! | G2 | Grace [7] (salt day Jan 15) | Direct | FI | Firefox | Jan 15 00:10 pv `/docs/api`. Salt rotated: new visitor, new visit. Bounce |
//! | H1 | Heidi [8] | Google | EE | Chrome | 09:00 pv `/`, 09:20 pv `/pricing`, 09:21 ev signup on `/pricing`. dur 1260 |
//! | I1 | Ivan [9] | Google | FI | Chrome | 10:00 pv `/docs/install`. Bounce |
//! | J1 | Judy [10] | newsletter | EE | Firefox | 11:00:00 pv `/docs`; 11:00:09 pv `/docs` (reload, dropped); 11:05:00 pv `/docs/api`; 11:05:30 ev download on `/docs/api`. dur 330 |
//! | M1 | Mia [13] | newsletter | FI | Chrome | 12:00 pv `/pricing`. Bounce |
//! | L1 | Liam [12] | Direct | EE | Chrome | 13:57:00 pv `/`. Bounce |
//! | K1 | Ken [11] | Direct | FI | Firefox | 13:59:30 pv `/pricing`. Bounce |
//! | A3 | Alice [14] (new salt day, new ID) | Direct | EE | Chrome | 14:00 pv `/docs`, 14:01 pv `/docs/install`. dur 60 |
//!
//! Grace's two visits deliberately use the same visitor bytes in two salt
//! epochs: a visit never spans the rotation, whatever the bytes.
//!
//! A second site, `dst`, holds five single page views around the
//! 2026-03-29 DST change (03:00 EET → 04:00 EEST at 01:00Z).

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use pagemeter::classify::{Channel, Source};
use pagemeter::model::{Device, Kind, PendingHit};
use pagemeter::normalize::Campaign;
use pagemeter::record::Recorder;
use pagemeter::sites::{self, SiteChanges};
use pagemeter::stats::filter::{Dimension, Filter};
use pagemeter::stats::period::{CompareMode, Granularity, PeriodSpec, Range, resolve};
use pagemeter::stats::{self, Breakdown, BreakdownOptions, Metric, Query, SiteRef, Summary};
use pagemeter::ua::UaInfo;
use rusqlite::Connection;

const TZ: &str = "Europe/Tallinn";

// ---------------------------------------------------------------------------
// Soft assertions: collect every mismatch, fail once at the end.

#[derive(Default)]
struct Check {
    n: usize,
    fails: Vec<String>,
}

impl Check {
    fn int(&mut self, what: &str, got: i64, want: i64) {
        self.n += 1;
        if got != want {
            self.fails
                .push(format!("{what}: expected {want}, got {got}"));
        }
    }

    fn num(&mut self, what: &str, got: Option<f64>, want: f64) {
        self.n += 1;
        let ok = matches!(got, Some(g) if (g - want).abs() <= 1e-6 * want.abs().max(1.0));
        if !ok {
            self.fails
                .push(format!("{what}: expected {want}, got {got:?}"));
        }
    }

    fn opt(&mut self, what: &str, got: Option<f64>, want: Option<f64>) {
        match want {
            Some(w) => self.num(what, got, w),
            None => {
                self.n += 1;
                if got.is_some() {
                    self.fails
                        .push(format!("{what}: expected None, got {got:?}"));
                }
            }
        }
    }

    fn text(&mut self, what: &str, got: &str, want: &str) {
        self.n += 1;
        if got != want {
            self.fails
                .push(format!("{what}: expected {want:?}, got {got:?}"));
        }
    }

    fn truth(&mut self, what: &str, ok: bool, detail: String) {
        self.n += 1;
        if !ok {
            self.fails.push(format!("{what}: {detail}"));
        }
    }

    fn finish(self, test: &str) {
        eprintln!("{test}: {} checks, {} mismatches", self.n, self.fails.len());
        if !self.fails.is_empty() {
            panic!(
                "{test}: {} of {} checks failed:\n  {}",
                self.fails.len(),
                self.n,
                self.fails.join("\n  ")
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The event log.

fn utc(y: i16, mo: i8, d: i8, h: i8, mi: i8, s: i8) -> i64 {
    TimeZone::UTC
        .to_timestamp(date(y, mo, d).at(h, mi, s, 0))
        .unwrap()
        .as_second()
}

#[derive(Clone, Copy)]
enum Br {
    Chrome,
    Firefox,
}

#[derive(Clone, Copy)]
struct Who {
    id: u8,
    country: &'static str,
    browser: Br,
    width: u32,
}

const fn who(id: u8, country: &'static str, browser: Br) -> Who {
    let width = match browser {
        Br::Chrome => 1500,
        Br::Firefox => 1280,
    };
    Who {
        id,
        country,
        browser,
        width,
    }
}

#[derive(Clone, Copy)]
enum Src {
    /// No referrer, no campaign; also every non-landing hit (internal).
    Direct,
    Google,
    HackerNews,
    Blog,
    Newsletter,
}

fn hit(
    site_id: i64,
    ts: i64,
    w: Who,
    kind: Kind,
    path: &str,
    event: Option<&str>,
    src: Src,
) -> PendingHit {
    let (channel, name, referrer, campaign) = match src {
        Src::Direct => (Channel::Direct, "Direct", None, Campaign::default()),
        Src::Google => (
            Channel::Search,
            "Google",
            Some("https://www.google.com/"),
            Campaign::default(),
        ),
        Src::HackerNews => (
            Channel::Social,
            "Hacker News",
            Some("https://news.ycombinator.com/item"),
            Campaign::default(),
        ),
        Src::Blog => (
            Channel::Website,
            "blog.example.org",
            Some("https://blog.example.org/post"),
            Campaign::default(),
        ),
        Src::Newsletter => (
            Channel::Campaign,
            "newsletter",
            None,
            Campaign {
                source: Some("newsletter".into()),
                medium: Some("email".into()),
                campaign: Some("jan".into()),
                content: None,
                term: None,
            },
        ),
    };
    let ua = match w.browser {
        Br::Chrome => UaInfo {
            browser: "Chrome".into(),
            browser_version: Some("131".into()),
            system: "Windows".into(),
            system_version: Some("10".into()),
        },
        Br::Firefox => UaInfo {
            browser: "Firefox".into(),
            browser_version: Some("133".into()),
            system: "Linux".into(),
            system_version: None,
        },
    };
    let language = if w.country == "EE" { "et" } else { "fi" };
    PendingHit {
        site_id,
        ts,
        epoch: ts.div_euclid(86400),
        visitor: [w.id; 16],
        kind,
        path: path.into(),
        title: (kind == Kind::Pageview).then(|| format!("Title of {path}")),
        event: event.map(str::to_string),
        source: Source {
            channel,
            name: name.into(),
        },
        referrer: referrer.map(str::to_string),
        campaign,
        ua,
        device: Device::from_width(Some(w.width)),
        width: Some(w.width),
        country: Some(w.country.into()),
        region: None,
        language: Some(language.into()),
    }
}

/// The main log, in three batches (UTC Jan 13, Jan 14, Jan 15).
fn main_log(site: i64) -> Vec<Vec<PendingHit>> {
    use Kind::{Event as E, Pageview as P};
    use Src::*;
    let pv = |ts, w, path, src| hit(site, ts, w, P, path, None, src);
    let ev = |ts, w, path, name, src| hit(site, ts, w, E, path, Some(name), src);
    let t13 = |h, m, s| utc(2026, 1, 13, h, m, s);
    let t14 = |h, m, s| utc(2026, 1, 14, h, m, s);
    let t15 = |h, m, s| utc(2026, 1, 15, h, m, s);

    let v20 = who(20, "EE", Br::Chrome);
    let v21 = who(21, "FI", Br::Firefox);
    let v22 = who(22, "EE", Br::Chrome);
    let v23 = who(23, "FI", Br::Chrome);
    let v24 = who(24, "EE", Br::Firefox);
    let v25 = who(25, "EE", Br::Chrome);

    let alice = who(1, "EE", Br::Chrome);
    let bob = Who {
        width: 400,
        ..who(2, "FI", Br::Firefox)
    };
    let carol = who(3, "EE", Br::Chrome);
    let dave = who(4, "FI", Br::Chrome);
    let eve = who(5, "EE", Br::Firefox);
    let frank = who(6, "EE", Br::Chrome);
    let grace = who(7, "FI", Br::Firefox);
    let heidi = who(8, "EE", Br::Chrome);
    let ivan = who(9, "FI", Br::Chrome);
    let judy = who(10, "EE", Br::Firefox);
    let ken = who(11, "FI", Br::Firefox);
    let liam = who(12, "EE", Br::Chrome);
    let mia = who(13, "FI", Br::Chrome);
    let alice15 = who(14, "EE", Br::Chrome);

    let jan13 = vec![
        pv(t13(10, 0, 0), v20, "/", Direct),
        pv(t13(10, 5, 0), v20, "/docs", Direct),
        pv(t13(11, 0, 0), v21, "/docs", Google),
        pv(t13(12, 0, 0), v22, "/pricing", Google),
        pv(t13(13, 0, 0), v23, "/blog/launch", HackerNews),
        pv(t13(13, 2, 0), v23, "/", Direct),
        pv(t13(14, 0, 0), v24, "/blog/launch", HackerNews),
        pv(t13(15, 0, 0), v25, "/blog/launch", HackerNews),
    ];
    let jan14 = vec![
        // A1
        pv(t14(8, 0, 0), alice, "/", Direct),
        pv(t14(8, 0, 5), alice, "/", Direct), // reload after 5 s: dropped
        pv(t14(8, 0, 15), alice, "/docs", Direct),
        pv(t14(8, 0, 25), alice, "/docs", Direct), // repeat after exactly 10 s: kept
        pv(t14(8, 10, 0), alice, "/docs/install", Direct),
        ev(t14(8, 12, 0), alice, "/docs/install", "download", Direct),
        pv(t14(8, 42, 0), alice, "/pricing", Direct), // gap exactly 1800 s
        // A2: gap 1801 s, new visit from Google
        pv(t14(9, 12, 1), alice, "/docs", Google),
        // B1
        pv(t14(10, 0, 0), bob, "/docs/api", Google),
        // C1
        pv(t14(11, 0, 0), carol, "/blog/launch", HackerNews),
        ev(t14(11, 0, 40), carol, "/blog/launch", "signup", Direct),
        // D1
        pv(t14(12, 0, 0), dave, "/pricing", Newsletter),
        pv(t14(12, 1, 0), dave, "/docs", Direct),
        pv(t14(12, 3, 0), dave, "/docs/install", Direct),
        // E1: event only
        ev(t14(13, 0, 0), eve, "/", "download", Direct),
        // F1: across local midnight (22:00Z)
        pv(t14(21, 50, 0), frank, "/", Blog),
        pv(t14(22, 5, 0), frank, "/blog/launch", Direct),
        // G1: local Jan 15 01:50, salt day Jan 14
        pv(t14(23, 50, 0), grace, "/docs", Direct),
    ];
    let jan15 = vec![
        // G2: after the salt rotation
        pv(t15(0, 10, 0), grace, "/docs/api", Direct),
        // H1
        pv(t15(9, 0, 0), heidi, "/", Google),
        pv(t15(9, 20, 0), heidi, "/pricing", Direct),
        ev(t15(9, 21, 0), heidi, "/pricing", "signup", Direct),
        // I1
        pv(t15(10, 0, 0), ivan, "/docs/install", Google),
        // J1
        pv(t15(11, 0, 0), judy, "/docs", Newsletter),
        pv(t15(11, 0, 9), judy, "/docs", Direct), // reload after 9 s: dropped
        pv(t15(11, 5, 0), judy, "/docs/api", Direct),
        ev(t15(11, 5, 30), judy, "/docs/api", "download", Direct),
        // M1
        pv(t15(12, 0, 0), mia, "/pricing", Newsletter),
        // L1, K1
        pv(t15(13, 57, 0), liam, "/", Direct),
        pv(t15(13, 59, 30), ken, "/pricing", Direct),
        // A3
        pv(t15(14, 0, 0), alice15, "/docs", Direct),
        pv(t15(14, 1, 0), alice15, "/docs/install", Direct),
    ];
    vec![jan13, jan14, jan15]
}

fn dst_log(site: i64) -> Vec<PendingHit> {
    let pv = |ts, id| {
        hit(
            site,
            ts,
            who(id, "EE", Br::Chrome),
            Kind::Pageview,
            "/",
            None,
            Src::Direct,
        )
    };
    vec![
        pv(utc(2026, 3, 28, 21, 59, 0), 30), // local Mar 28 23:59 +02
        pv(utc(2026, 3, 29, 0, 30, 0), 31),  // local Mar 29 02:30 +02
        pv(utc(2026, 3, 29, 1, 30, 0), 32),  // local Mar 29 04:30 +03
        pv(utc(2026, 3, 29, 20, 59, 0), 33), // local Mar 29 23:59 +03
        pv(utc(2026, 3, 29, 21, 0, 0), 34),  // local Mar 30 00:00 +03
    ]
}

struct Fixture {
    _dir: tempfile::TempDir,
    conn: Connection,
    site: SiteRef,
    dst: SiteRef,
    dropped: usize,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut conn = pagemeter::db::open(&dir.path().join("golden.db")).unwrap();
    let id = sites::create(
        &mut conn,
        "golden",
        &SiteChanges {
            timezone: Some(TZ.into()),
            add_domains: vec!["example.com".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let dst_id = sites::create(
        &mut conn,
        "dst",
        &SiteChanges {
            timezone: Some(TZ.into()),
            add_domains: vec!["dst.example".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let mut rec = Recorder::new();
    let mut dropped = 0;
    let mut last = i64::MIN;
    let mut batches = main_log(id);
    batches.push(dst_log(dst_id));
    for batch in &batches {
        for h in batch {
            assert!(h.ts >= last, "log not in timestamp order at {}", h.ts);
            last = h.ts;
        }
        dropped += rec.record(&conn, batch).unwrap();
    }
    Fixture {
        _dir: dir,
        conn,
        site: SiteRef::new(id, TZ).unwrap(),
        dst: SiteRef::new(dst_id, TZ).unwrap(),
        dropped,
    }
}

// ---------------------------------------------------------------------------
// Query helpers.

fn days(site: &SiteRef, a: Date, b: Date) -> Range {
    Range::for_dates(a, b, &site.tz, i64::MAX).unwrap()
}

fn query(range: Range, compare: Option<Range>, filters: &[&str]) -> Query {
    Query {
        range,
        compare,
        filters: Filter::parse_all(filters).unwrap(),
    }
}

fn jan(d: i8) -> Date {
    date(2026, 1, d)
}

/// [visitors, visits, pageviews, views_per_visit, bounce_rate,
/// visit_duration, events]
type Seven = [Option<f64>; 7];

fn values(c: &mut Check, label: &str, s: &Summary, want: Seven) {
    for (m, w) in Metric::ALL.into_iter().zip(want) {
        c.opt(&format!("{label} {}", m.as_str()), s.get(m).value, w);
    }
}

fn previous(c: &mut Check, label: &str, s: &Summary, want: Seven) {
    for (m, w) in Metric::ALL.into_iter().zip(want) {
        c.opt(
            &format!("{label} {} previous", m.as_str()),
            s.get(m).previous,
            w,
        );
    }
}

fn changes(c: &mut Check, label: &str, s: &Summary, want: Seven) {
    for (m, w) in Metric::ALL.into_iter().zip(want) {
        c.opt(
            &format!("{label} {} change", m.as_str()),
            s.get(m).change,
            w,
        );
    }
}

fn summary(f: &Fixture, q: &Query) -> Summary {
    stats::summary(&f.conn, &f.site, q).unwrap()
}

/// Expected breakdown row: (value, visitors, pageviews, visits).
type Row = (&'static str, i64, i64, Option<i64>);

/// Checks that the non-empty items are exactly `rows` (with share =
/// visitors ÷ `period_visitors`), and that items are ranked by visitors.
fn rows(c: &mut Check, label: &str, b: &Breakdown, period_visitors: f64, want: &[Row]) {
    let got: HashMap<&str, &stats::Item> = b.items.iter().map(|i| (i.value.as_str(), i)).collect();
    let mut got_values: Vec<&str> = got.keys().copied().filter(|v| !v.is_empty()).collect();
    got_values.sort();
    let mut want_values: Vec<&str> = want.iter().map(|r| r.0).collect();
    want_values.sort();
    c.truth(
        &format!("{label} values"),
        got_values == want_values,
        format!("expected {want_values:?}, got {got_values:?}"),
    );
    for &(value, visitors, pageviews, visits) in want {
        let Some(item) = got.get(value) else { continue };
        c.int(
            &format!("{label} [{value}] visitors"),
            item.visitors,
            visitors,
        );
        c.int(
            &format!("{label} [{value}] pageviews"),
            item.pageviews,
            pageviews,
        );
        if let Some(v) = visits {
            c.opt(
                &format!("{label} [{value}] visits"),
                item.visits.map(|x| x as f64),
                Some(v as f64),
            );
        }
        c.num(
            &format!("{label} [{value}] share"),
            item.share,
            visitors as f64 / period_visitors,
        );
    }
    let order: Vec<i64> = b.items.iter().map(|i| i.visitors).collect();
    c.truth(
        &format!("{label} ranked by visitors"),
        order.windows(2).all(|w| w[0] >= w[1]),
        format!("visitor counts in order: {order:?}"),
    );
}

fn breakdown(f: &Fixture, q: &Query, d: Dimension) -> Breakdown {
    stats::breakdown(&f.conn, &f.site, q, d, &BreakdownOptions::default()).unwrap()
}

const N: Option<f64> = None;

fn e(x: f64) -> Option<f64> {
    Some(x)
}

// ---------------------------------------------------------------------------
// Tests.

#[test]
fn recording_drops_reloads_within_ten_seconds() {
    let f = fixture();
    let mut c = Check::default();
    // Alice's `/` after 5 s and Judy's `/docs` after 9 s are reloads;
    // Alice's `/docs` after exactly 10 s is not (the window is "within 10 s").
    c.int("reloads dropped", f.dropped as i64, 2);
    c.finish("recording");
}

#[test]
fn summary_single_day_with_comparison() {
    let f = fixture();
    let mut c = Check::default();
    let s14 = summary(
        &f,
        &query(
            days(&f.site, jan(14), jan(14)),
            Some(days(&f.site, jan(13), jan(13))),
            &[],
        ),
    );
    // Jan 14: visits starting in the day: A1 A2 B1 C1 D1 E1 F1 = 7.
    // Visitors: first visit of each visitor's salt day among them: A1 B1 C1
    //   D1 E1 F1 = 6 (A2 is Alice's second).
    // Page views with ts in the day: A1 5 + A2 1 + B1 1 + C1 1 + D1 3 +
    //   E1 0 + F1 1 (21:50Z; 22:05Z is Jan 15) = 12.
    // Views per visit = 12 / 7.
    // Bounces (1 pv, 0 ev): A2, B1 = 2 → 2/7. C1 has an event; E1 has no pv.
    // Duration over visits with > 1 action: A1 2520, C1 40, D1 180, F1 900
    //   → 3640 / 4 = 910 (A2, B1, E1 are single-action).
    // Events: A1 download, C1 signup, E1 download = 3.
    values(
        &mut c,
        "Jan14",
        &s14,
        [
            e(6.),
            e(7.),
            e(12.),
            e(12. / 7.),
            e(2. / 7.),
            e(910.),
            e(3.),
        ],
    );
    // Jan 13: P20..P25: 6 visitors, 6 visits, 2+1+1+2+1+1 = 8 pv,
    // 8/6 views per visit, bounces P21 P22 P24 P25 = 4/6, duration (300 +
    // 120) / 2 = 210, 0 events.
    previous(
        &mut c,
        "Jan14",
        &s14,
        [e(6.), e(6.), e(8.), e(8. / 6.), e(4. / 6.), e(210.), e(0.)],
    );
    // Relative changes: 6/6-1 = 0; 7/6-1; 12/8-1 = 0.5; (12/7)/(8/6)-1 =
    // 2/7; (2/7)/(4/6)-1 = -4/7; 910/210-1 = 10/3; events: previous 0 → None.
    changes(
        &mut c,
        "Jan14",
        &s14,
        [
            e(0.),
            e(1. / 6.),
            e(0.5),
            e(2. / 7.),
            e(-4. / 7.),
            e(10. / 3.),
            N,
        ],
    );

    let s15 = summary(&f, &query(days(&f.site, jan(15), jan(15)), None, &[]));
    // Jan 15: visits G1 G2 H1 I1 J1 M1 L1 K1 A3 = 9, each its visitor's first
    // of the salt day (G1 on salt day Jan 14, G2 on Jan 15) → 9 visitors.
    // Page views: F1's 22:05Z + G1 1 + G2 1 + H1 2 + I1 1 + J1 2 + M1 1 +
    //   L1 1 + K1 1 + A3 2 = 13.
    // Bounces: G1 G2 I1 M1 L1 K1 = 6 → 6/9.
    // Duration: H1 1260, J1 330, A3 60 → 1650 / 3 = 550.
    // Events: H1 signup, J1 download = 2.
    values(
        &mut c,
        "Jan15",
        &s15,
        [
            e(9.),
            e(9.),
            e(13.),
            e(13. / 9.),
            e(6. / 9.),
            e(550.),
            e(2.),
        ],
    );
    for m in Metric::ALL {
        c.opt(
            &format!("Jan15 {} previous without comparison", m.as_str()),
            s15.get(m).previous,
            None,
        );
    }
    c.finish("summary_single_day_with_comparison");
}

#[test]
fn summary_whole_span_with_comparison() {
    let f = fixture();
    let mut c = Check::default();
    let span = days(&f.site, jan(14), jan(15));
    let prev = days(&f.site, jan(12), jan(13));
    let s = summary(&f, &query(span, Some(prev), &[]));
    // Visitors over several days = sum of daily visitors: 6 + 9 = 15.
    // Visits 7 + 9 = 16; page views 12 + 13 = 25; views per visit 25/16.
    // Bounces 2 + 6 = 8 → 8/16 = 0.5.
    // Duration: A1 2520, C1 40, D1 180, F1 900, H1 1260, J1 330, A3 60 →
    //   5290 / 7.
    // Events 3 + 2 = 5.
    values(
        &mut c,
        "Jan14-15",
        &s,
        [
            e(15.),
            e(16.),
            e(25.),
            e(25. / 16.),
            e(0.5),
            e(5290. / 7.),
            e(5.),
        ],
    );
    // Previous: the two preceding days, Jan 12 (empty) and Jan 13.
    previous(
        &mut c,
        "Jan14-15",
        &s,
        [e(6.), e(6.), e(8.), e(8. / 6.), e(4. / 6.), e(210.), e(0.)],
    );
    // 15/6-1 = 1.5; 16/6-1; 25/8-1 = 2.125; (25/16)/(8/6)-1 = 0.171875;
    // 0.5/(4/6)-1 = -0.25; (5290/7)/210-1; events None (previous 0).
    changes(
        &mut c,
        "Jan14-15",
        &s,
        [
            e(1.5),
            e(10. / 6.),
            e(2.125),
            e(0.171875),
            e(-0.25),
            e(5290. / 7. / 210. - 1.),
            N,
        ],
    );
    c.finish("summary_whole_span_with_comparison");
}

#[test]
fn resolved_periods() {
    let f = fixture();
    let mut c = Check::default();
    let now = Timestamp::from_second(utc(2026, 1, 15, 14, 3, 45)).unwrap();

    // `yesterday` at Jan 15 16:03 local is Jan 14, compared with Jan 13.
    let r = resolve(
        &PeriodSpec::Yesterday,
        CompareMode::Previous,
        &f.site.tz,
        now,
        None,
    )
    .unwrap();
    c.truth(
        "yesterday range",
        r.current == days(&f.site, jan(14), jan(14)),
        format!("{:?}", r.current),
    );
    c.truth(
        "yesterday comparison",
        r.compare == Some(days(&f.site, jan(13), jan(13))),
        format!("{:?}", r.compare),
    );
    let s = summary(&f, &query(r.current, r.compare, &[]));
    c.num("yesterday visitors", s.visitors.value, 6.);
    c.num("yesterday visitors previous", s.visitors.previous, 6.);

    // `today` = Jan 15 so far (cutoff now + 1 s = 14:03:46Z); all of Jan 15's
    // hits are before it, so the values are Jan 15's.
    // The comparison is Jan 14 cut off after the same elapsed time:
    // Jan 13 22:00Z + (14:03:46Z - Jan 14 22:00Z) = Jan 14 14:03:46Z, so it
    // holds A1 A2 B1 C1 D1 E1 (F1 starts 21:50Z): 6 visits, 5 visitors,
    // 5+1+1+1+3 = 11 page views, 3 events, bounces A2 B1 = 2/6, duration
    // (2520 + 40 + 180) / 3.
    let r = resolve(
        &PeriodSpec::Today,
        CompareMode::Previous,
        &f.site.tz,
        now,
        None,
    )
    .unwrap();
    let s = summary(&f, &query(r.current, r.compare, &[]));
    values(
        &mut c,
        "today",
        &s,
        [
            e(9.),
            e(9.),
            e(13.),
            e(13. / 9.),
            e(6. / 9.),
            e(550.),
            e(2.),
        ],
    );
    previous(
        &mut c,
        "today",
        &s,
        [
            e(5.),
            e(6.),
            e(11.),
            e(11. / 6.),
            e(2. / 6.),
            e(2740. / 3.),
            e(3.),
        ],
    );
    // 9/5-1 = 0.8; 9/6-1 = 0.5; 13/11-1; ...; (6/9)/(2/6)-1 = 1;
    // 550/(2740/3)-1; 2/3-1.
    changes(
        &mut c,
        "today",
        &s,
        [
            e(0.8),
            e(0.5),
            e(2. / 11.),
            e((13. / 9.) / (11. / 6.) - 1.),
            e(1.),
            e(1650. / 2740. - 1.),
            e(-1. / 3.),
        ],
    );
    c.finish("resolved_periods");
}

#[test]
fn daily_time_series_with_comparison() {
    let f = fixture();
    let mut c = Check::default();
    let metrics = [
        Metric::Visitors,
        Metric::Visits,
        Metric::Pageviews,
        Metric::BounceRate,
        Metric::VisitDuration,
        Metric::Events,
    ];
    let q = query(
        days(&f.site, jan(14), jan(15)),
        Some(days(&f.site, jan(12), jan(13))),
        &[],
    );
    let ts = stats::timeseries(&f.conn, &f.site, &q, &metrics, Granularity::Day).unwrap();
    c.int("daily buckets", ts.points.len() as i64, 2);
    if ts.points.len() == 2 {
        let (p0, p1) = (&ts.points[0], &ts.points[1]);
        c.text("day 0 label", &p0.label, "2026-01-14");
        c.text("day 1 label", &p1.label, "2026-01-15");
        // Local midnights: Jan 13 22:00Z, Jan 14 22:00Z, Jan 15 22:00Z.
        c.int("day 0 start", p0.start, utc(2026, 1, 13, 22, 0, 0));
        c.int("day 0 end", p0.end, utc(2026, 1, 14, 22, 0, 0));
        c.int("day 1 end", p1.end, utc(2026, 1, 15, 22, 0, 0));
        let v = |p: &stats::Point, k: &str| p.values.get(k).copied().flatten();
        // Same numbers as the single-day summaries.
        for (k, w) in [
            ("visitors", 6.),
            ("visits", 7.),
            ("pageviews", 12.),
            ("bounce_rate", 2. / 7.),
            ("visit_duration", 910.),
            ("events", 3.),
        ] {
            c.num(&format!("day 0 {k}"), v(p0, k), w);
        }
        for (k, w) in [
            ("visitors", 9.),
            ("visits", 9.),
            ("pageviews", 13.),
            ("bounce_rate", 6. / 9.),
            ("visit_duration", 550.),
            ("events", 2.),
        ] {
            c.num(&format!("day 1 {k}"), v(p1, k), w);
        }
        // Aligned comparison: Jan 14 ↔ Jan 12 (empty, zeroes), Jan 15 ↔ Jan 13.
        c.text(
            "day 0 previous label",
            p0.previous_label.as_deref().unwrap_or("-"),
            "2026-01-12",
        );
        c.text(
            "day 1 previous label",
            p1.previous_label.as_deref().unwrap_or("-"),
            "2026-01-13",
        );
        let pv = |p: &stats::Point, k: &str| {
            p.previous
                .as_ref()
                .and_then(|m| m.get(k).copied().flatten())
        };
        for k in ["visitors", "visits", "pageviews", "events"] {
            c.num(&format!("day 0 previous {k}"), pv(p0, k), 0.);
        }
        for (k, w) in [
            ("visitors", 6.),
            ("visits", 6.),
            ("pageviews", 8.),
            ("bounce_rate", 4. / 6.),
            ("visit_duration", 210.),
            ("events", 0.),
        ] {
            c.num(&format!("day 1 previous {k}"), pv(p1, k), w);
        }
    }
    c.finish("daily_time_series_with_comparison");
}

#[test]
fn hourly_time_series() {
    let f = fixture();
    let mut c = Check::default();
    let q = query(days(&f.site, jan(15), jan(15)), None, &[]);
    let ts = stats::timeseries(
        &f.conn,
        &f.site,
        &q,
        &[
            Metric::Visitors,
            Metric::Visits,
            Metric::Pageviews,
            Metric::Events,
        ],
        Granularity::Hour,
    )
    .unwrap();
    // A 24-hour day: local hour h starts at Jan 14 22:00Z + h h.
    c.int("Jan 15 hourly buckets", ts.points.len() as i64, 24);
    // Local hour → (visitors, visits, pageviews, events), from the UTC times + 2 h:
    //  0: F1's 22:05Z pv (visit started Jan 14) → (0, 0, 1, 0)
    //  1: G1 23:50Z → (1, 1, 1, 0)
    //  2: G2 00:10Z → (1, 1, 1, 0)
    // 11: H1 09:00, 09:20 pv + 09:21 ev → (1, 1, 2, 1)
    // 12: I1 → (1, 1, 1, 0)
    // 13: J1 11:00, 11:05 pv + 11:05:30 ev → (1, 1, 2, 1)
    // 14: M1 → (1, 1, 1, 0)
    // 15: L1 13:57, K1 13:59:30 → (2, 2, 2, 0)
    // 16: A3 14:00, 14:01 → (1, 1, 2, 0)
    // others: zeroes. Totals 9 visitors, 9 visits, 13 pv, 2 events.
    let mut want: [(f64, f64, f64, f64); 24] = [(0., 0., 0., 0.); 24];
    want[0] = (0., 0., 1., 0.);
    want[1] = (1., 1., 1., 0.);
    want[2] = (1., 1., 1., 0.);
    want[11] = (1., 1., 2., 1.);
    want[12] = (1., 1., 1., 0.);
    want[13] = (1., 1., 2., 1.);
    want[14] = (1., 1., 1., 0.);
    want[15] = (2., 2., 2., 0.);
    want[16] = (1., 1., 2., 0.);
    let base = utc(2026, 1, 14, 22, 0, 0);
    for (h, p) in ts.points.iter().enumerate().take(24) {
        c.int(&format!("hour {h} start"), p.start, base + h as i64 * 3600);
        let v = |k: &str| p.values.get(k).copied().flatten();
        let (vi, vs, pv, ev) = want[h];
        c.num(&format!("hour {h} visitors"), v("visitors"), vi);
        c.num(&format!("hour {h} visits"), v("visits"), vs);
        c.num(&format!("hour {h} pageviews"), v("pageviews"), pv);
        c.num(&format!("hour {h} events"), v("events"), ev);
    }
    if let Some(p) = ts.points.first() {
        c.text("hour 0 label", &p.label, "2026-01-15T00:00:00+02:00");
    }
    c.finish("hourly_time_series");
}

#[test]
fn dst_day_has_23_hourly_buckets() {
    let f = fixture();
    let mut c = Check::default();
    let site = &f.dst;
    let r = Range::for_dates(date(2026, 3, 29), date(2026, 3, 29), &site.tz, i64::MAX).unwrap();
    let q = Query {
        range: r,
        compare: None,
        filters: vec![],
    };
    let ts = stats::timeseries(
        &f.conn,
        site,
        &q,
        &[Metric::Pageviews, Metric::Visitors],
        Granularity::Hour,
    )
    .unwrap();
    // Mar 29 local = [Mar 28 22:00Z, Mar 29 21:00Z): 23 hours. Buckets:
    // 00:00+02 (22Z), 01:00+02 (23Z), 02:00+02 (00Z), then 04:00+03 (01Z)
    // … 23:00+03 (20Z): 3 + 20 = 23. Local 03:00 doesn't exist.
    c.int("DST day hourly buckets", ts.points.len() as i64, 23);
    // Page views: 00:30Z → bucket 2 (02:30+02), 01:30Z → bucket 3
    // (04:30+03), 20:59Z → bucket 22 (23:59+03). 21:59Z Mar 28 and 21:00Z
    // Mar 29 are outside the day.
    let expect = [
        (
            0,
            "2026-03-29T00:00:00+02:00",
            utc(2026, 3, 28, 22, 0, 0),
            0.,
        ),
        (
            2,
            "2026-03-29T02:00:00+02:00",
            utc(2026, 3, 29, 0, 0, 0),
            1.,
        ),
        (
            3,
            "2026-03-29T04:00:00+03:00",
            utc(2026, 3, 29, 1, 0, 0),
            1.,
        ),
        (
            22,
            "2026-03-29T23:00:00+03:00",
            utc(2026, 3, 29, 20, 0, 0),
            1.,
        ),
    ];
    for (i, label, start, pv) in expect {
        if let Some(p) = ts.points.get(i) {
            c.text(&format!("DST bucket {i} label"), &p.label, label);
            c.int(&format!("DST bucket {i} start"), p.start, start);
            c.int(&format!("DST bucket {i} end"), p.end, start + 3600);
            c.num(
                &format!("DST bucket {i} pageviews"),
                p.values.get("pageviews").copied().flatten(),
                pv,
            );
            c.num(
                &format!("DST bucket {i} visitors"),
                p.values.get("visitors").copied().flatten(),
                pv,
            );
        }
    }
    let total: f64 = ts
        .points
        .iter()
        .filter_map(|p| p.values.get("pageviews").copied().flatten())
        .sum();
    c.num("DST day hourly pageviews total", Some(total), 3.);
    let s = stats::summary(&f.conn, site, &q).unwrap();
    c.num("DST day pageviews", s.pageviews.value, 3.);
    c.num("DST day visitors", s.visitors.value, 3.);

    // Daily Mar 28–30: lengths 24 h, 23 h, 24 h; one, three and one page views.
    let r = Range::for_dates(date(2026, 3, 28), date(2026, 3, 30), &site.tz, i64::MAX).unwrap();
    let q = Query {
        range: r,
        compare: None,
        filters: vec![],
    };
    let ts = stats::timeseries(&f.conn, site, &q, &[Metric::Pageviews], Granularity::Day).unwrap();
    c.int("DST daily buckets", ts.points.len() as i64, 3);
    let expect = [
        (
            "2026-03-28",
            utc(2026, 3, 27, 22, 0, 0),
            utc(2026, 3, 28, 22, 0, 0),
            1.,
        ),
        (
            "2026-03-29",
            utc(2026, 3, 28, 22, 0, 0),
            utc(2026, 3, 29, 21, 0, 0),
            3.,
        ),
        (
            "2026-03-30",
            utc(2026, 3, 29, 21, 0, 0),
            utc(2026, 3, 30, 21, 0, 0),
            1.,
        ),
    ];
    for (p, (label, start, end, pv)) in ts.points.iter().zip(expect) {
        c.text(&format!("DST day {label} label"), &p.label, label);
        c.int(&format!("DST day {label} start"), p.start, start);
        c.int(&format!("DST day {label} end"), p.end, end);
        c.num(
            &format!("DST day {label} pageviews"),
            p.values.get("pageviews").copied().flatten(),
            pv,
        );
    }
    c.finish("dst_day_has_23_hourly_buckets");
}

#[test]
fn breakdowns() {
    let f = fixture();
    let mut c = Check::default();
    let q = query(days(&f.site, jan(14), jan(15)), None, &[]);
    // Period visitors: 15 (shares are visitors ÷ 15).
    let pv_total = 15.;

    // Pages (hit-level). Page views per path; visitors = (salt day, visitor)
    // pairs that viewed the path (once per day and page):
    //   /             pv A1 H1 F1 L1 = 4;                visitors Alice, Heidi, Frank, Liam = 4
    //   /docs         pv A1 ×2, A2, D1, G1, J1, A3 = 7; visitors Alice (A1+A2 once), Dave, Grace(14), Judy, Alice(15) = 5
    //   /docs/install pv A1 D1 I1 A3 = 4;               visitors Alice, Dave, Ivan, Alice(15) = 4
    //   /docs/api     pv B1 G2 J1 = 3;                  visitors Bob, Grace(15), Judy = 3
    //   /pricing      pv A1 D1 H1 M1 K1 = 5;            visitors 5
    //   /blog/launch  pv C1 F1 = 2;                     visitors 2
    // (Eve's event on `/` is not a page view.)
    let b = breakdown(&f, &q, Dimension::Page);
    rows(
        &mut c,
        "page",
        &b,
        pv_total,
        &[
            ("/docs", 5, 7, None),
            ("/pricing", 5, 5, None),
            ("/", 4, 4, None),
            ("/docs/install", 4, 4, None),
            ("/docs/api", 3, 3, None),
            ("/blog/launch", 2, 2, None),
        ],
    );
    c.int("page total", b.total, 6);
    c.opt("page breakdown visitors", b.visitors, Some(15.));

    // Entry pages (visit-level): first page view of each visit; page views
    // are all page views of those visits.
    //   /             A1 F1 H1 L1 → 4 visits, 4 visitors, pv 5+2+2+1 = 10
    //   /docs         A2 G1 J1 A3 → 4 visits, 4 visitors, pv 1+1+2+2 = 6
    //   /pricing      D1 M1 K1    → 3, 3, pv 3+1+1 = 5
    //   /docs/api     B1 G2       → 2, 2, pv 2
    //   /blog/launch  C1          → 1, 1, pv 1
    //   /docs/install I1          → 1, 1, pv 1
    // E1 (event only) has no entry page.
    let b = breakdown(&f, &q, Dimension::EntryPage);
    rows(
        &mut c,
        "entry_page",
        &b,
        pv_total,
        &[
            ("/", 4, 10, Some(4)),
            ("/docs", 4, 6, Some(4)),
            ("/pricing", 3, 5, Some(3)),
            ("/docs/api", 2, 2, Some(2)),
            ("/blog/launch", 1, 1, Some(1)),
            ("/docs/install", 1, 1, Some(1)),
        ],
    );
    unknown_is_eve(&mut c, "entry_page", &b);

    // Exit pages: last page view of each visit.
    //   /pricing      A1 H1 M1 K1 → 4, 4, pv 5+2+1+1 = 9
    //   /docs/install D1 I1 A3    → 3, 3, pv 3+1+2 = 6
    //   /docs/api     B1 G2 J1    → 3, 3, pv 1+1+2 = 4
    //   /blog/launch  C1 F1       → 2, 2, pv 1+2 = 3
    //   /docs         A2 G1       → 2, 2, pv 2
    //   /             L1          → 1, 1, pv 1
    let b = breakdown(&f, &q, Dimension::ExitPage);
    rows(
        &mut c,
        "exit_page",
        &b,
        pv_total,
        &[
            ("/pricing", 4, 9, Some(4)),
            ("/docs/install", 3, 6, Some(3)),
            ("/docs/api", 3, 4, Some(3)),
            ("/blog/launch", 2, 3, Some(2)),
            ("/docs", 2, 2, Some(2)),
            ("/", 1, 1, Some(1)),
        ],
    );
    unknown_is_eve(&mut c, "exit_page", &b);

    // Channels. Alice counts once under direct (A1) and once under search
    // (A2): once per day and value.
    //   direct   A1 E1 G1 G2 L1 K1 A3 → 7 visitors, 7 visits, pv 5+0+1+1+1+1+2 = 11
    //   search   A2 B1 H1 I1          → 4, 4, pv 1+1+2+1 = 5
    //   campaign D1 J1 M1             → 3, 3, pv 3+2+1 = 6
    //   social   C1                   → 1, 1, pv 1
    //   website  F1                   → 1, 1, pv 2 (both of Frank's views,
    //            attributed to the visit's first-hit source)
    let b = breakdown(&f, &q, Dimension::Channel);
    rows(
        &mut c,
        "channel",
        &b,
        pv_total,
        &[
            ("direct", 7, 11, Some(7)),
            ("search", 4, 5, Some(4)),
            ("campaign", 3, 6, Some(3)),
            ("social", 1, 1, Some(1)),
            ("website", 1, 2, Some(1)),
        ],
    );
    if let Some(first) = b.items.first() {
        c.text("channel top", &first.value, "direct");
        c.text(
            "channel top label",
            first.label.as_deref().unwrap_or(""),
            "Direct",
        );
    }

    // Sources, with the comparison Jan 12–13 (Direct 1, Google 2, Hacker News 3).
    let qc = query(
        days(&f.site, jan(14), jan(15)),
        Some(days(&f.site, jan(12), jan(13))),
        &[],
    );
    let b = breakdown(&f, &qc, Dimension::Source);
    rows(
        &mut c,
        "source",
        &b,
        pv_total,
        &[
            ("Direct", 7, 11, Some(7)),
            ("Google", 4, 5, Some(4)),
            ("newsletter", 3, 6, Some(3)),
            ("Hacker News", 1, 1, Some(1)),
            ("blog.example.org", 1, 2, Some(1)),
        ],
    );
    let by: HashMap<&str, &stats::Item> = b.items.iter().map(|i| (i.value.as_str(), i)).collect();
    // change = visitors / previous - 1: Direct 7/1-1 = 6, Google 4/2-1 = 1,
    // Hacker News 1/3-1 = -2/3; newcomers have no relative change.
    for (v, prev, change) in [
        ("Direct", 1, Some(6.)),
        ("Google", 2, Some(1.)),
        ("Hacker News", 3, Some(-2. / 3.)),
        ("newsletter", 0, None),
        ("blog.example.org", 0, None),
    ] {
        if let Some(i) = by.get(v) {
            c.int(
                &format!("source [{v}] previous visitors"),
                i.previous_visitors.unwrap_or(0),
                prev,
            );
            c.opt(&format!("source [{v}] change"), i.change, change);
        }
    }

    // Countries:
    //   EE A1 A2 C1 E1 F1 H1 J1 L1 A3 → visits 9, visitors 8 (Alice once),
    //      pv 5+1+1+0+2+2+2+1+2 = 16
    //   FI B1 D1 G1 G2 I1 M1 K1 → visits 7, visitors 7, pv 1+3+1+1+1+1+1 = 9
    let b = breakdown(&f, &q, Dimension::Country);
    rows(
        &mut c,
        "country",
        &b,
        pv_total,
        &[("EE", 8, 16, Some(9)), ("FI", 7, 9, Some(7))],
    );

    // Browsers:
    //   Chrome  A1 A2 C1 D1 F1 H1 I1 M1 L1 A3 → visits 10, visitors 9,
    //           pv 5+1+1+3+2+2+1+1+1+2 = 19
    //   Firefox B1 E1 G1 G2 J1 K1 → visits 6, visitors 6, pv 1+0+1+1+2+1 = 6
    let b = breakdown(&f, &q, Dimension::Browser);
    rows(
        &mut c,
        "browser",
        &b,
        pv_total,
        &[("Chrome", 9, 19, Some(10)), ("Firefox", 6, 6, Some(6))],
    );

    // Events (pageviews = number of events):
    //   download A1 E1 J1 → 3 events, 3 visitors
    //   signup   C1 H1    → 2 events, 2 visitors
    let b = breakdown(&f, &q, Dimension::Event);
    rows(
        &mut c,
        "event",
        &b,
        pv_total,
        &[("download", 3, 3, None), ("signup", 2, 2, None)],
    );
    if let Some(first) = b.items.first() {
        c.text("event top", &first.value, "download");
    }
    c.finish("breakdowns");
}

/// An "unknown" entry/exit item may exist only for Eve's event-only visit.
fn unknown_is_eve(c: &mut Check, label: &str, b: &Breakdown) {
    if let Some(i) = b.items.iter().find(|i| i.value.is_empty()) {
        c.int(&format!("{label} [unknown] visitors"), i.visitors, 1);
        c.int(&format!("{label} [unknown] pageviews"), i.pageviews, 0);
    }
}

#[test]
fn filters() {
    let f = fixture();
    let mut c = Check::default();
    let span = days(&f.site, jan(14), jan(15));
    let run = |filters: &[&str], range: Range| {
        stats::summary(&f.conn, &f.site, &query(range, None, filters)).unwrap()
    };

    // page:is:/pricing — visits that include a /pricing hit: A1 D1 H1 M1 K1.
    // Visitors 5 (one per visitor). Page views = hits on /pricing = 5;
    // events on /pricing: H1 signup = 1. Bounces M1 K1 = 2/5. Duration over
    // A1 2520, D1 180, H1 1260 (whole visits) = 3960/3 = 1320. Views per
    // visit 5/5.
    let s = run(&["page:is:/pricing"], span);
    values(
        &mut c,
        "page:is:/pricing",
        &s,
        [e(5.), e(5.), e(5.), e(1.), e(0.4), e(1320.), e(1.)],
    );

    // page:is:/ — an event on a page matches the page filter too, so Eve's
    // event-only visit E1 (download on `/`) is included. Visits A1 E1 F1 H1
    // L1 = 5, by five distinct visitors (exact for one filter value). Page
    // views on `/`: A1 H1 F1 L1 = 4; events on `/`: E1 = 1. Bounces: L1 only
    // (E1 has no page view) = 1/5. Duration: A1 2520, F1 900, H1 1260 →
    // 4680/3 = 1560 (E1, L1 single-action).
    let s = run(&["page:is:/"], span);
    values(
        &mut c,
        "page:is:/",
        &s,
        [e(5.), e(5.), e(4.), e(4. / 5.), e(0.2), e(1560.), e(1.)],
    );

    // page:is:/docs on Jan 14 only: visits A1 A2 D1; visitors Alice, Dave =
    // 2; pv A1 2 + A2 1 + D1 1 = 4; no events on /docs; bounce A2 = 1/3;
    // duration (2520 + 180) / 2 = 1350.
    let s = run(&["page:is:/docs"], days(&f.site, jan(14), jan(14)));
    values(
        &mut c,
        "Jan14 page:is:/docs",
        &s,
        [e(2.), e(3.), e(4.), e(4. / 3.), e(1. / 3.), e(1350.), e(0.)],
    );

    // country:is:FI — B1 D1 G1 G2 I1 M1 K1: 7 visitors, 7 visits, pv 9,
    // 0 events, bounces 6/7 (all but D1), duration D1 180.
    let s = run(&["country:is:FI"], span);
    values(
        &mut c,
        "country:is:FI",
        &s,
        [e(7.), e(7.), e(9.), e(9. / 7.), e(6. / 7.), e(180.), e(0.)],
    );
    // Country `is` ignores case.
    let s = run(&["country:is:fi"], span);
    c.num("country:is:fi visitors", s.visitors.value, 7.);

    // source:is_not:Google — all but A2 B1 H1 I1: 12 visits; visitors =
    // first-of-day visits among them (A1 C1 D1 E1 F1 G1 G2 J1 M1 L1 K1 A3)
    // = 12; pv 25 - 5 = 20; events 5 - 1 (H1) = 4; bounces 8 - 3 (A2 B1 I1)
    // = 5/12; duration (5290 - 1260) / 6 = 4030/6.
    let s = run(&["source:is_not:Google"], span);
    values(
        &mut c,
        "source:is_not:Google",
        &s,
        [
            e(12.),
            e(12.),
            e(20.),
            e(20. / 12.),
            e(5. / 12.),
            e(4030. / 6.),
            e(4.),
        ],
    );

    // page:contains:DOCS (case-insensitive) → /docs, /docs/install,
    // /docs/api. Hits: pv 7 + 4 + 3 = 14; events on them: A1 download
    // (/docs/install), J1 download (/docs/api) = 2. Visits with a matching
    // hit: A1 A2 B1 D1 G1 G2 I1 J1 A3 = 9. Bounces A2 B1 G1 G2 I1 = 5/9.
    // Duration A1 2520, D1 180, J1 330, A3 60 → 3090/4 = 772.5.
    // Visitors: the stats module doc says that when a filter matches
    // several pages a visitor counts once per matched page, i.e. the page
    // breakdown's 5 + 4 + 3 = 12 (distinct visitor IDs per §3 would be 8:
    // Alice, Bob, Dave, Grace×2, Ivan, Judy, Alice(15)).
    let s = run(&["page:contains:DOCS"], span);
    values(
        &mut c,
        "page:contains:DOCS",
        &s,
        [
            e(12.),
            e(9.),
            e(14.),
            e(14. / 9.),
            e(5. / 9.),
            e(772.5),
            e(2.),
        ],
    );

    // page:is:/docs/* → /docs/install, /docs/api (not /docs). pv 4 + 3 = 7,
    // events 2 (same two downloads); visits A1 B1 D1 G2 I1 J1 A3 = 7;
    // visitors 4 + 3 = 7 (nobody viewed both, so also exact); bounces B1 G2
    // I1 = 3/7; duration (2520 + 180 + 330 + 60) / 4 = 772.5.
    let s = run(&["page:is:/docs/*"], span);
    values(
        &mut c,
        "page:is:/docs/*",
        &s,
        [e(7.), e(7.), e(7.), e(1.), e(3. / 7.), e(772.5), e(2.)],
    );

    // AND: country:is:EE + page:is:/docs → EE visits with a /docs hit: A1 A2
    // J1 A3 (G1 and D1 are FI). Visitors Alice, Judy, Alice(15) = 3; pv on
    // /docs: 2 + 1 + 1 + 1 = 5; 0 events; bounce A2 = 1/4; duration (2520 +
    // 330 + 60) / 3 = 970.
    let s = run(&["country:is:EE", "page:is:/docs"], span);
    values(
        &mut c,
        "EE AND /docs",
        &s,
        [e(3.), e(4.), e(5.), e(5. / 4.), e(0.25), e(970.), e(0.)],
    );

    // OR: source:is:Google|newsletter → A2 B1 H1 I1 + D1 J1 M1 = 7 visits,
    // each the visitor's first of the day with that source → 7 visitors;
    // pv 1+1+2+1 + 3+2+1 = 11; events H1 + J1 = 2; bounces A2 B1 I1 M1 = 4/7;
    // duration (1260 + 180 + 330) / 3 = 590.
    let s = run(&["source:is:Google|newsletter"], span);
    values(
        &mut c,
        "Google OR newsletter",
        &s,
        [
            e(7.),
            e(7.),
            e(11.),
            e(11. / 7.),
            e(4. / 7.),
            e(590.),
            e(2.),
        ],
    );
    // Repeating the dimension and op is the same OR.
    let s = run(&["source:is:Google", "source:is:newsletter"], span);
    c.num("Google, newsletter (repeated) visits", s.visits.value, 7.);

    // event:is:download → events of that name (A1, E1, J1 = 3) and the page
    // views of the visits that sent it (A1 5 + E1 0 + J1 2 = 7). Visits A1 E1
    // J1 = 3, visitors 3; no bounces (E1 has no page view, A1/J1 several);
    // duration (2520 + 330) / 2 = 1425 (E1 is a single action).
    let s = run(&["event:is:download"], span);
    values(
        &mut c,
        "event:is:download",
        &s,
        [e(3.), e(3.), e(7.), e(7. / 3.), e(0.), e(1425.), e(3.)],
    );

    // A filtered breakdown: entry pages of FI visits: /pricing (D1, M1, K1)
    // 3; /docs (G1) 1; /docs/api (B1, G2) 2; /docs/install (I1) 1. Share of
    // the filtered period's 7 visitors.
    let b = stats::breakdown(
        &f.conn,
        &f.site,
        &query(span, None, &["country:is:FI"]),
        Dimension::EntryPage,
        &BreakdownOptions::default(),
    )
    .unwrap();
    rows(
        &mut c,
        "FI entry_page",
        &b,
        7.,
        &[
            ("/pricing", 3, 5, Some(3)),
            ("/docs/api", 2, 2, Some(2)),
            ("/docs", 1, 1, Some(1)),
            ("/docs/install", 1, 1, Some(1)),
        ],
    );
    c.finish("filters");
}

#[test]
fn trending_sources() {
    let f = fixture();
    let mut c = Check::default();
    let q = query(
        days(&f.site, jan(14), jan(15)),
        Some(days(&f.site, jan(12), jan(13))),
        &[],
    );
    let t = stats::trending(&f.conn, &f.site, &q, Dimension::Source, 10).unwrap();
    // Source visitors now / before: Direct 7/1, Google 4/2, newsletter 3/0,
    // Hacker News 1/3, blog.example.org 1/0. The threshold isn't given by
    // the spec; with ~15 visitors it is its floor of 3, so
    // blog.example.org (1 and 0, both under 3) is left out, while Hacker
    // News (3 before) and newsletter (3 now) stay.
    c.int("trending min_visitors", t.min_visitors, 3);
    let show = |v: &[stats::TrendItem]| -> Vec<(String, i64, i64, i64)> {
        v.iter()
            .map(|i| (i.value.clone(), i.visitors, i.previous_visitors, i.change))
            .collect()
    };
    // Risers, biggest first: Direct +6 (rel 6.0), Google +2 (rel 1.0).
    let risers = show(&t.risers);
    c.truth(
        "risers",
        risers == vec![("Direct".into(), 7, 1, 6), ("Google".into(), 4, 2, 2)],
        format!("got {risers:?}"),
    );
    if t.risers.len() == 2 {
        c.opt(
            "riser Direct relative",
            t.risers[0].relative_change,
            Some(6.),
        );
        c.opt(
            "riser Google relative",
            t.risers[1].relative_change,
            Some(1.),
        );
    }
    // Fallers: Hacker News 1 vs 3 → -2 (rel -2/3).
    let fallers = show(&t.fallers);
    c.truth(
        "fallers",
        fallers == vec![("Hacker News".into(), 1, 3, -2)],
        format!("got {fallers:?}"),
    );
    if let Some(i) = t.fallers.first() {
        c.opt("faller relative", i.relative_change, Some(-2. / 3.));
    }
    // Newcomers: newsletter 3 vs 0 (blog.example.org is under the threshold).
    let newcomers = show(&t.newcomers);
    c.truth(
        "newcomers",
        newcomers == vec![("newsletter".into(), 3, 0, 3)],
        format!("got {newcomers:?}"),
    );
    if let Some(i) = t.newcomers.first() {
        c.opt("newcomer relative", i.relative_change, None);
    }
    c.finish("trending_sources");
}

#[test]
fn realtime() {
    let f = fixture();
    let mut c = Check::default();
    let id = f.site.id;
    // now = Jan 15 14:03:45Z. Last 5 minutes (from 13:58:45): K1 13:59:30,
    // A3 14:00 and 14:01 → 2 visits. L1 (13:57:00) is 6¾ minutes old.
    let now = utc(2026, 1, 15, 14, 3, 45);
    c.int(
        "live visitors at 14:03:45",
        stats::live_visitors(&f.conn, id, now).unwrap(),
        2,
    );
    // From 14:00:45: only A3's 14:01 → 1. From 14:02:30: nothing → 0.
    c.int(
        "live visitors at 14:05:45",
        stats::live_visitors(&f.conn, id, utc(2026, 1, 15, 14, 5, 45)).unwrap(),
        1,
    );
    c.int(
        "live visitors at 14:07:30",
        stats::live_visitors(&f.conn, id, utc(2026, 1, 15, 14, 7, 30)).unwrap(),
        0,
    );

    let rt = stats::realtime(&f.conn, id, now, 3).unwrap();
    c.int("realtime live visitors", rt.live_visitors, 2);
    // 30 minutes, oldest first, the last the current minute 14:03. Index i is
    // minute 14:03 - (29 - i): 13:57 → 23 (L1), 13:59 → 25 (K1), 14:00 → 26,
    // 14:01 → 27 (A3). (now is 45 s into its minute, so minutes counted back
    // from now give the same slots.)
    let mut want = vec![0i64; 30];
    want[23] = 1;
    want[25] = 1;
    want[26] = 1;
    want[27] = 1;
    c.truth(
        "pageviews per minute",
        rt.pageviews_per_minute == want,
        format!("expected {want:?}, got {:?}", rt.pageviews_per_minute),
    );
    // Feed of the last 3 hits: A3 /docs/install (165 s), A3 /docs (225 s),
    // K1 /pricing (255 s).
    let mut feed: Vec<(String, i64, String, Option<String>, &str)> = rt
        .feed
        .unwrap_or_default()
        .into_iter()
        .map(|i| (i.path, i.seconds_ago, i.source, i.country, i.device))
        .collect();
    feed.sort_by_key(|i| i.1);
    let want_feed = vec![
        (
            "/docs/install".to_string(),
            165,
            "Direct".to_string(),
            Some("EE".to_string()),
            "desktop",
        ),
        (
            "/docs".to_string(),
            225,
            "Direct".to_string(),
            Some("EE".to_string()),
            "desktop",
        ),
        (
            "/pricing".to_string(),
            255,
            "Direct".to_string(),
            Some("FI".to_string()),
            "laptop",
        ),
    ];
    c.truth(
        "feed",
        feed == want_feed,
        format!("expected {want_feed:?}, got {feed:?}"),
    );
    c.finish("realtime");
}
