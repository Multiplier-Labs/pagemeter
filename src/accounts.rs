// SPDX-License-Identifier: MIT OR Apache-2.0

//! Users, roles, sessions, second factors, invitations and API tokens
//! (SPEC §9.2, §10). Cryptographic primitives live in [`crate::auth`].

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::auth::{password, token, totp};

/// Sessions last 30 days from their last use.
pub const SESSION_TTL: i64 = 30 * 86_400;
/// A sign-in waiting for the second factor must finish within this time.
pub const PENDING_TTL: i64 = 10 * 60;
/// Sliding expiry is refreshed at most this often.
const SESSION_TOUCH: i64 = 3600;
/// "Trust this browser" lasts 30 days.
pub const TRUST_TTL: i64 = 30 * 86_400;
/// Invitations and password links are valid 72 hours.
pub const INVITE_TTL: i64 = 72 * 3600;
/// Failed second-factor attempts before the account is locked, and for how
/// long.
pub const MFA_MAX_FAILURES: u32 = 5;
pub const MFA_LOCK_SECONDS: i64 = 15 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Admin,
    Viewer,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Viewer => "viewer",
        }
    }
}

impl std::str::FromStr for Role {
    type Err = AccountError;
    fn from_str(s: &str) -> std::result::Result<Self, AccountError> {
        match s {
            "owner" => Ok(Role::Owner),
            "admin" => Ok(Role::Admin),
            "viewer" => Ok(Role::Viewer),
            _ => Err(AccountError::Invalid(format!(
                "unknown role {s:?} (owner, admin or viewer)"
            ))),
        }
    }
}

#[derive(Debug)]
pub enum AccountError {
    NotFound,
    Exists,
    Policy(password::PolicyError),
    Invalid(String),
    /// The last owner can't be removed or demoted.
    LastOwner,
    /// Credentials, code or link not accepted (deliberately unspecific).
    Rejected,
    /// Too many failed attempts; retry after this many seconds.
    Locked(i64),
    Db(rusqlite::Error),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccountError::NotFound => f.write_str("not found"),
            AccountError::Exists => f.write_str("a user with that email address already exists"),
            AccountError::Policy(p) => write!(f, "{p}"),
            AccountError::Invalid(m) => f.write_str(m),
            AccountError::LastOwner => f.write_str("the instance needs at least one owner"),
            AccountError::Rejected => f.write_str("not accepted"),
            AccountError::Locked(s) => write!(
                f,
                "too many attempts; try again in {} minutes",
                (s + 59) / 60
            ),
            AccountError::Db(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for AccountError {}

impl From<rusqlite::Error> for AccountError {
    fn from(e: rusqlite::Error) -> Self {
        AccountError::Db(e)
    }
}

pub type Result<T> = std::result::Result<T, AccountError>;

pub fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Longest email address accepted (RFC 5321 path limit).
pub const MAX_EMAIL_LEN: usize = 254;

pub fn valid_email(email: &str) -> bool {
    let e = email.trim();
    e.len() <= MAX_EMAIL_LEN
        && !e.chars().any(char::is_whitespace)
        && matches!(e.split_once('@'), Some((l, d)) if !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.') && !d.contains('@'))
}

use crate::db::begin;

// ---------------------------------------------------------------------------
// Users

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct User {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub role: Role,
    pub totp_enabled: bool,
    /// False until an invited or imported user sets a password.
    pub has_password: bool,
    pub created_at: i64,
    /// Codes of the sites an admin or viewer can access (owners: all).
    pub sites: Vec<String>,
    #[serde(skip)]
    pub site_ids: Vec<i64>,
}

impl User {
    pub fn can_read(&self, site_id: i64) -> bool {
        self.role == Role::Owner || self.site_ids.contains(&site_id)
    }

    pub fn can_admin(&self, site_id: i64) -> bool {
        self.role == Role::Owner || (self.role == Role::Admin && self.site_ids.contains(&site_id))
    }
}

const USER_COLUMNS: &str =
    "id, email, name, role, totp_enabled, password_hash IS NOT NULL, created_at";

fn user_from_row(conn: &Connection, r: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    let id: i64 = r.get(0)?;
    let role: String = r.get(3)?;
    let mut sites = Vec::new();
    let mut site_ids = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT s.id, s.code FROM user_sites u JOIN sites s ON s.id = u.site_id WHERE u.user_id = ? ORDER BY s.code",
    )?;
    let rows = stmt.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (sid, code) = row?;
        site_ids.push(sid);
        sites.push(code);
    }
    Ok(User {
        id,
        email: r.get(1)?,
        name: r.get(2)?,
        role: role.parse().unwrap_or(Role::Viewer),
        totp_enabled: r.get(4)?,
        has_password: r.get(5)?,
        created_at: r.get(6)?,
        sites,
        site_ids,
    })
}

pub fn user_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM users", [], |r| r.get(0))?)
}

pub fn get_user(conn: &Connection, id: i64) -> Result<User> {
    conn.query_row(
        &format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?"),
        [id],
        |r| user_from_row(conn, r),
    )
    .optional()?
    .ok_or(AccountError::NotFound)
}

pub fn find_user(conn: &Connection, email: &str) -> Result<Option<User>> {
    Ok(conn
        .query_row(
            &format!("SELECT {USER_COLUMNS} FROM users WHERE email = ?"),
            [email.trim()],
            |r| user_from_row(conn, r),
        )
        .optional()?)
}

pub fn list_users(conn: &Connection) -> Result<Vec<User>> {
    let mut stmt = conn.prepare(&format!("SELECT {USER_COLUMNS} FROM users ORDER BY email"))?;
    let users = stmt
        .query_map([], |r| user_from_row(conn, r))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(users)
}

fn site_ids(conn: &Connection, codes: &[String]) -> Result<Vec<i64>> {
    codes
        .iter()
        .map(|c| {
            conn.query_row("SELECT id FROM sites WHERE code = ?", [c], |r| r.get(0))
                .optional()?
                .ok_or_else(|| AccountError::Invalid(format!("no site {c:?}")))
        })
        .collect()
}

fn set_sites(conn: &Connection, user_id: i64, codes: &[String]) -> Result<()> {
    let ids = site_ids(conn, codes)?;
    conn.execute("DELETE FROM user_sites WHERE user_id = ?", [user_id])?;
    for id in ids {
        conn.execute(
            "INSERT OR IGNORE INTO user_sites (user_id, site_id) VALUES (?, ?)",
            [user_id, id],
        )?;
    }
    Ok(())
}

/// Create a user. Without a password, they set one through a link.
pub fn create_user(
    conn: &Connection,
    email: &str,
    name: &str,
    role: Role,
    password_plain: Option<&str>,
    sites: &[String],
) -> Result<i64> {
    let email = email.trim();
    if !valid_email(email) {
        return Err(AccountError::Invalid("invalid email address".into()));
    }
    if let Some(p) = password_plain {
        password::check_policy(p, email).map_err(AccountError::Policy)?;
    }
    let tx = begin(conn)?;
    if find_user(&tx, email)?.is_some() {
        return Err(AccountError::Exists);
    }
    let hash = password_plain.map(password::hash);
    let t = now();
    tx.execute(
        "INSERT INTO users (email, name, role, password_hash, password_changed_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
        params![
            email,
            name.trim(),
            role.as_str(),
            hash,
            hash.as_ref().map(|_| t),
            t
        ],
    )?;
    let id = tx.last_insert_rowid();
    set_sites(&tx, id, sites)?;
    tx.commit()?;
    Ok(id)
}

fn owner_count(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT count(*) FROM users WHERE role = 'owner'", [], |r| {
            r.get(0)
        })?,
    )
}

#[derive(Debug, Default, Clone)]
pub struct UserChanges {
    pub name: Option<String>,
    pub role: Option<Role>,
    pub sites: Option<Vec<String>>,
}

pub fn update_user(conn: &Connection, id: i64, c: &UserChanges) -> Result<User> {
    let tx = begin(conn)?;
    let user = get_user(&tx, id)?;
    if let Some(role) = c.role {
        if user.role == Role::Owner && role != Role::Owner && owner_count(&tx)? <= 1 {
            return Err(AccountError::LastOwner);
        }
        tx.execute(
            "UPDATE users SET role = ? WHERE id = ?",
            params![role.as_str(), id],
        )?;
    }
    if let Some(name) = &c.name {
        tx.execute(
            "UPDATE users SET name = ? WHERE id = ?",
            params![name.trim(), id],
        )?;
    }
    if let Some(sites) = &c.sites {
        set_sites(&tx, id, sites)?;
    }
    let user = get_user(&tx, id)?;
    tx.commit()?;
    Ok(user)
}

pub fn delete_user(conn: &Connection, id: i64) -> Result<()> {
    let tx = begin(conn)?;
    let user = get_user(&tx, id)?;
    if user.role == Role::Owner && owner_count(&tx)? <= 1 {
        return Err(AccountError::LastOwner);
    }
    tx.execute("DELETE FROM users WHERE id = ?", [id])?;
    tx.commit()?;
    Ok(())
}

/// Set a new password and end the user's sessions, except `keep` (§10:
/// changing the password ends all other sessions).
pub fn set_password(
    conn: &Connection,
    user_id: i64,
    new_password: &str,
    keep: Option<i64>,
) -> Result<()> {
    let user = get_user(conn, user_id)?;
    password::check_policy(new_password, &user.email).map_err(AccountError::Policy)?;
    let hash = password::hash(new_password);
    let tx = begin(conn)?;
    tx.execute(
        "UPDATE users SET password_hash = ?, password_changed_at = ? WHERE id = ?",
        params![hash, now(), user_id],
    )?;
    tx.execute(
        "DELETE FROM sessions WHERE user_id = ? AND id IS NOT ?",
        params![user_id, keep],
    )?;
    // A new password also ends "trust this browser".
    tx.execute("DELETE FROM trusted_browsers WHERE user_id = ?", [user_id])?;
    tx.commit()?;
    Ok(())
}

/// Check an email and password. Unknown accounts take as long as known ones.
pub fn check_password(conn: &Connection, email: &str, password_plain: &str) -> Result<User> {
    let row: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT id, password_hash FROM users WHERE email = ?",
            [email.trim()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((id, Some(hash))) => {
            if password::verify(password_plain, &hash) {
                if password::needs_rehash(&hash) {
                    conn.execute(
                        "UPDATE users SET password_hash = ? WHERE id = ?",
                        params![password::hash(password_plain), id],
                    )?;
                }
                get_user(conn, id)
            } else {
                Err(AccountError::Rejected)
            }
        }
        _ => {
            password::dummy_verify(password_plain);
            Err(AccountError::Rejected)
        }
    }
}

pub fn verify_current_password(
    conn: &Connection,
    user_id: i64,
    password_plain: &str,
) -> Result<()> {
    let hash: Option<String> = conn.query_row(
        "SELECT password_hash FROM users WHERE id = ?",
        [user_id],
        |r| r.get(0),
    )?;
    match hash {
        Some(h) if password::verify(password_plain, &h) => Ok(()),
        _ => Err(AccountError::Rejected),
    }
}

// ---------------------------------------------------------------------------
// Second factor

/// Start TOTP enrolment: store a new (unconfirmed) secret. Returns the
/// base32 secret and the `otpauth://` URI for authenticator apps.
pub fn totp_begin(conn: &Connection, user_id: i64, issuer: &str) -> Result<(String, String)> {
    let user = get_user(conn, user_id)?;
    if user.totp_enabled {
        return Err(AccountError::Invalid(
            "two-factor authentication is already on".into(),
        ));
    }
    let secret = totp::generate_secret();
    conn.execute(
        "UPDATE users SET totp_secret = ?, totp_last_step = NULL WHERE id = ?",
        params![secret, user_id],
    )?;
    Ok((
        totp::base32_encode(&secret),
        totp::otpauth_uri(&secret, issuer, &user.email),
    ))
}

/// Confirm enrolment with a code; turns TOTP on and returns 10 new
/// single-use recovery codes.
pub fn totp_enable(conn: &Connection, user_id: i64, code: &str, at: i64) -> Result<Vec<String>> {
    let (secret, enabled): (Option<Vec<u8>>, bool) = conn.query_row(
        "SELECT totp_secret, totp_enabled FROM users WHERE id = ?",
        [user_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if enabled {
        return Err(AccountError::Invalid(
            "two-factor authentication is already on".into(),
        ));
    }
    let secret = secret.ok_or_else(|| AccountError::Invalid("start enrolment first".into()))?;
    let step = totp::verify(&secret, code, at, None).ok_or(AccountError::Rejected)?;
    let tx = begin(conn)?;
    tx.execute(
        "UPDATE users SET totp_enabled = 1, totp_last_step = ? WHERE id = ?",
        params![step, user_id],
    )?;
    let codes = replace_recovery_codes(&tx, user_id)?;
    tx.commit()?;
    Ok(codes)
}

fn replace_recovery_codes(conn: &Connection, user_id: i64) -> Result<Vec<String>> {
    conn.execute("DELETE FROM recovery_codes WHERE user_id = ?", [user_id])?;
    let codes = token::recovery_codes();
    for c in &codes {
        let h = token::hash_token(&token::normalize_recovery_code(c));
        conn.execute(
            "INSERT INTO recovery_codes (user_id, code_hash) VALUES (?, ?)",
            params![user_id, h],
        )?;
    }
    Ok(codes)
}

pub fn regenerate_recovery_codes(conn: &Connection, user_id: i64) -> Result<Vec<String>> {
    if !get_user(conn, user_id)?.totp_enabled {
        return Err(AccountError::Invalid(
            "two-factor authentication is off".into(),
        ));
    }
    let tx = begin(conn)?;
    let codes = replace_recovery_codes(&tx, user_id)?;
    tx.commit()?;
    Ok(codes)
}

/// Turn the second factor off (also `pagemeter user reset-2fa`), forgetting
/// recovery codes and trusted browsers.
pub fn totp_disable(conn: &Connection, user_id: i64) -> Result<()> {
    get_user(conn, user_id)?;
    let tx = begin(conn)?;
    tx.execute(
        "UPDATE users SET totp_enabled = 0, totp_secret = NULL, totp_last_step = NULL, locked_until = NULL WHERE id = ?",
        [user_id],
    )?;
    tx.execute("DELETE FROM recovery_codes WHERE user_id = ?", [user_id])?;
    tx.execute("DELETE FROM trusted_browsers WHERE user_id = ?", [user_id])?;
    tx.commit()?;
    Ok(())
}

pub fn recovery_codes_left(conn: &Connection, user_id: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM recovery_codes WHERE user_id = ? AND used_at IS NULL",
        [user_id],
        |r| r.get(0),
    )?)
}

/// Check a TOTP code or a recovery code. `failures` is the caller's count of
/// recent failures for this account; at [`MFA_MAX_FAILURES`] the account is
/// locked for [`MFA_LOCK_SECONDS`].
pub fn check_second_factor(
    conn: &Connection,
    user_id: i64,
    code: &str,
    at: i64,
    failures: u32,
) -> Result<()> {
    let (secret, last_step, locked_until): (Option<Vec<u8>>, Option<i64>, Option<i64>) = conn.query_row(
        "SELECT totp_secret, totp_last_step, locked_until FROM users WHERE id = ? AND totp_enabled = 1",
        [user_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if let Some(until) = locked_until
        && until > at
    {
        return Err(AccountError::Locked(until - at));
    }
    let code_digits: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some(secret) = &secret
        && code_digits.len() == totp::DIGITS as usize
        && let Some(step) = totp::verify(secret, &code_digits, at, last_step)
    {
        // Conditional, so two requests racing with the same code can't
        // both succeed (each code is accepted once).
        let n = conn.execute(
            "UPDATE users SET totp_last_step = ?1 WHERE id = ?2
               AND (totp_last_step IS NULL OR totp_last_step < ?1)",
            params![step, user_id],
        )?;
        if n == 1 {
            return Ok(());
        }
        return Err(AccountError::Rejected);
    }
    let h = token::hash_token(&token::normalize_recovery_code(code));
    let used = conn.execute(
        "UPDATE recovery_codes SET used_at = ? WHERE user_id = ? AND code_hash = ? AND used_at IS NULL",
        params![at, user_id, h],
    )?;
    if used == 1 {
        return Ok(());
    }
    if failures + 1 >= MFA_MAX_FAILURES {
        conn.execute(
            "UPDATE users SET locked_until = ? WHERE id = ?",
            params![at + MFA_LOCK_SECONDS, user_id],
        )?;
        return Err(AccountError::Locked(MFA_LOCK_SECONDS));
    }
    Err(AccountError::Rejected)
}

// ---------------------------------------------------------------------------
// Sessions

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Session {
    pub id: i64,
    #[serde(skip)]
    pub user_id: i64,
    #[serde(skip)]
    pub mfa_pending: bool,
    #[serde(skip)]
    pub csrf_token: String,
    pub client: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
}

fn session_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get(0)?,
        user_id: r.get(1)?,
        mfa_pending: r.get(2)?,
        csrf_token: r.get(3)?,
        client: r.get(4)?,
        created_at: r.get(5)?,
        last_seen_at: r.get(6)?,
        expires_at: r.get(7)?,
    })
}

const SESSION_COLUMNS: &str =
    "id, user_id, mfa_pending, csrf_token, client, created_at, last_seen_at, expires_at";

/// Create a session; returns the cookie token (shown once) and the session.
pub fn create_session(
    conn: &Connection,
    user_id: i64,
    mfa_pending: bool,
    client: &str,
    at: i64,
) -> Result<(String, Session)> {
    let secret = token::random_token();
    let csrf = token::random_token();
    conn.execute(
        "INSERT INTO sessions (token_hash, user_id, mfa_pending, csrf_token, client, created_at, last_seen_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![token::hash_token(&secret), user_id, mfa_pending, csrf, client, at, at, at + SESSION_TTL],
    )?;
    let id = conn.last_insert_rowid();
    Ok((
        secret,
        Session {
            id,
            user_id,
            mfa_pending,
            csrf_token: csrf,
            client: client.to_string(),
            created_at: at,
            last_seen_at: at,
            expires_at: at + SESSION_TTL,
        },
    ))
}

/// Find a live session by its cookie token, extending its expiry.
pub fn lookup_session(conn: &Connection, secret: &str, at: i64) -> Result<Option<Session>> {
    let s = conn
        .prepare_cached(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions WHERE token_hash = ?"
        ))?
        .query_row([token::hash_token(secret)], session_from_row)
        .optional()?;
    let Some(mut s) = s else { return Ok(None) };
    // A session waiting for the second factor lasts 10 minutes.
    if s.expires_at <= at || (s.mfa_pending && at - s.created_at > PENDING_TTL) {
        conn.execute("DELETE FROM sessions WHERE id = ?", [s.id])?;
        return Ok(None);
    }
    if at - s.last_seen_at >= SESSION_TOUCH {
        conn.execute(
            "UPDATE sessions SET last_seen_at = ?, expires_at = ? WHERE id = ?",
            params![at, at + SESSION_TTL, s.id],
        )?;
        s.last_seen_at = at;
        s.expires_at = at + SESSION_TTL;
    }
    Ok(Some(s))
}

pub fn complete_mfa(conn: &Connection, session_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE sessions SET mfa_pending = 0 WHERE id = ?",
        [session_id],
    )?;
    Ok(())
}

pub fn list_sessions(conn: &Connection, user_id: i64, at: i64) -> Result<Vec<Session>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {SESSION_COLUMNS} FROM sessions WHERE user_id = ? AND expires_at > ? AND mfa_pending = 0
         ORDER BY last_seen_at DESC"
    ))?;
    let rows = stmt
        .query_map(params![user_id, at], session_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Revoke one of the user's sessions.
pub fn delete_session(conn: &Connection, user_id: i64, session_id: i64) -> Result<()> {
    let n = conn.execute(
        "DELETE FROM sessions WHERE id = ? AND user_id = ?",
        [session_id, user_id],
    )?;
    if n == 0 {
        return Err(AccountError::NotFound);
    }
    Ok(())
}

pub fn delete_sessions_of(conn: &Connection, user_id: i64) -> Result<()> {
    conn.execute("DELETE FROM sessions WHERE user_id = ?", [user_id])?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Trusted browsers

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TrustedBrowser {
    pub id: i64,
    pub client: String,
    pub created_at: i64,
    pub expires_at: i64,
}

pub fn trust_browser(conn: &Connection, user_id: i64, client: &str, at: i64) -> Result<String> {
    let secret = token::random_token();
    conn.execute(
        "INSERT INTO trusted_browsers (token_hash, user_id, client, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
        params![token::hash_token(&secret), user_id, client, at, at + TRUST_TTL],
    )?;
    Ok(secret)
}

pub fn is_trusted_browser(conn: &Connection, user_id: i64, secret: &str, at: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM trusted_browsers WHERE token_hash = ? AND user_id = ? AND expires_at > ?",
            params![token::hash_token(secret), user_id, at],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub fn list_trusted_browsers(
    conn: &Connection,
    user_id: i64,
    at: i64,
) -> Result<Vec<TrustedBrowser>> {
    let mut stmt = conn.prepare(
        "SELECT id, client, created_at, expires_at FROM trusted_browsers WHERE user_id = ? AND expires_at > ?
         ORDER BY created_at DESC",
    )?;
    let rows = stmt
        .query_map(params![user_id, at], |r| {
            Ok(TrustedBrowser {
                id: r.get(0)?,
                client: r.get(1)?,
                created_at: r.get(2)?,
                expires_at: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn revoke_trusted_browser(conn: &Connection, user_id: i64, id: i64) -> Result<()> {
    let n = conn.execute(
        "DELETE FROM trusted_browsers WHERE id = ? AND user_id = ?",
        [id, user_id],
    )?;
    if n == 0 {
        return Err(AccountError::NotFound);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Invitations and password links

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Invite {
    pub id: i64,
    pub email: String,
    pub role: Role,
    pub sites: Vec<String>,
    /// For a password link: the existing user it's for.
    pub user_id: Option<i64>,
    pub created_at: i64,
    pub expires_at: i64,
}

fn invite_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Invite> {
    let role: String = r.get(2)?;
    let sites: String = r.get(3)?;
    Ok(Invite {
        id: r.get(0)?,
        email: r.get(1)?,
        role: role.parse().unwrap_or(Role::Viewer),
        sites: serde_json::from_str(&sites).unwrap_or_default(),
        user_id: r.get(4)?,
        created_at: r.get(5)?,
        expires_at: r.get(6)?,
    })
}

const INVITE_COLUMNS: &str = "id, email, role, sites, user_id, created_at, expires_at";

/// Invite a new user. Returns the one-time token for the link.
pub fn create_invite(
    conn: &Connection,
    email: &str,
    role: Role,
    sites: &[String],
    created_by: Option<i64>,
    at: i64,
) -> Result<String> {
    let email = email.trim();
    if !valid_email(email) {
        return Err(AccountError::Invalid("invalid email address".into()));
    }
    if find_user(conn, email)?.is_some() {
        return Err(AccountError::Exists);
    }
    site_ids(conn, sites)?;
    let secret = token::random_token();
    conn.execute(
        "INSERT INTO invites (token_hash, email, role, sites, created_by, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![
            token::hash_token(&secret),
            email,
            role.as_str(),
            serde_json::to_string(sites).unwrap(),
            created_by,
            at,
            at + INVITE_TTL
        ],
    )?;
    Ok(secret)
}

/// A one-time link for an existing user to set a new password (imported
/// users, forgotten passwords). Earlier unused links for them are revoked.
pub fn create_password_link(
    conn: &Connection,
    user_id: i64,
    created_by: Option<i64>,
    at: i64,
) -> Result<String> {
    let user = get_user(conn, user_id)?;
    let secret = token::random_token();
    let tx = begin(conn)?;
    tx.execute(
        "DELETE FROM invites WHERE user_id = ? AND used_at IS NULL",
        [user_id],
    )?;
    tx.execute(
        "INSERT INTO invites (token_hash, email, role, sites, user_id, created_by, created_at, expires_at)
         VALUES (?, ?, ?, '[]', ?, ?, ?, ?)",
        params![token::hash_token(&secret), user.email, user.role.as_str(), user_id, created_by, at, at + INVITE_TTL],
    )?;
    tx.commit()?;
    Ok(secret)
}

/// The invitation behind a link, if it's still valid.
pub fn invite_for_token(conn: &Connection, secret: &str, at: i64) -> Result<Option<Invite>> {
    Ok(conn
        .query_row(
            &format!("SELECT {INVITE_COLUMNS} FROM invites WHERE token_hash = ? AND used_at IS NULL AND expires_at > ?"),
            params![token::hash_token(secret), at],
            invite_from_row,
        )
        .optional()?)
}

/// Use a link: create the invited user (or set the existing user's
/// password). Returns the user id.
pub fn accept_invite(
    conn: &Connection,
    secret: &str,
    name: Option<&str>,
    password_plain: &str,
    at: i64,
) -> Result<i64> {
    let tx = begin(conn)?;
    let invite = invite_for_token(&tx, secret, at)?.ok_or(AccountError::Rejected)?;
    // Claim the link first, conditionally, so two requests racing with the
    // same link can't both use it.
    let claimed = tx.execute(
        "UPDATE invites SET used_at = ? WHERE id = ? AND used_at IS NULL",
        params![at, invite.id],
    )?;
    if claimed != 1 {
        return Err(AccountError::Rejected);
    }
    let user_id = match invite.user_id {
        Some(uid) => {
            set_password(&tx, uid, password_plain, None)?;
            if let Some(n) = name {
                tx.execute(
                    "UPDATE users SET name = ? WHERE id = ?",
                    params![n.trim(), uid],
                )?;
            }
            uid
        }
        None => create_user(
            &tx,
            &invite.email,
            name.unwrap_or(""),
            invite.role,
            Some(password_plain),
            &invite.sites,
        )?,
    };
    tx.commit()?;
    Ok(user_id)
}

pub fn list_invites(conn: &Connection, at: i64) -> Result<Vec<Invite>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {INVITE_COLUMNS} FROM invites WHERE used_at IS NULL AND expires_at > ? ORDER BY created_at DESC"
    ))?;
    let rows = stmt
        .query_map([at], invite_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn revoke_invite(conn: &Connection, id: i64) -> Result<()> {
    if conn.execute("DELETE FROM invites WHERE id = ? AND used_at IS NULL", [id])? == 0 {
        return Err(AccountError::NotFound);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// API tokens

pub const SCOPE_READ: u8 = 1;
pub const SCOPE_COUNT: u8 = 2;
pub const SCOPE_ADMIN: u8 = 4;

pub fn parse_scopes(list: &[String]) -> Result<u8> {
    let mut s = 0;
    for name in list {
        s |= match name.as_str() {
            "read" => SCOPE_READ,
            "count" => SCOPE_COUNT,
            "admin" => SCOPE_ADMIN,
            other => {
                return Err(AccountError::Invalid(format!(
                    "unknown scope {other:?} (read, count or admin)"
                )));
            }
        };
    }
    if s == 0 {
        return Err(AccountError::Invalid(
            "a token needs at least one scope".into(),
        ));
    }
    Ok(s)
}

pub fn scope_names(s: u8) -> Vec<&'static str> {
    [
        (SCOPE_READ, "read"),
        (SCOPE_COUNT, "count"),
        (SCOPE_ADMIN, "admin"),
    ]
    .into_iter()
    .filter(|(b, _)| s & b != 0)
    .map(|(_, n)| n)
    .collect()
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ApiToken {
    pub id: i64,
    /// Shown in listings to identify the token: the 8 characters after
    /// `pm_` in the token, e.g. `k3x9q2ab`.
    pub prefix: String,
    pub name: String,
    pub scopes: Vec<&'static str>,
    #[serde(skip)]
    pub scope_bits: u8,
    pub all_sites: bool,
    pub sites: Vec<String>,
    #[serde(skip)]
    pub site_ids: Vec<i64>,
    /// The user who created it; tokens act with at most their permissions.
    pub user_id: Option<i64>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
}

impl ApiToken {
    pub fn covers(&self, site_id: i64) -> bool {
        self.all_sites || self.site_ids.contains(&site_id)
    }
}

const TOKEN_COLUMNS: &str =
    "id, prefix, name, scopes, all_sites, user_id, created_at, expires_at, last_used_at";

fn token_from_row(conn: &Connection, r: &rusqlite::Row<'_>) -> rusqlite::Result<ApiToken> {
    let id: i64 = r.get(0)?;
    let mut sites = Vec::new();
    let mut ids = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT s.id, s.code FROM token_sites t JOIN sites s ON s.id = t.site_id WHERE t.token_id = ? ORDER BY s.code",
    )?;
    for row in stmt.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (i, c) = row?;
        ids.push(i);
        sites.push(c);
    }
    let bits: u8 = r.get(3)?;
    Ok(ApiToken {
        id,
        prefix: r.get(1)?,
        name: r.get(2)?,
        scopes: scope_names(bits),
        scope_bits: bits,
        all_sites: r.get(4)?,
        sites,
        site_ids: ids,
        user_id: r.get(5)?,
        created_at: r.get(6)?,
        expires_at: r.get(7)?,
        last_used_at: r.get(8)?,
    })
}

/// Create a token. Returns the full secret (shown once) and its record.
#[allow(clippy::too_many_arguments)]
pub fn create_token(
    conn: &Connection,
    name: &str,
    scopes: u8,
    all_sites: bool,
    sites: &[String],
    user_id: Option<i64>,
    expires_at: Option<i64>,
    at: i64,
) -> Result<(String, ApiToken)> {
    let name = name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(AccountError::Invalid(
            "a token needs a name of at most 100 characters".into(),
        ));
    }
    if !all_sites && sites.is_empty() {
        return Err(AccountError::Invalid("choose sites, or all sites".into()));
    }
    if expires_at.is_some_and(|e| e <= at) {
        return Err(AccountError::Invalid("the expiry is in the past".into()));
    }
    let ids = site_ids(conn, sites)?;
    let (secret, prefix) = token::new_api_token();
    let tx = begin(conn)?;
    tx.execute(
        "INSERT INTO api_tokens (prefix, token_hash, name, scopes, all_sites, user_id, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![prefix, token::hash_token(&secret), name, scopes, all_sites, user_id, at, expires_at],
    )?;
    let id = tx.last_insert_rowid();
    if !all_sites {
        for s in ids {
            tx.execute(
                "INSERT INTO token_sites (token_id, site_id) VALUES (?, ?)",
                [id, s],
            )?;
        }
    }
    let t = tx.query_row(
        &format!("SELECT {TOKEN_COLUMNS} FROM api_tokens WHERE id = ?"),
        [id],
        |r| token_from_row(&tx, r),
    )?;
    tx.commit()?;
    Ok((secret, t))
}

/// Authenticate a bearer token, recording when it was last used.
pub fn authenticate_token(conn: &Connection, secret: &str, at: i64) -> Result<Option<ApiToken>> {
    let Some((prefix, full)) = token::parse_api_token(secret) else {
        return Ok(None);
    };
    let row: Option<(Vec<u8>, ApiToken)> = conn
        .query_row(
            &format!("SELECT token_hash, {TOKEN_COLUMNS} FROM api_tokens WHERE prefix = ?"),
            [prefix],
            |r| {
                let hash: Vec<u8> = r.get(0)?;
                let bits: u8 = r.get(4)?;
                Ok((
                    hash,
                    ApiToken {
                        id: r.get(1)?,
                        prefix: r.get(2)?,
                        name: r.get(3)?,
                        scopes: scope_names(bits),
                        scope_bits: bits,
                        all_sites: r.get(5)?,
                        sites: Vec::new(),
                        site_ids: Vec::new(),
                        user_id: r.get(6)?,
                        created_at: r.get(7)?,
                        expires_at: r.get(8)?,
                        last_used_at: r.get(9)?,
                    },
                ))
            },
        )
        .optional()?;
    let Some((hash, mut t)) = row else {
        return Ok(None);
    };
    if !token::constant_time_eq(&hash, &token::hash_token(full))
        || t.expires_at.is_some_and(|e| e <= at)
    {
        return Ok(None);
    }
    if !t.all_sites {
        let mut stmt = conn.prepare_cached(
            "SELECT s.id, s.code FROM token_sites t JOIN sites s ON s.id = t.site_id WHERE t.token_id = ?",
        )?;
        for row in stmt.query_map([t.id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (i, c) = row?;
            t.site_ids.push(i);
            t.sites.push(c);
        }
    }
    if t.last_used_at.is_none_or(|l| at - l >= 60) {
        conn.execute(
            "UPDATE api_tokens SET last_used_at = ? WHERE id = ?",
            [at, t.id],
        )?;
        t.last_used_at = Some(at);
    }
    Ok(Some(t))
}

/// A user's tokens, or with `None` the instance tokens (made with the CLI,
/// bound to no user).
pub fn list_tokens(conn: &Connection, user_id: Option<i64>) -> Result<Vec<ApiToken>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TOKEN_COLUMNS} FROM api_tokens WHERE user_id IS ?1 ORDER BY created_at DESC"
    ))?;
    let rows = stmt
        .query_map([user_id], |r| token_from_row(conn, r))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn get_token(conn: &Connection, id: i64) -> Result<ApiToken> {
    conn.query_row(
        &format!("SELECT {TOKEN_COLUMNS} FROM api_tokens WHERE id = ?"),
        [id],
        |r| token_from_row(conn, r),
    )
    .optional()?
    .ok_or(AccountError::NotFound)
}

/// Find a token by its prefix, given bare (`k3x9q2ab`) or as it starts the
/// token (`pm_k3x9q2ab`).
pub fn find_token_by_prefix(conn: &Connection, prefix: &str) -> Result<ApiToken> {
    let prefix = prefix.strip_prefix("pm_").unwrap_or(prefix);
    let prefix = prefix.split('_').next().unwrap_or(prefix);
    conn.query_row(
        &format!("SELECT {TOKEN_COLUMNS} FROM api_tokens WHERE prefix = ?"),
        [prefix],
        |r| token_from_row(conn, r),
    )
    .optional()?
    .ok_or(AccountError::NotFound)
}

pub fn revoke_token(conn: &Connection, id: i64) -> Result<()> {
    if conn.execute("DELETE FROM api_tokens WHERE id = ?", [id])? == 0 {
        return Err(AccountError::NotFound);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Who is asking

/// The authenticated caller of an API request.
#[derive(Debug, Clone)]
pub enum Principal {
    /// A signed-in dashboard user.
    User { user: User, session: Session },
    /// An API token, with its creator if it has one.
    Token {
        token: ApiToken,
        owner: Option<User>,
    },
}

impl Principal {
    pub fn user(&self) -> Option<&User> {
        match self {
            Principal::User { user, .. } => Some(user),
            Principal::Token { owner, .. } => owner.as_ref(),
        }
    }

    fn token_allows(&self, scope: u8, site_id: Option<i64>) -> bool {
        match self {
            Principal::User { .. } => true,
            Principal::Token { token, .. } => {
                token.scope_bits & scope != 0 && site_id.is_none_or(|s| token.covers(s))
            }
        }
    }

    /// Instance-level tokens (made with the CLI) aren't bound to a user.
    fn as_instance(&self) -> bool {
        matches!(self, Principal::Token { owner: None, token } if token.user_id.is_none())
    }

    pub fn can_read(&self, site_id: i64) -> bool {
        self.token_allows(SCOPE_READ, Some(site_id))
            && (self.as_instance() || self.user().is_some_and(|u| u.can_read(site_id)))
    }

    pub fn can_count(&self, site_id: i64) -> bool {
        matches!(self, Principal::Token { .. })
            && self.token_allows(SCOPE_COUNT, Some(site_id))
            && (self.as_instance() || self.user().is_some_and(|u| u.can_admin(site_id)))
    }

    pub fn can_admin(&self, site_id: i64) -> bool {
        self.token_allows(SCOPE_ADMIN, Some(site_id))
            && (self.as_instance() || self.user().is_some_and(|u| u.can_admin(site_id)))
    }

    /// Creating sites: owners and admins (new sites are granted to the
    /// admin who made them); admin tokens covering all sites.
    pub fn can_create_site(&self) -> bool {
        let all = match self {
            Principal::Token { token, .. } => {
                token.all_sites && token.scope_bits & SCOPE_ADMIN != 0
            }
            Principal::User { .. } => true,
        };
        all && (self.as_instance()
            || self
                .user()
                .is_some_and(|u| matches!(u.role, Role::Owner | Role::Admin)))
    }

    /// Managing users and invitations: owners in the dashboard.
    pub fn can_manage_users(&self) -> bool {
        matches!(self, Principal::User { user, .. } if user.role == Role::Owner)
    }
}

/// Summarise a user agent as "Browser on System" for session lists.
pub fn client_summary(user_agent: &str) -> String {
    let ua = crate::ua::parse(user_agent, &Default::default());
    format!("{} on {}", ua.browser, ua.system)
}

// ---------------------------------------------------------------------------
// Setup token (§10: the instance can't be claimed without it)

pub fn setup_token_path(db: &Path) -> PathBuf {
    let mut p = db.as_os_str().to_owned();
    p.push(".setup-token");
    PathBuf::from(p)
}

/// When there are no users yet, make sure a setup token exists (in a 0600
/// file next to the database) and return it.
pub fn ensure_setup_token(conn: &Connection, db: &Path) -> Result<Option<String>> {
    if user_count(conn)? > 0 {
        let _ = std::fs::remove_file(setup_token_path(db));
        return Ok(None);
    }
    let path = setup_token_path(db);
    if let Some(t) = read_private_file(&path, db)
        && !t.trim().is_empty()
    {
        return Ok(Some(t.trim().to_string()));
    }
    // Anything else there (someone else's file, readable by others, a
    // symlink) is replaced, never trusted.
    let _ = std::fs::remove_file(&path);
    let t = token::random_token();
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    use std::io::Write;
    let mut f = opts
        .open(&path)
        .map_err(|e| AccountError::Invalid(format!("writing {}: {e}", path.display())))?;
    writeln!(f, "{t}").map_err(|e| AccountError::Invalid(e.to_string()))?;
    Ok(Some(t))
}

/// Read `path` if it is a regular file (not a symlink) with no group or
/// other permissions, owned by the database file's owner. The checks are
/// made on the opened file, and it must be the same file as the one the
/// path named before opening, so it can't be swapped in between.
fn read_private_file(path: &Path, db: &Path) -> Option<String> {
    use std::io::Read;
    let before = std::fs::symlink_metadata(path).ok()?;
    if !before.file_type().is_file() {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if (meta.dev(), meta.ino()) != (before.dev(), before.ino()) {
            return None;
        }
        let owner_ok = std::fs::metadata(db).is_ok_and(|d| d.uid() == meta.uid());
        if meta.permissions().mode() & 0o077 != 0 || !owner_ok {
            return None;
        }
    }
    #[cfg(not(unix))]
    let _ = db;
    // A token is one short line; don't read more than that.
    let mut s = String::new();
    f.by_ref().take(4096).read_to_string(&mut s).ok()?;
    Some(s)
}

/// Claim the instance: check the setup token, create the owner and delete
/// the token file.
pub fn claim(
    conn: &Connection,
    db: &Path,
    setup_token: &str,
    email: &str,
    name: &str,
    password_plain: &str,
) -> Result<i64> {
    let path = setup_token_path(db);
    let expected = read_private_file(&path, db).unwrap_or_default();
    let expected = expected.trim();
    if expected.is_empty()
        || user_count(conn)? > 0
        || !token::constant_time_eq(expected.as_bytes(), setup_token.trim().as_bytes())
    {
        return Err(AccountError::Rejected);
    }
    let id = create_user(conn, email, name, Role::Owner, Some(password_plain), &[])?;
    let _ = std::fs::remove_file(setup_token_path(db));
    Ok(id)
}
