// SPDX-License-Identifier: MIT OR Apache-2.0

//! Users and invitations, managed by owners (SPEC §9.2).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::{ApiError, ApiResult, ApiState, Auth, JsonBody};
use crate::accounts::{self, Invite, Principal, Role, User};

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(list_users))
        .routes(routes!(update_user, delete_user))
        .routes(routes!(reset_2fa))
        .routes(routes!(password_link))
        .routes(routes!(list_invites, create_invite))
        .routes(routes!(revoke_invite))
}

fn owner(p: &Principal) -> ApiResult<i64> {
    match p {
        Principal::User { user, .. } if p.can_manage_users() => Ok(user.id),
        _ => Err(ApiError::forbidden()),
    }
}

/// The path of a one-time link on this server, base path included
/// (`/stats/invite/<token>`).
pub fn link_path(base_path: &str, token: &str) -> String {
    format!("{base_path}/invite/{token}")
}

/// The full URL of a link path from [`link_path`]. `public_url` may be the
/// site root (`https://example.com`) or already include the base path
/// (`https://example.com/stats`); the base path appears once either way.
pub fn link_url(public_url: &str, path: &str) -> String {
    let public = public_url.trim_end_matches('/');
    if let Ok(u) = url::Url::parse(public) {
        let prefix = u.path().trim_end_matches('/');
        if !prefix.is_empty() && path.starts_with(&format!("{prefix}/")) {
            let origin = u.origin().ascii_serialization();
            return format!("{origin}{path}");
        }
    }
    format!("{public}{path}")
}

/// All users.
#[utoipa::path(get, path = "/users", tag = "users", responses((status = 200, body = Vec<User>)), security(("session" = [])))]
async fn list_users(State(s): State<ApiState>, Auth(p): Auth) -> ApiResult<Json<Vec<User>>> {
    owner(&p)?;
    Ok(Json(
        s.pool.run(|conn| Ok(accounts::list_users(conn)?)).await?,
    ))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUser {
    pub name: Option<String>,
    pub role: Option<String>,
    /// Site codes an admin or viewer can access (replaces the list).
    pub sites: Option<Vec<String>>,
}

/// Change a user's name, role or sites. The last owner can't be demoted.
#[utoipa::path(patch, path = "/users/{id}", tag = "users", params(("id" = i64, Path)), request_body = UpdateUser,
    responses((status = 200, body = User), (status = 409, body = super::Problem)), security(("session" = [])))]
async fn update_user(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
    JsonBody(req): JsonBody<UpdateUser>,
) -> ApiResult<Json<User>> {
    owner(&p)?;
    let role = req.role.as_deref().map(str::parse::<Role>).transpose()?;
    let user = s
        .pool
        .run(move |conn| {
            Ok(accounts::update_user(
                conn,
                id,
                &accounts::UserChanges {
                    name: req.name,
                    role,
                    sites: req.sites,
                },
            )?)
        })
        .await?;
    Ok(Json(user))
}

/// Delete a user, with their sessions and tokens.
#[utoipa::path(delete, path = "/users/{id}", tag = "users", params(("id" = i64, Path)),
    responses((status = 204), (status = 409, body = super::Problem)), security(("session" = [])))]
async fn delete_user(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    owner(&p)?;
    s.pool
        .run(move |conn| Ok(accounts::delete_user(conn, id)?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Turn off a user's second factor (for example, a lost phone).
#[utoipa::path(post, path = "/users/{id}/reset-2fa", tag = "users", params(("id" = i64, Path)),
    responses((status = 204)), security(("session" = [])))]
async fn reset_2fa(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    owner(&p)?;
    s.pool
        .run(move |conn| Ok(accounts::totp_disable(conn, id)?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_urls_have_the_base_path_once() {
        let p = link_path("/stats", "t0k");
        for public in [
            "https://example.com",
            "https://example.com/",
            "https://example.com/stats",
            "https://example.com/stats/",
        ] {
            assert_eq!(
                link_url(public, &p),
                "https://example.com/stats/invite/t0k",
                "{public}"
            );
        }
        assert_eq!(
            link_url("https://example.com", &link_path("", "t0k")),
            "https://example.com/invite/t0k"
        );
        // A proxy that strips the prefix: the server has no base path.
        assert_eq!(
            link_url("https://example.com/stats", &link_path("", "t0k")),
            "https://example.com/stats/invite/t0k"
        );
        assert_eq!(
            link_url("https://example.com:8443/stats", &p),
            "https://example.com:8443/stats/invite/t0k"
        );
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Link {
    /// The one-time token (shown once).
    pub token: String,
    /// The link's path on this instance, base path included, e.g.
    /// `/invite/<token>` (or `/stats/invite/<token>` under `--base-path`).
    pub path: String,
    pub expires_at: i64,
    /// Whether the link is being emailed (SMTP configured).
    pub emailed: bool,
}

/// Email a link in the background when SMTP is configured.
fn email(s: &ApiState, to: String, path: &str, invite: bool) -> bool {
    let Some(m) = s.mailer.clone() else {
        return false;
    };
    let path = path.to_string();
    tokio::spawn(async move {
        if let Err(e) = m.send_link(&to, &path, invite).await {
            tracing::warn!(error = %e, "sending a link by email failed");
        }
    });
    true
}

/// A one-time link for a user to set a new password (valid 72 hours).
#[utoipa::path(post, path = "/users/{id}/password-link", tag = "users", params(("id" = i64, Path)),
    responses((status = 201, body = Link)), security(("session" = [])))]
async fn password_link(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
) -> ApiResult<(StatusCode, Json<Link>)> {
    let by = owner(&p)?;
    let now = accounts::now();
    let (token, to) = s
        .pool
        .run(move |conn| {
            let t = accounts::create_password_link(conn, id, Some(by), now)?;
            Ok((t, accounts::get_user(conn, id)?.email))
        })
        .await?;
    let path = link_path(&s.cfg.base_path, &token);
    let emailed = email(&s, to, &path, false);
    Ok((
        StatusCode::CREATED,
        Json(Link {
            path,
            token,
            expires_at: now + accounts::INVITE_TTL,
            emailed,
        }),
    ))
}

/// Pending invitations.
#[utoipa::path(get, path = "/invites", tag = "users", responses((status = 200, body = Vec<Invite>)), security(("session" = [])))]
async fn list_invites(State(s): State<ApiState>, Auth(p): Auth) -> ApiResult<Json<Vec<Invite>>> {
    owner(&p)?;
    let now = accounts::now();
    Ok(Json(
        s.pool
            .run(move |conn| Ok(accounts::list_invites(conn, now)?))
            .await?,
    ))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInvite {
    pub email: String,
    /// `owner`, `admin` or `viewer`.
    pub role: String,
    /// Site codes for admins and viewers.
    #[serde(default)]
    pub sites: Vec<String>,
}

/// Invite a user. The link is shown to copy; it's valid for 72 hours.
#[utoipa::path(post, path = "/invites", tag = "users", request_body = CreateInvite,
    responses((status = 201, body = Link), (status = 409, body = super::Problem)), security(("session" = [])))]
async fn create_invite(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<CreateInvite>,
) -> ApiResult<(StatusCode, Json<Link>)> {
    let by = owner(&p)?;
    let role: Role = req.role.parse()?;
    let now = accounts::now();
    let to = req.email.clone();
    let token = s
        .pool
        .run(move |conn| {
            Ok(accounts::create_invite(
                conn,
                &req.email,
                role,
                &req.sites,
                Some(by),
                now,
            )?)
        })
        .await?;
    let path = link_path(&s.cfg.base_path, &token);
    let emailed = email(&s, to, &path, true);
    Ok((
        StatusCode::CREATED,
        Json(Link {
            path,
            token,
            expires_at: now + accounts::INVITE_TTL,
            emailed,
        }),
    ))
}

/// Withdraw an invitation.
#[utoipa::path(delete, path = "/invites/{id}", tag = "users", params(("id" = i64, Path)),
    responses((status = 204), (status = 404, body = super::Problem)), security(("session" = [])))]
async fn revoke_invite(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    owner(&p)?;
    s.pool
        .run(move |conn| Ok(accounts::revoke_invite(conn, id)?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
