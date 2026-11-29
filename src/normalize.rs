// SPDX-License-Identifier: MIT OR Apache-2.0

//! URL, path and referrer normalisation (SPEC §5.1, §5.2).
//!
//! # Canonical percent-encoding
//!
//! Paths and query components are rewritten byte by byte so that equivalent
//! spellings of a URL produce the same stored string:
//!
//! 1. A valid escape `%XY` whose decoded byte is *unreserved* (RFC 3986
//!    §2.3: `A–Z a–z 0–9 - . _ ~`) is replaced by that character, so `%41`
//!    becomes `A` and `%7e` becomes `~`.
//! 2. Any other valid escape is kept, with its hex digits upper-cased
//!    (`%2f` → `%2F`). Reserved characters are never decoded, because that
//!    could change the URL's meaning.
//! 3. A `%` not followed by two hex digits is encoded as `%25`.
//! 4. Literal bytes allowed in the component are kept as they are: unreserved
//!    characters, the sub-delimiters `! $ & ' ( ) * + , ; =`, and `: @ /`;
//!    in a query key or value also `?`, but not `&` or `=`, which separate
//!    parameters (a literal `=` inside a value is kept). `+` is kept as a
//!    literal, never turned into `%20`.
//! 5. Every other byte, including non-ASCII UTF-8 bytes, is encoded as
//!    `%XY` with upper-case hex.
//!
//! Dot segments (`/a/./b/../c`) are resolved by the WHATWG URL parser.
//! Repeated slashes inside a path are kept as they are. Trailing slashes are
//! removed, except that the root path stays `/`.

use std::collections::HashSet;
use std::sync::OnceLock;

use percent_encoding::percent_decode_str;
use serde::Deserialize;
use url::Url;

/// How the query string of a page URL is treated for one site.
#[derive(Debug, Clone, Default)]
pub struct QueryPolicy {
    /// Drop the whole query string ("strip all query parameters").
    pub strip_all: bool,
    /// Site-specific parameter names to strip, in addition to the built-in list.
    pub extra_strip: Vec<String>,
}

/// Campaign tags parsed from `utm_*` parameters of the landing URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Campaign {
    pub source: Option<String>,
    pub medium: Option<String>,
    pub campaign: Option<String>,
    pub content: Option<String>,
    pub term: Option<String>,
}

impl Campaign {
    pub fn is_empty(&self) -> bool {
        self.source.is_none()
            && self.medium.is_none()
            && self.campaign.is_none()
            && self.content.is_none()
            && self.term.is_none()
    }
}

/// A page URL after normalisation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageUrl {
    /// Lower-cased host without port; empty when the input was a bare path.
    pub host: String,
    /// Normalised pathname only (no query), e.g. `/docs/install`.
    pub pathname: String,
    /// What is stored: pathname plus `?` and the normalised query, if any.
    pub path: String,
    pub campaign: Campaign,
}

/// A referrer reduced to scheme, host and path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Referrer {
    /// `scheme://host/path` with no query or fragment (for `android-app://`
    /// referrers, `android-app://<package>`).
    pub url: String,
    /// Lower-cased host (for `android-app://` referrers, the package name).
    pub host: String,
    /// True for `android-app://` referrers.
    pub android_app: bool,
}

/// Longest stored page path and referrer URL, in bytes. Input limits count
/// characters before percent-encoding, which can grow them up to 12-fold;
/// these bound what a single hit adds to the dictionaries.
pub const MAX_STORED_PATH: usize = 4096;
pub const MAX_STORED_REFERRER: usize = 4096;

/// Maximum length, in characters, of one campaign value.
const CAMPAIGN_VALUE_MAX: usize = 200;

/// Maximum length, in characters, of an event name.
const EVENT_NAME_MAX: usize = 100;

/// Base used to parse bare paths; never appears in output.
const PATH_BASE: &str = "http://path.invalid";

#[derive(Debug, Deserialize)]
struct ParamFile {
    #[serde(default)]
    group: Vec<ParamGroup>,
}

#[derive(Debug, Deserialize)]
struct ParamGroup {
    #[allow(dead_code)]
    vendor: String,
    #[serde(default)]
    exact: Vec<String>,
    #[serde(default)]
    prefix: Vec<String>,
}

/// The built-in tracking-parameter list from `data/tracking-params.toml`.
struct TrackingParams {
    exact: HashSet<String>,
    prefixes: Vec<String>,
}

impl TrackingParams {
    fn parse(text: &str) -> Result<TrackingParams, String> {
        let file: ParamFile = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut exact = HashSet::new();
        let mut prefixes = Vec::new();
        for group in file.group {
            for name in group.exact {
                let name = name.to_ascii_lowercase();
                if name.is_empty() {
                    return Err("empty parameter name".into());
                }
                exact.insert(name);
            }
            for prefix in group.prefix {
                let prefix = prefix.to_ascii_lowercase();
                if prefix.is_empty() {
                    return Err("empty parameter prefix".into());
                }
                prefixes.push(prefix);
            }
        }
        Ok(TrackingParams { exact, prefixes })
    }

    fn builtin() -> &'static TrackingParams {
        static PARAMS: OnceLock<TrackingParams> = OnceLock::new();
        PARAMS.get_or_init(|| {
            TrackingParams::parse(include_str!("../data/tracking-params.toml"))
                .unwrap_or_else(|e| panic!("data/tracking-params.toml is invalid: {e}"))
        })
    }

    /// `key` is the decoded, lower-cased parameter name.
    fn matches(&self, key: &str) -> bool {
        self.exact.contains(key) || self.prefixes.iter().any(|p| key.starts_with(p.as_str()))
    }
}

/// True for RFC 3986 unreserved characters.
fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Which literal characters a component may keep unencoded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Component {
    Path,
    /// A query key or value: `&` and `=` are encoded, except `=` in values.
    QueryKey,
    QueryValue,
}

fn is_allowed_literal(b: u8, component: Component) -> bool {
    if is_unreserved(b) {
        return true;
    }
    match b {
        b'!' | b'$' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b':' | b'@' | b'/' => true,
        b'&' => component == Component::Path,
        b'=' => component != Component::QueryKey,
        b'?' => component != Component::Path,
        _ => false,
    }
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn push_escape(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[(b >> 4) as usize] as char);
    out.push(HEX[(b & 0xf) as usize] as char);
}

/// Rewrite `input` into the canonical percent-encoding described in the
/// module documentation.
fn canonical_encode(input: &str, component: Component) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            let decoded = bytes
                .get(i + 1)
                .and_then(|&h| hex_value(h))
                .zip(bytes.get(i + 2).and_then(|&l| hex_value(l)))
                .map(|(h, l)| (h << 4) | l);
            match decoded {
                Some(d) if is_unreserved(d) => out.push(d as char),
                Some(d) => push_escape(&mut out, d),
                None => {
                    push_escape(&mut out, b'%');
                    i += 1;
                    continue;
                }
            }
            i += 3;
        } else {
            if is_allowed_literal(b, component) {
                out.push(b as char);
            } else {
                push_escape(&mut out, b);
            }
            i += 1;
        }
    }
    out
}

/// Remove trailing slashes, keeping the root `/`.
fn trim_trailing_slashes(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

/// Fully decode a query component for comparisons (`+` counts as a space).
fn decode_query_component(raw: &str) -> String {
    let spaced = raw.replace('+', " ");
    percent_decode_str(&spaced).decode_utf8_lossy().into_owned()
}

/// Trim and cap a campaign value; `None` if empty.
fn campaign_value(raw: &str) -> Option<String> {
    let decoded = decode_query_component(raw);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(CAMPAIGN_VALUE_MAX).collect())
    }
}

/// Parse campaign tags and build the normalised query string.
fn normalize_query(query: &str, policy: &QueryPolicy) -> (Campaign, String) {
    let builtin = TrackingParams::builtin();
    let extra: Vec<String> = policy
        .extra_strip
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut campaign = Campaign::default();
    let mut kept: Vec<(String, Option<String>)> = Vec::new();

    for piece in query.split('&') {
        if piece.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = match piece.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (piece, None),
        };
        let key = decode_query_component(raw_key).to_lowercase();

        if let Some(tag) = key.strip_prefix("utm_") {
            let slot = match tag {
                "source" => Some(&mut campaign.source),
                "medium" => Some(&mut campaign.medium),
                "campaign" => Some(&mut campaign.campaign),
                "content" => Some(&mut campaign.content),
                "term" => Some(&mut campaign.term),
                _ => None,
            };
            if let Some(slot) = slot.filter(|slot| slot.is_none()) {
                *slot = raw_value.and_then(campaign_value);
            }
            continue;
        }
        if policy.strip_all || builtin.matches(&key) || extra.contains(&key) {
            continue;
        }
        if raw_key.is_empty() && raw_value.is_none_or(str::is_empty) {
            continue;
        }
        kept.push((
            canonical_encode(raw_key, Component::QueryKey),
            raw_value.map(|v| canonical_encode(v, Component::QueryValue)),
        ));
    }

    // Stable: duplicate keys keep their original relative order.
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (key, value) in kept {
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(&key);
        if let Some(value) = value {
            out.push('=');
            out.push_str(&value);
        }
    }
    (campaign, out)
}

/// Normalise a page URL (absolute `http(s)` URL, or a path starting with `/`).
/// Returns `None` when the input can't be parsed or uses another scheme.
///
/// A protocol-relative input (`//example.com/x`) is read as an `https` URL,
/// so its host is checked like any other.
pub fn normalize_page_url(input: &str, policy: &QueryPolicy) -> Option<PageUrl> {
    let input = input.trim();
    let (url, bare_path) = if input.starts_with("//") {
        (Url::parse(&format!("https:{input}")).ok()?, false)
    } else if input.starts_with('/') {
        let base = Url::parse(PATH_BASE).expect("valid base URL");
        (base.join(input).ok()?, true)
    } else {
        (Url::parse(input).ok()?, false)
    };
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = if bare_path {
        String::new()
    } else {
        let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        host
    };

    let pathname = trim_trailing_slashes(&canonical_encode(url.path(), Component::Path)).to_owned();
    let (campaign, query) = normalize_query(url.query().unwrap_or(""), policy);
    let path = if query.is_empty() {
        pathname.clone()
    } else {
        format!("{pathname}?{query}")
    };
    if path.len() > MAX_STORED_PATH {
        return None;
    }
    Some(PageUrl {
        host,
        pathname,
        path,
        campaign,
    })
}

/// Parse an `android-app://<package>[/…]` referrer.
fn android_app_referrer(input: &str) -> Option<Referrer> {
    const SCHEME: &str = "android-app://";
    let head = input.get(..SCHEME.len())?;
    if !head.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = &input[SCHEME.len()..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let package = rest[..end].to_ascii_lowercase();
    let valid = !package.is_empty()
        && package.len() <= 255
        && package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
        && !package.starts_with('.')
        && !package.ends_with('.');
    if !valid {
        return None;
    }
    Some(Referrer {
        url: format!("android-app://{package}"),
        host: package,
        android_app: true,
    })
}

/// Normalise a referrer. Returns `None` for empty or unparseable values.
pub fn normalize_referrer(input: &str) -> Option<Referrer> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Some(app) = android_app_referrer(input) {
        return Some(app);
    }
    let url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let path = canonical_encode(url.path(), Component::Path);
    let mut path = trim_trailing_slashes(&path);
    if host.len() + path.len() + 8 > MAX_STORED_REFERRER {
        // The host is what attribution needs.
        path = "";
    }
    if host.len() + 8 > MAX_STORED_REFERRER {
        return None;
    }
    Some(Referrer {
        url: format!("{}://{host}{path}", url.scheme()),
        host,
        android_app: false,
    })
}

/// Trim an event name and cap it at 100 characters. `None` if empty.
pub fn normalize_event_name(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Trim again: the cut may leave trailing whitespace.
    let capped: String = trimmed.chars().take(EVENT_NAME_MAX).collect();
    Some(capped.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_lengths_are_bounded_after_encoding() {
        // 2,000 four-byte characters encode to about 24 KB.
        let wide = "\u{1F600}".repeat(2000);
        assert!(normalize_page_url(&format!("/{wide}"), &QueryPolicy::default()).is_none());
        assert!(
            normalize_page_url(
                &format!("/{}", "\u{e9}".repeat(300)),
                &QueryPolicy::default()
            )
            .is_some()
        );
        let r = normalize_referrer(&format!("https://search.example/{wide}")).unwrap();
        assert_eq!(r.url, "https://search.example");
        assert_eq!(r.host, "search.example");
    }

    fn page(input: &str) -> PageUrl {
        normalize_page_url(input, &QueryPolicy::default()).expect(input)
    }

    fn path(input: &str) -> String {
        page(input).path
    }

    #[test]
    fn tracking_params_file_is_valid() {
        let params = TrackingParams::parse(include_str!("../data/tracking-params.toml")).unwrap();
        for name in [
            "gclid", "fbclid", "msclkid", "mc_eid", "_hsenc", "mkt_tok", "_gl",
        ] {
            assert!(params.matches(name), "{name}");
        }
        assert!(params.matches("mtm_campaign"));
        assert!(!params.matches("page"));
    }

    #[test]
    fn absolute_url_basics() {
        let p = page("HTTPS://Example.COM:8443/Docs/Install/?b=2&a=1#section");
        assert_eq!(p.host, "example.com");
        assert_eq!(p.pathname, "/Docs/Install");
        assert_eq!(p.path, "/Docs/Install?a=1&b=2");
        assert!(p.campaign.is_empty());
    }

    #[test]
    fn root_and_trailing_slashes() {
        assert_eq!(path("https://example.com"), "/");
        assert_eq!(path("https://example.com/"), "/");
        assert_eq!(path("https://example.com/docs/"), "/docs");
        assert_eq!(path("https://example.com/docs//"), "/docs");
        assert_eq!(path("https://example.com//"), "/");
        assert_eq!(path("https://example.com/?a=1"), "/?a=1");
    }

    #[test]
    fn repeated_inner_slashes_are_kept() {
        assert_eq!(path("https://example.com/a//b"), "/a//b");
    }

    #[test]
    fn dot_segments_are_resolved() {
        assert_eq!(path("https://example.com/a/./b/../c"), "/a/c");
        assert_eq!(path("/a/b/%2e%2e/c"), "/a/c");
        assert_eq!(path("https://example.com/../../x"), "/x");
    }

    #[test]
    fn case_is_preserved_in_path() {
        assert_ne!(
            path("https://example.com/Docs"),
            path("https://example.com/docs")
        );
    }

    #[test]
    fn bare_paths() {
        let p = page("/pricing?plan=pro&utm_source=x");
        assert_eq!(p.host, "");
        assert_eq!(p.path, "/pricing?plan=pro");
        assert_eq!(p.campaign.source.as_deref(), Some("x"));
        assert_eq!(page("/").path, "/");
    }

    #[test]
    fn protocol_relative_has_a_host() {
        let p = page("//Evil.example/x");
        assert_eq!(p.host, "evil.example");
        assert_eq!(p.path, "/x");
    }

    #[test]
    fn rejects_garbage_and_other_schemes() {
        let policy = QueryPolicy::default();
        for input in [
            "",
            "   ",
            "not a url",
            "example.com/path",
            "ftp://example.com/",
            "javascript:alert(1)",
            "data:text/html,hi",
            "file:///etc/passwd",
            "http://",
            "mailto:a@example.com",
        ] {
            assert_eq!(normalize_page_url(input, &policy), None, "{input:?}");
        }
    }

    #[test]
    fn idn_hosts_become_punycode() {
        assert_eq!(
            page("https://Bücher.example/").host,
            "xn--bcher-kva.example"
        );
    }

    #[test]
    fn trailing_dot_in_host_is_removed() {
        assert_eq!(page("https://example.com./a").host, "example.com");
    }

    #[test]
    fn percent_encoding_is_canonical() {
        // Unreserved escapes are decoded.
        assert_eq!(path("https://example.com/%41%62c%7e%2D"), "/Abc~-");
        // Other escapes keep upper-case hex and are not decoded.
        assert_eq!(path("https://example.com/a%2fb"), "/a%2Fb");
        assert_eq!(path("https://example.com/a%2Fb"), "/a%2Fb");
        // Non-ASCII is percent-encoded as UTF-8, upper-case.
        assert_eq!(path("https://example.com/caf%c3%a9"), "/caf%C3%A9");
        assert_eq!(path("https://example.com/café"), "/caf%C3%A9");
        // Spaces.
        assert_eq!(path("https://example.com/a b"), "/a%20b");
        // Stray percent signs.
        assert_eq!(path("https://example.com/100%"), "/100%25");
        assert_eq!(path("https://example.com/%zz"), "/%25zz");
        // Allowed literals are kept.
        assert_eq!(
            path("https://example.com/a:b@c!$'()*+,;=&"),
            "/a:b@c!$'()*+,;=&"
        );
    }

    #[test]
    fn query_encoding_is_canonical() {
        assert_eq!(path("https://example.com/?q=a%2bb"), "/?q=a%2Bb");
        assert_eq!(path("https://example.com/?q=a+b"), "/?q=a+b");
        assert_eq!(path("https://example.com/?q=%61"), "/?q=a");
        assert_eq!(path("https://example.com/?q=x=y"), "/?q=x=y");
        assert_eq!(path("https://example.com/?q=a%26b"), "/?q=a%26b");
        assert_eq!(path("https://example.com/?q=%3D"), "/?q=%3D");
        assert_eq!(path("https://example.com/?q=é"), "/?q=%C3%A9");
        assert_eq!(path("https://example.com/?q=a/b?c"), "/?q=a/b?c");
        // The same query spelled two ways is stored once.
        assert_eq!(
            path("https://example.com/?b=%7E&a=%c3%a9"),
            path("https://example.com/?a=%C3%A9&b=~")
        );
    }

    #[test]
    fn query_is_sorted_stably() {
        assert_eq!(path("https://example.com/?c=3&a=1&b=2"), "/?a=1&b=2&c=3");
        assert_eq!(
            path("https://example.com/?b=2&a=x&a=y&a=w"),
            "/?a=x&a=y&a=w&b=2"
        );
    }

    #[test]
    fn empty_query_and_empty_pieces() {
        assert_eq!(path("https://example.com/docs?"), "/docs");
        assert_eq!(path("https://example.com/docs?&&"), "/docs");
        assert_eq!(path("https://example.com/docs?="), "/docs");
        assert_eq!(path("https://example.com/docs?a&&b="), "/docs?a&b=");
    }

    #[test]
    fn utm_parameters_become_the_campaign() {
        let p = page(
            "https://example.com/?UTM_Source=News%20letter&utm_medium=+email+&utm_campaign=spring\
             &utm_content=hero&utm_term=shoes&utm_id=123&page=2",
        );
        assert_eq!(p.path, "/?page=2");
        assert_eq!(p.campaign.source.as_deref(), Some("News letter"));
        assert_eq!(p.campaign.medium.as_deref(), Some("email"));
        assert_eq!(p.campaign.campaign.as_deref(), Some("spring"));
        assert_eq!(p.campaign.content.as_deref(), Some("hero"));
        assert_eq!(p.campaign.term.as_deref(), Some("shoes"));
    }

    #[test]
    fn utm_edge_cases() {
        let p = page("https://example.com/?utm_source=&utm_medium&utm_source=b&utm_source=c");
        assert_eq!(p.campaign.source.as_deref(), Some("b"));
        assert_eq!(p.campaign.medium, None);
        assert_eq!(p.path, "/");

        let long = "x".repeat(300);
        let p = page(&format!("https://example.com/?utm_campaign={long}"));
        assert_eq!(p.campaign.campaign.as_ref().unwrap().chars().count(), 200);

        // Encoded key.
        let p = page("https://example.com/?utm%5Fsource=enc");
        assert_eq!(p.campaign.source.as_deref(), Some("enc"));
    }

    #[test]
    fn click_ids_are_stripped() {
        assert_eq!(
            path(
                "https://example.com/p?gclid=abc&id=7&fbclid=x&MSCLKID=y&_hsenc=z&mc_eid=1&mtm_kwd=k"
            ),
            "/p?id=7"
        );
    }

    #[test]
    fn site_specific_strip_list() {
        let policy = QueryPolicy {
            strip_all: false,
            extra_strip: vec!["Ref".into(), " session ".into(), "".into()],
        };
        let p = normalize_page_url("https://example.com/?ref=hn&session=1&q=a", &policy).unwrap();
        assert_eq!(p.path, "/?q=a");
    }

    #[test]
    fn strip_all_keeps_the_campaign() {
        let policy = QueryPolicy {
            strip_all: true,
            extra_strip: vec![],
        };
        let p = normalize_page_url("https://example.com/a/?q=1&utm_source=x#f", &policy).unwrap();
        assert_eq!(p.path, "/a");
        assert_eq!(p.campaign.source.as_deref(), Some("x"));
    }

    #[test]
    fn referrer_basics() {
        let r = normalize_referrer("https://News.YCombinator.com:443/item?id=1#c").unwrap();
        assert_eq!(r.url, "https://news.ycombinator.com/item");
        assert_eq!(r.host, "news.ycombinator.com");
        assert!(!r.android_app);

        assert_eq!(
            normalize_referrer("https://www.google.com/").unwrap().url,
            "https://www.google.com/"
        );
        assert_eq!(
            normalize_referrer("https://www.google.com").unwrap().url,
            "https://www.google.com/"
        );
        assert_eq!(
            normalize_referrer("http://example.com:8080/blog/post/")
                .unwrap()
                .url,
            "http://example.com/blog/post"
        );
        assert_eq!(
            normalize_referrer("https://example.com/caf%c3%a9")
                .unwrap()
                .url,
            "https://example.com/caf%C3%A9"
        );
    }

    #[test]
    fn referrer_rejects_garbage() {
        for input in [
            "",
            "  ",
            "garbage",
            "ftp://x.example/",
            "about:blank",
            "chrome://newtab/",
            "android-app://",
            "android-app://bad pkg/",
        ] {
            assert_eq!(normalize_referrer(input), None, "{input:?}");
        }
    }

    #[test]
    fn android_app_referrers() {
        let r = normalize_referrer("android-app://com.Google.android.gm/").unwrap();
        assert_eq!(r.url, "android-app://com.google.android.gm");
        assert_eq!(r.host, "com.google.android.gm");
        assert!(r.android_app);

        let r = normalize_referrer("ANDROID-APP://com.slack/https/slack.com/x?y").unwrap();
        assert_eq!(r.url, "android-app://com.slack");
        assert_eq!(r.host, "com.slack");
    }

    #[test]
    fn event_names() {
        assert_eq!(normalize_event_name("  signup "), Some("signup".into()));
        assert_eq!(normalize_event_name("   "), None);
        assert_eq!(normalize_event_name(""), None);
        let long = "é".repeat(150);
        assert_eq!(normalize_event_name(&long).unwrap().chars().count(), 100);
        assert_eq!(
            normalize_event_name("Download Mac"),
            Some("Download Mac".into())
        );
    }
}
