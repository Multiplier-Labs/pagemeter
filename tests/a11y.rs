// SPDX-License-Identifier: MIT OR Apache-2.0

//! Accessibility and small-screen checks for the dashboard (SPEC §9.3, §15:
//! "Accessibility checks pass; UI usable at 360 px").
//!
//! - `colour_tokens_meet_wcag_aa` parses the theme tokens in
//!   `assets/dashboard/app.css` and checks WCAG 2.2 AA contrast for both
//!   themes. No browser needed.
//! - `pages_pass_axe_and_fit_360px` runs axe-core in `chrome-headless-shell`
//!   on every dashboard page, at 1280 px and 360 px wide, in light and dark
//!   colour schemes, and fails on any WCAG A/AA violation or horizontal
//!   overflow. A test proxy sits in front of a real server with seeded data:
//!   it adds the signed-in user's session cookie and injects axe-core plus
//!   `tests/a11y/run.js` into HTML pages (same origin, so the page's strict
//!   CSP allows them; the CSP itself is passed through unchanged).
//!
//! Needs axe-core (`scripts/fetch-axe.sh`, or `AXE_JS=<path>`) and Chrome
//! (`CHROME`, or a Playwright `chromium_headless_shell` download). Without
//! either, the browser test prints a notice and passes.
//!
//! Chrome flags: `--window-size=W,H` sets the viewport; the colour scheme is
//! `--blink-settings=preferredColorScheme=0` (dark) or `=1` (light) —
//! `--force-dark-mode` alone doesn't change `prefers-color-scheme` in the
//! headless shell.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use pagemeter::accounts::{self, Role};
use pagemeter::classify::{Channel, Source};
use pagemeter::config::ServeConfig;
use pagemeter::model::{Device, Kind, PendingHit};
use pagemeter::normalize::Campaign;
use pagemeter::record::Recorder;
use pagemeter::sites::{self, SiteChanges};
use pagemeter::ua::UaInfo;

mod common;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const RUN_JS: &str = include_str!("a11y/run.js");

// ---------------------------------------------------------------------------
// Pages

/// Who loads a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    /// Signed in as the instance owner.
    Owner,
    /// No session, on the instance with data.
    Anonymous,
    /// No session, on a fresh instance that still needs setup.
    Fresh,
}

/// Dashboard pages to check. `{code}` and `{slug}` are replaced with the
/// seeded site's code and public slug.
///
/// `ready: false` pages are skipped until their views exist (they're
/// written in parallel). Flip them to `true` once merged, or run every
/// page regardless with `PAGEMETER_A11Y_ALL=1`.
const PAGES: &[(&str, Who, bool)] = &[
    ("/login", Who::Anonymous, true),
    ("/setup", Who::Fresh, true),
    ("/", Who::Owner, true),
    ("/?period=7d&filter=country:is:EE", Who::Owner, true),
    // Biggest changes and goals tabs; the filter form.
    (
        "/?period=7d&pages=changes&sources=changes&events=goals",
        Who::Owner,
        true,
    ),
    (
        "/#a11y-click=button[aria-haspopup=dialog]",
        Who::Owner,
        true,
    ),
    (
        "/share/{slug}?pages=changes#a11y-click=button[aria-haspopup=dialog]",
        Who::Anonymous,
        true,
    ),
    ("/live", Who::Owner, true),
    ("/settings/sites", Who::Owner, true),
    ("/settings/sites/{code}", Who::Owner, true),
    ("/settings/snippet", Who::Owner, true),
    ("/settings/users", Who::Owner, true),
    ("/settings/tokens", Who::Owner, true),
    ("/settings/account", Who::Owner, true),
    ("/share/{slug}", Who::Anonymous, true),
    ("/share/{slug}/live", Who::Anonymous, true),
];

/// Viewports: desktop and the 360 px phone width (§9.3).
const VIEWPORTS: &[(u32, u32)] = &[(1280, 900), (360, 800)];

/// How many Chrome processes run at once.
const PARALLEL: usize = 4;

// ---------------------------------------------------------------------------
// Colour contrast of the theme tokens

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rgba(f64, f64, f64, f64);

fn parse_colour(v: &str) -> Option<Rgba> {
    let v = v.trim();
    if let Some(hex) = v.strip_prefix('#') {
        let expand = |s: &str| -> Option<f64> { Some(f64::from(u8::from_str_radix(s, 16).ok()?)) };
        return match hex.len() {
            3 => {
                let c: Vec<String> = hex.chars().map(|c| format!("{c}{c}")).collect();
                Some(Rgba(expand(&c[0])?, expand(&c[1])?, expand(&c[2])?, 1.0))
            }
            6 => Some(Rgba(
                expand(&hex[0..2])?,
                expand(&hex[2..4])?,
                expand(&hex[4..6])?,
                1.0,
            )),
            _ => None,
        };
    }
    let inner = v
        .strip_prefix("rgba(")
        .or_else(|| v.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f64> = inner
        .split(',')
        .map(|p| p.trim().parse().ok())
        .collect::<Option<_>>()?;
    match parts.as_slice() {
        [r, g, b] => Some(Rgba(*r, *g, *b, 1.0)),
        [r, g, b, a] => Some(Rgba(*r, *g, *b, *a)),
        _ => None,
    }
}

/// Composite `fg` over an opaque `bg`.
fn blend(fg: Rgba, bg: Rgba) -> Rgba {
    let a = fg.3;
    Rgba(
        fg.0 * a + bg.0 * (1.0 - a),
        fg.1 * a + bg.1 * (1.0 - a),
        fg.2 * a + bg.2 * (1.0 - a),
        1.0,
    )
}

/// WCAG 2.x relative luminance.
fn luminance(c: Rgba) -> f64 {
    let ch = |v: f64| {
        let s = v / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c.0) + 0.7152 * ch(c.1) + 0.0722 * ch(c.2)
}

fn contrast(fg: Rgba, bg: Rgba) -> f64 {
    let fg = blend(fg, bg);
    let (a, b) = (luminance(fg), luminance(bg));
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// The `--token: value;` declarations of the first block opened by `opener`.
fn tokens(css: &str, opener: &str) -> HashMap<String, String> {
    let start = css
        .find(opener)
        .unwrap_or_else(|| panic!("no {opener:?} block in app.css"))
        + opener.len();
    let block = &css[start..start + css[start..].find('}').expect("block closes")];
    block
        .split(';')
        .filter_map(|decl| {
            let (k, v) = decl.split_once(':')?;
            let k = k.trim();
            k.starts_with("--")
                .then(|| (k.to_string(), v.trim().to_string()))
        })
        .collect()
}

#[test]
fn colour_tokens_meet_wcag_aa() {
    let css = std::fs::read_to_string(Path::new(ROOT).join("assets/dashboard/app.css")).unwrap();
    let light = tokens(&css, ":root {");
    let dark = tokens(&css, ":root[data-theme=\"dark\"] {");
    // The `prefers-color-scheme: dark` block must match the explicit one.
    let auto_dark = tokens(&css, ":root:not([data-theme=\"light\"]) {");
    assert_eq!(
        auto_dark, dark,
        "the automatic and explicit dark themes differ"
    );

    // (foreground, background, minimum ratio). 4.5:1 for text, 3:1 for
    // user-interface components and focus indicators (WCAG 1.4.3, 1.4.11).
    let checks: &[(&str, &str, f64)] = &[
        ("--text", "--bg", 4.5),
        ("--text", "--card", 4.5),
        ("--text", "--sunken", 4.5),
        ("--text", "--tab-active", 4.5),
        ("--muted", "--bg", 4.5),
        ("--muted", "--card", 4.5),
        ("--muted", "--sunken", 4.5),
        ("--muted", "--bar", 4.5),
        ("--text", "--bar", 4.5),
        ("--positive", "--card", 4.5),
        ("--negative", "--card", 4.5),
        ("--accent", "--card", 4.5),
        ("--on-accent", "--accent", 4.5),
        ("--border-strong", "--card", 3.0),
        ("--focus", "--card", 3.0),
        ("--focus", "--bg", 3.0),
    ];
    let mut failures = Vec::new();
    for (theme, t) in [("light", &light), ("dark", &dark)] {
        let get = |name: &str| -> Rgba {
            let v = t
                .get(name)
                .unwrap_or_else(|| panic!("{theme} theme has no {name}"));
            parse_colour(v).unwrap_or_else(|| panic!("{theme} {name}: can't parse {v:?}"))
        };
        for (fg, bg, min) in checks {
            // Backgrounds are opaque here; translucent ones blend over --card.
            let bgc = blend(get(bg), get("--card"));
            let ratio = contrast(get(fg), bgc);
            if ratio < *min {
                failures.push(format!(
                    "{theme}: {fg} ({}) on {bg} ({}) is {ratio:.2}:1, needs {min}:1",
                    t[*fg], t[*bg]
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "contrast failures:\n  {}",
        failures.join("\n  ")
    );
}

#[test]
fn contrast_maths() {
    let black = parse_colour("#000").unwrap();
    let white = parse_colour("#ffffff").unwrap();
    assert!((contrast(black, white) - 21.0).abs() < 1e-9);
    assert!((contrast(white, white) - 1.0).abs() < 1e-9);
    // #767676 is the classic 4.54:1 grey on white.
    let grey = parse_colour("#767676").unwrap();
    assert!((contrast(grey, white) - 4.54).abs() < 0.01);
    let half = parse_colour("rgba(0, 0, 0, 0.5)").unwrap();
    assert_eq!(blend(half, white), Rgba(127.5, 127.5, 127.5, 1.0));
}

// ---------------------------------------------------------------------------
// Browser harness

fn axe_js() -> Option<Vec<u8>> {
    let path = std::env::var_os("AXE_JS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(ROOT).join("target/axe/axe.min.js"));
    std::fs::read(path).ok()
}

/// Seed the main instance: a site with a few days of traffic, an owner and
/// a public dashboard. Returns (site code, public slug, owner session).
fn seed(db: &Path) -> (String, String, String) {
    let conn = pagemeter::db::open(db).unwrap();
    let site_id = sites::create(
        &conn,
        "a11y",
        &SiteChanges {
            name: Some("Accessibility test".into()),
            timezone: Some("Europe/Tallinn".into()),
            add_domains: vec!["a11y.example".into()],
            ..Default::default()
        },
    )
    .unwrap();
    sites::update(
        &conn,
        "a11y",
        &SiteChanges {
            public: Some(true),
            public_feed: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    let slug = sites::find(&conn, "a11y")
        .unwrap()
        .unwrap()
        .public_slug
        .expect("public slug");
    let site = sites::find(&conn, "a11y").unwrap().unwrap();
    pagemeter::goals::create(
        &conn,
        &site,
        "Newsletter signup",
        pagemeter::goals::GoalKind::Event,
        "signup",
    )
    .unwrap();
    pagemeter::goals::create(
        &conn,
        &site,
        "",
        pagemeter::goals::GoalKind::Page,
        "/pricing",
    )
    .unwrap();
    let uid = accounts::create_user(
        &conn,
        "owner@a11y.example",
        "Ada Owner",
        Role::Owner,
        Some("correct horse battery staple"),
        &[],
    )
    .unwrap();
    let now = accounts::now();
    let (secret, _) = accounts::create_session(&conn, uid, false, "Chrome on Linux", now).unwrap();

    // Six days of visits ending now, including the last few minutes (live).
    let pages = [
        ("/", "Home"),
        ("/docs", "Docs"),
        ("/docs/install", "Install"),
        ("/pricing", "Pricing"),
        ("/blog/launch", "We launched"),
    ];
    let sources = [
        (Channel::Direct, "Direct", None),
        (Channel::Search, "Google", Some("https://www.google.com/")),
        (
            Channel::Social,
            "Hacker News",
            Some("https://news.ycombinator.com/"),
        ),
        (Channel::Ai, "ChatGPT", Some("https://chatgpt.com/")),
        (
            Channel::Website,
            "blog.example.org",
            Some("https://blog.example.org/post"),
        ),
    ];
    let countries = [
        ("EE", "EE-37"),
        ("DE", "DE-BE"),
        ("US", "US-CA"),
        ("JP", "JP-13"),
    ];
    let uas = [
        ("Chrome", "131", "Windows", "10"),
        ("Safari", "18", "iOS", "18"),
        ("Firefox", "133", "Linux", ""),
    ];
    let mut hits = Vec::new();
    let mut n: u8 = 0;
    for day_offset in (0..6).rev() {
        for v in 0..14 {
            n = n.wrapping_add(1);
            let start = now - day_offset * 86_400 - (v * 2_400 + 300) as i64;
            if start > now - 60 {
                continue;
            }
            let (channel, name, referrer) = sources[v % sources.len()];
            let (country, region) = countries[(v + day_offset as usize) % countries.len()];
            let (browser, bv, system, sv) = uas[v % uas.len()];
            let width = [390, 1280, 1920][v % 3];
            let campaign = if v % 7 == 3 {
                Campaign {
                    source: Some("newsletter".into()),
                    medium: Some("email".into()),
                    campaign: Some("launch".into()),
                    ..Default::default()
                }
            } else {
                Campaign::default()
            };
            for (i, (path, title)) in pages.iter().cycle().skip(v).take(1 + v % 3).enumerate() {
                let ts = start + i as i64 * 40;
                let base = PendingHit {
                    site_id,
                    ts,
                    epoch: ts.div_euclid(86_400),
                    visitor: [
                        n,
                        (day_offset as u8),
                        v as u8,
                        7,
                        1,
                        2,
                        3,
                        4,
                        5,
                        6,
                        7,
                        8,
                        9,
                        10,
                        11,
                        12,
                    ],
                    kind: Kind::Pageview,
                    path: (*path).into(),
                    title: Some((*title).into()),
                    event: None,
                    source: Source {
                        channel: if campaign.source.is_some() {
                            Channel::Email
                        } else {
                            channel
                        },
                        name: if campaign.source.is_some() {
                            "newsletter".into()
                        } else {
                            name.into()
                        },
                    },
                    referrer: referrer.map(String::from),
                    campaign: campaign.clone(),
                    ua: UaInfo {
                        browser: browser.into(),
                        browser_version: Some(bv.into()),
                        system: system.into(),
                        system_version: (!sv.is_empty()).then(|| sv.into()),
                    },
                    device: Device::from_width(Some(width)),
                    width: Some(width / 50 * 50),
                    country: Some(country.into()),
                    region: Some(region.into()),
                    language: Some(["en", "et", "de"][v % 3].into()),
                };
                if i == 1 && v % 4 == 0 {
                    let mut ev = base.clone();
                    ev.kind = Kind::Event;
                    ev.event = Some("signup".into());
                    ev.ts += 5;
                    hits.push(base);
                    hits.push(ev);
                } else {
                    hits.push(base);
                }
            }
        }
    }
    hits.sort_by_key(|h| h.ts);
    let first_day = hits.first().map(|h| h.epoch);
    let mut rec = Recorder::new();
    for chunk in hits.chunk_by(|a, b| a.epoch == b.epoch) {
        rec.record(&conn, chunk).unwrap();
    }
    // An imported, approximate day (§13.2), so the chart's dotted segments
    // and note render too.
    if let Some(day) = first_day {
        conn.execute(
            "INSERT INTO approx_days (site_id, day) VALUES (?, ?)",
            [site_id, day],
        )
        .unwrap();
    }
    ("a11y".to_string(), slug, secret)
}

async fn start(db: PathBuf) -> pagemeter::server::Running {
    let mut cfg = ServeConfig::new(db);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.insecure_cookies = true;
    pagemeter::server::start(cfg).await.unwrap()
}

// ---------------------------------------------------------------------------
// Proxy

#[derive(Clone)]
struct Proxy {
    backend: String,
    cookie: Option<String>,
    axe: Arc<Vec<u8>>,
    client: reqwest::Client,
}

const INJECT: &str =
    "<script src=\"/__a11y/axe.min.js\"></script><script src=\"/__a11y/run.js\"></script>";

fn inject(html: &str) -> String {
    match html.rfind("</body>") {
        Some(i) => format!("{}{INJECT}{}", &html[..i], &html[i..]),
        None => format!("{html}{INJECT}"),
    }
}

fn fixture(name: &str) -> Option<(&'static str, String)> {
    let file = match name {
        "fixture-good.html" | "fixture-bad.html" => ("text/html; charset=utf-8", name),
        "fixture-bad.css" => ("text/css", name),
        _ => return None,
    };
    let body = std::fs::read_to_string(Path::new(ROOT).join("tests/a11y").join(file.1)).ok()?;
    Some((
        file.0,
        if file.0.starts_with("text/html") {
            inject(&body)
        } else {
            body
        },
    ))
}

async fn proxy(State(p): State<Proxy>, req: Request) -> Response {
    let path_q = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    if let Some(name) = req.uri().path().strip_prefix("/__a11y/") {
        return match name {
            "axe.min.js" => {
                ([(header::CONTENT_TYPE, "text/javascript")], p.axe.to_vec()).into_response()
            }
            "run.js" => ([(header::CONTENT_TYPE, "text/javascript")], RUN_JS).into_response(),
            _ => match fixture(name) {
                Some((mime, body)) => ([(header::CONTENT_TYPE, mime)], body).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            },
        };
    }
    let method = req.method().clone();
    let mut headers = HeaderMap::new();
    for (k, v) in req.headers() {
        if [
            header::HOST,
            header::CONTENT_LENGTH,
            header::CONNECTION,
            header::ACCEPT_ENCODING,
            header::COOKIE,
        ]
        .contains(k)
        {
            continue;
        }
        headers.append(k.clone(), v.clone());
    }
    if let Some(c) = &p.cookie {
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("pm_session={c}")).unwrap(),
        );
    }
    let body: Bytes = axum::body::to_bytes(req.into_body(), 4 << 20)
        .await
        .unwrap_or_default();
    let resp = match p
        .client
        .request(method, format!("{}{path_q}", p.backend))
        .headers(headers)
        .body(body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    let status = resp.status();
    let mut out_headers = HeaderMap::new();
    for (k, v) in resp.headers() {
        if [
            header::CONTENT_LENGTH,
            header::TRANSFER_ENCODING,
            header::CONNECTION,
        ]
        .contains(k)
        {
            continue;
        }
        out_headers.append(k.clone(), v.clone());
    }
    let is_html = out_headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    let bytes = resp.bytes().await.unwrap_or_default();
    let body = if is_html {
        Body::from(inject(&String::from_utf8_lossy(&bytes)))
    } else {
        Body::from(bytes)
    };
    let mut r = Response::new(body);
    *r.status_mut() = status;
    *r.headers_mut() = out_headers;
    r
}

async fn start_proxy(backend: String, cookie: Option<String>, axe: Arc<Vec<u8>>) -> String {
    let state = Proxy {
        backend,
        cookie,
        axe,
        client: reqwest::Client::new(),
    };
    let app = Router::new().fallback(proxy).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

// ---------------------------------------------------------------------------
// Chrome

#[derive(Debug, Clone)]
struct Job {
    label: String,
    url: String,
    width: u32,
    height: u32,
    dark: bool,
}

/// Load the page and return the result written by run.js, or an error.
fn run_chrome(chrome: &Path, job: &Job) -> Result<serde_json::Value, String> {
    let profile = tempfile::tempdir().unwrap();
    let mut child = Command::new(chrome)
        .args([
            "--headless",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-background-networking",
            "--no-first-run",
            "--no-default-browser-check",
            "--hide-scrollbars",
            "--virtual-time-budget=30000",
        ])
        .arg(format!("--window-size={},{}", job.width, job.height))
        .arg(format!(
            "--blink-settings=preferredColorScheme={}",
            if job.dark { 0 } else { 1 }
        ))
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .arg("--dump-dom")
        .arg(&job.url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("starting Chrome: {e}"))?;
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut dom = String::new();
        stdout.read_to_string(&mut dom).ok();
        dom
    });
    let deadline = Instant::now() + Duration::from_secs(90);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().ok();
            return Err("Chrome timed out".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let dom = reader.join().unwrap();
    let start = dom
        .find("id=\"a11y-result\"")
        .ok_or_else(|| format!("no result in the page (did it render?): {}", snippet(&dom)))?;
    let open = start + dom[start..].find('>').ok_or("malformed result")? + 1;
    let close = open + dom[open..].find("</pre>").ok_or("malformed result")?;
    let json = unescape(&dom[open..close]);
    serde_json::from_str(&json).map_err(|e| format!("bad result JSON ({e}): {json}"))
}

fn snippet(dom: &str) -> String {
    let body = dom.find("<body").map_or(dom, |i| &dom[i..]);
    body.chars().take(400).collect()
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", "\u{a0}")
        .replace("&amp;", "&")
}

/// Run jobs on `PARALLEL` threads, keeping their order.
fn run_all(chrome: &Path, jobs: Vec<Job>) -> Vec<(Job, Result<serde_json::Value, String>)> {
    let jobs = Arc::new(jobs);
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let results = Arc::new(std::sync::Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL {
            let (jobs, next, results) = (jobs.clone(), next.clone(), results.clone());
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some(job) = jobs.get(i) else { break };
                    let r = run_chrome(chrome, job);
                    results.lock().unwrap().push((i, job.clone(), r));
                }
            });
        }
    });
    let mut out = Arc::try_unwrap(results).unwrap().into_inner().unwrap();
    out.sort_by_key(|(i, _, _)| *i);
    out.into_iter().map(|(_, j, r)| (j, r)).collect()
}

/// Problems in one result: not rendered, axe violations, overflow.
fn problems(job: &Job, r: &Result<serde_json::Value, String>, expect_ready: bool) -> Vec<String> {
    let v = match r {
        Ok(v) => v,
        Err(e) => return vec![format!("{}: {e}", job.label)],
    };
    let mut out = Vec::new();
    if let Some(e) = v["error"].as_str() {
        out.push(format!("{}: {e}", job.label));
    }
    for e in v["errors"].as_array().into_iter().flatten() {
        out.push(format!("{}: {}", job.label, e.as_str().unwrap_or("")));
    }
    if expect_ready && v["ready"] != serde_json::Value::Bool(true) {
        out.push(format!(
            "{}: the page didn't render (no h1 in #app within 10 s)",
            job.label
        ));
    }
    for viol in v["violations"].as_array().into_iter().flatten() {
        let nodes: Vec<String> = viol["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| {
                format!(
                    "{} — {}",
                    n["target"].as_str().unwrap_or(""),
                    n["summary"].as_str().unwrap_or("")
                )
            })
            .collect();
        out.push(format!(
            "{}: [{}] {} ({})\n      {}",
            job.label,
            viol["impact"].as_str().unwrap_or("?"),
            viol["help"].as_str().unwrap_or(""),
            viol["id"].as_str().unwrap_or(""),
            nodes.join("\n      ")
        ));
    }
    if v["overflow"]["overflows"] == serde_json::Value::Bool(true) {
        out.push(format!(
            "{}: horizontal overflow, scroll width {} > viewport {}: {}",
            job.label,
            v["overflow"]["scroll_width"],
            v["overflow"]["viewport_width"],
            v["overflow"]["elements"]
        ));
    }
    out
}

fn violation_ids(r: &Result<serde_json::Value, String>) -> Vec<String> {
    r.as_ref()
        .ok()
        .and_then(|v| v["violations"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v["id"].as_str().map(String::from))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_pass_axe_and_fit_360px() {
    let Some(chrome) = common::chrome() else {
        eprintln!("skipping a11y test: no chrome-headless-shell found (set CHROME)");
        return;
    };
    let Some(axe) = axe_js() else {
        eprintln!("skipping a11y test: no axe-core (run scripts/fetch-axe.sh or set AXE_JS)");
        return;
    };
    let axe = Arc::new(axe);
    let all = std::env::var_os("PAGEMETER_A11Y_ALL").is_some();

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a11y.db");
    let (code, slug, secret) = seed(&db);
    let main = start(db).await;
    let fresh = start(dir.path().join("fresh.db")).await;

    let owner = start_proxy(format!("http://{}", main.addr), Some(secret), axe.clone()).await;
    let anon = start_proxy(format!("http://{}", main.addr), None, axe.clone()).await;
    let setup = start_proxy(format!("http://{}", fresh.addr), None, axe.clone()).await;

    // Harness self-test: a clean page passes, a broken one is caught.
    let fixtures = vec![
        Job {
            label: "fixture-good 360".into(),
            url: format!("{anon}/__a11y/fixture-good.html"),
            width: 360,
            height: 800,
            dark: false,
        },
        Job {
            label: "fixture-bad 360".into(),
            url: format!("{anon}/__a11y/fixture-bad.html"),
            width: 360,
            height: 800,
            dark: false,
        },
    ];
    let mut jobs = fixtures.clone();
    let mut skipped = Vec::new();
    for (path, who, ready) in PAGES {
        if !ready && !all {
            skipped.push(*path);
            continue;
        }
        let path = path.replace("{code}", &code).replace("{slug}", &slug);
        let origin = match who {
            Who::Owner => &owner,
            Who::Anonymous => &anon,
            Who::Fresh => &setup,
        };
        for (w, h) in VIEWPORTS {
            for dark in [false, true] {
                jobs.push(Job {
                    label: format!("{path} {w}px {}", if dark { "dark" } else { "light" }),
                    url: format!("{origin}{path}"),
                    width: *w,
                    height: *h,
                    dark,
                });
            }
        }
    }
    if !skipped.is_empty() {
        eprintln!(
            "a11y: skipping pages whose views aren't marked ready: {} (PAGEMETER_A11Y_ALL=1 runs them)",
            skipped.join(", ")
        );
    }

    let chrome2 = chrome.clone();
    let results = tokio::task::spawn_blocking(move || run_all(&chrome2, jobs))
        .await
        .unwrap();

    // The fixtures prove the harness works.
    let good = &results[0];
    assert!(
        problems(&good.0, &good.1, true).is_empty(),
        "the clean fixture should pass: {:?}",
        problems(&good.0, &good.1, true)
    );
    let bad = &results[1];
    let ids = violation_ids(&bad.1);
    for expected in ["image-alt", "color-contrast", "button-name", "label"] {
        assert!(
            ids.iter().any(|i| i == expected),
            "fixture-bad should report {expected}: {ids:?}"
        );
    }
    assert_eq!(
        bad.1.as_ref().unwrap()["overflow"]["overflows"],
        serde_json::Value::Bool(true),
        "fixture-bad overflows at 360 px"
    );

    let mut failures = Vec::new();
    for (job, r) in &results[fixtures.len()..] {
        failures.extend(problems(job, r, true));
    }
    eprintln!(
        "a11y: checked {} page loads",
        results.len() - fixtures.len()
    );
    main.stop().await;
    fresh.stop().await;
    assert!(
        failures.is_empty(),
        "{} accessibility problems:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}
