// SPDX-License-Identifier: MIT OR Apache-2.0

//! Helpers shared by the browser tests.

#![allow(dead_code)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A normal desktop Chrome user agent; headless Chrome's own says
/// `HeadlessChrome`, which the bot filter rejects.
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

/// The `chrome-headless-shell` binary: `CHROME`, else the newest Playwright
/// download.
pub fn chrome() -> Option<PathBuf> {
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
pub fn load(chrome: &Path, profile: &Path, url: &str, user_agent: &str) -> String {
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
        .arg(format!("--user-agent={user_agent}"))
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
