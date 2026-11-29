// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tests for the tracking script `assets/p.js` (SPEC §4.1–4.3, §4.6).
//!
//! The browser tests load the pages in `tests/pages/` in
//! `chrome-headless-shell` (Chrome for Testing) against a fake collector that
//! records every request the script makes. The shell is required because it
//! supports `--virtual-time-budget` with `--dump-dom`; full Chrome's new
//! headless mode doesn't exit after `--dump-dom` here. The binary comes from
//! `CHROME`, or the newest Playwright download under `~/.cache/ms-playwright`.
//! Without one the browser tests print a notice and pass, so plain
//! `cargo test` works anywhere; CI sets `CHROME`.

use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

const SCRIPT: &str = include_str!("../assets/p.js");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

// ---------------------------------------------------------------- static checks

#[test]
fn script_fits_the_size_budget() {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(SCRIPT.as_bytes()).unwrap();
    let size = gz.finish().unwrap().len();
    println!("assets/p.js: {} bytes, {size} bytes gzipped", SCRIPT.len());
    assert!(
        size <= 2048,
        "p.js is {size} bytes gzipped; the budget is 2048"
    );
}

#[test]
fn script_has_no_dynamic_code_and_a_licence_header() {
    assert!(SCRIPT.starts_with("// SPDX-License-Identifier: MIT OR Apache-2.0\n"));
    for banned in [
        "eval(",
        "new Function",
        "innerHTML",
        "document.write",
        "setAttribute('style",
    ] {
        assert!(!SCRIPT.contains(banned), "p.js must not use {banned}");
    }
}

// ---------------------------------------------------------------- fake collector

/// One request the script made to the collector.
#[derive(Debug, Clone)]
struct Hit {
    method: Method,
    path: String,
    content_type: Option<String>,
    /// The JSON body, or the query parameters of a pixel request as strings.
    data: Value,
}

impl Hit {
    fn str(&self, key: &str) -> Option<&str> {
        self.data.get(key).and_then(Value::as_str)
    }
    fn kind(&self) -> &str {
        self.str("k").unwrap_or_default()
    }
}

type Hits = Arc<Mutex<Vec<Hit>>>;

struct Collector {
    addr: SocketAddr,
    hits: Hits,
    _rt: tokio::runtime::Runtime,
}

impl Collector {
    fn start() -> Collector {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let hits = Hits::default();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(handle).with_state(hits.clone());
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        Collector {
            addr,
            hits,
            _rt: rt,
        }
    }

    fn url(&self, page: &str) -> String {
        format!("http://{}/pages/{page}", self.addr)
    }

    /// The collected hits, once no new one has arrived for 300 ms (at most 3 s).
    fn settled_hits(&self) -> Vec<Hit> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut seen = usize::MAX;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let n = self.hits.lock().unwrap().len();
            if n == seen || Instant::now() > deadline {
                return self.hits.lock().unwrap().clone();
            }
            seen = n;
        }
    }
}

async fn handle(
    State(hits): State<Hits>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let path = uri.path();
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let record = |data: Value| {
        hits.lock().unwrap().push(Hit {
            method: method.clone(),
            path: path.to_owned(),
            content_type: content_type.clone(),
            data,
        })
    };

    if method == Method::POST {
        record(serde_json::from_str(&body).unwrap_or(Value::String(body.clone())));
        return StatusCode::ACCEPTED.into_response();
    }
    if path.ends_with("/pixel.gif") {
        let query: Map<String, Value> =
            url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
                .map(|(k, v)| (k.into_owned(), Value::String(v.into_owned())))
                .collect();
        record(Value::Object(query));
        return ([(header::CONTENT_TYPE, "image/gif")], GIF).into_response();
    }
    if path == "/p.js" || path == "/stats/p.js" {
        return ([(header::CONTENT_TYPE, "text/javascript")], SCRIPT).into_response();
    }
    if let Some(name) = path.strip_prefix("/pages/") {
        let file = Path::new(ROOT).join("tests/pages").join(name);
        if !name.contains("..") {
            if let Ok(html) = std::fs::read_to_string(file) {
                return ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html)
                    .into_response();
            }
        }
    }
    if path == "/blank" {
        return (
            [(header::CONTENT_TYPE, "text/html")],
            "<!doctype html><title>Blank</title>",
        )
            .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

/// A 1×1 transparent GIF.
const GIF: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3b,
];

// ---------------------------------------------------------------- Chrome

/// The `chrome-headless-shell` binary: `CHROME`, else the newest Playwright
/// download.
fn chrome() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CHROME") {
        return Some(PathBuf::from(path));
    }
    let cache = PathBuf::from(std::env::var_os("HOME")?).join(".cache/ms-playwright");
    let mut dirs: Vec<(u32, PathBuf)> = std::fs::read_dir(&cache)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let rev = name
                .strip_prefix("chromium_headless_shell-")?
                .parse()
                .ok()?;
            Some((rev, e.path()))
        })
        .collect();
    dirs.sort();
    dirs.iter().rev().find_map(|(_, dir)| {
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|sub| sub.path().join("chrome-headless-shell"))
            .find(|bin| bin.is_file())
    })
}

/// Load `url` in headless Chrome and return the DOM after the virtual-time
/// budget has run out. `--disable-blink-features=AutomationControlled` keeps
/// `navigator.webdriver` false; the tracker ignores automated browsers.
fn load(chrome: &Path, profile: &Path, url: &str) -> String {
    let mut child = Command::new(chrome)
        .args([
            "--headless",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-blink-features=AutomationControlled",
            "--disable-background-networking",
            "--no-first-run",
            "--no-default-browser-check",
            "--window-size=1280,800",
            "--virtual-time-budget=5000",
        ])
        .arg(format!("--user-agent={USER_AGENT}"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--dump-dom")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start Chrome");
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut dom = String::new();
        stdout.read_to_string(&mut dom).ok();
        dom
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().ok();
            panic!("Chrome timed out loading {url}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    reader.join().unwrap()
}

/// Runs one page and returns the collector, the hits and the final DOM; or
/// `None` (after a notice) when there's no Chrome.
struct Run {
    c: Collector,
    hits: Vec<Hit>,
    dom: String,
}

fn chrome_or_skip() -> Option<PathBuf> {
    let chrome = chrome();
    if chrome.is_none() {
        eprintln!("skipping browser test: no chrome-headless-shell found (set CHROME)");
    }
    chrome
}

fn run(page: &str) -> Option<Run> {
    let chrome = chrome_or_skip()?;
    let c = Collector::start();
    let profile = tempfile::tempdir().unwrap();
    let dom = load(&chrome, profile.path(), &c.url(page));
    let hits = c.settled_hits();
    Some(Run { c, hits, dom })
}

impl Run {
    fn base(&self) -> String {
        format!("http://{}", self.c.addr)
    }
    fn pageviews(&self) -> Vec<&Hit> {
        self.hits.iter().filter(|h| h.kind() == "pv").collect()
    }
    fn page_urls(&self) -> Vec<String> {
        self.pageviews()
            .iter()
            .map(|h| {
                h.str("u")
                    .unwrap()
                    .trim_start_matches(&self.base())
                    .to_owned()
            })
            .collect()
    }
    fn event_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .hits
            .iter()
            .filter(|h| h.kind() == "ev")
            .map(|h| h.str("n").unwrap().to_owned())
            .collect();
        names.sort();
        names
    }
}

// ---------------------------------------------------------------- browser tests

#[test]
fn page_view_on_load_has_the_documented_fields() {
    let Some(r) = run("basic.html?b=2&a=1#frag") else {
        return;
    };
    assert_eq!(r.hits.len(), 1, "{:?}", r.hits);
    let h = &r.hits[0];
    assert_eq!(h.method, Method::POST);
    assert_eq!(h.path, "/api/event");
    assert!(
        h.content_type.as_deref().unwrap().starts_with("text/plain"),
        "{h:?}"
    );
    let o = h.data.as_object().unwrap();
    assert_eq!(o["s"], "test");
    assert_eq!(o["k"], "pv");
    assert_eq!(
        o["u"],
        format!("{}/pages/basic.html?b=2&a=1#frag", r.base())
    );
    assert_eq!(o["t"], "Basic page");
    assert_eq!(o["w"], 1280);
    let lang = o["l"].as_str().unwrap();
    assert!(
        !lang.is_empty() && !lang.contains('-'),
        "primary subtag only: {lang}"
    );
    // Empty fields are omitted: there was no referrer, and GPC is off.
    assert!(
        !o.contains_key("r") && !o.contains_key("g") && !o.contains_key("n"),
        "{o:?}"
    );
}

#[test]
fn page_view_carries_the_document_referrer() {
    let Some(r) = run("referrer.html") else {
        return;
    };
    assert_eq!(r.hits.len(), 1, "{:?}", r.hits);
    assert_eq!(
        r.hits[0].str("u"),
        Some(&*format!("{}/pages/basic.html", r.base()))
    );
    assert_eq!(
        r.hits[0].str("r"),
        Some(&*format!("{}/pages/referrer.html", r.base()))
    );
}

#[test]
fn same_origin_canonical_url_is_used() {
    let Some(r) = run("canonical.html") else {
        return;
    };
    assert_eq!(r.page_urls(), ["/pages/canonical-target?x=1"]);
}

#[test]
fn cross_origin_canonical_url_is_ignored() {
    let Some(r) = run("canonical-cross.html") else {
        return;
    };
    assert_eq!(r.page_urls(), ["/pages/canonical-cross.html"]);
}

#[test]
fn auto_off_sends_only_manual_page_views() {
    let Some(r) = run("manual.html") else { return };
    assert_eq!(r.hits.len(), 1, "{:?}", r.hits);
    let h = &r.hits[0];
    assert_eq!(h.str("u"), Some(&*format!("{}/virtual/page", r.base())));
    assert_eq!(h.str("t"), Some("Virtual"));
    assert_eq!(h.str("r"), Some("https://ref.example/"));
}

#[test]
fn spa_navigation_tracks_path_and_query_changes_only() {
    let Some(r) = run("spa.html") else { return };
    // pushState a; replaceState to b; hash-only and same-path changes are
    // ignored; c→d within 100 ms collapses to d; query change; back to d.
    assert_eq!(
        r.page_urls(),
        [
            "/pages/spa.html",
            "/spa/a",
            "/spa/b",
            "/spa/d",
            "/spa/d?x=1",
            "/spa/d"
        ]
    );
    // Each SPA page view's referrer is the previous page.
    let pvs = r.pageviews();
    for pair in pvs.windows(2) {
        assert_eq!(pair[1].str("r"), pair[0].str("u"));
    }
    assert!(r.event_names().is_empty());
}

#[test]
fn spa_off_ignores_history_changes() {
    let Some(r) = run("spa-off.html") else { return };
    assert_eq!(r.page_urls(), ["/pages/spa-off.html"]);
}

#[test]
fn events_from_the_api_queue_and_markup() {
    let Some(r) = run("events.html") else { return };
    let long = "x".repeat(100);
    let mut expected = vec![
        "cta",
        "early",
        "newsletter",
        "padded",
        "signup",
        long.as_str(),
    ];
    expected.sort();
    assert_eq!(r.event_names(), expected);
    assert_eq!(r.page_urls(), ["/pages/events.html"]);
    let by_name = |n: &str| r.hits.iter().find(|h| h.str("n") == Some(n)).unwrap();
    assert_eq!(
        by_name("early").str("u"),
        Some(&*format!("{}/early-path", r.base()))
    );
    assert_eq!(by_name("padded").str("t"), Some("Other title"));
    assert_eq!(by_name("signup").str("t"), Some("Events"));
    assert_eq!(
        by_name("signup").str("u"),
        Some(&*format!("{}/pages/events.html", r.base()))
    );
}

#[test]
fn outbound_and_file_link_events() {
    let Some(r) = run("links.html") else { return };
    assert_eq!(
        r.event_names(),
        [
            "file:/dl/app.zip",
            "file:/files/report.PDF",
            "outbound:example.org",
            "outbound:localhost"
        ]
    );
    // The beacon for the link that navigated away still arrived, and the
    // browser reached the next page.
    assert!(r.dom.contains("<title>Blank</title>"), "{}", r.dom);
}

#[test]
fn link_events_are_off_by_default() {
    let Some(r) = run("links-off.html") else {
        return;
    };
    assert!(r.event_names().is_empty(), "{:?}", r.hits);
    assert_eq!(r.page_urls(), ["/pages/links-off.html"]);
}

#[test]
fn excluded_paths_are_never_tracked() {
    let Some(r) = run("exclude.html") else { return };
    assert_eq!(r.page_urls(), ["/public/x"]);
    assert_eq!(r.event_names(), ["elsewhere"]);
}

#[test]
fn opt_out_hash_stores_the_flag_and_suppresses_hits() {
    let Some(r) = run("optout.html#pagemeter-optout") else {
        return;
    };
    assert!(r.dom.contains("toast=Pagemeter: opted out"), "{}", r.dom);
    assert!(r.dom.contains("stored=1"), "{}", r.dom);
    assert!(r.dom.contains("restored=null"), "{}", r.dom);
    // Nothing while opted out; tracking resumes after #pagemeter-optin.
    assert_eq!(r.page_urls(), ["/after-optin"]);
}

#[test]
fn opt_out_persists_across_page_loads() {
    let Some(chrome) = chrome_or_skip() else {
        return;
    };
    let c = Collector::start();
    let profile = tempfile::tempdir().unwrap();
    load(
        &chrome,
        profile.path(),
        &c.url("basic.html#pagemeter-optout"),
    );
    load(&chrome, profile.path(), &c.url("basic.html"));
    assert!(c.settled_hits().is_empty());
}

#[test]
fn missing_site_warns_once_and_sends_nothing() {
    let Some(r) = run("nosite.html") else { return };
    assert!(r.hits.is_empty(), "{:?}", r.hits);
    assert_eq!(r.dom.matches("warn:pagemeter").count(), 1, "{}", r.dom);
    assert!(r.dom.contains("api=undefined"), "{}", r.dom);
}

#[test]
fn local_addresses_are_ignored_unless_enabled() {
    let Some(chrome) = chrome_or_skip() else {
        return;
    };
    let c = Collector::start();
    let profile = tempfile::tempdir().unwrap();
    load(&chrome, profile.path(), &c.url("local.html"));
    let localhost = format!("http://localhost:{}/pages/local.html", c.addr.port());
    load(&chrome, profile.path(), &localhost);
    assert!(c.settled_hits().is_empty());
}

#[test]
fn endpoint_is_derived_from_the_script_url() {
    let Some(r) = run("basepath.html") else {
        return;
    };
    assert_eq!(r.hits.len(), 1, "{:?}", r.hits);
    assert_eq!(r.hits[0].path, "/stats/api/event");
}

#[test]
fn data_endpoint_overrides_the_collection_url() {
    let Some(r) = run("endpoint.html") else {
        return;
    };
    assert_eq!(r.hits.len(), 1, "{:?}", r.hits);
    assert_eq!(r.hits[0].path, "/collect/here");
}

#[test]
fn falls_back_to_fetch_and_sends_gpc() {
    let Some(r) = run("fetch.html") else { return };
    assert_eq!(r.hits.len(), 1, "{:?}", r.hits);
    let h = &r.hits[0];
    assert_eq!((h.method.as_str(), h.path.as_str()), ("POST", "/api/event"));
    assert!(
        h.content_type.as_deref().unwrap().starts_with("text/plain"),
        "{h:?}"
    );
    assert_eq!(h.data["g"], 1);
}

#[test]
fn falls_back_to_the_pixel() {
    let Some(r) = run("pixel.html") else { return };
    assert_eq!(r.hits.len(), 1, "{:?}", r.hits);
    let h = &r.hits[0];
    assert_eq!(
        (h.method.as_str(), h.path.as_str()),
        ("GET", "/api/pixel.gif")
    );
    assert_eq!(h.str("s"), Some("test"));
    assert_eq!(h.str("k"), Some("pv"));
    assert_eq!(h.str("u"), Some(&*format!("{}/pages/pixel.html", r.base())));
    assert_eq!(h.str("t"), Some("Pixel fallback"));
}

#[test]
fn frames_are_ignored_unless_enabled() {
    let Some(r) = run("iframe.html") else { return };
    assert_eq!(r.page_urls(), ["/pages/framed-ok.html"]);
}
