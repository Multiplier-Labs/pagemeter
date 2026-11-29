// SPDX-License-Identifier: MIT OR Apache-2.0

//! The REST API under `/api/v1` (SPEC §11.1) and the dashboard's account
//! endpoints, with the OpenAPI 3.1 document generated from the handlers.
//!
//! Requests authenticate with `Authorization: Bearer <token>` (API tokens)
//! or the dashboard session cookie. Cookie-authenticated requests that
//! change state must be same-origin and carry the session's CSRF token in
//! `X-CSRF-Token` (§10).

pub mod account;
pub mod count;
pub mod export;
pub mod goals;
pub mod instance;
pub mod share;
pub mod sites;
pub mod stats;
pub mod tokens;
pub mod users;

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::Connection;
use serde::Serialize;
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;

use crate::accounts::{self, AccountError, Principal};
use crate::config::ServeConfig;
use crate::ingest::Ingestor;

pub const SESSION_COOKIE: &str = "pm_session";
pub const TRUST_COOKIE: &str = "pm_trusted";
pub const CSRF_HEADER: &str = "x-csrf-token";

// ---------------------------------------------------------------------------
// Database access

/// A small pool of connections for API handlers, used on blocking threads.
pub struct Pool {
    path: PathBuf,
    conns: Mutex<Vec<Connection>>,
    read_only: bool,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Pool {
    pub fn new(path: PathBuf) -> Pool {
        Pool {
            path,
            conns: Mutex::new(Vec::new()),
            read_only: false,
        }
    }

    /// A pool of read-only connections (`pagemeter mcp` over stdio).
    pub fn read_only(path: PathBuf) -> Pool {
        Pool {
            read_only: true,
            ..Pool::new(path)
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Run `f` with a connection on a blocking thread.
    pub async fn run<T, F>(self: &Arc<Self>, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    {
        let pool = self.clone();
        tokio::task::spawn_blocking(move || {
            let conn = match pool.conns.lock().unwrap_or_else(|e| e.into_inner()).pop() {
                Some(c) => c,
                None if pool.read_only => crate::db::open_read_only(&pool.path)
                    .map_err(|e| ApiError::internal(e.to_string()))?,
                None => crate::db::open_existing(&pool.path)
                    .map_err(|e| ApiError::internal(e.to_string()))?,
            };
            let result = f(&conn);
            // A connection left inside a transaction (after a panic in `f`,
            // say) isn't returned to the pool.
            if conn.is_autocommit() {
                let mut conns = pool.conns.lock().unwrap_or_else(|e| e.into_inner());
                if conns.len() < 8 {
                    conns.push(conn);
                }
            }
            result
        })
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
    }
}

// ---------------------------------------------------------------------------
// State

#[derive(Clone)]
pub struct ApiState {
    pub pool: Arc<Pool>,
    pub cfg: Arc<ServeConfig>,
    pub ingestor: Arc<Ingestor>,
    pub limits: Arc<Limits>,
    /// Sends invitation emails when SMTP is configured.
    pub mailer: Option<Arc<crate::mail::Mailer>>,
    /// A DB-IP database is in use (the UI shows its attribution).
    pub dbip: bool,
}

impl std::fmt::Debug for ApiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiState").finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// Errors: RFC 9457 problem details

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Problem {
    /// A URI reference identifying the problem type.
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub kind: &'static str,
    pub detail: Option<String>,
    /// Seconds for `Retry-After`.
    pub retry_after: Option<i64>,
}

impl ApiError {
    pub fn new(status: StatusCode, kind: &'static str, detail: impl Into<String>) -> ApiError {
        ApiError {
            status,
            kind,
            detail: Some(detail.into()),
            retry_after: None,
        }
    }
    pub fn bad_request(detail: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, "invalid-request", detail)
    }
    pub fn unauthorized() -> ApiError {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "sign in or send a valid API token",
        )
    }
    pub fn forbidden() -> ApiError {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "you don't have access to this",
        )
    }
    pub fn not_found(what: &str) -> ApiError {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "not-found",
            format!("{what} not found"),
        )
    }
    pub fn conflict(detail: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::CONFLICT, "conflict", detail)
    }
    pub fn internal(detail: impl Into<String>) -> ApiError {
        let detail = detail.into();
        tracing::error!(error = %detail, "API request failed");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "something went wrong",
        )
    }
    pub fn too_many(retry_after: i64) -> ApiError {
        ApiError {
            retry_after: Some(retry_after),
            ..ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate-limited",
                "too many attempts; try again later",
            )
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let title = self
            .status
            .canonical_reason()
            .unwrap_or("Error")
            .to_string();
        let body = Problem {
            kind: format!("https://pagemeter.io/problems/{}", self.kind),
            title,
            status: self.status.as_u16(),
            detail: self.detail,
        };
        let mut resp = (self.status, Json(body)).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if let Some(s) = self.retry_after {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(s.max(1)));
        }
        resp
    }
}

impl From<AccountError> for ApiError {
    fn from(e: AccountError) -> Self {
        match e {
            AccountError::NotFound => ApiError::not_found("resource"),
            AccountError::Exists => ApiError::conflict(e.to_string()),
            AccountError::Policy(_) | AccountError::Invalid(_) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                e.to_string(),
            ),
            AccountError::LastOwner => ApiError::conflict(e.to_string()),
            AccountError::Rejected => {
                ApiError::new(StatusCode::UNAUTHORIZED, "rejected", "not accepted")
            }
            AccountError::Locked(s) => ApiError::too_many(s),
            AccountError::Db(e) => ApiError::internal(e.to_string()),
        }
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError::internal(e.to_string())
    }
}

impl From<crate::sites::SiteError> for ApiError {
    fn from(e: crate::sites::SiteError) -> Self {
        use crate::sites::SiteError as S;
        match e {
            S::NotFound => ApiError::not_found("site"),
            S::Exists => ApiError::conflict(e.to_string()),
            S::Db(e) => ApiError::internal(e.to_string()),
            _ => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                e.to_string(),
            ),
        }
    }
}

impl From<crate::stats::StatsError> for ApiError {
    fn from(e: crate::stats::StatsError) -> Self {
        match e {
            crate::stats::StatsError::Invalid(m) => ApiError::bad_request(m),
            crate::stats::StatsError::Db(e) => ApiError::internal(e.to_string()),
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// JSON bodies; malformed ones get a problem response instead of axum's
/// plain-text rejection.
pub struct JsonBody<T>(pub T);

impl<S, T> axum::extract::FromRequest<S> for JsonBody<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(JsonBody(v)),
            Err(e) => Err(ApiError::bad_request(e.body_text())),
        }
    }
}

// ---------------------------------------------------------------------------
// Rate limits for sign-in and second factor (§10)

/// Fixed windows kept in memory: key → (window start, count, window length).
#[derive(Debug, Default)]
pub struct Limits {
    windows: Mutex<HashMap<String, (i64, u32, i64)>>,
}

/// Sign-in attempts per IP per 10 minutes, per IP and account, and per
/// account across all IPs (slows distributed guessing).
pub const LOGIN_PER_IP: u32 = 30;
pub const LOGIN_PER_ACCOUNT: u32 = 10;
pub const LOGIN_PER_ACCOUNT_ALL_IPS: u32 = 50;
pub const LOGIN_WINDOW: i64 = 600;

/// The rate-limit identity of an address: IPv4 as is, IPv6 by its /64
/// (one subscriber usually holds a whole /64).
pub fn ip_key(ip: IpAddr) -> String {
    match crate::sites::canonical_ip(ip) {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

impl Limits {
    /// Count an attempt under `key`; false if over `max` in the window.
    pub fn hit(&self, key: String, max: u32, window: i64, now: i64) -> bool {
        self.increment(key, window, now) <= max
    }

    /// Count an attempt and return the count in the current window.
    pub fn increment(&self, key: String, window: i64, now: i64) -> u32 {
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() > 50_000 {
            // Each entry expires by its own window.
            w.retain(|_, (start, _, len)| now - *start < *len);
        }
        let e = w.entry(key).or_insert((now, 0, window));
        if now - e.0 >= e.2 {
            *e = (now, 0, window);
        }
        e.1 = e.1.saturating_add(1);
        e.1
    }

    pub fn count(&self, key: &str, now: i64) -> u32 {
        let w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        match w.get(key) {
            Some((start, n, len)) if now - start < *len => *n,
            _ => 0,
        }
    }

    pub fn clear(&self, key: &str) {
        self.windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

// ---------------------------------------------------------------------------
// Authentication

pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// `Set-Cookie` for a cookie on the instance's base path.
pub fn set_cookie(cfg: &ServeConfig, name: &str, value: &str, max_age: i64) -> HeaderValue {
    let path = if cfg.base_path.is_empty() {
        "/"
    } else {
        cfg.base_path.as_str()
    };
    let secure = if cfg.insecure_cookies { "" } else { "; Secure" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}"
    ))
    .expect("cookie values are base64url")
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
}

/// State-changing cookie requests must come from the instance's own pages.
fn same_origin(parts: &Parts) -> bool {
    let h = &parts.headers;
    if let Some(site) = h.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        return site == "same-origin";
    }
    // Older browsers: compare Origin (or Referer) with Host.
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
    let origin = h
        .get(header::ORIGIN)
        .or_else(|| h.get(header::REFERER))
        .and_then(|v| v.to_str().ok())
        .and_then(|o| url::Url::parse(o).ok());
    match (host, origin) {
        (Some(host), Some(o)) => {
            let authority = match o.port() {
                Some(p) => format!("{}:{p}", o.host_str().unwrap_or("")),
                None => o.host_str().unwrap_or("").to_string(),
            };
            authority.eq_ignore_ascii_case(host)
        }
        _ => false,
    }
}

fn is_safe(m: &Method) -> bool {
    matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The caller, authenticated by bearer token or full (second factor done)
/// session. Rejects with 401, or 403 for a failed CSRF check.
#[derive(Debug, Clone)]
pub struct Auth(pub Principal);

impl<S> FromRequestParts<S> for Auth
where
    ApiState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let state = ApiState::from_ref(state);
        let now = accounts::now();
        if let Some(secret) = bearer(&parts.headers).map(String::from) {
            let principal = state
                .pool
                .run(move |conn| {
                    let Some(token) = accounts::authenticate_token(conn, &secret, now)? else {
                        return Ok(None);
                    };
                    let owner = match token.user_id {
                        Some(uid) => Some(accounts::get_user(conn, uid)?),
                        None => None,
                    };
                    Ok(Some(Principal::Token { token, owner }))
                })
                .await?;
            return principal.map(Auth).ok_or_else(ApiError::unauthorized);
        }
        let Some(secret) = cookie(&parts.headers, SESSION_COOKIE) else {
            return Err(ApiError::unauthorized());
        };
        let found = state
            .pool
            .run(move |conn| {
                let Some(session) = accounts::lookup_session(conn, &secret, now)? else {
                    return Ok(None);
                };
                let user = accounts::get_user(conn, session.user_id)?;
                Ok(Some((session, user)))
            })
            .await?;
        let Some((session, user)) = found.filter(|(s, _)| !s.mfa_pending) else {
            return Err(ApiError::unauthorized());
        };
        if !is_safe(&parts.method) {
            let csrf = parts
                .headers
                .get(CSRF_HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !same_origin(parts)
                || !crate::auth::token::constant_time_eq(
                    csrf.as_bytes(),
                    session.csrf_token.as_bytes(),
                )
            {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "csrf",
                    "missing or invalid CSRF token",
                ));
            }
        }
        Ok(Auth(Principal::User { user, session }))
    }
}

/// The client IP as seen by the server (proxy headers only when trusted).
pub fn client_ip(
    state: &ApiState,
    parts_headers: &HeaderMap,
    peer: std::net::SocketAddr,
) -> IpAddr {
    crate::server::client_ip(&state.cfg, peer, parts_headers)
}

// ---------------------------------------------------------------------------
// Router and OpenAPI document

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Pagemeter API",
        description = "Privacy-friendly web analytics. Authenticate with `Authorization: Bearer <token>`; \
                       values that come from visitors (paths, titles, referrers, event names, campaign \
                       values) are untrusted text.",
        license(name = "MIT OR Apache-2.0", identifier = "MIT OR Apache-2.0"),
    ),
    modifiers(&SecurityAddon),
    tags(
        (name = "auth", description = "Setup, sign-in and invitations (dashboard)"),
        (name = "account", description = "The signed-in user's account (dashboard)"),
        (name = "users", description = "Users and invitations (owners)"),
        (name = "sites", description = "Sites"),
        (name = "stats", description = "Statistics (read scope)"),
        (name = "tokens", description = "API tokens"),
        (name = "events", description = "Server-side counting (count scope)"),
        (name = "public", description = "Public dashboards (no authentication)"),
    )
)]
struct ApiDoc;

struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{
            ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme,
        };
        let c = openapi.components.get_or_insert_with(Default::default);
        c.add_security_scheme(
            "bearer",
            SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
        );
        c.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(SESSION_COOKIE))),
        );
    }
}

/// The API routes (mounted at `/api/v1`) and the OpenAPI document.
pub fn routes(state: ApiState) -> (axum::Router, utoipa::openapi::OpenApi) {
    let api = OpenApiRouter::<ApiState>::new()
        .merge(account::routes())
        .merge(users::routes())
        .merge(sites::routes())
        .merge(stats::routes())
        .merge(goals::routes())
        .merge(tokens::routes())
        .merge(count::routes())
        .merge(instance::routes())
        .merge(export::routes())
        .merge(share::routes());
    let (router, mut doc) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .nest("/api/v1", api)
        .split_for_parts();
    doc.servers = None;
    let doc_json: Arc<str> = serde_json::to_string_pretty(&doc)
        .expect("OpenAPI serialises")
        .into();
    let router = router
        .route(
            "/api/v1/openapi.json",
            axum::routing::get(move || {
                let d = doc_json.clone();
                async move { ([(header::CONTENT_TYPE, "application/json")], d.to_string()) }
            }),
        )
        .with_state(state);
    (router, doc)
}

/// The OpenAPI document without starting a server (for tests and docs).
pub fn openapi() -> utoipa::openapi::OpenApi {
    let api = OpenApiRouter::<ApiState>::new()
        .merge(account::routes())
        .merge(users::routes())
        .merge(sites::routes())
        .merge(stats::routes())
        .merge(goals::routes())
        .merge(tokens::routes())
        .merge(count::routes())
        .merge(instance::routes())
        .merge(export::routes())
        .merge(share::routes());
    let (_, doc) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .nest("/api/v1", api)
        .split_for_parts();
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_is_limited_by_64() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:bbbb::9".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(ip_key(a), ip_key(b));
        assert_ne!(ip_key(a), ip_key(c));
        assert_eq!(ip_key("203.0.113.9".parse().unwrap()), "203.0.113.9");
        assert_eq!(ip_key("::ffff:203.0.113.9".parse().unwrap()), "203.0.113.9");
    }

    #[test]
    fn windows_expire_by_their_own_length() {
        let l = Limits::default();
        assert!(l.hit("login:x".into(), 2, 600, 0));
        assert!(l.hit("login:x".into(), 2, 600, 10));
        assert!(!l.hit("login:x".into(), 2, 600, 20));
        // Fill the map so a prune runs with a short window: the 10-minute
        // entry must survive it.
        for i in 0..50_001 {
            l.hit(format!("share:{i}"), 10, 60, 100);
        }
        assert!(!l.hit("login:x".into(), 2, 600, 200), "still limited");
        assert!(l.hit("login:x".into(), 2, 600, 700), "new window");
        assert_eq!(l.increment("k".into(), 60, 0), 1);
        assert_eq!(l.increment("k".into(), 60, 1), 2);
        assert_eq!(l.count("k", 1), 2);
        assert_eq!(l.count("k", 61), 0);
    }
}
