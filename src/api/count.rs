// SPDX-License-Identifier: MIT OR Apache-2.0

//! Server-side counting: `POST /api/v1/events` with a count-scope token
//! (SPEC §4.5).

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::{ApiError, ApiResult, ApiState, Auth, JsonBody};
use crate::ingest::{RawHit, RequestMeta};
use crate::model::Kind;

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new().routes(routes!(count_events))
}

/// At most this many events per request.
pub const MAX_EVENTS: usize = 500;
/// Timestamps may be this far in the past…
pub const MAX_AGE: i64 = 48 * 3600;
/// …and this far ahead, for clock skew.
pub const MAX_SKEW: i64 = 60;

#[derive(Debug, Deserialize, ToSchema)]
pub struct ServerEvent {
    pub site: String,
    /// `pageview` or `event`.
    pub kind: String,
    /// The page URL (absolute, on one of the site's domains, or a path).
    pub url: String,
    pub referrer: Option<String>,
    pub title: Option<String>,
    /// Event name (required for events), at most 100 characters.
    pub name: Option<String>,
    /// The visitor's user agent. With `ip`, used only to derive the
    /// daily visitor ID and location, then discarded.
    pub user_agent: Option<String>,
    pub ip: Option<String>,
    pub language: Option<String>,
    /// Viewport width in pixels.
    pub width: Option<u32>,
    /// RFC 3339; at most 48 hours in the past, not in the future. Defaults
    /// to now.
    pub timestamp: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EventsRequest {
    /// Up to 500 events.
    pub events: Vec<ServerEvent>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EventError {
    /// Position in the request's `events` array.
    pub index: usize,
    pub error: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EventsResponse {
    pub accepted: usize,
    /// Events that weren't recorded, with the reason (invalid, or filtered
    /// by the site's settings).
    pub errors: Vec<EventError>,
}

/// Record page views and events from a backend.
#[utoipa::path(post, path = "/events", tag = "events", request_body = EventsRequest,
    responses((status = 200, body = EventsResponse), (status = 400, body = super::Problem), (status = 403, body = super::Problem)),
    security(("bearer" = [])))]
async fn count_events(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<EventsRequest>,
) -> ApiResult<Json<EventsResponse>> {
    if req.events.len() > MAX_EVENTS {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_EVENTS} events per request"
        )));
    }
    let now = jiff::Timestamp::now().as_second();
    let mut accepted = 0;
    let mut errors = Vec::new();
    for (index, e) in req.events.into_iter().enumerate() {
        let mut fail = |error: String| errors.push(EventError { index, error });
        // One message for both, so a token can't probe which sites exist.
        if !s
            .ingestor
            .sites
            .get(&e.site)
            .is_some_and(|site| p.can_count(site.id))
        {
            fail("unknown site, or this token can't count for it".into());
            continue;
        };
        let kind = match e.kind.as_str() {
            "pageview" => Kind::Pageview,
            "event" => Kind::Event,
            _ => {
                fail("kind must be pageview or event".into());
                continue;
            }
        };
        let ts = match e.timestamp.as_deref() {
            None => now,
            Some(t) => match t.parse::<jiff::Timestamp>() {
                Ok(t) => t.as_second(),
                Err(_) => {
                    fail("timestamp isn't RFC 3339".into());
                    continue;
                }
            },
        };
        if ts < now - MAX_AGE || ts > now + MAX_SKEW {
            fail("timestamp must be within the last 48 hours".into());
            continue;
        }
        let ip = match e.ip.as_deref() {
            None => None,
            Some(i) => match i.trim().parse() {
                Ok(ip) => Some(ip),
                Err(_) => {
                    fail("ip isn't an IP address".into());
                    continue;
                }
            },
        };
        let raw = RawHit {
            site: e.site,
            kind: Some(kind),
            url: Some(e.url),
            referrer: e.referrer,
            title: e.title,
            name: e.name,
            width: e.width,
            language: e.language,
            gpc: false,
        };
        let meta = RequestMeta {
            ip,
            user_agent: e.user_agent.unwrap_or_default(),
            ..Default::default()
        };
        match s.ingestor.submit_server(raw, &meta, ts.min(now)) {
            Ok(()) => accepted += 1,
            Err(reason) => fail(format!("not recorded: {}", reason.as_str())),
        }
    }
    Ok(Json(EventsResponse { accepted, errors }))
}
