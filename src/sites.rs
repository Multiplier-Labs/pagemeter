// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sites and their settings (SPEC §3, §4.6, §4.7, §5.1).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, RwLock};

use ipnet::IpNet;
use rusqlite::{Connection, OptionalExtension, params};

use crate::normalize::QueryPolicy;

/// A site's ingestion-relevant settings, cached in memory by the server.
#[derive(Debug, Clone)]
pub struct Site {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub timezone: String,
    pub enabled: bool,
    /// Lower-cased hostnames without port.
    pub domains: Vec<String>,
    pub include_subdomains: bool,
    pub allow_local: bool,
    pub honour_gpc: bool,
    pub query: QueryPolicy,
    pub excluded_paths: Vec<String>,
    pub ignored_ips: Vec<IpNet>,
    pub retention_months: Option<u32>,
    /// Public dashboard slug (§9.4), if the site is public.
    pub public_slug: Option<String>,
    pub public_feed: bool,
    pub public_referrers: bool,
}

impl Site {
    /// Whether `host` (lower-case, no port) is one of the site's domains.
    pub fn owns_host(&self, host: &str) -> bool {
        let host = host.strip_suffix('.').unwrap_or(host);
        self.domains.iter().any(|d| {
            host == d
                || (self.include_subdomains
                    && host.len() > d.len()
                    && host.ends_with(d.as_str())
                    && host.as_bytes()[host.len() - d.len() - 1] == b'.')
        })
    }

    pub fn is_excluded_path(&self, pathname: &str) -> bool {
        self.excluded_paths.iter().any(|g| glob_match(g, pathname))
    }

    pub fn is_ignored_ip(&self, ip: IpAddr) -> bool {
        let ip = canonical_ip(ip);
        self.ignored_ips.iter().any(|n| n.contains(&ip))
    }
}

/// IPv4-mapped IPv6 addresses (`::ffff:1.2.3.4`) are treated as IPv4.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

/// Glob match where `*` matches any run of characters (including `/`).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

pub fn valid_code(code: &str) -> bool {
    (2..=40).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn valid_timezone(tz: &str) -> bool {
    jiff::tz::TimeZone::get(tz).is_ok()
}

/// Normalise a domain as entered by a user: lower-case, no scheme, port,
/// path or trailing dot.
pub fn normalize_domain(input: &str) -> Option<String> {
    let s = input.trim().to_ascii_lowercase();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(&s);
    let s = s.split(['/', '?', '#']).next().unwrap_or("");
    let s = match s.rsplit_once(':') {
        Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) && !h.contains(':') => h,
        _ => s,
    };
    let s = s.strip_suffix('.').unwrap_or(s);
    if s.is_empty() || s.contains(char::is_whitespace) {
        return None;
    }
    // IDNs are stored in their ASCII (punycode) form, as `url` reports them.
    let ascii = url::Host::parse(s).ok()?.to_string();
    Some(ascii)
}

fn split_lines(s: &str) -> Vec<String> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// Load every site with its domains and ignored IPs.
pub fn load_all(conn: &Connection) -> rusqlite::Result<Vec<Site>> {
    let mut domains: HashMap<i64, Vec<String>> = HashMap::new();
    let mut stmt = conn.prepare("SELECT site_id, domain FROM site_domains ORDER BY domain")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, d) = row?;
        domains.entry(id).or_default().push(d);
    }
    let mut ips: HashMap<i64, Vec<IpNet>> = HashMap::new();
    let mut stmt = conn.prepare("SELECT site_id, cidr FROM site_ignored_ips ORDER BY cidr")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, c) = row?;
        if let Some(net) = parse_ip_or_cidr(&c) {
            ips.entry(id).or_default().push(net);
        }
    }
    let mut stmt = conn.prepare(
        "SELECT id, code, name, timezone, enabled, include_subdomains, allow_local, honour_gpc,
                strip_all_query, strip_params, excluded_paths, retention_months,
                public_slug, public_feed, public_referrers
         FROM sites ORDER BY code",
    )?;
    let rows = stmt.query_map([], |r| {
        let id: i64 = r.get(0)?;
        Ok(Site {
            id,
            code: r.get(1)?,
            name: r.get(2)?,
            timezone: r.get(3)?,
            enabled: r.get(4)?,
            domains: domains.remove(&id).unwrap_or_default(),
            include_subdomains: r.get(5)?,
            allow_local: r.get(6)?,
            honour_gpc: r.get(7)?,
            query: QueryPolicy {
                strip_all: r.get(8)?,
                extra_strip: split_lines(&r.get::<_, String>(9)?),
            },
            excluded_paths: split_lines(&r.get::<_, String>(10)?),
            ignored_ips: ips.remove(&id).unwrap_or_default(),
            retention_months: r.get(11)?,
            public_slug: r.get(12)?,
            public_feed: r.get(13)?,
            public_referrers: r.get(14)?,
        })
    })?;
    rows.collect()
}

pub fn find(conn: &Connection, code: &str) -> rusqlite::Result<Option<Site>> {
    Ok(load_all(conn)?.into_iter().find(|s| s.code == code))
}

/// Accept a bare IP (as a /32 or /128) or a CIDR range.
pub fn parse_ip_or_cidr(s: &str) -> Option<IpNet> {
    let s = s.trim();
    if let Ok(net) = s.parse::<IpNet>() {
        return Some(net.trunc());
    }
    s.parse::<IpAddr>()
        .ok()
        .map(|ip| IpNet::from(canonical_ip(ip)))
}

/// Settings for creating or editing a site. `None` leaves a value unchanged.
#[derive(Debug, Default, Clone)]
pub struct SiteChanges {
    pub name: Option<String>,
    pub timezone: Option<String>,
    pub enabled: Option<bool>,
    pub include_subdomains: Option<bool>,
    pub allow_local: Option<bool>,
    pub honour_gpc: Option<bool>,
    pub strip_all_query: Option<bool>,
    pub strip_params: Option<Vec<String>>,
    pub excluded_paths: Option<Vec<String>>,
    /// `Some(None)` keeps data forever.
    pub retention_months: Option<Option<u32>>,
    pub add_domains: Vec<String>,
    pub remove_domains: Vec<String>,
    pub add_ignored_ips: Vec<String>,
    pub remove_ignored_ips: Vec<String>,
    /// Make the dashboard public (creating a slug) or private (dropping it).
    pub public: Option<bool>,
    /// Replace the public slug, revoking the old link.
    pub regenerate_public_slug: bool,
    pub public_feed: Option<bool>,
    pub public_referrers: Option<bool>,
}

#[derive(Debug)]
pub enum SiteError {
    InvalidCode,
    InvalidTimezone(String),
    InvalidDomain(String),
    InvalidIp(String),
    InvalidRetention(u32),
    NoDomains,
    Exists,
    NotFound,
    Db(rusqlite::Error),
}

impl std::fmt::Display for SiteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SiteError::InvalidCode => {
                write!(f, "site code must be 2–40 characters of a-z, 0-9 and -")
            }
            SiteError::InvalidTimezone(t) => write!(f, "unknown IANA time zone {t:?}"),
            SiteError::InvalidDomain(d) => write!(f, "invalid domain {d:?}"),
            SiteError::InvalidIp(d) => write!(f, "invalid IP address or CIDR range {d:?}"),
            SiteError::InvalidRetention(m) => {
                write!(f, "retention must be 6, 12, 24 or 36 months (got {m})")
            }
            SiteError::NoDomains => write!(f, "a site needs at least one domain"),
            SiteError::Exists => write!(f, "a site with that code already exists"),
            SiteError::NotFound => write!(f, "no such site"),
            SiteError::Db(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for SiteError {}

impl From<rusqlite::Error> for SiteError {
    fn from(e: rusqlite::Error) -> Self {
        SiteError::Db(e)
    }
}

pub const RETENTION_OPTIONS: [u32; 4] = [6, 12, 24, 36];

fn validate(changes: &SiteChanges) -> Result<(), SiteError> {
    if let Some(tz) = &changes.timezone
        && !valid_timezone(tz)
    {
        return Err(SiteError::InvalidTimezone(tz.clone()));
    }
    if let Some(Some(m)) = changes.retention_months
        && !RETENTION_OPTIONS.contains(&m)
    {
        return Err(SiteError::InvalidRetention(m));
    }
    for ip in &changes.add_ignored_ips {
        if parse_ip_or_cidr(ip).is_none() {
            return Err(SiteError::InvalidIp(ip.clone()));
        }
    }
    Ok(())
}

pub fn create(conn: &Connection, code: &str, changes: &SiteChanges) -> Result<i64, SiteError> {
    if !valid_code(code) {
        return Err(SiteError::InvalidCode);
    }
    validate(changes)?;
    if changes.add_domains.is_empty() {
        return Err(SiteError::NoDomains);
    }
    let tx = crate::db::begin(conn)?;
    let exists: bool = tx
        .query_row("SELECT 1 FROM sites WHERE code = ?", [code], |_| Ok(true))
        .optional()?
        .unwrap_or(false);
    if exists {
        return Err(SiteError::Exists);
    }
    tx.execute(
        "INSERT INTO sites (code, name, timezone, created_at) VALUES (?, ?, ?, ?)",
        params![
            code,
            changes.name.as_deref().unwrap_or(code),
            changes.timezone.as_deref().unwrap_or("UTC"),
            jiff::Timestamp::now().as_second()
        ],
    )?;
    let id = tx.last_insert_rowid();
    apply(&tx, id, changes)?;
    tx.commit()?;
    Ok(id)
}

pub fn update(conn: &Connection, code: &str, changes: &SiteChanges) -> Result<(), SiteError> {
    validate(changes)?;
    let tx = crate::db::begin(conn)?;
    let id: i64 = tx
        .query_row("SELECT id FROM sites WHERE code = ?", [code], |r| r.get(0))
        .optional()?
        .ok_or(SiteError::NotFound)?;
    apply(&tx, id, changes)?;
    let remaining: i64 = tx.query_row(
        "SELECT count(*) FROM site_domains WHERE site_id = ?",
        [id],
        |r| r.get(0),
    )?;
    if remaining == 0 {
        return Err(SiteError::NoDomains);
    }
    tx.commit()?;
    Ok(())
}

fn apply(tx: &Connection, id: i64, c: &SiteChanges) -> Result<(), SiteError> {
    let set = |col: &str, v: &dyn rusqlite::ToSql| -> rusqlite::Result<usize> {
        tx.execute(
            &format!("UPDATE sites SET {col} = ? WHERE id = ?"),
            params![v, id],
        )
    };
    if let Some(v) = &c.name {
        set("name", v)?;
    }
    if let Some(v) = &c.timezone {
        set("timezone", v)?;
    }
    if let Some(v) = c.enabled {
        set("enabled", &v)?;
    }
    if let Some(v) = c.include_subdomains {
        set("include_subdomains", &v)?;
    }
    if let Some(v) = c.allow_local {
        set("allow_local", &v)?;
    }
    if let Some(v) = c.honour_gpc {
        set("honour_gpc", &v)?;
    }
    if let Some(v) = c.strip_all_query {
        set("strip_all_query", &v)?;
    }
    if let Some(v) = &c.strip_params {
        set("strip_params", &v.join("\n"))?;
    }
    if let Some(v) = &c.excluded_paths {
        set("excluded_paths", &v.join("\n"))?;
    }
    if let Some(v) = c.retention_months {
        set("retention_months", &v)?;
    }
    if let Some(v) = c.public_feed {
        set("public_feed", &v)?;
    }
    if let Some(v) = c.public_referrers {
        set("public_referrers", &v)?;
    }
    let new_slug = || crate::auth::token::random_token()[..16].to_string();
    match c.public {
        Some(false) => {
            tx.execute("UPDATE sites SET public_slug = NULL WHERE id = ?", [id])?;
        }
        Some(true) => {
            tx.execute(
                "UPDATE sites SET public_slug = ? WHERE id = ? AND public_slug IS NULL",
                params![new_slug(), id],
            )?;
        }
        None => {}
    }
    if c.regenerate_public_slug {
        tx.execute(
            "UPDATE sites SET public_slug = ? WHERE id = ? AND public_slug IS NOT NULL",
            params![new_slug(), id],
        )?;
    }
    for d in &c.add_domains {
        let d = normalize_domain(d).ok_or_else(|| SiteError::InvalidDomain(d.clone()))?;
        tx.execute(
            "INSERT OR IGNORE INTO site_domains (site_id, domain) VALUES (?, ?)",
            params![id, d],
        )?;
    }
    for d in &c.remove_domains {
        let d = normalize_domain(d).unwrap_or_else(|| d.clone());
        tx.execute(
            "DELETE FROM site_domains WHERE site_id = ? AND domain = ?",
            params![id, d],
        )?;
    }
    for ip in &c.add_ignored_ips {
        let net = parse_ip_or_cidr(ip).ok_or_else(|| SiteError::InvalidIp(ip.clone()))?;
        tx.execute(
            "INSERT OR IGNORE INTO site_ignored_ips (site_id, cidr) VALUES (?, ?)",
            params![id, net.to_string()],
        )?;
    }
    for ip in &c.remove_ignored_ips {
        let cidr = parse_ip_or_cidr(ip)
            .map(|n| n.to_string())
            .unwrap_or_else(|| ip.clone());
        tx.execute(
            "DELETE FROM site_ignored_ips WHERE site_id = ? AND cidr = ?",
            params![id, cidr],
        )?;
    }
    Ok(())
}

pub fn delete(conn: &Connection, code: &str) -> Result<(), SiteError> {
    let n = conn.execute("DELETE FROM sites WHERE code = ?", [code])?;
    if n == 0 {
        return Err(SiteError::NotFound);
    }
    Ok(())
}

/// The current `config_version`; changes whenever any site setting changes.
pub fn config_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT value FROM meta WHERE key = 'config_version'",
        [],
        |r| r.get(0),
    )
}

/// In-memory site lookup by code, swapped atomically on reload.
#[derive(Debug, Default)]
pub struct Registry {
    inner: RwLock<Arc<HashMap<String, Arc<Site>>>>,
}

impl Registry {
    pub fn new(sites: Vec<Site>) -> Registry {
        let r = Registry::default();
        r.replace(sites);
        r
    }

    pub fn replace(&self, sites: Vec<Site>) {
        let map = sites
            .into_iter()
            .map(|s| (s.code.clone(), Arc::new(s)))
            .collect();
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(map);
    }

    pub fn get(&self, code: &str) -> Option<Arc<Site>> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(code)
            .cloned()
    }

    pub fn all(&self) -> Vec<Arc<Site>> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(domains: &[&str], subdomains: bool) -> Site {
        Site {
            id: 1,
            code: "t".into(),
            name: "t".into(),
            timezone: "UTC".into(),
            enabled: true,
            domains: domains.iter().map(|s| s.to_string()).collect(),
            include_subdomains: subdomains,
            allow_local: false,
            honour_gpc: false,
            query: QueryPolicy::default(),
            excluded_paths: vec!["/admin/*".into(), "/preview".into()],
            ignored_ips: vec![parse_ip_or_cidr("203.0.113.0/24").unwrap()],
            retention_months: None,
            public_slug: None,
            public_feed: false,
            public_referrers: false,
        }
    }

    #[test]
    fn host_matching() {
        let s = site(&["example.com"], false);
        assert!(s.owns_host("example.com"));
        assert!(s.owns_host("example.com."));
        assert!(!s.owns_host("www.example.com"));
        assert!(!s.owns_host("badexample.com"));
        let s = site(&["example.com"], true);
        assert!(s.owns_host("www.example.com"));
        assert!(s.owns_host("a.b.example.com"));
        assert!(!s.owns_host("badexample.com"));
        assert!(!s.owns_host("example.com.evil.net"));
    }

    #[test]
    fn globs() {
        assert!(glob_match("/admin/*", "/admin/users/1"));
        assert!(glob_match("/admin/*", "/admin/"));
        assert!(!glob_match("/admin/*", "/admin"));
        assert!(glob_match("*.pdf", "/files/a.pdf"));
        assert!(glob_match("/a*b*c", "/aXXbYYc"));
        assert!(!glob_match("/a*b*c", "/aXXbYY"));
        assert!(glob_match("/preview", "/preview"));
        assert!(!glob_match("/preview", "/previews"));
        assert!(glob_match("*", ""));
        let s = site(&["example.com"], false);
        assert!(s.is_excluded_path("/admin/x"));
        assert!(!s.is_excluded_path("/docs"));
    }

    #[test]
    fn ignored_ips() {
        let s = site(&["example.com"], false);
        assert!(s.is_ignored_ip("203.0.113.9".parse().unwrap()));
        assert!(s.is_ignored_ip("::ffff:203.0.113.9".parse().unwrap()));
        assert!(!s.is_ignored_ip("198.51.100.1".parse().unwrap()));
        assert_eq!(
            parse_ip_or_cidr("10.1.2.3/8").unwrap().to_string(),
            "10.0.0.0/8"
        );
        assert_eq!(
            parse_ip_or_cidr("2001:db8::1").unwrap().to_string(),
            "2001:db8::1/128"
        );
        assert!(parse_ip_or_cidr("nope").is_none());
    }

    #[test]
    fn domains_and_codes() {
        assert_eq!(
            normalize_domain("https://Example.COM:8443/x").unwrap(),
            "example.com"
        );
        assert_eq!(normalize_domain("example.com.").unwrap(), "example.com");
        assert_eq!(
            normalize_domain("bücher.example").unwrap(),
            "xn--bcher-kva.example"
        );
        assert_eq!(normalize_domain("localhost").unwrap(), "localhost");
        assert!(normalize_domain(" ").is_none());
        assert!(valid_code("my-site2"));
        assert!(!valid_code("a"));
        assert!(!valid_code("My-Site"));
        assert!(!valid_code(&"a".repeat(41)));
        assert!(valid_timezone("Europe/Tallinn"));
        assert!(!valid_timezone("Mars/Base"));
    }

    #[test]
    fn crud_and_config_version() {
        let conn = crate::db::open_in_memory().unwrap();
        let v0 = config_version(&conn).unwrap();
        let changes = SiteChanges {
            name: Some("Example".into()),
            timezone: Some("Europe/Tallinn".into()),
            add_domains: vec!["Example.com".into()],
            ..Default::default()
        };
        create(&conn, "example", &changes).unwrap();
        assert!(matches!(
            create(&conn, "example", &changes),
            Err(SiteError::Exists)
        ));
        assert!(config_version(&conn).unwrap() > v0);
        update(
            &conn,
            "example",
            &SiteChanges {
                add_domains: vec!["www.example.com".into()],
                add_ignored_ips: vec!["192.0.2.1".into()],
                excluded_paths: Some(vec!["/admin/*".into()]),
                retention_months: Some(Some(12)),
                ..Default::default()
            },
        )
        .unwrap();
        let s = find(&conn, "example").unwrap().unwrap();
        assert_eq!(s.domains, vec!["example.com", "www.example.com"]);
        assert_eq!(s.timezone, "Europe/Tallinn");
        assert_eq!(s.excluded_paths, vec!["/admin/*"]);
        assert_eq!(s.retention_months, Some(12));
        assert!(s.is_ignored_ip("192.0.2.1".parse().unwrap()));
        let removing_all = SiteChanges {
            remove_domains: vec!["example.com".into(), "www.example.com".into()],
            ..Default::default()
        };
        assert!(matches!(
            update(&conn, "example", &removing_all),
            Err(SiteError::NoDomains)
        ));
        assert!(matches!(
            update(
                &conn,
                "example",
                &SiteChanges {
                    retention_months: Some(Some(7)),
                    ..Default::default()
                }
            ),
            Err(SiteError::InvalidRetention(7))
        ));
        delete(&conn, "example").unwrap();
        assert!(find(&conn, "example").unwrap().is_none());
    }
}
