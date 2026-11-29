// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sites (SPEC §3, §9.1 settings; admin scope for changes).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::{ApiError, ApiResult, ApiState, Auth, JsonBody};
use crate::accounts::{Principal, Role};
use crate::sites::{self, Site, SiteChanges};

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .routes(routes!(list_sites, create_site))
        .routes(routes!(get_site, update_site, delete_site))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SiteInfo {
    pub code: String,
    pub name: String,
    /// IANA time zone; day, week and month boundaries use it.
    pub timezone: String,
    pub enabled: bool,
    pub domains: Vec<String>,
    pub include_subdomains: bool,
    /// First and last dates with data, in the site's time zone.
    pub first_data: Option<String>,
    pub last_data: Option<String>,
    /// Goals whose conversion rates the dashboard shows
    /// (`GET /sites/{code}/goals`).
    pub goals: Vec<crate::goals::Goal>,
    /// Settings, for callers who can manage the site.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<SiteSettings>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, Default)]
pub struct SiteSettings {
    pub allow_local: bool,
    pub honour_gpc: bool,
    pub strip_all_query: bool,
    pub strip_params: Vec<String>,
    pub excluded_paths: Vec<String>,
    pub ignored_ips: Vec<String>,
    /// Months of data kept: 6, 12, 24 or 36; null keeps everything.
    pub retention_months: Option<u32>,
    /// The public dashboard's slug (`/share/<slug>`), if the site is public.
    pub public_slug: Option<String>,
    /// The public dashboard shows the live feed (otherwise only the count).
    pub public_feed: bool,
    /// The public dashboard shows referrer URLs.
    pub public_referrers: bool,
}

fn info(conn: &Connection, s: &Site, admin: bool) -> ApiResult<SiteInfo> {
    let tz = jiff::tz::TimeZone::get(&s.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
    let bounds = crate::stats::data_bounds(conn, s.id)?;
    let date = |t: i64| {
        crate::stats::period::local_date(t, &tz)
            .ok()
            .map(|d| d.to_string())
    };
    Ok(SiteInfo {
        code: s.code.clone(),
        name: s.name.clone(),
        timezone: s.timezone.clone(),
        enabled: s.enabled,
        domains: s.domains.clone(),
        include_subdomains: s.include_subdomains,
        first_data: bounds.and_then(|b| date(b.0)),
        last_data: bounds.and_then(|b| date(b.1)),
        goals: crate::goals::list(conn, s.id)?,
        settings: admin.then(|| SiteSettings {
            allow_local: s.allow_local,
            honour_gpc: s.honour_gpc,
            strip_all_query: s.query.strip_all,
            strip_params: s.query.extra_strip.clone(),
            excluded_paths: s.excluded_paths.clone(),
            ignored_ips: s.ignored_ips.iter().map(|n| n.to_string()).collect(),
            retention_months: s.retention_months,
            public_slug: s.public_slug.clone(),
            public_feed: s.public_feed,
            public_referrers: s.public_referrers,
        }),
    })
}

/// Look up a site the principal can read (404 otherwise, so codes of other
/// sites aren't revealed).
pub fn readable_site(conn: &Connection, p: &Principal, code: &str) -> ApiResult<Site> {
    match sites::find(conn, code)? {
        Some(s) if p.can_read(s.id) || p.can_admin(s.id) => Ok(s),
        _ => Err(ApiError::not_found("site")),
    }
}

/// Sites the caller can read.
#[utoipa::path(get, path = "/sites", tag = "sites", responses((status = 200, body = Vec<SiteInfo>)),
    security(("bearer" = []), ("session" = [])))]
async fn list_sites(State(s): State<ApiState>, Auth(p): Auth) -> ApiResult<Json<Vec<SiteInfo>>> {
    let list = s
        .pool
        .run(move |conn| {
            sites::load_all(conn)?
                .iter()
                .filter(|site| p.can_read(site.id) || p.can_admin(site.id))
                .map(|site| info(conn, site, p.can_admin(site.id)))
                .collect::<ApiResult<Vec<_>>>()
        })
        .await?;
    Ok(Json(list))
}

/// One site.
#[utoipa::path(get, path = "/sites/{code}", tag = "sites", params(("code" = String, Path)),
    responses((status = 200, body = SiteInfo), (status = 404, body = super::Problem)), security(("bearer" = []), ("session" = [])))]
async fn get_site(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
) -> ApiResult<Json<SiteInfo>> {
    Ok(Json(
        s.pool
            .run(move |conn| {
                let site = readable_site(conn, &p, &code)?;
                info(conn, &site, p.can_admin(site.id))
            })
            .await?,
    ))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSite {
    /// `[a-z0-9-]`, 2–40 characters; used in the tracking snippet.
    pub code: String,
    pub name: Option<String>,
    pub domains: Vec<String>,
    /// IANA time zone (default UTC).
    pub timezone: Option<String>,
    pub include_subdomains: Option<bool>,
    #[serde(flatten)]
    pub settings: SettingsChanges,
}

#[derive(Debug, Deserialize, ToSchema, Default)]
pub struct SettingsChanges {
    pub allow_local: Option<bool>,
    pub honour_gpc: Option<bool>,
    pub strip_all_query: Option<bool>,
    pub strip_params: Option<Vec<String>>,
    pub excluded_paths: Option<Vec<String>>,
    /// Replaces the list of ignored IPs and CIDR ranges.
    pub ignored_ips: Option<Vec<String>>,
    /// 6, 12, 24 or 36; `null` keeps data forever. Leave out to keep the
    /// current setting.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<u32>)]
    pub retention_months: Option<Option<u32>>,
    /// Make the dashboard public at `/share/<slug>`, or private again.
    pub public: Option<bool>,
    /// Replace the public link (the old one stops working).
    #[serde(default)]
    pub regenerate_public_slug: bool,
    pub public_feed: Option<bool>,
    pub public_referrers: Option<bool>,
}

/// Distinguish an absent field (`None`) from `null` (`Some(None)`).
fn double_option<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<u32>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

fn changes(site: Option<&Site>, c: SettingsChanges) -> SiteChanges {
    let mut out = SiteChanges {
        allow_local: c.allow_local,
        honour_gpc: c.honour_gpc,
        strip_all_query: c.strip_all_query,
        strip_params: c.strip_params,
        excluded_paths: c.excluded_paths,
        retention_months: c.retention_months,
        public: c.public,
        regenerate_public_slug: c.regenerate_public_slug,
        public_feed: c.public_feed,
        public_referrers: c.public_referrers,
        ..Default::default()
    };
    if let Some(ips) = c.ignored_ips {
        let new: Vec<String> = ips
            .iter()
            .map(|i| sites::parse_ip_or_cidr(i).map_or_else(|| i.clone(), |n| n.to_string()))
            .collect();
        out.remove_ignored_ips = site
            .map(|s| {
                s.ignored_ips
                    .iter()
                    .map(|n| n.to_string())
                    .filter(|n| !new.contains(n))
                    .collect()
            })
            .unwrap_or_default();
        out.add_ignored_ips = ips;
    }
    out
}

/// Create a site (admin scope). An admin who creates a site gets access to
/// it.
#[utoipa::path(post, path = "/sites", tag = "sites", request_body = CreateSite,
    responses((status = 201, body = SiteInfo), (status = 409, body = super::Problem), (status = 422, body = super::Problem)),
    security(("bearer" = []), ("session" = [])))]
async fn create_site(
    State(s): State<ApiState>,
    Auth(p): Auth,
    JsonBody(req): JsonBody<CreateSite>,
) -> ApiResult<(StatusCode, Json<SiteInfo>)> {
    if !p.can_create_site() {
        return Err(ApiError::forbidden());
    }
    // Make changes visible to ingestion now, not at the next reload.
    let registry = s.ingestor.sites.clone();
    let info = s
        .pool
        .run(move |conn| {
            let mut c = changes(None, req.settings);
            c.name = req.name;
            c.timezone = Some(req.timezone.unwrap_or_else(|| "UTC".into()));
            c.include_subdomains = req.include_subdomains;
            c.add_domains = req.domains;
            let id = sites::create(conn, &req.code, &c)?;
            registry.replace(sites::load_all(conn)?);
            if let Some(u) = p.user().filter(|u| u.role == Role::Admin) {
                conn.execute(
                    "INSERT OR IGNORE INTO user_sites (user_id, site_id) VALUES (?, ?)",
                    [u.id, id],
                )?;
            }
            let site = sites::find(conn, &req.code)?.ok_or_else(|| ApiError::not_found("site"))?;
            info(conn, &site, true)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(info)))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateSite {
    pub name: Option<String>,
    pub timezone: Option<String>,
    pub enabled: Option<bool>,
    pub include_subdomains: Option<bool>,
    /// Replaces the list of domains.
    pub domains: Option<Vec<String>>,
    #[serde(flatten)]
    pub settings: SettingsChanges,
}

/// Change a site's settings (admin scope).
#[utoipa::path(patch, path = "/sites/{code}", tag = "sites", params(("code" = String, Path)), request_body = UpdateSite,
    responses((status = 200, body = SiteInfo), (status = 404, body = super::Problem), (status = 422, body = super::Problem)),
    security(("bearer" = []), ("session" = [])))]
async fn update_site(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    JsonBody(req): JsonBody<UpdateSite>,
) -> ApiResult<Json<SiteInfo>> {
    // Make changes visible to ingestion now, not at the next reload.
    let registry = s.ingestor.sites.clone();
    let info = s
        .pool
        .run(move |conn| {
            let site = readable_site(conn, &p, &code)?;
            if !p.can_admin(site.id) {
                return Err(ApiError::forbidden());
            }
            let mut c = changes(Some(&site), req.settings);
            c.name = req.name;
            c.timezone = req.timezone;
            c.enabled = req.enabled;
            c.include_subdomains = req.include_subdomains;
            if let Some(d) = req.domains {
                let new: Vec<String> = d
                    .iter()
                    .map(|x| sites::normalize_domain(x).unwrap_or_else(|| x.clone()))
                    .collect();
                c.remove_domains = site
                    .domains
                    .iter()
                    .filter(|x| !new.contains(x))
                    .cloned()
                    .collect();
                c.add_domains = d;
            }
            sites::update(conn, &code, &c)?;
            registry.replace(sites::load_all(conn)?);
            let site = sites::find(conn, &code)?.ok_or_else(|| ApiError::not_found("site"))?;
            info(conn, &site, true)
        })
        .await?;
    Ok(Json(info))
}

/// Delete a site and all its data (admin scope).
#[utoipa::path(delete, path = "/sites/{code}", tag = "sites", params(("code" = String, Path)),
    responses((status = 204), (status = 404, body = super::Problem)), security(("bearer" = []), ("session" = [])))]
async fn delete_site(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
) -> ApiResult<StatusCode> {
    // Make changes visible to ingestion now, not at the next reload.
    let registry = s.ingestor.sites.clone();
    s.pool
        .run(move |conn| {
            let site = readable_site(conn, &p, &code)?;
            if !p.can_admin(site.id) {
                return Err(ApiError::forbidden());
            }
            sites::delete(conn, &code)?;
            registry.replace(sites::load_all(conn)?);
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
