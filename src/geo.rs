// SPDX-License-Identifier: MIT OR Apache-2.0

//! Country and region lookup (SPEC §5.5). City is never looked up or stored.

use std::net::IpAddr;
use std::path::Path;

use maxminddb::{Reader, path};

/// Location derived from an IP address or a trusted CDN header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Location {
    /// ISO 3166-1 alpha-2, upper case.
    pub country: Option<String>,
    /// ISO 3166-2 subdivision, e.g. `EE-37`.
    pub region: Option<String>,
}

/// CDN headers carrying the visitor's country, used only with `--trust-proxy`.
pub const CDN_COUNTRY_HEADERS: [&str; 3] = [
    "cf-ipcountry",
    "cloudfront-viewer-country",
    "x-vercel-ip-country",
];

pub struct Geo {
    reader: Option<Reader<Vec<u8>>>,
    dbip: bool,
}

impl std::fmt::Debug for Geo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Geo")
            .field("database", &self.reader.is_some())
            .field("dbip", &self.dbip)
            .finish()
    }
}

impl Geo {
    pub fn none() -> Geo {
        Geo {
            reader: None,
            dbip: false,
        }
    }

    /// Open a MaxMind GeoLite2 or DB-IP Lite `.mmdb` file (country or city
    /// edition).
    pub fn open(path: &Path) -> Result<Geo, maxminddb::MaxMindDbError> {
        let reader = Reader::open_readfile(path)?;
        let ty = reader.metadata().database_type.to_ascii_lowercase();
        let dbip = ty.contains("dbip") || ty.contains("db-ip");
        Ok(Geo {
            reader: Some(reader),
            dbip,
        })
    }

    /// Whether a DB-IP database is in use, so the UI shows its attribution.
    pub fn is_dbip(&self) -> bool {
        self.dbip
    }

    /// Look up `ip` in the database; without one, use the CDN country value
    /// (which the caller passes only when proxy trust is on).
    pub fn locate(&self, ip: IpAddr, cdn_country: Option<&str>) -> Location {
        if let Some(reader) = &self.reader {
            return lookup(reader, ip).unwrap_or_default();
        }
        Location {
            country: cdn_country.and_then(country_code),
            region: None,
        }
    }
}

fn lookup(reader: &Reader<Vec<u8>>, ip: IpAddr) -> Option<Location> {
    let result = reader.lookup(ip).ok()?;
    let country: Option<String> = result
        .decode_path(&path!["country", "iso_code"])
        .ok()
        .flatten();
    let country = country.as_deref().and_then(country_code);
    let sub: Option<String> = result
        .decode_path(&path!["subdivisions", 0, "iso_code"])
        .ok()
        .flatten();
    let region = match (&country, sub) {
        (Some(c), Some(s))
            if !s.is_empty() && s.len() <= 3 && s.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            Some(format!("{c}-{}", s.to_ascii_uppercase()))
        }
        _ => None,
    };
    Some(Location { country, region })
}

/// Validate an ISO 3166-1 alpha-2 code. CDNs use `XX`/`T1` for unknown or
/// Tor; those are treated as unknown.
pub fn country_code(s: &str) -> Option<String> {
    let s = s.trim();
    if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let up = s.to_ascii_uppercase();
    if up == "XX" || up == "ZZ" {
        return None;
    }
    Some(up)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdn_country_codes() {
        let g = Geo::none();
        let ip = "192.0.2.1".parse().unwrap();
        assert_eq!(g.locate(ip, Some("ee")).country.as_deref(), Some("EE"));
        assert_eq!(g.locate(ip, Some("XX")).country, None);
        assert_eq!(g.locate(ip, Some("T1")).country, None);
        assert_eq!(g.locate(ip, Some("EST")).country, None);
        assert_eq!(g.locate(ip, None), Location::default());
    }
}
