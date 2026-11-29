// SPDX-License-Identifier: MIT OR Apache-2.0

//! API tokens (SPEC §10): scopes `read`, `count`, `admin`, restricted to
//! chosen sites or all sites, with optional expiry.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::{ApiError, ApiResult, ApiState, Auth, JsonBody};
use crate::accounts::{self, ApiToken, Principal, Role, SCOPE_ADMIN, SCOPE_COUNT};

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(list_tokens, create_token))
        .routes(routes!(revoke_token))
}

/// Whether the caller may see and revoke token `t` beyond whose it is: an
/// admin token limited to some sites manages only tokens limited to those
/// sites (it mustn't revoke, say, the creator's tokens for other sites).
fn within_caller(p: &Principal, t: &ApiToken) -> bool {
    match p {
        Principal::Token { token, .. } if !token.all_sites => {
            !t.all_sites && t.site_ids.iter().all(|s| token.covers(*s))
        }
        _ => true,
    }
}

/// Whose tokens the caller manages: a signed-in user's own (owners: all),
/// or an admin token's creator's.
fn manager(p: &Principal) -> ApiResult<(Option<i64>, bool)> {
    match p {
        Principal::User { user, .. } => Ok((Some(user.id), user.role == Role::Owner)),
        Principal::Token { token, .. } if token.scope_bits & SCOPE_ADMIN != 0 => {
            Ok((token.user_id, token.user_id.is_none()))
        }
        Principal::Token { .. } => Err(ApiError::forbidden()),
    }
}

/// The caller's tokens (owners and instance admin tokens: every token).
#[utoipa::path(get, path = "/tokens", tag = "tokens", responses((status = 200, body = Vec<ApiToken>)),
    security(("bearer" = []), ("session" = [])))]
async fn list_tokens(State(s): State<ApiState>, Auth(p): Auth) -> ApiResult<Json<Vec<ApiToken>>> {
    let (user, all) = manager(&p)?;
    let list = s
        .pool
        .run(move |conn| {
            let mut all_tokens = Vec::new();
            if all {
                for u in accounts::list_users(conn)? {
                    all_tokens.extend(accounts::list_tokens(conn, Some(u.id))?);
                }
                all_tokens.extend(accounts::list_tokens(conn, None)?);
            } else {
                all_tokens = accounts::list_tokens(conn, user)?;
            }
            all_tokens.retain(|t| within_caller(&p, t));
            all_tokens.sort_by_key(|t| std::cmp::Reverse(t.created_at));
            Ok(all_tokens)
        })
        .await?;
    Ok(Json(list))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateToken {
    pub name: String,
    /// Any of `read`, `count`, `admin`.
    pub scopes: Vec<String>,
    /// Site codes the token is restricted to; or set `all_sites`.
    #[serde(default)]
    pub sites: Vec<String>,
    #[serde(default)]
    pub all_sites: bool,
    /// Unix seconds; omit for no expiry.
    pub expires_at: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedToken {
    /// The secret: shown once, send as `Authorization: Bearer <token>`.
    pub token: String,
    #[serde(flatten)]
    pub info: ApiToken,
}

/// Create a token. It can't have more access than its creator.
#[utoipa::path(post, path = "/tokens", tag = "tokens", request_body = CreateToken,
    responses((status = 201, body = CreatedToken), (status = 403, body = super::Problem), (status = 422, body = super::Problem)),
    security(("bearer" = []), ("session" = [])))]
async fn create_token(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<CreateToken>,
) -> ApiResult<(StatusCode, Json<CreatedToken>)> {
    manager(&p)?;
    let scopes = accounts::parse_scopes(&req.scopes)?;
    let now = accounts::now();
    let created = s
        .pool
        .run(move |conn| {
            let ids: Vec<i64> = req
                .sites
                .iter()
                .map(|c| {
                    crate::sites::find(conn, c)?
                        .map(|site| site.id)
                        .ok_or_else(|| {
                            ApiError::new(
                                StatusCode::UNPROCESSABLE_ENTITY,
                                "validation",
                                format!("no site {c:?}"),
                            )
                        })
                })
                .collect::<ApiResult<_>>()?;
            // The new token's access must be within the caller's.
            let allowed = |site: i64| {
                (scopes & !SCOPE_ADMIN & !SCOPE_COUNT == 0 || p.can_read(site))
                    && (scopes & SCOPE_COUNT == 0 || p.can_admin(site) || p.can_count(site))
                    && (scopes & SCOPE_ADMIN == 0 || p.can_admin(site))
            };
            let within = match &p {
                Principal::User { user, .. } => {
                    (scopes & (SCOPE_ADMIN | SCOPE_COUNT) == 0 || user.role != Role::Viewer)
                        && ids.iter().all(|id| allowed(*id))
                }
                Principal::Token { token, .. } => {
                    scopes & !token.scope_bits == 0
                        && (!req.all_sites || token.all_sites)
                        && ids.iter().all(|id| token.covers(*id))
                }
            };
            if !within {
                return Err(ApiError::forbidden());
            }
            // A token can't outlive the expiring token that made it.
            if let Principal::Token { token, .. } = &p
                && let Some(limit) = token.expires_at
                && req.expires_at.is_none_or(|e| e > limit)
            {
                return Err(ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "validation",
                    "a token made with an expiring token must expire no later than it",
                ));
            }
            let user_id = match &p {
                Principal::User { user, .. } => Some(user.id),
                Principal::Token { token, .. } => token.user_id,
            };
            let (secret, info) = accounts::create_token(
                conn,
                &req.name,
                scopes,
                req.all_sites,
                &req.sites,
                user_id,
                req.expires_at,
                now,
            )?;
            Ok(CreatedToken {
                token: secret,
                info,
            })
        })
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Revoke a token.
#[utoipa::path(delete, path = "/tokens/{id}", tag = "tokens", params(("id" = i64, Path)),
    responses((status = 204), (status = 404, body = super::Problem)), security(("bearer" = []), ("session" = [])))]
async fn revoke_token(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let (user, all) = manager(&p)?;
    s.pool
        .run(move |conn| {
            let t = accounts::get_token(conn, id).map_err(|_| ApiError::not_found("token"))?;
            if (!all && t.user_id != user) || !within_caller(&p, &t) {
                return Err(ApiError::not_found("token"));
            }
            Ok(accounts::revoke_token(conn, id)?)
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
