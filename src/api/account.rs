// SPDX-License-Identifier: MIT OR Apache-2.0

//! Setup, sign-in, second factor, invitations and the signed-in user's own
//! account (SPEC §10).

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::{
    ApiError, ApiResult, ApiState, Auth, JsonBody, LOGIN_PER_ACCOUNT, LOGIN_PER_IP, LOGIN_WINDOW,
    SESSION_COOKIE, TRUST_COOKIE, cookie, set_cookie,
};
use crate::accounts::{self, AccountError, Principal, Session, TrustedBrowser, User};

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(status))
        .routes(routes!(setup))
        .routes(routes!(login))
        .routes(routes!(login_2fa))
        .routes(routes!(logout))
        .routes(routes!(invite_info, accept_invite))
        .routes(routes!(me, update_me))
        .routes(routes!(change_password))
        .routes(routes!(list_sessions))
        .routes(routes!(revoke_session))
        .routes(routes!(totp_setup))
        .routes(routes!(totp_enable))
        .routes(routes!(totp_disable))
        .routes(routes!(recovery_codes))
        .routes(routes!(list_trusted))
        .routes(routes!(revoke_trusted))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Status {
    /// No owner yet: the instance must be claimed with the setup token.
    pub setup_required: bool,
    pub signed_in: bool,
    /// Signed in with a password; the second factor is still needed.
    pub second_factor_required: bool,
}

/// Whether the instance needs setup and whether this browser is signed in.
#[utoipa::path(get, path = "/auth/status", tag = "auth", responses((status = 200, body = Status)))]
async fn status(State(s): State<ApiState>, headers: HeaderMap) -> ApiResult<Json<Status>> {
    let secret = cookie(&headers, SESSION_COOKIE);
    let now = accounts::now();
    let (setup_required, session) = s
        .pool
        .run(move |conn| {
            let setup = accounts::user_count(conn)? == 0;
            let session = match secret {
                Some(t) => accounts::lookup_session(conn, &t, now)?,
                None => None,
            };
            Ok((setup, session))
        })
        .await?;
    Ok(Json(Status {
        setup_required,
        signed_in: session.as_ref().is_some_and(|s| !s.mfa_pending),
        second_factor_required: session.as_ref().is_some_and(|s| s.mfa_pending),
    }))
}

/// The signed-in user and the CSRF token for state-changing requests.
#[derive(Debug, Serialize, ToSchema)]
pub struct Me {
    pub user: User,
    /// Send as `X-CSRF-Token` on POST, PATCH and DELETE requests.
    pub csrf_token: String,
    pub recovery_codes_left: i64,
}

fn client(headers: &HeaderMap) -> String {
    accounts::client_summary(
        headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
    )
}

fn with_cookie(
    state: &ApiState,
    body: impl IntoResponse,
    name: &str,
    value: &str,
    max_age: i64,
) -> Response {
    let mut resp = body.into_response();
    resp.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&state.cfg, name, value, max_age),
    );
    resp
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetupRequest {
    /// From the startup log or the `.setup-token` file next to the database.
    pub setup_token: String,
    pub email: String,
    #[serde(default)]
    pub name: String,
    pub password: String,
}

/// Claim a new instance: create the owner and sign in.
#[utoipa::path(post, path = "/auth/setup", tag = "auth", request_body = SetupRequest,
    responses((status = 201, body = Me), (status = 401, body = super::Problem), (status = 422, body = super::Problem)))]
async fn setup(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<SetupRequest>,
) -> ApiResult<Response> {
    let ip = super::client_ip(&s, &headers, peer);
    let now = accounts::now();
    if !s.limits.hit(
        format!("setup:{}", super::ip_key(ip)),
        LOGIN_PER_ACCOUNT,
        LOGIN_WINDOW,
        now,
    ) {
        return Err(ApiError::too_many(LOGIN_WINDOW));
    }
    let db = s.pool.path().to_owned();
    let client = client(&headers);
    let (secret, me) = s
        .pool
        .run(move |conn| {
            let id = accounts::claim(
                conn,
                &db,
                &req.setup_token,
                &req.email,
                &req.name,
                &req.password,
            )?;
            let (secret, session) = accounts::create_session(conn, id, false, &client, now)?;
            Ok((secret, me_for(conn, id, &session)?))
        })
        .await?;
    tracing::info!("instance claimed; owner created");
    Ok(with_cookie(
        &s,
        (StatusCode::CREATED, Json(me)),
        SESSION_COOKIE,
        &secret,
        accounts::SESSION_TTL,
    ))
}

fn me_for(conn: &rusqlite::Connection, user_id: i64, session: &Session) -> Result<Me, ApiError> {
    Ok(Me {
        user: accounts::get_user(conn, user_id)?,
        csrf_token: session.csrf_token.clone(),
        recovery_codes_left: accounts::recovery_codes_left(conn, user_id)?,
    })
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LoginResponse {
    /// When true, finish with `POST /auth/login/2fa`.
    pub second_factor_required: bool,
    /// The CSRF token (also for the second-factor step).
    pub csrf_token: String,
}

/// Sign in with email and password. Responses don't reveal whether an
/// account exists.
#[utoipa::path(post, path = "/auth/login", tag = "auth", request_body = LoginRequest,
    responses((status = 200, body = LoginResponse), (status = 401, body = super::Problem), (status = 429, body = super::Problem)))]
async fn login(
    State(s): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<LoginRequest>,
) -> ApiResult<Response> {
    // No account can have a longer email address or password, so refuse
    // these before they become rate-limit keys or reach the hasher.
    if req.email.trim().len() > accounts::MAX_EMAIL_LEN
        || req.password.len() > 4 * crate::auth::password::MAX_LENGTH
    {
        return Err(AccountError::Rejected.into());
    }
    let ip = super::client_ip(&s, &headers, peer);
    let now = accounts::now();
    let email_key = req.email.trim().to_lowercase();
    let ipk = super::ip_key(ip);
    if !s
        .limits
        .hit(format!("login-ip:{ipk}"), LOGIN_PER_IP, LOGIN_WINDOW, now)
        || !s.limits.hit(
            format!("login:{ipk}:{email_key}"),
            LOGIN_PER_ACCOUNT,
            LOGIN_WINDOW,
            now,
        )
        || !s.limits.hit(
            format!("login-account:{email_key}"),
            super::LOGIN_PER_ACCOUNT_ALL_IPS,
            LOGIN_WINDOW,
            now,
        )
    {
        return Err(ApiError::too_many(LOGIN_WINDOW));
    }
    let trusted = cookie(&headers, TRUST_COOKIE);
    let client = client(&headers);
    let (secret, session) = s
        .pool
        .run(move |conn| {
            let user = accounts::check_password(conn, &req.email, &req.password)?;
            let trusted = match &trusted {
                Some(t) => accounts::is_trusted_browser(conn, user.id, t, now)?,
                None => false,
            };
            let pending = user.totp_enabled && !trusted;
            Ok(accounts::create_session(
                conn, user.id, pending, &client, now,
            )?)
        })
        .await?;
    let body = LoginResponse {
        second_factor_required: session.mfa_pending,
        csrf_token: session.csrf_token.clone(),
    };
    Ok(with_cookie(
        &s,
        Json(body),
        SESSION_COOKIE,
        &secret,
        accounts::SESSION_TTL,
    ))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SecondFactorRequest {
    /// A 6-digit authenticator code or a recovery code.
    pub code: String,
    /// Skip the second factor in this browser for 30 days.
    #[serde(default)]
    pub trust_browser: bool,
}

/// Finish signing in with a TOTP or recovery code. Five failures lock the
/// account for 15 minutes.
#[utoipa::path(post, path = "/auth/login/2fa", tag = "auth", request_body = SecondFactorRequest,
    responses((status = 200, body = Me), (status = 401, body = super::Problem), (status = 429, body = super::Problem)))]
async fn login_2fa(
    State(s): State<ApiState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<SecondFactorRequest>,
) -> ApiResult<Response> {
    let Some(secret) = cookie(&headers, SESSION_COOKIE) else {
        return Err(ApiError::unauthorized());
    };
    let csrf = headers
        .get(super::CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let now = accounts::now();
    let limits = s.limits.clone();
    let client = client(&headers);
    let (me, trust) = s
        .pool
        .run(move |conn| {
            let session = accounts::lookup_session(conn, &secret, now)?
                .filter(|s| s.mfa_pending)
                .ok_or_else(ApiError::unauthorized)?;
            if !crate::auth::token::constant_time_eq(csrf.as_bytes(), session.csrf_token.as_bytes())
            {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "csrf",
                    "missing or invalid CSRF token",
                ));
            }
            // Count the attempt before checking, so parallel attempts can't
            // all see the same failure count; success clears it.
            let key = format!("2fa:{}", session.user_id);
            let attempt = limits.increment(key.clone(), accounts::MFA_LOCK_SECONDS, now);
            match accounts::check_second_factor(conn, session.user_id, &req.code, now, attempt - 1)
            {
                Ok(()) => limits.clear(&key),
                Err(e) => return Err(e.into()),
            }
            accounts::complete_mfa(conn, session.id)?;
            let trust = if req.trust_browser {
                Some(accounts::trust_browser(
                    conn,
                    session.user_id,
                    &client,
                    now,
                )?)
            } else {
                None
            };
            Ok((me_for(conn, session.user_id, &session)?, trust))
        })
        .await?;
    let resp = Json(me).into_response();
    Ok(match trust {
        Some(t) => with_cookie(&s, resp, TRUST_COOKIE, &t, accounts::TRUST_TTL),
        None => resp,
    })
}

/// Sign out of this browser.
#[utoipa::path(post, path = "/auth/logout", tag = "auth", responses((status = 204)), security(("session" = [])))]
async fn logout(State(s): State<ApiState>, Auth(p): Auth) -> ApiResult<Response> {
    if let Principal::User { user, session } = p {
        s.pool
            .run(move |conn| Ok(accounts::delete_session(conn, user.id, session.id)?))
            .await?;
    }
    Ok(with_cookie(
        &s,
        StatusCode::NO_CONTENT,
        SESSION_COOKIE,
        "",
        0,
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InviteInfo {
    pub email: String,
    pub role: accounts::Role,
    /// `invite` for a new account, `password` to set an existing account's
    /// password.
    pub kind: &'static str,
    pub expires_at: i64,
}

/// What a one-time link is for.
#[utoipa::path(get, path = "/auth/invites/{token}", tag = "auth", params(("token" = String, Path)),
    responses((status = 200, body = InviteInfo), (status = 404, body = super::Problem)))]
async fn invite_info(
    State(s): State<ApiState>,
    Path(token): Path<String>,
) -> ApiResult<Json<InviteInfo>> {
    let now = accounts::now();
    let inv = s
        .pool
        .run(move |conn| Ok(accounts::invite_for_token(conn, &token, now)?))
        .await?
        .ok_or_else(|| ApiError::not_found("link"))?;
    Ok(Json(InviteInfo {
        email: inv.email,
        role: inv.role,
        kind: if inv.user_id.is_some() {
            "password"
        } else {
            "invite"
        },
        expires_at: inv.expires_at,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AcceptInvite {
    pub name: Option<String>,
    pub password: String,
}

/// Use a one-time link: create the account (or set the password) and sign
/// in.
#[utoipa::path(post, path = "/auth/invites/{token}", tag = "auth", params(("token" = String, Path)),
    request_body = AcceptInvite, responses((status = 200, body = Me), (status = 401, body = super::Problem), (status = 422, body = super::Problem)))]
async fn accept_invite(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    JsonBody(req): JsonBody<AcceptInvite>,
) -> ApiResult<Response> {
    let now = accounts::now();
    let client = client(&headers);
    let (secret, me) = s
        .pool
        .run(move |conn| {
            let id =
                accounts::accept_invite(conn, &token, req.name.as_deref(), &req.password, now)?;
            let user = accounts::get_user(conn, id)?;
            // An account with a second factor still has to pass it.
            let (secret, session) =
                accounts::create_session(conn, id, user.totp_enabled, &client, now)?;
            Ok((secret, me_for(conn, id, &session)?))
        })
        .await?;
    Ok(with_cookie(
        &s,
        Json(me),
        SESSION_COOKIE,
        &secret,
        accounts::SESSION_TTL,
    ))
}

/// A wrong password while signed in (confirming a change) is a validation
/// error, not "unauthenticated": the session is still valid.
fn wrong_password(e: AccountError) -> ApiError {
    match e {
        AccountError::Rejected => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "wrong-password",
            "the password isn't right",
        ),
        e => e.into(),
    }
}

fn session_user(p: Principal) -> ApiResult<(User, Session)> {
    match p {
        Principal::User { user, session } => Ok((user, session)),
        Principal::Token { .. } => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "session-required",
            "this endpoint is for signed-in dashboard users",
        )),
    }
}

/// The signed-in user.
#[utoipa::path(get, path = "/me", tag = "account", responses((status = 200, body = Me)), security(("session" = [])))]
async fn me(State(s): State<ApiState>, Auth(p): Auth) -> ApiResult<Json<Me>> {
    let (user, session) = session_user(p)?;
    Ok(Json(
        s.pool
            .run(move |conn| me_for(conn, user.id, &session))
            .await?,
    ))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMe {
    pub name: Option<String>,
}

/// Change the signed-in user's display name.
#[utoipa::path(patch, path = "/me", tag = "account", request_body = UpdateMe, responses((status = 200, body = Me)),
    security(("session" = [])))]
async fn update_me(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<UpdateMe>,
) -> ApiResult<Json<Me>> {
    let (user, session) = session_user(p)?;
    let me = s
        .pool
        .run(move |conn| {
            accounts::update_user(
                conn,
                user.id,
                &accounts::UserChanges {
                    name: req.name,
                    ..Default::default()
                },
            )?;
            me_for(conn, user.id, &session)
        })
        .await?;
    Ok(Json(me))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ChangePassword {
    pub current_password: String,
    pub new_password: String,
}

/// Change the password. Every other session of the user ends.
#[utoipa::path(post, path = "/me/password", tag = "account", request_body = ChangePassword,
    responses((status = 204), (status = 401, body = super::Problem), (status = 422, body = super::Problem)), security(("session" = [])))]
async fn change_password(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<ChangePassword>,
) -> ApiResult<StatusCode> {
    let (user, session) = session_user(p)?;
    s.pool
        .run(move |conn| {
            accounts::verify_current_password(conn, user.id, &req.current_password)
                .map_err(wrong_password)?;
            Ok(accounts::set_password(
                conn,
                user.id,
                &req.new_password,
                Some(session.id),
            )?)
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SessionInfo {
    #[serde(flatten)]
    pub session: Session,
    /// This browser's session.
    pub current: bool,
}

/// The user's sessions.
#[utoipa::path(get, path = "/me/sessions", tag = "account", responses((status = 200, body = Vec<SessionInfo>)),
    security(("session" = [])))]
async fn list_sessions(
    State(s): State<ApiState>,
    Auth(p): Auth,
) -> ApiResult<Json<Vec<SessionInfo>>> {
    let (user, current) = session_user(p)?;
    let now = accounts::now();
    let list = s
        .pool
        .run(move |conn| Ok(accounts::list_sessions(conn, user.id, now)?))
        .await?;
    Ok(Json(
        list.into_iter()
            .map(|session| SessionInfo {
                current: session.id == current.id,
                session,
            })
            .collect(),
    ))
}

/// Revoke a session.
#[utoipa::path(delete, path = "/me/sessions/{id}", tag = "account", params(("id" = i64, Path)),
    responses((status = 204), (status = 404, body = super::Problem)), security(("session" = [])))]
async fn revoke_session(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let (user, _) = session_user(p)?;
    s.pool
        .run(move |conn| Ok(accounts::delete_session(conn, user.id, id)?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TotpSetup {
    /// Base32 secret for manual entry.
    pub secret: String,
    /// `otpauth://` URI for a QR code.
    pub uri: String,
}

/// Start enrolling an authenticator app.
#[utoipa::path(post, path = "/me/2fa/setup", tag = "account", responses((status = 200, body = TotpSetup)),
    security(("session" = [])))]
async fn totp_setup(State(s): State<ApiState>, Auth(p): Auth) -> ApiResult<Json<TotpSetup>> {
    let (user, _) = session_user(p)?;
    let (secret, uri) = s
        .pool
        .run(move |conn| Ok(accounts::totp_begin(conn, user.id, "Pagemeter")?))
        .await?;
    Ok(Json(TotpSetup { secret, uri }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CodeRequest {
    pub code: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecoveryCodes {
    /// Single-use codes, shown once.
    pub recovery_codes: Vec<String>,
}

/// Confirm enrolment with a code from the app. Returns recovery codes.
#[utoipa::path(post, path = "/me/2fa/enable", tag = "account", request_body = CodeRequest,
    responses((status = 200, body = RecoveryCodes), (status = 401, body = super::Problem)), security(("session" = [])))]
async fn totp_enable(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<CodeRequest>,
) -> ApiResult<Json<RecoveryCodes>> {
    let (user, _) = session_user(p)?;
    let now = accounts::now();
    let codes = s
        .pool
        .run(move |conn| {
            accounts::totp_enable(conn, user.id, &req.code, now).map_err(|e| match e {
                AccountError::Rejected => ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid-code",
                    "that code isn't right; check that your device's clock is correct",
                ),
                e => e.into(),
            })
        })
        .await?;
    Ok(Json(RecoveryCodes {
        recovery_codes: codes,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PasswordConfirm {
    pub password: String,
}

/// Turn two-factor authentication off.
#[utoipa::path(post, path = "/me/2fa/disable", tag = "account", request_body = PasswordConfirm,
    responses((status = 204), (status = 401, body = super::Problem)), security(("session" = [])))]
async fn totp_disable(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<PasswordConfirm>,
) -> ApiResult<StatusCode> {
    let (user, _) = session_user(p)?;
    s.pool
        .run(move |conn| {
            accounts::verify_current_password(conn, user.id, &req.password)
                .map_err(wrong_password)?;
            Ok(accounts::totp_disable(conn, user.id)?)
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Replace the recovery codes.
#[utoipa::path(post, path = "/me/2fa/recovery-codes", tag = "account", request_body = PasswordConfirm,
    responses((status = 200, body = RecoveryCodes)), security(("session" = [])))]
async fn recovery_codes(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<PasswordConfirm>,
) -> ApiResult<Json<RecoveryCodes>> {
    let (user, _) = session_user(p)?;
    let codes = s
        .pool
        .run(move |conn| {
            accounts::verify_current_password(conn, user.id, &req.password)
                .map_err(wrong_password)?;
            Ok(accounts::regenerate_recovery_codes(conn, user.id)?)
        })
        .await?;
    Ok(Json(RecoveryCodes {
        recovery_codes: codes,
    }))
}

/// Browsers that skip the second factor.
#[utoipa::path(get, path = "/me/trusted-browsers", tag = "account", responses((status = 200, body = Vec<TrustedBrowser>)),
    security(("session" = [])))]
async fn list_trusted(
    State(s): State<ApiState>,
    Auth(p): Auth,
) -> ApiResult<Json<Vec<TrustedBrowser>>> {
    let (user, _) = session_user(p)?;
    let now = accounts::now();
    Ok(Json(
        s.pool
            .run(move |conn| Ok(accounts::list_trusted_browsers(conn, user.id, now)?))
            .await?,
    ))
}

/// Stop trusting a browser.
#[utoipa::path(delete, path = "/me/trusted-browsers/{id}", tag = "account", params(("id" = i64, Path)),
    responses((status = 204), (status = 404, body = super::Problem)), security(("session" = [])))]
async fn revoke_trusted(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let (user, _) = session_user(p)?;
    s.pool
        .run(move |conn| Ok(accounts::revoke_trusted_browser(conn, user.id, id)?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
