// SPDX-License-Identifier: MIT OR Apache-2.0

//! Random secrets, their stored hashes, API token and recovery code formats
//! (SPEC §10).
//!
//! Every secret handed to a client (session cookies, trusted-browser
//! cookies, invitation links, API tokens) is 256 random bits and stored only
//! as its SHA-256 hash ([`hash_token`]), so a database leak doesn't reveal
//! usable credentials.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// `N` bytes from the operating system's random number generator.
///
/// Panics if the OS generator fails; there is no safe fallback.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).expect("the OS random number generator failed");
    out
}

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url (RFC 4648 §5) without padding.
pub fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            out.push(B64URL[((n >> (18 - 6 * i)) & 0x3f) as usize] as char);
        }
    }
    out
}

/// A new random token: 32 bytes, base64url without padding (43 characters).
pub fn random_token() -> String {
    base64url_encode(&random_bytes::<32>())
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// The stored form of a client-held token: SHA-256 of its UTF-8 bytes.
pub fn hash_token(token: &str) -> Vec<u8> {
    sha256(token.as_bytes()).to_vec()
}

/// Compare secrets without leaking where they differ. Different lengths
/// compare unequal (the length itself isn't secret).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

const B32_LOWER: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// `n` (≤ 32) random characters of lowercase base32, 5 bits each.
fn random_base32(n: usize) -> String {
    assert!(n <= 32);
    let bytes = random_bytes::<32>();
    bytes[..n]
        .iter()
        .map(|b| B32_LOWER[(b & 0x1f) as usize] as char)
        .collect()
}

/// The fixed start of every API token.
pub const API_TOKEN_PREFIX: &str = "pm_";
/// Length of the visible identification prefix after `pm_`.
pub const API_PREFIX_LEN: usize = 8;
/// Length of an API token's secret part.
const API_SECRET_LEN: usize = 43;

/// A new API token `pm_<prefix>_<secret>`: an 8-character lowercase base32
/// prefix (shown in listings to identify the token) and a 43-character
/// base64url secret. Returns `(token, prefix)`; only the token's hash is
/// stored.
pub fn new_api_token() -> (String, String) {
    let prefix = random_base32(API_PREFIX_LEN);
    let token = format!("{API_TOKEN_PREFIX}{prefix}_{}", random_token());
    (token, prefix)
}

/// Split an API token into `(prefix, full token)`, or `None` if it doesn't
/// have the `pm_<8 base32>_<43 base64url>` shape. (The secret's alphabet
/// includes `_`, so the prefix is split off by length, not by searching.)
pub fn parse_api_token(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix(API_TOKEN_PREFIX)?;
    if rest.len() != API_PREFIX_LEN + 1 + API_SECRET_LEN || !rest.is_ascii() {
        return None;
    }
    let (prefix, sep_secret) = rest.split_at(API_PREFIX_LEN);
    let secret = sep_secret.strip_prefix('_')?;
    let prefix_ok = prefix.bytes().all(|b| B32_LOWER.contains(&b));
    let secret_ok = secret.bytes().all(|b| B64URL.contains(&b));
    (prefix_ok && secret_ok).then_some((prefix, s))
}

/// Number of recovery codes issued when two-factor authentication is set up.
pub const RECOVERY_CODES: usize = 10;

/// Ten distinct single-use recovery codes, each `xxxxx-xxxxx` in lowercase
/// base32 (50 random bits). Store them as [`hash_token`] of
/// [`normalize_recovery_code`].
pub fn recovery_codes() -> Vec<String> {
    let mut codes: Vec<String> = Vec::with_capacity(RECOVERY_CODES);
    while codes.len() < RECOVERY_CODES {
        let s = random_base32(10);
        let code = format!("{}-{}", &s[..5], &s[5..]);
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes
}

/// The canonical form of a typed recovery code: lower-case, without
/// whitespace or dashes.
pub fn normalize_recovery_code(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_vectors() {
        // RFC 4648 §10, without padding.
        for (input, want) in [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg"),
            ("fooba", "Zm9vYmE"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64url_encode(input.as_bytes()), want, "{input:?}");
        }
        // The URL-safe alphabet: standard "+/8" becomes "-_8".
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn random_tokens() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 43);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| B64URL.contains(&c)));
        assert_eq!(hash_token(&a).len(), 32);
        assert_eq!(hash_token(&a), hash_token(&a.clone()));
        assert_ne!(hash_token(&a), hash_token(&b));
    }

    #[test]
    fn sha256_vector() {
        // FIPS 180-2 example "abc": ba7816bf … f20015ad.
        let h = sha256(b"abc");
        assert_eq!(h[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(h[28..], [0xf2, 0x00, 0x15, 0xad]);
    }

    #[test]
    fn constant_time_comparison() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn api_tokens() {
        let (token, prefix) = new_api_token();
        assert_eq!(token.len(), 3 + 8 + 1 + 43);
        assert!(token.starts_with(&format!("pm_{prefix}_")));
        assert_eq!(
            parse_api_token(&token),
            Some((prefix.as_str(), token.as_str()))
        );
        let (other, _) = new_api_token();
        assert_ne!(token, other);
        // A secret may itself contain '_'.
        let underscore = "pm_abcdefgh__123456789012345678901234567890123456789012";
        assert_eq!(parse_api_token(underscore).map(|p| p.0), Some("abcdefgh"));
        for bad in [
            "",
            "pm_",
            "pm_abcdefgh",
            "pm_abcdefgh_short",
            "xx_abcdefgh_0123456789012345678901234567890123456789012",
            "pm_ABCDEFGH_0123456789012345678901234567890123456789012",
            "pm_abcdefg1_0123456789012345678901234567890123456789012",
            "pm_abcdefgh-0123456789012345678901234567890123456789012",
            "pm_abcdefgh_012345678901234567890123456789012345678901!",
            "pm_abcdefgh_01234567890123456789012345678901234567890123",
            "pm_abcdefgh_0123456789012345678901234567890123456789é",
        ] {
            assert_eq!(parse_api_token(bad), None, "{bad:?}");
        }
        assert!(
            parse_api_token("pm_abcdefgh_0123456789012345678901234567890123456789012").is_some()
        );
    }

    #[test]
    fn recovery_code_shape() {
        let codes = recovery_codes();
        assert_eq!(codes.len(), RECOVERY_CODES);
        for c in &codes {
            assert_eq!(c.len(), 11);
            assert_eq!(&c[5..6], "-");
            assert!(
                c.bytes()
                    .filter(|b| *b != b'-')
                    .all(|b| B32_LOWER.contains(&b))
            );
        }
        let mut sorted = codes.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), codes.len(), "unique");
        assert_ne!(codes, recovery_codes());
        assert_eq!(normalize_recovery_code(" ABCDE-fghij "), "abcdefghij");
        assert_eq!(normalize_recovery_code("abcde fghij"), "abcdefghij");
        assert_eq!(
            normalize_recovery_code(&codes[0]),
            codes[0].replace('-', "")
        );
    }
}
