// SPDX-License-Identifier: MIT OR Apache-2.0

//! Browser, system and device detection (SPEC §5.4).
//!
//! A small hand-written parser: it scans for the product tokens that browsers
//! document for their user agent strings (MDN, "User-Agent header" and
//! "Browser detection using the user agent"; Chrome for Developers, "User-Agent
//! reduction"; Microsoft Edge, "Detect Microsoft Edge from your website";
//! Apple, Mozilla, Samsung, Opera, Yandex, Vivaldi and DuckDuckGo developer
//! notes on their UA strings) and refines the result with the low-entropy
//! `Sec-CH-UA` client hints (WICG "User-Agent Client Hints"). Only major
//! versions are reported. Anything unrecognised is `Other`.

/// Low-entropy client hints sent by Chromium-based browsers.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClientHints<'a> {
    /// `Sec-CH-UA`, e.g. `"Chromium";v="130", "Google Chrome";v="130", "Not?A_Brand";v="99"`.
    pub ua: Option<&'a str>,
    /// `Sec-CH-UA-Mobile`, `?0` or `?1`.
    pub mobile: Option<&'a str>,
    /// `Sec-CH-UA-Platform`, e.g. `"Windows"`.
    pub platform: Option<&'a str>,
}

/// Browser and system families with major versions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UaInfo {
    /// e.g. `Chrome`, `Firefox`, `Safari`, `Edge`; `Other` if unknown.
    pub browser: String,
    /// Major version, e.g. `130`.
    pub browser_version: Option<String>,
    /// e.g. `Windows`, `macOS`, `iOS`, `Android`, `Linux`; `Other` if unknown.
    pub system: String,
    /// Major version, e.g. `17` for iOS 17.4.
    pub system_version: Option<String>,
}

/// The name used for anything the parser doesn't recognise.
pub const OTHER: &str = "Other";

/// Parse a user agent string, refined by client hints when present.
pub fn parse(user_agent: &str, hints: &ClientHints<'_>) -> UaInfo {
    let ua = user_agent.trim();
    let system = detect_system(ua);
    let browser = detect_browser(ua, system.0);

    let (browser, browser_version) = match hints.ua.and_then(best_brand) {
        Some(hint) if hint.strong || matches!(browser.0, OTHER | "Chrome" | "Chromium") => {
            let version = hint
                .version
                .or_else(|| (hint.name == browser.0).then_some(browser.1).flatten());
            (hint.name, version)
        }
        _ => browser,
    };

    let (system, system_version) = match hints.platform.and_then(platform_from_hint) {
        Some(platform) if !same_system(platform, system.0) => (platform, None),
        _ => system,
    };

    UaInfo {
        browser: browser.to_owned(),
        browser_version,
        system: system.to_owned(),
        system_version,
    }
}

type Detected = (&'static str, Option<String>);

/// The text following `token` where `token` starts a word (it isn't preceded
/// by a letter or digit, so `Chrome/` doesn't match inside `HeadlessChrome/`).
fn after<'a>(ua: &'a str, token: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(pos) = ua[from..].find(token) {
        let start = from + pos;
        let end = start + token.len();
        if start == 0 || !ua.as_bytes()[start - 1].is_ascii_alphanumeric() {
            return Some(&ua[end..]);
        }
        from = end;
    }
    None
}

/// The leading run of digits (the major version), if any.
fn major(text: &str) -> Option<String> {
    let digits: String = text
        .chars()
        .take_while(char::is_ascii_digit)
        .take(6)
        .collect();
    (!digits.is_empty()).then_some(digits)
}

fn version_after(ua: &str, token: &str) -> Option<String> {
    after(ua, token).and_then(major)
}

fn has(ua: &str, token: &str) -> bool {
    ua.contains(token)
}

fn detect_system(ua: &str) -> Detected {
    if has(ua, "Windows Phone") {
        return ("Windows Phone", version_after(ua, "Windows Phone "));
    }
    if has(ua, "Xbox") {
        return ("Xbox", None);
    }
    if let Some(rest) = after(ua, "Windows NT ") {
        let nt: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let version = match nt.as_str() {
            "10.0" => Some("10"),
            "6.3" | "6.2" => Some("8"),
            "6.1" => Some("7"),
            "6.0" => Some("Vista"),
            "5.1" | "5.2" => Some("XP"),
            _ => None,
        };
        return ("Windows", version.map(str::to_owned));
    }
    if has(ua, "Windows") {
        return ("Windows", None);
    }
    if has(ua, "iPad") {
        return ("iPadOS", version_after(ua, "CPU OS "));
    }
    if has(ua, "iPhone") || has(ua, "iPod") {
        let version = version_after(ua, "iPhone OS ").or_else(|| version_after(ua, "CPU OS "));
        return ("iOS", version);
    }
    if has(ua, "Macintosh") || has(ua, "Mac OS X") {
        return ("macOS", version_after(ua, "Mac OS X "));
    }
    if has(ua, "CrOS") {
        return ("ChromeOS", None);
    }
    if has(ua, "KAIOS") || has(ua, "KaiOS") {
        return (
            "KaiOS",
            version_after(ua, "KAIOS/").or_else(|| version_after(ua, "KaiOS/")),
        );
    }
    if has(ua, "HarmonyOS") || has(ua, "OpenHarmony") {
        return ("HarmonyOS", version_after(ua, "OpenHarmony "));
    }
    if has(ua, "Android") {
        return ("Android", version_after(ua, "Android "));
    }
    if has(ua, "Tizen") {
        return ("Tizen", version_after(ua, "Tizen "));
    }
    if has(ua, "PlayStation") {
        return ("PlayStation", None);
    }
    if has(ua, "FreeBSD") {
        return ("FreeBSD", None);
    }
    if has(ua, "OpenBSD") {
        return ("OpenBSD", None);
    }
    if has(ua, "Linux") || has(ua, "X11") {
        return ("Linux", None);
    }
    (OTHER, None)
}

fn detect_browser(ua: &str, system: &str) -> Detected {
    // In-app browsers of large apps, before the engines they embed.
    if has(ua, "FBAN/") || has(ua, "FB_IAB/") || has(ua, "FBAV/") {
        return ("Facebook", version_after(ua, "FBAV/"));
    }
    if let Some(rest) = after(ua, "Instagram ") {
        return ("Instagram", major(rest));
    }
    if has(ua, "MicroMessenger/") {
        return ("WeChat", version_after(ua, "MicroMessenger/"));
    }
    if has(ua, "musical_ly") || has(ua, "BytedanceWebview") {
        return ("TikTok", version_after(ua, "app_version/"));
    }
    if has(ua, "Snapchat") {
        return ("Snapchat", version_after(ua, "Snapchat/"));
    }
    if has(ua, "LinkedInApp") {
        return ("LinkedIn", version_after(ua, "LinkedInApp/"));
    }
    if has(ua, "GSA/") {
        return ("Google App", version_after(ua, "GSA/"));
    }

    // Browsers built on another engine announce their own token in addition
    // to the engine's (Chrome/, Safari/, ...), so they're checked first.
    for token in ["EdgA/", "EdgiOS/", "Edg/", "Edge/"] {
        if let Some(rest) = after(ua, token) {
            return ("Edge", major(rest));
        }
    }
    if let Some(rest) = after(ua, "Opera Mini/") {
        return ("Opera Mini", major(rest));
    }
    for token in ["OPR/", "OPT/", "OPiOS/", "OPX/"] {
        if let Some(rest) = after(ua, token) {
            return ("Opera", major(rest));
        }
    }
    if ua.starts_with("Opera/") {
        let version = version_after(ua, "Version/").or_else(|| version_after(ua, "Opera/"));
        return ("Opera", version);
    }
    if let Some(rest) = after(ua, "SamsungBrowser/") {
        return ("Samsung Internet", major(rest));
    }
    for token in ["YaBrowser/", "YaSearchBrowser/"] {
        if let Some(rest) = after(ua, token) {
            return ("Yandex", major(rest));
        }
    }
    if let Some(rest) = after(ua, "UCBrowser/") {
        return ("UC Browser", major(rest));
    }
    if has(ua, "UCWEB") {
        return ("UC Browser", None);
    }
    if let Some(rest) = after(ua, "Vivaldi/") {
        return ("Vivaldi", major(rest));
    }
    if let Some(rest) = after(ua, "DuckDuckGo/") {
        return ("DuckDuckGo", major(rest));
    }
    if let Some(rest) = after(ua, "Silk/") {
        return ("Silk", major(rest));
    }
    for token in ["Focus/", "Klar/"] {
        if let Some(rest) = after(ua, token) {
            return ("Firefox Focus", major(rest));
        }
    }
    if let Some(rest) = after(ua, "FxiOS/") {
        return ("Firefox", major(rest));
    }
    if let Some(rest) = after(ua, "CriOS/") {
        return ("Chrome", major(rest));
    }
    if system == "Android" && has(ua, "; wv)") {
        return ("Android WebView", version_after(ua, "Chrome/"));
    }
    if let Some(rest) = after(ua, "Firefox/") {
        return ("Firefox", major(rest));
    }
    if let Some(rest) = after(ua, "Chromium/") {
        return ("Chromium", major(rest));
    }
    if let Some(rest) = after(ua, "Chrome/") {
        return ("Chrome", major(rest));
    }
    if has(ua, "Trident/") || has(ua, "MSIE ") {
        let version = version_after(ua, "MSIE ").or_else(|| version_after(ua, "rv:"));
        return ("Internet Explorer", version);
    }
    let apple = matches!(system, "macOS" | "iOS" | "iPadOS");
    if apple && has(ua, "AppleWebKit/") {
        if has(ua, "Safari/") {
            if let Some(rest) = after(ua, "Version/") {
                return ("Safari", major(rest));
            }
        } else if system != "macOS" {
            // WKWebView inside an iOS app: same engine and release cadence as
            // Safari on that system, so it reports the system's major version.
            return ("Safari", version_after(ua, "OS "));
        }
    }
    (OTHER, None)
}

struct Brand {
    name: &'static str,
    version: Option<String>,
    /// Strong brands name a specific browser and override the user agent;
    /// weak ones (`Google Chrome`, `Chromium`, `Android WebView`) only fill
    /// in when the user agent says no more than that.
    strong: bool,
    rank: u8,
}

fn brand(name: &str) -> Option<(&'static str, bool, u8)> {
    Some(match name {
        "Microsoft Edge" => ("Edge", true, 3),
        "Opera" | "Opera GX" => ("Opera", true, 3),
        "Brave" => ("Brave", true, 3),
        "YaBrowser" | "Yandex" => ("Yandex", true, 3),
        "Samsung Internet" => ("Samsung Internet", true, 3),
        "Vivaldi" => ("Vivaldi", true, 3),
        "DuckDuckGo" => ("DuckDuckGo", true, 3),
        "Android WebView" => ("Android WebView", false, 2),
        "Google Chrome" => ("Chrome", false, 1),
        "Chromium" => ("Chromium", false, 0),
        // GREASE brands ("Not?A_Brand", "Not A(Brand", ...) and unknown ones.
        _ => return None,
    })
}

fn best_brand(header: &str) -> Option<Brand> {
    parse_brands(header)
        .into_iter()
        .filter_map(|(name, version)| {
            let (name, strong, rank) = brand(&name)?;
            Some(Brand {
                name,
                version: version.as_deref().and_then(major),
                strong,
                rank,
            })
        })
        .max_by_key(|b| b.rank)
}

/// Parse a `Sec-CH-UA` value (an RFC 8941 list of strings with a `v`
/// parameter) into `(brand, version)` pairs. Malformed members are skipped.
fn parse_brands(header: &str) -> Vec<(String, Option<String>)> {
    let b = header.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && (b[*i] == b' ' || b[*i] == b'\t') {
            *i += 1;
        }
    };
    let quoted = |i: &mut usize| -> Vec<u8> {
        // Precondition: b[*i] == b'"'.
        *i += 1;
        let mut s = Vec::new();
        while *i < b.len() && b[*i] != b'"' {
            if b[*i] == b'\\' && *i + 1 < b.len() {
                *i += 1;
            }
            s.push(b[*i]);
            *i += 1;
        }
        *i += 1;
        s
    };
    while i < b.len() && out.len() < 16 {
        skip_ws(&mut i);
        if i >= b.len() {
            break;
        }
        if b[i] != b'"' {
            while i < b.len() && b[i] != b',' {
                i += 1;
            }
            i += 1;
            continue;
        }
        let name = String::from_utf8_lossy(&quoted(&mut i)).into_owned();
        let mut version = None;
        loop {
            skip_ws(&mut i);
            if i >= b.len() || b[i] != b';' {
                break;
            }
            i += 1;
            skip_ws(&mut i);
            let key_start = i;
            while i < b.len() && !matches!(b[i], b'=' | b';' | b',') {
                i += 1;
            }
            let key = header[key_start..i].trim().to_owned();
            if i < b.len() && b[i] == b'=' {
                i += 1;
                let value = if i < b.len() && b[i] == b'"' {
                    quoted(&mut i)
                } else {
                    let start = i;
                    while i < b.len() && !matches!(b[i], b';' | b',' | b' ') {
                        i += 1;
                    }
                    b[start..i].to_vec()
                };
                if key == "v" {
                    version = Some(String::from_utf8_lossy(&value).into_owned());
                }
            }
        }
        while i < b.len() && b[i] != b',' {
            i += 1;
        }
        i += 1;
        out.push((name, version));
    }
    out
}

fn platform_from_hint(value: &str) -> Option<&'static str> {
    Some(match value.trim().trim_matches('"') {
        "Windows" => "Windows",
        "macOS" => "macOS",
        "iOS" => "iOS",
        "Android" => "Android",
        "Linux" => "Linux",
        "Chrome OS" | "Chromium OS" => "ChromeOS",
        _ => return None,
    })
}

fn same_system(hint: &str, detected: &str) -> bool {
    hint == detected || (hint == "iOS" && detected == "iPadOS")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(ua: &str, browser: &str, bv: Option<&str>, system: &str, sv: Option<&str>) {
        let info = parse(ua, &ClientHints::default());
        let expected = UaInfo {
            browser: browser.into(),
            browser_version: bv.map(Into::into),
            system: system.into(),
            system_version: sv.map(Into::into),
        };
        assert_eq!(info, expected, "for {ua}");
    }

    #[test]
    fn desktop_browsers() {
        check(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            "Chrome",
            Some("131"),
            "Windows",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.2903.70",
            "Edge",
            Some("131"),
            "Windows",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0",
            "Firefox",
            Some("133"),
            "Windows",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Windows NT 6.1; WOW64; Trident/7.0; rv:11.0) like Gecko",
            "Internet Explorer",
            Some("11"),
            "Windows",
            Some("7"),
        );
        check(
            "Mozilla/5.0 (Windows NT 6.3; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/109.0.0.0 Safari/537.36",
            "Chrome",
            Some("109"),
            "Windows",
            Some("8"),
        );
        check(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
            "Safari",
            Some("18"),
            "macOS",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:133.0) Gecko/20100101 Firefox/133.0",
            "Firefox",
            Some("133"),
            "macOS",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            "Chrome",
            Some("131"),
            "macOS",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            "Chrome",
            Some("131"),
            "Linux",
            None,
        );
        check(
            "Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
            "Firefox",
            Some("133"),
            "Linux",
            None,
        );
        check(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chromium/120.0.6099.224 Chrome/120.0.6099.224 Safari/537.36",
            "Chromium",
            Some("120"),
            "Linux",
            None,
        );
        check(
            "Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            "Chrome",
            Some("131"),
            "ChromeOS",
            None,
        );
        check(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 OPR/115.0.0.0",
            "Opera",
            Some("115"),
            "Windows",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 YaBrowser/24.12.0.0 Safari/537.36",
            "Yandex",
            Some("24"),
            "Windows",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 Vivaldi/7.0.3495.18",
            "Vivaldi",
            Some("7"),
            "Windows",
            Some("10"),
        );
        check(
            "Opera/9.80 (Windows NT 6.1; WOW64) Presto/2.12.388 Version/12.18",
            "Opera",
            Some("12"),
            "Windows",
            Some("7"),
        );
        check(
            "Mozilla/5.0 (X11; FreeBSD amd64; rv:128.0) Gecko/20100101 Firefox/128.0",
            "Firefox",
            Some("128"),
            "FreeBSD",
            None,
        );
    }

    #[test]
    fn mobile_browsers() {
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
            "Safari",
            Some("18"),
            "iOS",
            Some("18"),
        );
        check(
            "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
            "Safari",
            Some("17"),
            "iPadOS",
            Some("17"),
        );
        check(
            "Mozilla/5.0 (iPod touch; CPU iPhone OS 15_8 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Mobile/15E148 Safari/604.1",
            "Safari",
            Some("15"),
            "iOS",
            Some("15"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148",
            "Safari",
            Some("17"),
            "iOS",
            Some("17"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1",
            "Chrome",
            Some("131"),
            "iOS",
            Some("18"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/133.0 Mobile/15E148 Safari/605.1.15",
            "Firefox",
            Some("133"),
            "iOS",
            Some("18"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 EdgiOS/131.2903.68 Mobile/15E148 Safari/605.1.15",
            "Edge",
            Some("131"),
            "iOS",
            Some("18"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) GSA/343.0.695551749 Mobile/15E148 Safari/604.1",
            "Google App",
            Some("343"),
            "iOS",
            Some("17"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 DuckDuckGo/7 Safari/605.1.15",
            "DuckDuckGo",
            Some("7"),
            "iOS",
            Some("17"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
            "Chrome",
            Some("131"),
            "Android",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 EdgA/131.0.2903.68",
            "Edge",
            Some("131"),
            "Android",
            Some("10"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 14; SAMSUNG SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/26.0 Chrome/122.0.0.0 Mobile Safari/537.36",
            "Samsung Internet",
            Some("26"),
            "Android",
            Some("14"),
        );
        check(
            "Mozilla/5.0 (Android 14; Mobile; rv:133.0) Gecko/133.0 Firefox/133.0",
            "Firefox",
            Some("133"),
            "Android",
            Some("14"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 14; Pixel 8 Build/AP2A.240805.005; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/131.0.6778.39 Mobile Safari/537.36",
            "Android WebView",
            Some("131"),
            "Android",
            Some("14"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 OPR/86.0.0.0",
            "Opera",
            Some("86"),
            "Android",
            Some("10"),
        );
        check(
            "Opera/9.80 (Android; Opera Mini/36.2.2254/119.132; U; id) Presto/2.12.423 Version/12.16",
            "Opera Mini",
            Some("36"),
            "Android",
            None,
        );
        check(
            "Mozilla/5.0 (Linux; U; Android 12; en-US; V2111 Build/SP1A.210812.003) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/123.0.6312.80 UCBrowser/13.7.0.1320 Mobile Safari/537.36",
            "UC Browser",
            Some("13"),
            "Android",
            Some("12"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 DuckDuckGo/5",
            "DuckDuckGo",
            Some("5"),
            "Android",
            Some("14"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 9; KFTRWI) AppleWebKit/537.36 (KHTML, like Gecko) Silk/131.3.1 like Chrome/131.0.6778.135 Safari/537.36",
            "Silk",
            Some("131"),
            "Android",
            Some("9"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Focus/131.0 Chrome/131.0.6778.81 Mobile Safari/537.36",
            "Firefox Focus",
            Some("131"),
            "Android",
            Some("14"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 14; SM-A546B) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 YaBrowser/24.10.5.82.00 SA/3 Mobile Safari/537.36",
            "Yandex",
            Some("24"),
            "Android",
            Some("14"),
        );
        check(
            "Mozilla/5.0 (Mobile; Nokia 8110 4G; rv:48.0) Gecko/48.0 Firefox/48.0 KAIOS/2.5",
            "Firefox",
            Some("48"),
            "KaiOS",
            Some("2"),
        );
        check(
            "Mozilla/5.0 (Windows Phone 10.0; Android 6.0.1; Microsoft; Lumia 950) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/52.0.2743.116 Mobile Safari/537.36 Edge/15.15063",
            "Edge",
            Some("15"),
            "Windows Phone",
            Some("10"),
        );
    }

    #[test]
    fn in_app_browsers() {
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 [FBAN/FBIOS;FBAV/470.0.0.40.97;FBBV/619048046;FBDV/iPhone15,2;FBMD/iPhone;FBSN/iOS;FBSV/17.5;FBSS/3;FBID/phone;FBLC/en_US;FBOP/5]",
            "Facebook",
            Some("470"),
            "iOS",
            Some("17"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 14; SM-S911B Build/UP1A.231005.007; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/131.0.6778.39 Mobile Safari/537.36 [FB_IAB/FB4A;FBAV/490.0.0.50.80;]",
            "Facebook",
            Some("490"),
            "Android",
            Some("14"),
        );
        check(
            "Mozilla/5.0 (Linux; Android 13; SM-A536B Build/TP1A.220624.014; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/130.0.6723.107 Mobile Safari/537.36 Instagram 356.0.0.41.101 Android (33/13; 450dpi; 1080x2177; samsung; SM-A536B; a53x; s5e8825; en_GB; 654867612)",
            "Instagram",
            Some("356"),
            "Android",
            Some("13"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 LinkedInApp/9.30.1234",
            "LinkedIn",
            Some("9"),
            "iOS",
            Some("17"),
        );
        check(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 MicroMessenger/8.0.49(0x18003137) NetType/WIFI Language/zh_CN",
            "WeChat",
            Some("8"),
            "iOS",
            Some("17"),
        );
    }

    #[test]
    fn unknown_user_agents() {
        check("", OTHER, None, OTHER, None);
        check("SomethingElse/1.0", OTHER, None, OTHER, None);
        check(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/131.0.0.0 Safari/537.36",
            OTHER,
            None,
            "Linux",
            None,
        );
        // An old Android stock browser carries Version/ and Safari/ but isn't Safari.
        check(
            "Mozilla/5.0 (Linux; U; Android 4.0.3; ko-kr; LG-L160L Build/IML74K) AppleWebkit/534.30 (KHTML, like Gecko) Version/4.0 Mobile Safari/534.30",
            OTHER,
            None,
            "Android",
            Some("4"),
        );
    }

    fn with_hints(ua: &str, brands: &str, platform: Option<&str>) -> UaInfo {
        parse(
            ua,
            &ClientHints {
                ua: Some(brands),
                mobile: Some("?0"),
                platform,
            },
        )
    }

    const CHROME_WIN: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    #[test]
    fn hints_identify_brands_the_ua_hides() {
        let brave = with_hints(
            CHROME_WIN,
            r#""Brave";v="131", "Chromium";v="131", "Not_A Brand";v="24""#,
            Some(r#""Windows""#),
        );
        assert_eq!(brave.browser, "Brave");
        assert_eq!(brave.browser_version.as_deref(), Some("131"));
        assert_eq!(brave.system, "Windows");
        assert_eq!(brave.system_version.as_deref(), Some("10"));

        let edge = with_hints(
            CHROME_WIN,
            r#""Microsoft Edge";v="131", "Chromium";v="131", "Not_A Brand";v="24""#,
            None,
        );
        assert_eq!(
            (edge.browser.as_str(), edge.browser_version.as_deref()),
            ("Edge", Some("131"))
        );

        let opera = with_hints(
            CHROME_WIN,
            r#""Chromium";v="130", "Opera GX";v="115", "Not?A_Brand";v="99""#,
            None,
        );
        assert_eq!(
            (opera.browser.as_str(), opera.browser_version.as_deref()),
            ("Opera", Some("115"))
        );
    }

    #[test]
    fn weak_hints_do_not_override_specific_browsers() {
        let samsung = "Mozilla/5.0 (Linux; Android 14; SAMSUNG SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/26.0 Chrome/122.0.0.0 Mobile Safari/537.36";
        let info = with_hints(
            samsung,
            r#""Chromium";v="122", "Not(A:Brand";v="24""#,
            Some(r#""Android""#),
        );
        assert_eq!(info.browser, "Samsung Internet");
        assert_eq!(info.browser_version.as_deref(), Some("26"));

        let fb = "Mozilla/5.0 (Linux; Android 14; SM-S911B Build/UP1A.231005.007; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/131.0.6778.39 Mobile Safari/537.36 [FB_IAB/FB4A;FBAV/490.0.0.50.80;]";
        let info = with_hints(
            fb,
            r#""Android WebView";v="131", "Chromium";v="131", "Not_A Brand";v="24""#,
            Some(r#""Android""#),
        );
        assert_eq!(info.browser, "Facebook");
    }

    #[test]
    fn chrome_hints() {
        let info = with_hints(
            CHROME_WIN,
            r#""Google Chrome";v="131", "Chromium";v="131", "Not_A Brand";v="24""#,
            Some(r#""Windows""#),
        );
        assert_eq!(
            info,
            UaInfo {
                browser: "Chrome".into(),
                browser_version: Some("131".into()),
                system: "Windows".into(),
                system_version: Some("10".into()),
            }
        );
        // Hints alone, with an unhelpful user agent.
        let info = with_hints(
            "Mozilla/5.0",
            r#""Google Chrome";v="131""#,
            Some(r#""macOS""#),
        );
        assert_eq!(info.browser, "Chrome");
        assert_eq!(info.browser_version.as_deref(), Some("131"));
        assert_eq!(info.system, "macOS");
        assert_eq!(info.system_version, None);
    }

    #[test]
    fn platform_hint_overrides_system_without_version() {
        // Chrome for Android in "desktop site" mode sends a Linux UA.
        let desktop_mode = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        let info = with_hints(
            desktop_mode,
            r#""Google Chrome";v="131""#,
            Some(r#""Android""#),
        );
        assert_eq!(info.system, "Android");
        assert_eq!(info.system_version, None);

        let cros = with_hints(
            desktop_mode,
            r#""Google Chrome";v="131""#,
            Some(r#""Chrome OS""#),
        );
        assert_eq!(cros.system, "ChromeOS");

        let unknown = with_hints(
            CHROME_WIN,
            r#""Google Chrome";v="131""#,
            Some(r#""Unknown""#),
        );
        assert_eq!(unknown.system, "Windows");
    }

    #[test]
    fn brand_list_parsing() {
        assert_eq!(
            parse_brands(r#""Not?A_Brand";v="99", "Chromium";v="130", "Google Chrome";v="130""#),
            vec![
                ("Not?A_Brand".to_owned(), Some("99".to_owned())),
                ("Chromium".to_owned(), Some("130".to_owned())),
                ("Google Chrome".to_owned(), Some("130".to_owned())),
            ]
        );
        // GREASE brands may contain separators; escapes and odd spacing.
        assert_eq!(
            parse_brands(r#""Not;A=Brand" ; v="8",  "Chro\"mium";v=130;x, junk, "Edge""#),
            vec![
                ("Not;A=Brand".to_owned(), Some("8".to_owned())),
                ("Chro\"mium".to_owned(), Some("130".to_owned())),
                ("Edge".to_owned(), None),
            ]
        );
        assert!(parse_brands("").is_empty());
        assert!(parse_brands("\"unterminated").len() <= 1);
        assert!(best_brand(r#""Not A(Brand";v="99""#).is_none());
    }

    #[test]
    fn word_boundaries() {
        assert_eq!(after("HeadlessChrome/1 Chrome/2", "Chrome/"), Some("2"));
        assert_eq!(after("HeadlessChrome/1", "Chrome/"), None);
        assert_eq!(major("10_15_7"), Some("10".into()));
        assert_eq!(major("x"), None);
    }

    #[test]
    fn hostile_input_does_not_panic() {
        for ua in [
            "Chrome/",
            "Windows NT ",
            "Instagram ",
            "é Chrome/é",
            "\u{0}\u{ffff}",
        ] {
            let _ = parse(
                ua,
                &ClientHints {
                    ua: Some(ua),
                    mobile: Some(ua),
                    platform: Some(ua),
                },
            );
        }
        let long = "Mozilla/5.0 ".repeat(1000);
        let _ = parse(&long, &ClientHints::default());
    }
}
