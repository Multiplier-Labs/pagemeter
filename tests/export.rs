// SPDX-License-Identifier: MIT OR Apache-2.0

//! Export (SPEC §13.1) from raw rows and compacted segments, through the
//! library, the CLI and the API.

use pagemeter::classify::{Channel, Source};
use pagemeter::export::{Format, export};
use pagemeter::model::{Device, Kind, PendingHit};
use pagemeter::record::Recorder;
use pagemeter::sites::{self, SiteChanges};

fn hit(site: i64, ts: i64, visitor: u8, kind: Kind, path: &str, name: Option<&str>) -> PendingHit {
    PendingHit {
        site_id: site,
        ts,
        epoch: ts.div_euclid(86_400),
        visitor: [visitor; 16],
        kind,
        path: path.into(),
        title: Some("A title, with \"quotes\"".into()),
        event: name.map(String::from),
        source: Source {
            channel: Channel::Search,
            name: "Google".into(),
        },
        referrer: Some("https://www.google.com/".into()),
        campaign: Default::default(),
        ua: pagemeter::ua::UaInfo {
            browser: "Firefox".into(),
            browser_version: Some("133".into()),
            system: "Linux".into(),
            system_version: None,
        },
        device: Device::Laptop,
        width: Some(1400),
        country: Some("EE".into()),
        region: Some("EE-37".into()),
        language: Some("et".into()),
    }
}

/// 2026-01-14 10:00 UTC.
const T: i64 = 1_768_384_800;

fn setup() -> (tempfile::TempDir, std::path::PathBuf, sites::Site) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("e.db");
    let conn = pagemeter::db::open(&db).unwrap();
    let id = sites::create(
        &conn,
        "exp",
        &SiteChanges {
            timezone: Some("UTC".into()),
            add_domains: vec!["exp.example".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let mut rec = Recorder::new();
    rec.record(
        &conn,
        &[
            hit(id, T, 1, Kind::Pageview, "/", None),
            hit(id, T + 60, 1, Kind::Event, "/", Some("signup")),
            hit(id, T + 120, 1, Kind::Pageview, "/=cmd()", None),
        ],
    )
    .unwrap();
    // The first day is compacted; the next stays in raw rows.
    pagemeter::segment::compact(&conn, T / 86_400 + 1).unwrap();
    let mut rec2 = Recorder::new();
    rec2.record(
        &conn,
        &[hit(id, T + 86_400, 2, Kind::Pageview, "/docs", None)],
    )
    .unwrap();
    let site = sites::find(&conn, "exp").unwrap().unwrap();
    (dir, db, site)
}

#[test]
fn ndjson_and_csv_with_every_field() {
    let (_dir, db, site) = setup();
    let conn = pagemeter::db::open(&db).unwrap();

    let mut out = Vec::new();
    let n = export(&conn, &site, None, None, Format::Ndjson, &mut out).unwrap();
    assert_eq!(n, 4);
    let lines: Vec<serde_json::Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["format_version"], 1);
    assert_eq!(lines[0]["site"], "exp");
    let r = &lines[1];
    assert_eq!(r["ts"], "2026-01-14T10:00:00Z");
    assert_eq!(r["kind"], "pageview");
    assert_eq!(r["path"], "/");
    assert_eq!(r["title"], "A title, with \"quotes\"");
    assert_eq!(r["visit_start"], true);
    assert_eq!(r["first_visit"], true);
    assert_eq!(r["channel"], "search");
    assert_eq!(r["source"], "Google");
    assert_eq!(r["referrer"], "https://www.google.com/");
    assert_eq!(r["browser"], "Firefox");
    assert_eq!(r["browser_version"], "133");
    assert_eq!(r["device"], "laptop");
    assert_eq!(r["width"], 1400);
    assert_eq!(
        (r["country"].as_str(), r["region"].as_str()),
        (Some("EE"), Some("EE-37"))
    );
    assert_eq!(r["language"], "et");
    assert_eq!(lines[2]["kind"], "event");
    assert_eq!(lines[2]["name"], "signup");
    assert_eq!(lines[2]["visit"], r["visit"], "same visit");
    assert_eq!(lines[4]["path"], "/docs", "raw rows of the next day");
    assert_ne!(lines[4]["visit"], r["visit"]);

    // Date bounds: only the second day.
    let mut out = Vec::new();
    let n = export(
        &conn,
        &site,
        Some(T - T % 86_400 + 86_400),
        None,
        Format::Csv,
        &mut out,
    )
    .unwrap();
    assert_eq!(n, 1);
    let csv = String::from_utf8(out).unwrap();
    let mut rows = csv.split("\r\n");
    assert_eq!(
        rows.next().unwrap().split(',').count(),
        pagemeter::export::CSV_COLUMNS.len()
    );
    assert!(rows.next().unwrap().contains(",/docs,"));

    // Formulas in untrusted fields are neutralised; quotes are escaped.
    let mut out = Vec::new();
    export(&conn, &site, None, None, Format::Csv, &mut out).unwrap();
    let csv = String::from_utf8(out).unwrap();
    assert!(
        csv.contains(",'/=cmd(),") || csv.contains(",/=cmd(),"),
        "{csv}"
    );
    assert!(csv.contains("\"A title, with \"\"quotes\"\"\""), "{csv}");
}

#[test]
fn csv_neutralises_leading_formula_characters() {
    assert_eq!(pagemeter::export::csv_cell("=1+1"), "'=1+1");
    assert_eq!(pagemeter::export::csv_cell("/=1"), "/=1");
}

#[test]
fn cli_export() {
    let (dir, db, _) = setup();
    let out = dir.path().join("out.ndjson");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_pagemeter"))
        .args([
            "export",
            "--site",
            "exp",
            "--start",
            "2026-01-14",
            "--end",
            "2026-01-14",
            "-o",
        ])
        .arg(&out)
        .env("PAGEMETER_DB", &db)
        .env("PAGEMETER_LOG", "warn")
        .status()
        .unwrap();
    assert!(status.success());
    let text = std::fs::read_to_string(out).unwrap();
    assert_eq!(
        text.lines().count(),
        4,
        "header + three rows of the first day"
    );
}

#[tokio::test]
async fn api_export_streams_with_headers() {
    let (_dir, db, _) = setup();
    let (secret, _) = {
        let conn = pagemeter::db::open(&db).unwrap();
        pagemeter::accounts::create_token(
            &conn,
            "export",
            pagemeter::accounts::SCOPE_READ,
            true,
            &[],
            None,
            None,
            T,
        )
        .unwrap()
    };
    let mut cfg = pagemeter::config::ServeConfig::new(db.clone());
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    let running = pagemeter::server::start(cfg).await.unwrap();
    let c = reqwest::Client::new();
    let url = format!("http://{}/api/v1/sites/exp/export?format=csv", running.addr);
    let r = c.get(&url).bearer_auth(&secret).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    assert!(
        r.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .contains("pagemeter-exp-v1.csv")
    );
    let body = r.text().await.unwrap();
    assert_eq!(body.trim_end().split("\r\n").count(), 5);
    assert_eq!(c.get(&url).send().await.unwrap().status(), 401);
    let bad = c
        .get(format!(
            "http://{}/api/v1/sites/exp/export?format=xml",
            running.addr
        ))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    assert!(running.stop().await);
}
