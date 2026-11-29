// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end tests of the collection pipeline: HTTP requests in, rows in a
//! temporary SQLite database out.

use std::time::Duration;

use pagemeter::config::ServeConfig;
use pagemeter::model::DropReason;
use pagemeter::server::{self, Running};
use pagemeter::sites::{self, SiteChanges};
use rusqlite::Connection;

const CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";

struct Harness {
    _dir: tempfile::TempDir,
    db: std::path::PathBuf,
    running: Option<Running>,
    base: String,
    client: reqwest::Client,
}

impl Harness {
    async fn new() -> Harness {
        Harness::with(|_| {}).await
    }

    async fn with(tweak: impl FnOnce(&mut ServeConfig)) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        {
            let mut conn = pagemeter::db::open(&db).unwrap();
            sites::create(
                &mut conn,
                "example",
                &SiteChanges {
                    timezone: Some("Europe/Tallinn".into()),
                    add_domains: vec!["example.com".into()],
                    excluded_paths: Some(vec!["/admin/*".into()]),
                    add_ignored_ips: vec!["203.0.113.0/24".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            sites::create(
                &mut conn,
                "off",
                &SiteChanges {
                    enabled: Some(false),
                    add_domains: vec!["off.example".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let mut cfg = ServeConfig::new(db.clone());
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
        cfg.trust_proxy = true;
        tweak(&mut cfg);
        let base_path = cfg.base_path.clone();
        let running = server::start(cfg).await.unwrap();
        let base = format!("http://{}{}", running.addr, base_path);
        Harness {
            _dir: dir,
            db,
            running: Some(running),
            base,
            client: reqwest::Client::new(),
        }
    }

    fn running(&self) -> &Running {
        self.running.as_ref().unwrap()
    }

    async fn post(&self, ip: &str, ua: &str, body: serde_json::Value) -> reqwest::StatusCode {
        self.post_with(ip, ua, body, &[]).await
    }

    async fn post_with(
        &self,
        ip: &str,
        ua: &str,
        body: serde_json::Value,
        headers: &[(&str, &str)],
    ) -> reqwest::StatusCode {
        let mut req = self
            .client
            .post(format!("{}/api/event", self.base))
            .header("content-type", "text/plain")
            .header("user-agent", ua)
            .header("x-forwarded-for", ip)
            .body(body.to_string());
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.send().await.unwrap().status()
    }

    fn flush(&self) {
        assert!(self.running().ingestor.flush(Duration::from_secs(5)));
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn dropped(&self, r: DropReason) -> u64 {
        self.running().metrics.dropped(r)
    }

    /// Stop the server; the temporary directory lives as long as the
    /// returned guard.
    async fn stop(mut self) -> (Connection, tempfile::TempDir) {
        assert!(self.running.take().unwrap().stop().await, "drained");
        (self.conn(), self._dir)
    }
}

#[derive(Debug)]
#[allow(dead_code)]
struct Row {
    kind: i64,
    path: String,
    title: String,
    event: Option<String>,
    visit_id: i64,
    id: i64,
    flags: i64,
    channel: i64,
    source: String,
    referrer: Option<String>,
    campaign: Option<String>,
    browser: String,
    system: String,
    device: i64,
    width: Option<i64>,
    language: Option<String>,
}

fn rows(conn: &Connection) -> Vec<Row> {
    let mut stmt = conn
        .prepare(
            "SELECT h.kind, p.path, p.title, e.name, h.visit_id, h.id, h.flags, h.channel, s.name,
                    r.url, c.source || '/' || c.medium || '/' || c.campaign,
                    b.name || ' ' || b.version, y.name || ' ' || y.version, h.device, h.width, h.language
             FROM hits h
             JOIN paths p ON p.id = h.path_id
             LEFT JOIN event_names e ON e.id = h.event_id
             JOIN sources s ON s.id = h.source_id
             LEFT JOIN referrers r ON r.id = h.referrer_id
             LEFT JOIN campaigns c ON c.id = h.campaign_id
             JOIN browsers b ON b.id = h.browser_id
             JOIN systems y ON y.id = h.system_id
             ORDER BY h.id",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok(Row {
            kind: r.get(0)?,
            path: r.get(1)?,
            title: r.get(2)?,
            event: r.get(3)?,
            visit_id: r.get(4)?,
            id: r.get(5)?,
            flags: r.get(6)?,
            channel: r.get(7)?,
            source: r.get(8)?,
            referrer: r.get(9)?,
            campaign: r.get(10)?,
            browser: r.get(11)?,
            system: r.get(12)?,
            device: r.get(13)?,
            width: r.get(14)?,
            language: r.get(15)?,
        })
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn pv(url: &str, referrer: &str) -> serde_json::Value {
    serde_json::json!({"s": "example", "k": "pv", "u": url, "r": referrer, "t": "A page", "w": 1440, "l": "et-EE"})
}

#[tokio::test]
async fn visits_are_classified_and_attributed() {
    let h = Harness::new().await;
    let o = [("origin", "https://example.com")];
    // Visitor A lands from a Google search, then browses internally.
    assert_eq!(
        h.post_with(
            "198.51.100.1",
            CHROME,
            pv(
                "https://example.com/docs/?b=2&a=1&gclid=x#top",
                "https://www.google.de/search?q=x"
            ),
            &o
        )
        .await,
        202
    );
    h.post_with(
        "198.51.100.1",
        CHROME,
        pv("https://example.com/pricing", "https://example.com/docs"),
        &o,
    )
    .await;
    // Visitor B (other IP and UA) arrives through a campaign.
    h.post(
        "198.51.100.2",
        IPHONE,
        pv(
            "https://example.com/?utm_source=Newsletter&utm_medium=social&utm_campaign=launch",
            "",
        ),
    )
    .await;
    // Visitor C: direct, then an event.
    h.post("198.51.100.3", CHROME, pv("https://example.com/", ""))
        .await;
    h.post(
        "198.51.100.3",
        CHROME,
        serde_json::json!({"s": "example", "k": "ev", "n": "  download-mac ", "u": "https://example.com/"}),
    )
    .await;
    // Visitor D: AI assistant referral; E: Hacker News.
    h.post(
        "198.51.100.4",
        CHROME,
        pv("https://example.com/blog/post", "https://chatgpt.com/"),
    )
    .await;
    h.post(
        "198.51.100.5",
        CHROME,
        pv(
            "https://example.com/blog/post",
            "https://news.ycombinator.com/item?id=1",
        ),
    )
    .await;
    h.flush();
    let r = rows(&h.conn());
    assert_eq!(r.len(), 7, "{r:#?}");

    // A
    assert_eq!(r[0].path, "/docs?a=1&b=2");
    assert_eq!(r[0].title, "A page");
    assert_eq!(r[0].source, "Google");
    assert_eq!(r[0].channel, 2);
    assert_eq!(
        r[0].referrer.as_deref(),
        Some("https://www.google.de/search")
    );
    assert_eq!(
        r[0].flags, 23,
        "visit start + first visit + first view of the page"
    );
    assert_eq!(r[0].visit_id, r[0].id);
    assert_eq!(r[0].browser, "Chrome 131");
    assert_eq!(r[0].system, "Windows 10");
    assert_eq!(r[0].device, 4);
    assert_eq!(r[0].width, Some(1400));
    assert_eq!(r[0].language.as_deref(), Some("et"));
    assert_eq!(r[1].path, "/pricing");
    assert_eq!(r[1].visit_id, r[0].visit_id, "same visit");
    assert_eq!(r[1].flags, 22, "not a visit start");
    assert_eq!(r[1].source, "Google", "attributed to the visit's source");
    // B
    assert_eq!(r[2].channel, 6);
    assert_eq!(r[2].source, "Newsletter");
    assert_eq!(r[2].campaign.as_deref(), Some("Newsletter/social/launch"));
    assert_eq!(r[2].path, "/");
    assert_eq!(r[2].system, "iOS 18");
    assert_ne!(r[2].visit_id, r[0].visit_id);
    // C
    assert_eq!(r[3].source, "Direct");
    assert_eq!(r[3].channel, 0);
    assert_eq!(r[4].kind, 1);
    assert_eq!(r[4].event.as_deref(), Some("download-mac"));
    assert_eq!(r[4].visit_id, r[3].visit_id);
    // D, E
    assert_eq!((r[5].channel, r[5].source.as_str()), (5, "ChatGPT"));
    assert_eq!((r[6].channel, r[6].source.as_str()), (3, "Hacker News"));

    // One visit row per visit, with entry, exit and counts.
    let visits: Vec<(i64, i64, i64, String, String, i64)> = h
        .conn()
        .prepare(
            "SELECT v.id, v.pageviews, v.events, e.path, x.path, v.flags FROM visits v
             JOIN paths e ON e.id = v.entry_path_id JOIN paths x ON x.id = v.exit_path_id
             ORDER BY v.id",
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
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(visits.len(), 5);
    assert_eq!(
        visits[0],
        (
            r[0].id,
            2,
            0,
            "/docs?a=1&b=2".into(),
            "/pricing".into(),
            127
        )
    );
    assert_eq!((visits[2].1, visits[2].2), (1, 1), "page view + event");
    h.stop().await;
}

#[tokio::test]
async fn filtered_hits_are_dropped_and_counted() {
    let h = Harness::new().await;
    let ok = pv("https://example.com/x", "");

    assert_eq!(h.post("198.51.100.1", "curl/8.5.0", ok.clone()).await, 202);
    assert_eq!(h.post("198.51.100.1", "", ok.clone()).await, 202);
    assert_eq!(
        h.post(
            "198.51.100.1",
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            ok.clone()
        )
        .await,
        202
    );
    assert_eq!(h.dropped(DropReason::Bot), 3);

    h.post_with(
        "198.51.100.1",
        CHROME,
        ok.clone(),
        &[("sec-purpose", "prefetch;prerender")],
    )
    .await;
    h.post_with(
        "198.51.100.1",
        CHROME,
        ok.clone(),
        &[("purpose", "prefetch")],
    )
    .await;
    assert_eq!(h.dropped(DropReason::Prefetch), 2);

    h.post_with(
        "198.51.100.1",
        CHROME,
        ok.clone(),
        &[("origin", "https://evil.example")],
    )
    .await;
    h.post("198.51.100.1", CHROME, pv("https://evil.example/x", ""))
        .await;
    assert_eq!(h.dropped(DropReason::RejectedDomain), 2);

    h.post(
        "198.51.100.1",
        CHROME,
        serde_json::json!({"s": "nope", "k": "pv", "u": "https://example.com/"}),
    )
    .await;
    h.post(
        "198.51.100.1",
        CHROME,
        serde_json::json!({"s": "off", "k": "pv", "u": "https://off.example/"}),
    )
    .await;
    assert_eq!(h.dropped(DropReason::UnknownSite), 2);

    h.post(
        "198.51.100.1",
        CHROME,
        pv("https://example.com/admin/users", ""),
    )
    .await;
    assert_eq!(h.dropped(DropReason::ExcludedPath), 1);

    h.post("203.0.113.77", CHROME, ok.clone()).await;
    assert_eq!(h.dropped(DropReason::IgnoredIp), 1);

    h.post("192.168.1.10", CHROME, ok.clone()).await;
    h.post("::1", CHROME, ok.clone()).await;
    assert_eq!(h.dropped(DropReason::LocalAddress), 2);

    h.post(
        "198.51.100.1",
        CHROME,
        serde_json::json!({"s": "example", "k": "ev", "u": "https://example.com/"}),
    )
    .await;
    h.post(
        "198.51.100.1",
        CHROME,
        serde_json::json!({"s": "example", "k": "pv", "u": "javascript:alert(1)"}),
    )
    .await;
    assert_eq!(h.dropped(DropReason::Invalid), 2);

    // Malformed bodies are the only 400s.
    let resp = h
        .client
        .post(format!("{}/api/event", h.base))
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    assert_eq!(resp.headers()["access-control-allow-origin"], "*");
    assert!(resp.headers().get("set-cookie").is_none());
    let resp = h
        .client
        .post(format!("{}/api/event", h.base))
        .body(serde_json::json!({"s": "example", "k": "zz", "u": "/"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let big = format!(
        "{{\"s\":\"example\",\"k\":\"pv\",\"u\":\"/{}\"}}",
        "a".repeat(9000)
    );
    let resp = h
        .client
        .post(format!("{}/api/event", h.base))
        .body(big)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 413);

    h.flush();
    assert_eq!(rows(&h.conn()).len(), 0, "nothing stored");
    assert_eq!(h.running().metrics.accepted(), 0);
    h.stop().await;
}

#[tokio::test]
async fn reloads_are_counted_once() {
    let h = Harness::new().await;
    // Same page twice within 10 s is a reload; another page isn't.
    h.post("198.51.100.9", CHROME, pv("https://example.com/a", ""))
        .await;
    h.post("198.51.100.9", CHROME, pv("https://example.com/a", ""))
        .await;
    h.post("198.51.100.9", CHROME, pv("https://example.com/b", ""))
        .await;
    h.flush();
    assert_eq!(rows(&h.conn()).len(), 2);
    assert_eq!(h.dropped(DropReason::Reload), 1);

    h.stop().await;
}

#[tokio::test]
async fn rate_limit_rejects_the_301st_hit() {
    let h = Harness::new().await;
    let minute = || rand_suffix() / 60_000_000_000;
    let start = minute();
    for i in 0..310 {
        h.post(
            "198.51.100.11",
            CHROME,
            pv(&format!("https://example.com/r{i}"), ""),
        )
        .await;
    }
    let same_window = minute() == start;
    let limited = h.dropped(DropReason::RateLimit);
    assert_eq!(h.running().metrics.accepted() + limited, 310);
    if same_window {
        assert_eq!(limited, 10);
    } else {
        assert!(limited <= 10, "limited={limited}");
    }
    h.stop().await;
}

#[tokio::test]
async fn pixel_preflight_script_and_health() {
    let h = Harness::new().await;
    let resp = h
        .client
        .get(format!(
            "{}/api/pixel.gif?s=example&u=/no-js&r=https://duckduckgo.com/",
            h.base
        ))
        .header("user-agent", CHROME)
        .header("x-forwarded-for", "198.51.100.20")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "image/gif");
    assert_eq!(resp.headers()["cache-control"], "no-store");
    assert_eq!(&resp.bytes().await.unwrap()[..6], b"GIF89a");
    // A pixel with no parameters still returns the image.
    let resp = h
        .client
        .get(format!("{}/api/pixel.gif", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = h
        .client
        .request(reqwest::Method::OPTIONS, format!("{}/api/event", h.base))
        .header("origin", "https://example.com")
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    assert_eq!(resp.headers()["access-control-allow-origin"], "*");

    let resp = h
        .client
        .get(format!("{}/p.js", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    let etag = resp.headers()["etag"].to_str().unwrap().to_string();
    let resp = h
        .client
        .get(format!("{}/p.js", h.base))
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304);

    assert_eq!(
        h.client
            .get(format!("{}/healthz", h.base))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        h.client
            .get(format!("{}/readyz", h.base))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    h.flush();
    let r = rows(&h.conn());
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].path, "/no-js");
    assert_eq!(r[0].source, "DuckDuckGo");
    assert_eq!(r[0].device, 0, "no width → unknown device");

    let metrics = h
        .client
        .get(format!(
            "http://{}/metrics",
            h.running().metrics_addr.unwrap()
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("pagemeter_hits_accepted_total 1\n"),
        "{metrics}"
    );
    assert!(metrics.contains("pagemeter_hits_dropped_total{reason=\"unknown_site\"} 0\n"));
    assert!(metrics.contains("pagemeter_http_request_seconds_count{route=\"/api/pixel.gif\"} 2\n"));
    assert!(metrics.contains("pagemeter_batch_write_seconds_count"));
    h.stop().await;
}

#[tokio::test]
async fn base_path_and_cdn_country() {
    let h = Harness::with(|c| c.base_path = "/stats".into()).await;
    assert!(h.base.ends_with("/stats"));
    h.post_with(
        "198.51.100.30",
        CHROME,
        pv("https://example.com/x", ""),
        &[("cf-ipcountry", "ee")],
    )
    .await;
    h.flush();
    let country: String = h
        .conn()
        .query_row(
            "SELECT l.country FROM hits h JOIN locations l ON l.id = h.location_id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(country, "EE");
    let root = format!("http://{}/api/event", h.running().addr);
    assert_eq!(
        h.client
            .post(root)
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    h.stop().await;
}

#[tokio::test]
async fn shutdown_drains_the_queue() {
    let h = Harness::new().await;
    for i in 0..250 {
        h.post(
            &format!("198.51.100.{}", i % 200 + 1),
            CHROME,
            pv(&format!("https://example.com/d{i}"), ""),
        )
        .await;
    }
    // No flush: stopping must drain what's queued.
    let (conn, _dir) = h.stop().await;
    assert_eq!(rows(&conn).len(), 250);
}

#[tokio::test]
async fn site_changes_are_picked_up_while_running() {
    let h = Harness::new().await;
    h.post("198.51.100.40", CHROME, pv("https://new.example/x", ""))
        .await;
    assert_eq!(h.dropped(DropReason::RejectedDomain), 1);
    {
        let mut conn = pagemeter::db::open(&h.db).unwrap();
        sites::update(
            &mut conn,
            "example",
            &SiteChanges {
                add_domains: vec!["new.example".into()],
                ..Default::default()
            },
        )
        .unwrap();
    }
    let mut accepted = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        h.post(
            "198.51.100.40",
            CHROME,
            pv(&format!("https://new.example/y{}", rand_suffix()), ""),
        )
        .await;
        if h.running().metrics.accepted() > 0 {
            accepted = true;
            break;
        }
    }
    assert!(accepted, "new domain accepted after reload");
    h.stop().await;
}

fn rand_suffix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

#[tokio::test]
async fn nothing_identifying_is_stored() {
    let h = Harness::new().await;
    h.post(
        "198.51.100.77",
        CHROME,
        pv("https://example.com/private?email=x", ""),
    )
    .await;
    let (conn, _dir) = h.stop().await;
    // Dump every text value in the database and look for the IP and UA.
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for t in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let n = stmt.column_count();
        let mut q = stmt.query([]).unwrap();
        while let Some(row) = q.next().unwrap() {
            for i in 0..n {
                if let Ok(rusqlite::types::ValueRef::Text(s)) = row.get_ref(i) {
                    let s = String::from_utf8_lossy(s);
                    assert!(!s.contains("198.51.100.77"), "IP stored in {t}");
                    assert!(!s.contains("AppleWebKit"), "UA stored in {t}");
                }
            }
        }
    }
}
