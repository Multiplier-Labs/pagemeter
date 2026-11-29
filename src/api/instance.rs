// SPDX-License-Identifier: MIT OR Apache-2.0

//! Facts about the instance the dashboard needs.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::ApiState;

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new().routes(routes!(instance))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Instance {
    pub version: &'static str,
    /// Location data comes from DB-IP, whose licence asks for attribution.
    pub dbip_attribution: bool,
    /// The dashboard and API are served under this path prefix.
    pub base_path: String,
}

/// Version and display facts (no authentication needed).
#[utoipa::path(get, path = "/instance", tag = "auth", responses((status = 200, body = Instance)))]
async fn instance(State(s): State<ApiState>) -> Json<Instance> {
    Json(Instance {
        version: env!("CARGO_PKG_VERSION"),
        dbip_attribution: s.dbip,
        base_path: s.cfg.base_path.clone(),
    })
}
