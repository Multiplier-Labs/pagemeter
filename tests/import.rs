// SPDX-License-Identifier: MIT OR Apache-2.0

//! Import (SPEC §13.2): exact round trips of exports, raw history, users,
//! idempotency and resuming.

use std::io::Write;

use pagemeter::classify::{Channel, Source};
use pagemeter::export::{Format, export};
use pagemeter::model::{Device, Kind, PendingHit};
use pagemeter::record::Recorder;
use pagemeter::sites::{self, SiteChanges};
use pagemeter::stats::filter::Dimension;
use pagemeter::stats::period::Range;
use pagemeter::stats::{self, BreakdownOptions, Query, SiteRef};
use rusqlite::Connection;

/// 2026-01-12 00:00 UTC (a Monday).
const DAY0: i64 = 1_768_176_000;

fn new_db(dir: &tempfile::TempDir, name: &str) -> (Connection, sites::Site) {
    let conn = pagemeter::db::open(&dir.path().join(name)).unwrap();
    sites::create(
        &conn,
        "imp",
        &SiteChanges {
            timezone: Some("Europe/Tallinn".into()),
            add_domains: vec!["imp.example".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let site = sites::find(&conn, "imp").unwrap().unwrap();
    (conn, site)
}

fn hit(
    site: i64,
    ts: i64,
    visitor: u8,
    kind: Kind,
    path: &str,
    src: (Channel, &str),
    country: &str,
) -> PendingHit {
    PendingHit {
        site_id: site,
        ts,
        epoch: ts.div_euclid(86_400),
        visitor: [visitor; 16],
        kind,
        path: path.into(),
        title: Some(format!("Title {path}")),
        event: (kind == Kind::Event).then(|| "signup".to_string()),
        source: Source {
            channel: src.0,
            name: src.1.into(),
        },
        referrer: (src.0 == Channel::Search).then(|| "https://www.google.com/".to_string()),
        campaign: Default::default(),
        ua: pagemeter::ua::UaInfo {
            browser: if visitor.is_multiple_of(2) {
                "Firefox"
            } else {
                "Chrome"
            }
            .into(),
            browser_version: Some("133".into()),
            system: "Linux".into(),
            system_version: None,
        },
        device: if visitor.is_multiple_of(3) {
            Device::Phone
        } else {
            Device::Laptop
        },
        width: Some(if visitor.is_multiple_of(3) { 390 } else { 1400 }),
        country: Some(country.into()),
        region: None,
        language: Some("en".into()),
    }
}

/// Three days, several visitors with repeat visits, events and reloads.
fn seed(conn: &Connection, site: i64) {
    let mut rec = Recorder::new();
    let mut hits = Vec::new();
    for d in 0..3i64 {
        let t = DAY0 + d * 86_400 + 8 * 3600;
        for v in 1..=12u8 {
            let base = t + i64::from(v) * 300;
            let src = if v.is_multiple_of(2) {
                (Channel::Search, "Google")
            } else {
                (Channel::Direct, "Direct")
            };
            let country = if v.is_multiple_of(4) { "EE" } else { "FI" };
            hits.push(hit(site, base, v, Kind::Pageview, "/", src, country));
            hits.push(hit(
                site,
                base + 60,
                v,
                Kind::Pageview,
                &format!("/docs/{}", v % 3),
                src,
                country,
            ));
            if v.is_multiple_of(5) {
                hits.push(hit(
                    site,
                    base + 90,
                    v,
                    Kind::Event,
                    "/docs/0",
                    src,
                    country,
                ));
            }
            // A stored path longer than the raw-input limit of 2,000
            // characters (it was percent-encoded on the way in).
            if v == 7 {
                let mut h = hit(
                    site,
                    base + 120,
                    v,
                    Kind::Pageview,
                    &format!("/long/{}", "%C3%A4".repeat(400)),
                    src,
                    country,
                );
                h.title = Some("Long".into());
                hits.push(h);
            }
            // A second visit two hours later from another source.
            if v.is_multiple_of(3) {
                hits.push(hit(
                    site,
                    base + 7200,
                    v,
                    Kind::Pageview,
                    "/pricing",
                    (Channel::Social, "Hacker News"),
                    country,
                ));
            }
        }
    }
    hits.sort_by_key(|h| h.ts);
    rec.record(conn, &hits).unwrap();
}

fn all_numbers(conn: &Connection, site: &sites::Site) -> String {
    let sref = SiteRef::new(site.id, &site.timezone).unwrap();
    let tz = sref.tz.clone();
    let range = Range::for_dates(
        "2026-01-12".parse().unwrap(),
        "2026-01-14".parse().unwrap(),
        &tz,
        i64::MAX,
    )
    .unwrap();
    let mut out = String::new();
    for filters in [
        vec![],
        vec!["page:is:/docs/0".to_string()],
        vec!["channel:is:search".to_string()],
    ] {
        let q = Query {
            range,
            compare: None,
            filters: pagemeter::stats::filter::Filter::parse_all(&filters).unwrap(),
        };
        out += &serde_json::to_string(&stats::summary(conn, &sref, &q).unwrap()).unwrap();
        for d in Dimension::ALL {
            let b = stats::breakdown(
                conn,
                &sref,
                &q,
                d,
                &BreakdownOptions {
                    limit: 100,
                    ..Default::default()
                },
            )
            .unwrap();
            out += &serde_json::to_string(&b).unwrap();
        }
    }
    out
}

#[test]
fn export_then_import_round_trips_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let (a, site_a) = new_db(&dir, "a.db");
    seed(&a, site_a.id);
    pagemeter::segment::compact(&a, i64::MAX / 86_400).unwrap();
    let file = dir.path().join("export.ndjson");
    let mut f = std::fs::File::create(&file).unwrap();
    let rows = export(&a, &site_a, None, None, Format::Ndjson, &mut f).unwrap();
    drop(f);
    assert!(rows > 80);

    let (b, site_b) = new_db(&dir, "b.db");
    let report =
        pagemeter::import::import(&b, &site_b, &file, &Default::default(), |_| {}).unwrap();
    assert_eq!(report.rows, rows);
    assert_eq!(report.per_day.len(), 3);
    assert_eq!(
        all_numbers(&a, &site_a),
        all_numbers(&b, &site_b),
        "identical statistics after a round trip"
    );

    // Idempotent: the same file again does nothing.
    let again = pagemeter::import::import(&b, &site_b, &file, &Default::default(), |_| {}).unwrap();
    assert!(again.already_imported);
    assert_eq!(all_numbers(&a, &site_a), all_numbers(&b, &site_b));
}

fn write_lines(path: &std::path::Path, lines: &[serde_json::Value]) {
    let mut f = std::fs::File::create(path).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

#[test]
fn raw_rows_users_and_resume() {
    let dir = tempfile::tempdir().unwrap();
    let (conn, site) = new_db(&dir, "r.db");
    let file = dir.path().join("raw.ndjson");
    let ts = |secs: i64| {
        jiff::Timestamp::from_second(DAY0 + secs)
            .unwrap()
            .to_string()
    };
    write_lines(
        &file,
        &[
            serde_json::json!({"type": "user", "email": "old@example.com", "name": "Old", "role": "admin", "sites": ["imp"]}),
            // One group (visitor-day): two visits split by a 31-minute gap.
            serde_json::json!({"ts": ts(36_000), "kind": "pageview", "path": "/a?utm_source=news&utm_medium=email", "group": "g1", "referrer": "https://www.bing.com/"}),
            serde_json::json!({"ts": ts(36_060), "kind": "pageview", "path": "/b", "group": "g1"}),
            serde_json::json!({"ts": ts(36_060 + 31 * 60), "kind": "event", "name": "download", "path": "/b", "group": "g1"}),
            // The same page twice within 10 s: both kept (history, not traffic).
            serde_json::json!({"ts": ts(40_000), "kind": "pageview", "path": "/c", "group": "g2", "browser": "Firefox 133", "width": 390}),
            serde_json::json!({"ts": ts(40_003), "kind": "pageview", "path": "/c", "group": "g2"}),
            // No group: its own visit, approximate.
            serde_json::json!({"ts": ts(50_000), "kind": "pageview", "path": "/d"}),
            serde_json::json!({"ts": ts(86_400 + 100), "kind": "pageview", "path": "/e", "group": "g3", "approx": true, "country": "ee"}),
        ],
    );
    let r = pagemeter::import::import(&conn, &site, &file, &Default::default(), |_| {}).unwrap();
    assert_eq!(r.rows, 7);
    assert_eq!(r.users.len(), 1);
    assert_eq!(r.users[0].0, "old@example.com");
    let user = pagemeter::accounts::find_user(&conn, "old@example.com")
        .unwrap()
        .unwrap();
    assert_eq!(user.role, pagemeter::accounts::Role::Admin);
    assert_eq!(user.sites, vec!["imp"]);
    assert!(
        !user.has_password,
        "imported users set a password through the link"
    );
    assert!(
        pagemeter::accounts::invite_for_token(&conn, &r.users[0].1, pagemeter::accounts::now())
            .unwrap()
            .is_some()
    );
    // Per local (Tallinn) day: 6 page views + 1 event on the 12th, 1 on the 13th.
    assert_eq!(r.per_day.get("2026-01-12"), Some(&(5, 1)));
    assert_eq!(r.per_day.get("2026-01-13"), Some(&(1, 0)));

    let sref = SiteRef::new(site.id, &site.timezone).unwrap();
    let range = Range::for_dates(
        "2026-01-12".parse().unwrap(),
        "2026-01-12".parse().unwrap(),
        &sref.tz,
        i64::MAX,
    )
    .unwrap();
    let q = Query {
        range,
        compare: None,
        filters: vec![],
    };
    let s = stats::summary(&conn, &sref, &q).unwrap();
    assert_eq!(s.pageviews.value, Some(5.0), "reloads kept");
    assert_eq!(s.events.value, Some(1.0));
    // Visits: g1 twice (31-minute gap), g2 once, the ungrouped row once.
    assert_eq!(s.visits.value, Some(4.0));
    assert_eq!(s.visitors.value, Some(3.0), "g1, g2 and the ungrouped row");
    let ch = stats::breakdown(
        &conn,
        &sref,
        &q,
        Dimension::Channel,
        &BreakdownOptions::default(),
    )
    .unwrap();
    assert!(
        ch.items.iter().any(|i| i.value == "email"),
        "utm_medium=email classified like live traffic"
    );
    let days: Vec<i64> = conn
        .prepare("SELECT day FROM approx_days ORDER BY day")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(days, vec![DAY0 / 86_400, DAY0 / 86_400 + 1]);

    // Resume: pretend the run stopped after line 3; nothing is doubled
    // because those rows are skipped.
    let file2 = dir.path().join("raw2.ndjson");
    write_lines(
        &file2,
        &[
            serde_json::json!({"ts": ts(3 * 86_400), "kind": "pageview", "path": "/x", "group": "r"}),
            serde_json::json!({"ts": ts(3 * 86_400 + 10), "kind": "pageview", "path": "/y", "group": "r"}),
            serde_json::json!({"ts": ts(3 * 86_400 + 20), "kind": "pageview", "path": "/z", "group": "r"}),
        ],
    );
    let r2 = pagemeter::import::import(&conn, &site, &file2, &Default::default(), |_| {}).unwrap();
    assert_eq!(r2.rows, 3);
    conn.execute(
        "UPDATE imports SET finished_at = NULL, lines_done = 2 WHERE file_name = 'raw2.ndjson'",
        [],
    )
    .unwrap();
    // Remove the third row as if it had never been written.
    conn.execute("DELETE FROM segments WHERE day = ?", [DAY0 / 86_400 + 3])
        .unwrap();
    conn.execute("DELETE FROM hits WHERE ts >= ?", [DAY0 + 3 * 86_400])
        .unwrap();
    conn.execute(
        "DELETE FROM visits WHERE start_ts >= ?",
        [DAY0 + 3 * 86_400],
    )
    .unwrap();
    let r3 = pagemeter::import::import(&conn, &site, &file2, &Default::default(), |_| {}).unwrap();
    assert_eq!(r3.resumed_after, 2);
    assert_eq!(r3.rows, 1, "only the line after the committed ones");

    // Owner accounts need --allow-owner.
    let owners = dir.path().join("owners.ndjson");
    write_lines(
        &owners,
        &[serde_json::json!({"type": "user", "email": "boss@example.com", "role": "owner"})],
    );
    let e =
        pagemeter::import::import(&conn, &site, &owners, &Default::default(), |_| {}).unwrap_err();
    assert!(e.to_string().contains("--allow-owner"), "{e}");
    let opts = pagemeter::import::Options { allow_owner: true };
    let r = pagemeter::import::import(&conn, &site, &owners, &opts, |_| {}).unwrap();
    assert_eq!(r.users.len(), 1);

    // Errors name the line.
    let bad = dir.path().join("bad.ndjson");
    write_lines(
        &bad,
        &[serde_json::json!({"ts": "yesterday", "kind": "pageview", "path": "/"})],
    );
    let e = pagemeter::import::import(&conn, &site, &bad, &Default::default(), |_| {})
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("line 1:"), "{e}");
    let newer = dir.path().join("newer.ndjson");
    write_lines(&newer, &[serde_json::json!({"format_version": 99})]);
    assert!(pagemeter::import::import(&conn, &site, &newer, &Default::default(), |_| {}).is_err());
}

/// A bad line anywhere stops the import before anything is written, so
/// correcting the file and importing it again doesn't double earlier rows.
#[test]
fn bad_line_imports_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (conn, site) = new_db(&dir, "partial.db");
    let ts = |s: i64| jiff::Timestamp::from_second(DAY0 + s).unwrap().to_string();
    let hits = |conn: &Connection| -> i64 {
        let raw: i64 = conn
            .query_row("SELECT count(*) FROM hits", [], |r| r.get(0))
            .unwrap();
        let seg: i64 = conn
            .query_row("SELECT coalesce(sum(hits), 0) FROM segments", [], |r| {
                r.get(0)
            })
            .unwrap();
        raw + seg
    };
    let mut lines: Vec<serde_json::Value> = (0..6_001)
        .map(|i| serde_json::json!({"ts": ts(i), "kind": "pageview", "path": "/", "group": "g"}))
        .collect();
    lines[6_000] = serde_json::json!({"ts": "nope", "kind": "pageview", "path": "/"});
    let file = dir.path().join("history.ndjson");
    write_lines(&file, &lines);
    let e = pagemeter::import::import(&conn, &site, &file, &Default::default(), |_| {})
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("line 6001:"), "{e}");
    assert_eq!(hits(&conn), 0);

    lines[6_000] = serde_json::json!({"ts": ts(6_000), "kind": "pageview", "path": "/"});
    write_lines(&file, &lines);
    let r = pagemeter::import::import(&conn, &site, &file, &Default::default(), |_| {}).unwrap();
    assert_eq!(r.rows, 6_001);
    assert_eq!(hits(&conn), 6_001);

    // Rows from before the web or from the future, and user lines for
    // unknown sites, are refused up front too.
    for bad in [
        serde_json::json!({"ts": "0001-01-01T00:00:00Z", "kind": "pageview", "path": "/"}),
        serde_json::json!({"ts": "2999-01-01T00:00:00Z", "kind": "pageview", "path": "/"}),
        serde_json::json!({"type": "user", "email": "x@example.com", "sites": ["nope"]}),
    ] {
        let f = dir.path().join("bad-row.ndjson");
        write_lines(&f, std::slice::from_ref(&bad));
        assert!(
            pagemeter::import::import(&conn, &site, &f, &Default::default(), |_| {}).is_err(),
            "{bad}"
        );
    }
    assert!(
        pagemeter::accounts::find_user(&conn, "x@example.com")
            .unwrap()
            .is_none()
    );
}
