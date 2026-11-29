// SPDX-License-Identifier: MIT OR Apache-2.0

//! Serving the dashboard (SPEC §9): the HTML shell, embedded assets,
//! caching, security headers and the page-weight budget (§9.3).

use std::io::Write;

use pagemeter::config::ServeConfig;

/// §9.3: total page weight under 150 KB gzipped.
const BUDGET: usize = 150 * 1024;

fn gzip(bytes: &[u8]) -> usize {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(bytes).unwrap();
    e.finish().unwrap().len()
}

#[test]
fn page_weight_fits_the_budget() {
    // Everything the dashboard can load (all views, styles and scripts),
    // which is more than any single page needs.
    let total: usize = pagemeter::dashboard::asset_paths()
        .into_iter()
        .filter(|p| !p.starts_with("brand/") || p.ends_with(".svg"))
        .map(|p| gzip(pagemeter::dashboard::asset_bytes(p).unwrap()))
        .sum();
    assert!(
        total <= BUDGET,
        "dashboard assets are {total} bytes gzipped (budget {BUDGET})"
    );
}

#[test]
fn no_inline_code_or_html_injection_sinks() {
    for p in pagemeter::dashboard::asset_paths() {
        let bytes = pagemeter::dashboard::asset_bytes(p).unwrap();
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        if p.ends_with(".js") {
            for bad in [
                "innerHTML",
                "outerHTML",
                "insertAdjacentHTML",
                "document.write",
                "eval(",
                "new Function",
            ] {
                assert!(!text.contains(bad), "{p} uses {bad}");
            }
            assert!(
                text.starts_with("// SPDX-License-Identifier: MIT OR Apache-2.0"),
                "{p} licence header"
            );
        }
        if p.ends_with(".html") {
            // Only external scripts (CSP: no inline code) and no style attributes.
            for (i, _) in text.match_indices("<script") {
                let tag = &text[i..i + text[i..].find('>').unwrap()];
                assert!(tag.contains("src="), "{p} has an inline script");
            }
            assert!(!text.contains(" style="), "{p} has a style attribute");
        }
    }
}

async fn start(base_path: &str) -> (pagemeter::server::Running, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ServeConfig::new(dir.path().join("d.db"));
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.base_path = base_path.into();
    let running = pagemeter::server::start(cfg).await.unwrap();
    let url = format!("http://{}{}", running.addr, base_path);
    (running, dir, url)
}

#[tokio::test]
async fn shell_assets_and_headers() {
    for base in ["", "/stats"] {
        let (running, _dir, url) = start(base).await;
        let c = reqwest::Client::new();
        for page in [
            "/",
            "/live",
            "/settings/sites",
            "/login",
            "/setup",
            "/invite/abc",
            "/share/xyz",
            "/share/xyz/live",
        ] {
            let r = c.get(format!("{url}{page}")).send().await.unwrap();
            assert_eq!(r.status(), 200, "{base}{page}");
            assert!(
                r.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with("text/html")
            );
            assert_eq!(r.headers()["cache-control"], "no-cache");
            let csp = r.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .to_string();
            assert!(
                csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"),
                "{csp}"
            );
            assert_eq!(r.headers()["x-content-type-options"], "nosniff");
            assert_eq!(r.headers()["referrer-policy"], "same-origin");
            let html = r.text().await.unwrap();
            assert!(html.contains(&format!("data-base=\"{base}\"")), "{html}");
            assert!(!html.contains("{{"), "template filled in");
        }
        let v = pagemeter::dashboard::version();
        let r = c
            .get(format!("{url}/assets/app.css?v={v}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(
            r.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/css")
        );
        assert!(
            r.headers()["cache-control"]
                .to_str()
                .unwrap()
                .contains("immutable")
        );
        let r = c
            .get(format!("{url}/assets/js/main.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.headers()["cache-control"],
            "no-cache",
            "unversioned assets revalidate"
        );
        let etag = r.headers()["etag"].to_str().unwrap().to_string();
        let r = c
            .get(format!("{url}/assets/js/main.js"))
            .header("if-none-match", etag)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 304);
        assert_eq!(
            c.get(format!("{url}/assets/nope.js"))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        assert_eq!(
            c.get(format!("{url}/assets/brand/logo.svg"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert!(running.stop().await);
    }
}
