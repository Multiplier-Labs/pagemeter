// SPDX-License-Identifier: MIT OR Apache-2.0

//! Password policy and hashing (SPEC §10).
//!
//! Passwords are hashed with Argon2id and stored as PHC strings
//! (`$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>`). The parameters are the
//! minimum recommended by the OWASP Password Storage Cheat Sheet for
//! Argon2id: 19 MiB of memory, 2 iterations, 1 degree of parallelism.
//! Hashes made with other parameters still verify; [`needs_rehash`] tells
//! the caller to re-hash on the next successful sign-in.

use std::collections::HashSet;
use std::sync::OnceLock;

use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};

use super::token::random_bytes;

/// Minimum password length, in characters.
pub const MIN_LENGTH: usize = 10;
/// Maximum password length, in characters (bounds hashing work).
pub const MAX_LENGTH: usize = 1024;

/// Argon2id memory cost in KiB (OWASP: m = 19456).
pub const M_COST: u32 = 19_456;
/// Argon2id iterations (OWASP: t = 2).
pub const T_COST: u32 = 2;
/// Argon2id parallelism (OWASP: p = 1).
pub const P_COST: u32 = 1;
/// Salt length in bytes.
const SALT_LEN: usize = 16;

/// Why a new password was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyError {
    TooShort,
    TooLong,
    Common,
    ContainsEmail,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PolicyError::TooShort => {
                write!(
                    f,
                    "the password must be at least {MIN_LENGTH} characters long"
                )
            }
            PolicyError::TooLong => {
                write!(
                    f,
                    "the password must be at most {MAX_LENGTH} characters long"
                )
            }
            PolicyError::Common => {
                f.write_str("this password is too common; choose one that's harder to guess")
            }
            PolicyError::ContainsEmail => {
                f.write_str("the password must not be your email address or its name part")
            }
        }
    }
}

impl std::error::Error for PolicyError {}

/// The built-in list of the 10,000 most common passwords, lower-cased.
fn common() -> &'static HashSet<String> {
    static COMMON: OnceLock<HashSet<String>> = OnceLock::new();
    COMMON.get_or_init(|| {
        include_str!("../../data/common-passwords.txt")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_lowercase)
            .collect()
    })
}

/// Check a new password: 10 to 1,024 characters, not on the common list
/// (ignoring case), and not the account's email address or its local part
/// (when that's at least 4 characters), ignoring case.
pub fn check_policy(password: &str, email: &str) -> Result<(), PolicyError> {
    let len = password.chars().count();
    if len < MIN_LENGTH {
        return Err(PolicyError::TooShort);
    }
    if len > MAX_LENGTH {
        return Err(PolicyError::TooLong);
    }
    let lower = password.to_lowercase();
    if common().contains(&lower) {
        return Err(PolicyError::Common);
    }
    let email = email.trim().to_lowercase();
    let local = email.split('@').next().unwrap_or("");
    if (!email.is_empty() && lower == email) || (local.chars().count() >= 4 && lower == local) {
        return Err(PolicyError::ContainsEmail);
    }
    Ok(())
}

fn params() -> Params {
    Params::new(M_COST, T_COST, P_COST, None).expect("valid Argon2 parameters")
}

fn hasher() -> Argon2<'static> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params())
}

/// Hash a password into a PHC string with a fresh random salt.
pub fn hash(password: &str) -> String {
    let salt = random_bytes::<SALT_LEN>();
    hasher()
        .hash_password_with_salt(password.as_bytes(), &salt)
        .expect("Argon2 hashing with valid parameters and salt")
        .to_string()
}

/// Whether `password` matches the stored PHC string. False for malformed or
/// non-Argon2 hashes; never panics.
pub fn verify(password: &str, phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return false;
    };
    if !parsed.algorithm.as_str().starts_with("argon2") {
        return false;
    }
    // Verification uses the parameters recorded in the hash.
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Whether a stored hash uses other parameters than [`hash`] would now.
pub fn needs_rehash(phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return true;
    };
    if parsed.algorithm.as_str() != "argon2id" || parsed.version != Some(u32::from(Version::V0x13))
    {
        return true;
    }
    match Params::try_from(&parsed) {
        Ok(p) => p.m_cost() != M_COST || p.t_cost() != T_COST || p.p_cost() != P_COST,
        Err(_) => true,
    }
}

/// Spend as long as a real [`verify`], against a fixed dummy hash, so that
/// signing in as an unknown account takes the same time as a wrong password.
pub fn dummy_verify(password: &str) {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let phc = DUMMY.get_or_init(|| hash("pagemeter-dummy-password"));
    let _ = verify(password, phc);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy() {
        assert_eq!(check_policy("short", "a@b.c"), Err(PolicyError::TooShort));
        assert_eq!(
            check_policy("123456789", "a@b.c"),
            Err(PolicyError::TooShort),
            "9 characters"
        );
        // Length counts characters, not bytes.
        assert_eq!(
            check_policy("ééééééééé", "a@b.c"),
            Err(PolicyError::TooShort)
        );
        assert!(check_policy("éééééééééé", "a@b.c").is_ok());
        let long = "x".repeat(MAX_LENGTH + 1);
        assert_eq!(check_policy(&long, "a@b.c"), Err(PolicyError::TooLong));
        assert!(check_policy(&"x7".repeat(MAX_LENGTH / 2), "a@b.c").is_ok());
        // On the list (data/common-passwords.txt), ignoring case.
        for common in [
            "1234567890",
            "qwertyuiop",
            "QWERTYUIOP",
            "1Q2W3E4R5T",
            "basketball",
        ] {
            assert_eq!(
                check_policy(common, "a@b.c"),
                Err(PolicyError::Common),
                "{common}"
            );
        }
        assert_eq!(
            check_policy("Margaret.Hamilton", "margaret.hamilton@example.com"),
            Err(PolicyError::ContainsEmail)
        );
        assert_eq!(
            check_policy("Someone@Example.com", "someone@example.com"),
            Err(PolicyError::ContainsEmail)
        );
        assert!(check_policy("correct horse battery", "ann@example.com").is_ok());
        // A short local part isn't treated as the email.
        assert!(check_policy("abcdefghijk", "abc@example.com").is_ok());
        assert!(common().len() >= 9_900, "list loaded");
        assert!(
            !common().contains(
                "# the 10,000 most common passwords, one per line, rejected at sign-up and"
            )
        );
    }

    #[test]
    fn hash_verify_rehash() {
        let h = hash("correct horse battery");
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{h}");
        assert!(verify("correct horse battery", &h));
        assert!(!verify("correct horse batterY", &h));
        assert!(!needs_rehash(&h));
        // Fresh salt every time.
        assert_ne!(h, hash("correct horse battery"));
        // Weaker parameters still verify but need a rehash.
        let weak = Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(8 * 1024, 1, 1, None).unwrap(),
        )
        .hash_password_with_salt(b"pw-weak-params", &[7u8; 16])
        .unwrap()
        .to_string();
        assert!(verify("pw-weak-params", &weak));
        assert!(needs_rehash(&weak));
        dummy_verify("anything");
    }

    #[test]
    fn malformed_hashes() {
        for bad in [
            "",
            "plaintext",
            "$argon2id$",
            "$argon2id$v=19$m=19456,t=2,p=1$bad$bad",
            "$bcrypt$v=1$abc$def",
            "$2b$12$abcdefghijklmnopqrstuuJ8vGWL1o5C1MDkqmRTZ9J7jxcJ7Rh5a",
        ] {
            assert!(!verify("x", bad), "{bad:?}");
            assert!(needs_rehash(bad), "{bad:?}");
        }
    }
}
