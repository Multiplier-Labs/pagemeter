// SPDX-License-Identifier: MIT OR Apache-2.0

//! Time-based one-time passwords for two-factor authentication (SPEC §10):
//! TOTP per RFC 6238 over HOTP (RFC 4226) with HMAC-SHA-1, 6 digits and a
//! 30-second step. A code is accepted for the current step and one step on
//! either side, and each step is accepted at most once per account (the
//! caller stores the returned step and passes it back as `last_used_step`).

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

use super::token::{constant_time_eq, random_bytes};

/// Seconds per step.
pub const STEP: i64 = 30;
/// Digits per code.
pub const DIGITS: u32 = 6;
/// Steps accepted on either side of the current one.
pub const WINDOW: i64 = 1;
/// Secret length in bytes (160 bits, as RFC 4226 §4 recommends).
pub const SECRET_LEN: usize = 20;

/// A new random 20-byte secret.
pub fn generate_secret() -> Vec<u8> {
    random_bytes::<SECRET_LEN>().to_vec()
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Base32 (RFC 4648 §6), upper case, without `=` padding — the form
/// authenticator apps expect in `otpauth://` URIs.
pub fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in bytes {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

/// Decode base32, ignoring case, spaces, dashes and `=` padding, as people
/// copy secrets in several forms. `None` for any other character or for
/// trailing bits that don't form a whole byte.
pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let (mut buf, mut bits) = (0u32, 0u32);
    let mut count = 0usize;
    for c in s.bytes() {
        if c.is_ascii_whitespace() || c == b'=' || c == b'-' {
            continue;
        }
        let v = B32.iter().position(|&x| x == c.to_ascii_uppercase())? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        count += 1;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
        buf &= (1 << bits) - 1;
    }
    // Valid unpadded lengths leave 0, 2, 4, 1 or 3 characters in the last
    // group of 8; 1, 3 and 6 are impossible.
    if matches!(count % 8, 1 | 3 | 6) {
        return None;
    }
    Some(out)
}

/// RFC 3986 percent-encoding of everything but unreserved characters.
fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The provisioning URI shown as a QR code:
/// `otpauth://totp/<Issuer>:<account>?secret=…&issuer=…&algorithm=SHA1&digits=6&period=30`.
pub fn otpauth_uri(secret: &[u8], issuer: &str, account: &str) -> String {
    format!(
        "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits={DIGITS}&period={STEP}",
        encode_component(issuer),
        encode_component(account),
        base32_encode(secret),
        encode_component(issuer),
    )
}

/// The HOTP value (RFC 4226 §5.3) for a counter, truncated to `digits`.
fn hotp(secret: &[u8], counter: u64, digits: u32) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts keys of any length");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let offset = (h[h.len() - 1] & 0x0f) as usize;
    let bin = (u32::from(h[offset] & 0x7f) << 24)
        | (u32::from(h[offset + 1]) << 16)
        | (u32::from(h[offset + 2]) << 8)
        | u32::from(h[offset + 3]);
    bin % 10u32.pow(digits)
}

/// The 6-digit code for a step (`unix time / 30`).
pub fn code_at(secret: &[u8], step: i64) -> u32 {
    hotp(secret, step.max(0) as u64, DIGITS)
}

/// The step containing unix time `now`.
pub fn step_at(now: i64) -> i64 {
    now.div_euclid(STEP)
}

/// Check `code` (6 digits, spaces allowed) at unix time `now`, accepting the
/// current step ±1 but only steps strictly after `last_used_step`, so each
/// code works once. Returns the matched step to store as the new
/// `last_used_step`. Codes are compared in constant time, and every step in
/// the window is checked so timing doesn't reveal which one matched.
pub fn verify(secret: &[u8], code: &str, now: i64, last_used_step: Option<i64>) -> Option<i64> {
    let digits: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() != DIGITS as usize || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let current = step_at(now);
    let mut matched = None;
    for step in (current - WINDOW)..=(current + WINDOW) {
        let expected = format!("{:0width$}", code_at(secret, step), width = DIGITS as usize);
        let fresh = last_used_step.is_none_or(|last| step > last);
        if constant_time_eq(expected.as_bytes(), digits.as_bytes()) && fresh && matched.is_none() {
            matched = Some(step);
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238 Appendix B, SHA-1 seed.
    const SEED: &[u8] = b"12345678901234567890";

    #[test]
    fn rfc6238_vectors() {
        // (time, 8-digit TOTP) from Appendix B; 6-digit codes are the last
        // six digits (truncation modulo 10^6).
        for (time, eight) in [
            (59i64, 94287082u32),
            (1111111109, 7081804),
            (1111111111, 14050471),
            (1234567890, 89005924),
            (2000000000, 69279037),
            (20000000000, 65353130),
        ] {
            assert_eq!(hotp(SEED, step_at(time) as u64, 8), eight, "t={time}");
            assert_eq!(code_at(SEED, step_at(time)), eight % 1_000_000, "t={time}");
        }
    }

    #[test]
    fn rfc4226_vectors() {
        // RFC 4226 Appendix D, counters 0–9.
        let want = [
            755224, 287082, 359152, 969429, 338314, 254676, 287922, 162583, 399871, 520489,
        ];
        for (c, w) in want.iter().enumerate() {
            assert_eq!(hotp(SEED, c as u64, 6), *w);
        }
    }

    fn code(step: i64) -> String {
        format!("{:06}", code_at(SEED, step))
    }

    #[test]
    fn window_and_replay() {
        let now = 1_111_111_111; // step 37037037
        let s = step_at(now);
        assert_eq!(verify(SEED, &code(s), now, None), Some(s));
        assert_eq!(verify(SEED, &code(s - 1), now, None), Some(s - 1));
        assert_eq!(verify(SEED, &code(s + 1), now, None), Some(s + 1));
        assert_eq!(verify(SEED, &code(s - 2), now, None), None);
        assert_eq!(verify(SEED, &code(s + 2), now, None), None);
        // Each code once: the same step again, or an older one, is refused.
        assert_eq!(verify(SEED, &code(s), now, Some(s)), None);
        assert_eq!(verify(SEED, &code(s - 1), now, Some(s)), None);
        assert_eq!(verify(SEED, &code(s + 1), now, Some(s)), Some(s + 1));
        // Spaces are fine.
        let spaced = format!("{} {}", &code(s)[..3], &code(s)[3..]);
        assert_eq!(verify(SEED, &spaced, now, None), Some(s));
    }

    #[test]
    fn malformed_codes() {
        let now = 1_111_111_111;
        for bad in [
            "",
            "12345",
            "1234567",
            "abcdef",
            "12345a",
            "١٢٣٤٥٦",
            "-12345",
        ] {
            assert_eq!(verify(SEED, bad, now, None), None, "{bad:?}");
        }
    }

    #[test]
    fn base32_vectors() {
        // RFC 4648 §10, without padding.
        for (input, want) in [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foo", "MZXW6"),
            ("foob", "MZXW6YQ"),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(base32_encode(input.as_bytes()), want, "{input:?}");
            assert_eq!(base32_decode(want).unwrap(), input.as_bytes());
        }
        assert_eq!(base32_decode("mzxw6ytboi======").unwrap(), b"foobar");
        assert_eq!(base32_decode("MZXW 6YTB OI").unwrap(), b"foobar");
        assert_eq!(base32_decode("MZXW6YTB1"), None, "'1' isn't base32");
        assert_eq!(base32_decode("M"), None, "impossible length");
        let secret = generate_secret();
        assert_eq!(secret.len(), SECRET_LEN);
        assert_eq!(base32_encode(&secret).len(), 32);
        assert_eq!(base32_decode(&base32_encode(&secret)).unwrap(), secret);
        assert_ne!(secret, generate_secret());
    }

    #[test]
    fn otpauth_uris() {
        let uri = otpauth_uri(b"foobar", "Pagemeter", "ann@example.com");
        assert_eq!(
            uri,
            "otpauth://totp/Pagemeter:ann%40example.com?secret=MZXW6YTBOI&issuer=Pagemeter\
             &algorithm=SHA1&digits=6&period=30"
        );
        let uri = otpauth_uri(b"f", "Stats & Co: Ü", "a b+c@x.y");
        assert!(uri.starts_with("otpauth://totp/Stats%20%26%20Co%3A%20%C3%9C:a%20b%2Bc%40x.y?"));
        assert!(uri.contains("&issuer=Stats%20%26%20Co%3A%20%C3%9C&"));
    }
}
