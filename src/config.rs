// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runtime configuration for `pagemeter serve`.

use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ServeConfig {
    pub db: PathBuf,
    pub listen: SocketAddr,
    /// Prefix everything is served under, e.g. `/stats`; empty for none.
    pub base_path: String,
    pub geoip: Option<PathBuf>,
    /// Take the client IP from `X-Forwarded-For` (last entry) or
    /// `client_ip_header`, and trust CDN country headers.
    pub trust_proxy: bool,
    pub client_ip_header: Option<String>,
    /// Accepted now; used by sessions from M3.
    pub insecure_cookies: bool,
    pub metrics_listen: Option<SocketAddr>,
    pub queue_size: usize,
    /// Tokio worker threads; `None` uses one per CPU.
    pub threads: Option<usize>,
    /// The instance's public URL (for links in emails).
    pub public_url: Option<String>,
    /// SMTP server for invitation emails, and the sender address.
    pub smtp_url: Option<String>,
    pub smtp_from: Option<String>,
}

impl ServeConfig {
    pub fn new(db: PathBuf) -> ServeConfig {
        ServeConfig {
            db,
            listen: "127.0.0.1:8080".parse().unwrap(),
            base_path: String::new(),
            geoip: None,
            trust_proxy: false,
            client_ip_header: None,
            insecure_cookies: false,
            metrics_listen: None,
            queue_size: crate::ingest::DEFAULT_QUEUE_SIZE,
            threads: None,
            public_url: None,
            smtp_url: None,
            smtp_from: None,
        }
    }
}

/// Normalise `--base-path`: leading slash, no trailing slash, `/` → empty.
pub fn normalize_base_path(s: &str) -> Result<String, String> {
    let s = s.trim().trim_end_matches('/');
    if s.is_empty() {
        return Ok(String::new());
    }
    let s = if s.starts_with('/') {
        s.to_string()
    } else {
        format!("/{s}")
    };
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b))
        && !s.contains("//")
    {
        Ok(s)
    } else {
        Err(format!("invalid base path {s:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_paths() {
        assert_eq!(normalize_base_path("").unwrap(), "");
        assert_eq!(normalize_base_path("/").unwrap(), "");
        assert_eq!(normalize_base_path("stats/").unwrap(), "/stats");
        assert_eq!(normalize_base_path("/a/b").unwrap(), "/a/b");
        assert!(normalize_base_path("/a b").is_err());
        assert!(normalize_base_path("/a//b").is_err());
    }
}
