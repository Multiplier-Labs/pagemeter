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
    /// Bounds the [`Pool::query`] work running at once. A permit is held
    /// until the work itself stops, not just until its caller gives up.
    queries: Arc<tokio::sync::Semaphore>,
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
        let queries = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 16);
        Pool {
            path,
            conns: Mutex::new(Vec::new()),
            read_only: false,
            queries: Arc::new(tokio::sync::Semaphore::new(queries)),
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
        self.run_inner(None, f).await
    }

    /// Like [`Pool::run`] for read-only queries: if `f` takes longer than
    /// `deadline` (waiting for a free query slot included), or the request
    /// goes away first, it is cancelled (503): it doesn't start if it hasn't
    /// yet, and every SQL statement it runs from then on fails. Not for
    /// writes.
    pub async fn query<T, F>(
        self: &Arc<Self>,
        deadline: std::time::Duration,
        f: F,
    ) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _guard = Canceller(cancel.clone());
        let work = async {
            let permit = self
                .queries
                .clone()
                .acquire_owned()
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
            self.run_inner(Some((cancel, permit)), f).await
        };
        match tokio::time::timeout(deadline, work).await {
            Ok(r) => r,
            Err(_) => Err(ApiError::timeout()),
        }
    }

    async fn run_inner<T, F>(
        self: &Arc<Self>,
        cancel: Option<(
            Arc<std::sync::atomic::AtomicBool>,
            tokio::sync::OwnedSemaphorePermit,
        )>,
        f: F,
    ) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    {
        use std::sync::atomic::Ordering;
        let pool = self.clone();
        tokio::task::spawn_blocking(move || {
            // `cancel` holds the query slot until this closure returns.
            if let Some((flag, _)) = &cancel
                && flag.load(Ordering::SeqCst)
            {
                return Err(ApiError::timeout());
            }
            let mut conn = match pool.conns.lock().unwrap_or_else(|e| e.into_inner()).pop() {
                Some(c) => c,
                None if pool.read_only => crate::db::open_read_only(&pool.path)
                    .map_err(|e| ApiError::internal(e.to_string()))?,
                None => crate::db::open_existing(&pool.path)
                    .map_err(|e| ApiError::internal(e.to_string()))?,
            };
            if let Some((flag, _)) = &cancel {
                // SQLite calls this every few thousand VM steps of every
                // statement; true aborts it (SQLITE_INTERRUPT). Unlike a
                // one-off interrupt it also stops statements started later,
                // between which `f` may decode and aggregate.
                let flag = flag.clone();
                conn.progress_handler(PROGRESS_STEPS, Some(move || flag.load(Ordering::Relaxed)))
                    .map_err(|e| ApiError::internal(e.to_string()))?;
            }
            let result = f(&conn);
            let cleared =
                cancel.is_none() || conn.progress_handler(0, None::<fn() -> bool>).is_ok();
            // A connection left inside a transaction (after a panic in `f`,
            // say), or still carrying a cancel check, isn't returned to the
            // pool.
            if cleared && conn.is_autocommit() {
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

/// SQLite VM steps between cancellation checks in [`Pool::query`].
const PROGRESS_STEPS: std::ffi::c_int = 10_000;

/// Cancels a [`Pool::query`] when dropped: on its deadline, or when the
/// request's future is dropped (the client went away). Cancelling after the
/// work finished does nothing.
struct Canceller(Arc<std::sync::atomic::AtomicBool>);

impl Drop for Canceller {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Deadlines for statistics queries: public dashboards (unauthenticated)
/// and signed-in users, API tokens and MCP clients.
pub const PUBLIC_QUERY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
pub const QUERY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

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
    pub fn timeout() -> ApiError {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "timeout",
            "the query took too long; try a shorter period or fewer filters",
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
            kind: format!("https://pagemeter.org/problems/{}", self.kind),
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
        if interrupted(&e) {
            return ApiError::timeout();
        }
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
            crate::stats::StatsError::Db(e) if interrupted(&e) => ApiError::timeout(),
            crate::stats::StatsError::Db(e) => ApiError::internal(e.to_string()),
        }
    }
}

/// Whether a query was stopped by [`Pool::query`]'s deadline.
pub fn interrupted(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _)
        if f.code == rusqlite::ErrorCode::OperationInterrupted)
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
    inner: Mutex<LimitState>,
}

#[derive(Debug, Default)]
struct LimitState {
    windows: HashMap<String, (i64, u32, i64)>,
    /// (window end, key) for every window started, soonest first. Entries
    /// whose window was since restarted are stale and skipped when popped.
    expiries: std::collections::BinaryHeap<std::cmp::Reverse<(i64, String)>>,
}

/// Sign-in attempts per IP per 10 minutes, per IP and account, and per
/// account across all IPs (slows distributed guessing).
pub const LOGIN_PER_IP: u32 = 30;
pub const LOGIN_PER_ACCOUNT: u32 = 10;
pub const LOGIN_PER_ACCOUNT_ALL_IPS: u32 = 50;
pub const LOGIN_WINDOW: i64 = 600;
/// At most this many keys are tracked. Once full, a key not already
/// tracked is refused (fail closed) until windows expire, so a flood of
/// distinct keys costs neither memory nor time and existing counters stay.
const LIMITS_MAX_KEYS: usize = 100_000;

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

    /// Count an attempt and return the count in the current window
    /// (`u32::MAX` if the key is new and the table is full).
    pub fn increment(&self, key: String, window: i64, now: i64) -> u32 {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.expire(now);
        let LimitState { windows, expiries } = &mut *g;
        if !windows.contains_key(&key) && windows.len() >= LIMITS_MAX_KEYS {
            return u32::MAX;
        }
        let e = windows.entry(key.clone()).or_insert((now, 0, window));
        if e.1 == 0 || now - e.0 >= e.2 {
            *e = (now, 0, window);
            expiries.push(std::cmp::Reverse((now.saturating_add(window), key)));
        }
        e.1 = e.1.saturating_add(1);
        e.1
    }

    pub fn count(&self, key: &str, now: i64) -> u32 {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match g.windows.get(key) {
            Some((start, n, len)) if now - start < *len => *n,
            _ => 0,
        }
    }

    pub fn clear(&self, key: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .windows
            .remove(key);
    }
}

impl LimitState {
    /// Drop the windows that have ended by `now`: amortised O(log n) per
    /// window started, never a scan of the whole table.
    fn expire(&mut self, now: i64) {
        while let Some(std::cmp::Reverse((end, _))) = self.expiries.peek() {
            if *end > now {
                break;
            }
            let std::cmp::Reverse((end, key)) = self.expiries.pop().expect("peeked");
            // Only if this is still the key's current window.
            if let Some((start, _, len)) = self.windows.get(&key)
                && start.saturating_add(*len) <= end
            {
                self.windows.remove(&key);
            }
        }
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
        // Many short windows expire around it: the 10-minute entry stays.
        for i in 0..1_000 {
            l.hit(format!("share:{i}"), 10, 60, 100);
        }
        assert!(l.hit("other".into(), 10, 60, 170));
        assert_eq!(l.inner.lock().unwrap().windows.len(), 2);
        assert!(!l.hit("login:x".into(), 2, 600, 200), "still limited");
        assert!(l.hit("login:x".into(), 2, 600, 700), "new window");
        assert_eq!(l.increment("k".into(), 60, 0), 1);
        assert_eq!(l.increment("k".into(), 60, 1), 2);
        assert_eq!(l.count("k", 1), 2);
        assert_eq!(l.count("k", 61), 0);
    }

    #[tokio::test]
    async fn queries_past_their_deadline_are_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        crate::db::open(&path).unwrap();
        let pool = Arc::new(Pool::new(path));
        let started = std::time::Instant::now();
        let r = pool
            .query(std::time::Duration::from_millis(200), |conn| {
                // Counts for far longer than any test runs.
                Ok(conn.query_row(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c)
                     SELECT count(*) FROM c",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await;
        assert_eq!(r.unwrap_err().status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // The connection goes back to the pool and works.
        let n = pool
            .query(std::time::Duration::from_secs(5), |conn| {
                Ok(conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn sql_started_after_the_deadline_is_cancelled_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        crate::db::open(&path).unwrap();
        let pool = Arc::new(Pool::new(path));
        let (tx, rx) = std::sync::mpsc::channel();
        let r = pool
            .query(std::time::Duration::from_millis(100), move |conn| {
                conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?;
                // Rust-side work outlives the deadline; the next statement
                // must not run to completion.
                std::thread::sleep(std::time::Duration::from_millis(400));
                let late = conn.query_row(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 10000000)
                     SELECT count(*) FROM c",
                    [],
                    |r| r.get::<_, i64>(0),
                );
                tx.send(late.is_err()).unwrap();
                Ok(())
            })
            .await;
        assert_eq!(r.unwrap_err().status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap());
    }

    #[test]
    fn expired_windows_are_pruned_over_time() {
        let l = Limits::default();
        for i in 0..100 {
            l.hit(format!("login:{i}"), 10, LOGIN_WINDOW, 1_000);
        }
        l.hit("other".into(), 10, LOGIN_WINDOW, 1_000 + LOGIN_WINDOW);
        let g = l.inner.lock().unwrap();
        assert_eq!(g.windows.len(), 1);
        assert_eq!(g.expiries.len(), 1);
    }

    #[test]
    fn a_full_table_refuses_new_keys_but_keeps_counting_old_ones() {
        let l = Limits::default();
        assert!(l.hit("login:known".into(), 5, LOGIN_WINDOW, 0));
        for i in 1..LIMITS_MAX_KEYS {
            l.hit(format!("flood:{i}"), 5, LOGIN_WINDOW, 0);
        }
        assert!(
            !l.hit("login:new".into(), 5, LOGIN_WINDOW, 1),
            "fail closed"
        );
        assert_eq!(l.increment("login:known".into(), LOGIN_WINDOW, 1), 2);
        // Once the windows end there is room again.
        assert!(l.hit("login:new".into(), 5, LOGIN_WINDOW, LOGIN_WINDOW));
        assert_eq!(l.inner.lock().unwrap().windows.len(), 1);
    }

    #[test]
    fn restarted_windows_are_not_dropped_by_their_old_expiry() {
        let l = Limits::default();
        assert_eq!(l.increment("k".into(), 60, 0), 1);
        l.clear("k");
        assert_eq!(l.increment("k".into(), 60, 30), 1);
        assert_eq!(
            l.increment("k".into(), 60, 70),
            2,
            "old expiry at 60 is stale"
        );
        assert_eq!(l.count("k", 89), 2);
    }
}
