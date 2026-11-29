// SPDX-License-Identifier: MIT OR Apache-2.0

//! Goals and their conversion rates. Results need read access to the site
//! (they aren't on public dashboards); adding and removing goals needs
//! admin access.

use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::sites::readable_site;
use super::stats::{PeriodInfo, PeriodParams, with_query};
use super::{ApiError, ApiResult, ApiState, Auth, JsonBody};
use crate::goals::{self, Goal, GoalError, GoalKind};
use crate::stats;

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(goal_results, create_goal))
        .routes(routes!(delete_goal))
}

impl From<GoalError> for ApiError {
    fn from(e: GoalError) -> Self {
        match e {
            GoalError::NotFound => ApiError::not_found("goal"),
            GoalError::Exists => ApiError::conflict(e.to_string()),
            GoalError::Db(e) => ApiError::internal(e.to_string()),
            GoalError::Invalid(_) | GoalError::TooMany => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                e.to_string(),
            ),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GoalResult {
    #[serde(flatten)]
    pub goal: Goal,
    /// Visits of the period that reached the goal (each at most once).
    pub conversions: i64,
    /// Visits of the period, as in the summary.
    pub visits: i64,
    /// `conversions ÷ visits` (0–1); null without visits.
    pub rate: Option<f64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GoalsResponse {
    pub site: String,
    pub period: PeriodInfo,
    pub filters: Vec<String>,
    /// The period includes imported days rebuilt from aggregates, where
    /// visits are approximate.
    pub approximate: bool,
    pub goals: Vec<GoalResult>,
}

/// The site's goals with their conversion rates for a period and filters:
/// of the visits counted in the summary, how many sent the goal's event or
/// viewed its page.
#[utoipa::path(get, path = "/sites/{code}/goals", tag = "stats", params(("code" = String, Path), PeriodParams),
    responses((status = 200, body = GoalsResponse), (status = 400, body = super::Problem), (status = 404, body = super::Problem)),
    security(("bearer" = []), ("session" = [])))]
async fn goal_results(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Json<GoalsResponse>> {
    let site = code.clone();
    Ok(Json(
        with_query(&s, p, code, raw, move |conn, sref, q, info, _| {
            let list = goals::list(conn, sref.id)?;
            let targets: Vec<(GoalKind, &str)> =
                list.iter().map(|g| (g.kind, g.value.as_str())).collect();
            let c = stats::conversions(conn, sref, &q, &targets)?;
            let approximate = !stats::approximate_days(conn, sref.id, &q.range)?.is_empty();
            Ok(GoalsResponse {
                site,
                filters: q.filters.iter().map(|f| f.to_string()).collect(),
                approximate,
                goals: list
                    .into_iter()
                    .zip(c.converted)
                    .map(|(goal, n)| GoalResult {
                        goal,
                        conversions: n,
                        visits: c.visits,
                        rate: (c.visits > 0).then(|| n as f64 / c.visits as f64),
                    })
                    .collect(),
                period: info,
            })
        })
        .await?,
    ))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateGoal {
    /// What the goal is called on the dashboard; defaults to the value.
    #[serde(default)]
    pub label: String,
    pub kind: GoalKind,
    /// An exact event name (`signup`), or an exact page path (`/thanks`).
    pub value: String,
}

/// Add a goal (admin scope). It applies to all retained data at once.
#[utoipa::path(post, path = "/sites/{code}/goals", tag = "sites", params(("code" = String, Path)), request_body = CreateGoal,
    responses((status = 201, body = Goal), (status = 404, body = super::Problem), (status = 409, body = super::Problem), (status = 422, body = super::Problem)),
    security(("bearer" = []), ("session" = [])))]
async fn create_goal(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    JsonBody(req): JsonBody<CreateGoal>,
) -> ApiResult<(StatusCode, Json<Goal>)> {
    let goal = s
        .pool
        .run(move |conn| {
            let site = readable_site(conn, &p, &code)?;
            if !p.can_admin(site.id) {
                return Err(ApiError::forbidden());
            }
            Ok(goals::create(
                conn, &site, &req.label, req.kind, &req.value,
            )?)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(goal)))
}

/// Remove a goal (admin scope). Only the definition goes; no data changes.
#[utoipa::path(delete, path = "/sites/{code}/goals/{id}", tag = "sites", params(("code" = String, Path), ("id" = i64, Path)),
    responses((status = 204), (status = 404, body = super::Problem)), security(("bearer" = []), ("session" = [])))]
async fn delete_goal(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path((code, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    s.pool
        .run(move |conn| {
            let site = readable_site(conn, &p, &code)?;
            if !p.can_admin(site.id) {
                return Err(ApiError::forbidden());
            }
            let id: i64 = id.parse().map_err(|_| ApiError::not_found("goal"))?;
            goals::delete(conn, site.id, id)?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
