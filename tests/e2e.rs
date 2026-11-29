// SPDX-License-Identifier: MIT OR Apache-2.0

//! The M1 acceptance test: a real browser loads a test page, the tracker
//! sends hits to a real Pagemeter server, and they land in the database
//! correctly normalised and classified. Skipped (with a notice) when no
//! `chrome-headless-shell` is available; CI provides one.

use std::time::Duration;

use axum::Router;
use axum::response::Html;
use pagemeter::config::ServeConfig;
use pagemeter::sites::{self, SiteChanges};

mod common;

/// kind, path, event, visit_id, channel, source, browser, system, device
type HitRow = (
    i64,
    String,
    Option<String>,
    i64,
    i64,
    String,
    String,
    String,
    i64,
);

#[tokio::test(flavor = "multi_thread")]
async fn hits_from_a_test_page_land_in_the_database_classified() {
    let Some(chrome) = common::chrome() else {
        eprintln!("skipping browser test: no chrome-headless-shell found (set CHROME)");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("e2e.db");
    {
        let mut conn = pagemeter::db::open(&db).unwrap();
        sites::create(
            &mut conn,
            "e2e",
            &SiteChanges {
                add_domains: vec!["127.0.0.1".into()],
                // The browser connects from 127.0.0.1.
                allow_local: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let mut cfg = ServeConfig::new(db.clone());
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    let running = pagemeter::server::start(cfg).await.unwrap();

    // The page lives on another origin than Pagemeter, as on a real site.
    let page = include_str!("pages/e2e.html")
        .replace("{{PAGEMETER}}", &format!("http://{}", running.addr));
    let app = Router::new().fallback(move || {
        let page = page.clone();
        async move { Html(page) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let page_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let url =
        format!("http://{page_addr}/e2e/landing?utm_source=e2e-test&utm_medium=browser&fbclid=x");
    let profile = tempfile::tempdir().unwrap();
    let chrome_profile = profile.path().to_owned();
    tokio::task::spawn_blocking(move || {
        common::load(&chrome, &chrome_profile, &url, common::USER_AGENT)
    })
    .await
    .unwrap();

    assert!(running.ingestor.flush(Duration::from_secs(5)));
    let conn = rusqlite::Connection::open(&db).unwrap();
    let rows: Vec<HitRow> = conn
        .prepare(
            "SELECT h.kind, p.path, e.name, h.visit_id, h.channel, s.name,
                    b.name || ' ' || b.version, y.name, h.device
             FROM hits h JOIN paths p ON p.id = h.path_id
             LEFT JOIN event_names e ON e.id = h.event_id
             JOIN sources s ON s.id = h.source_id
             JOIN browsers b ON b.id = h.browser_id
             JOIN systems y ON y.id = h.system_id
             ORDER BY h.id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows.len(), 3, "{rows:#?}");
    // Landing page view: tracking parameters stripped, campaign parsed.
    assert_eq!(rows[0].0, 0);
    assert_eq!(rows[0].1, "/e2e/landing");
    // SPA navigation: click IDs stripped, remaining query sorted.
    assert_eq!(rows[1].1, "/e2e/next?a=1&b=2");
    // Event on the current page.
    assert_eq!((rows[2].0, rows[2].2.as_deref()), (1, Some("signup")));
    assert_eq!(rows[2].1, "/e2e/next?a=1&b=2");
    for r in &rows {
        assert_eq!(r.3, rows[0].3, "one visit");
        assert_eq!(
            (r.4, r.5.as_str()),
            (6, "e2e-test"),
            "campaign source for the whole visit"
        );
        // The shell sends real Sec-CH-UA hints ("Chromium"), which win over
        // the user-agent string.
        assert!(r.6.starts_with("Chrom"), "{}", r.6);
        assert_eq!(r.7, "Linux");
        assert_eq!(r.8, 3, "1280 px window → laptop");
    }
    let (title, campaign): (String, String) = conn
        .query_row(
            "SELECT p.title, c.source || '/' || c.medium FROM hits h
             JOIN paths p ON p.id = h.path_id JOIN campaigns c ON c.id = h.campaign_id
             ORDER BY h.id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, "End to end");
    assert_eq!(campaign, "e2e-test/browser");
    assert!(running.stop().await);
}
