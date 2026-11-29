// SPDX-License-Identifier: MIT OR Apache-2.0

//! The HTTP server: collection endpoint, pixel, tracker script, health
//! checks and metrics (SPEC §4.4, §12.2, §12.3).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;

use crate::config::ServeConfig;
use crate::geo::{CDN_COUNTRY_HEADERS, Geo};
use crate::ingest::{Ingestor, RawHit, RequestMeta, WriterHandle};
use crate::metrics::Metrics;
use crate::model::Kind;
use crate::sites::Registry;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Maximum body of a collection request (§4.4).
pub const MAX_BODY: usize = 8 * 1024;
/// Graceful shutdown budget for draining the queue (§7.1).
pub const DRAIN_BUDGET: Duration = Duration::from_secs(10);

pub const TRACKER_JS: &str = include_str!("../assets/p.js");

/// A 1×1 transparent GIF.
const PIXEL_GIF: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3b,
];

#[derive(Clone)]
pub struct AppState {
    pub ingestor: Arc<Ingestor>,
    pub metrics: Arc<Metrics>,
    cfg: Arc<ServeConfig>,
    tracker_etag: Arc<str>,
}

/// Build the router for `state`, mounted under the configured base path.
/// Maximum body of an API request (500 server-side events fit easily).
pub const MAX_API_BODY: usize = 1024 * 1024;

/// Build the router: collection endpoints, tracker, health checks and the
/// API, mounted under the configured base path.
pub fn router(state: AppState, api: Router) -> Router {
    let collection = Router::new()
        .route(
            "/api/event",
            axum::routing::post(collect).options(preflight),
        )
        .route("/api/pixel.gif", get(pixel))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .route("/p.js", get(tracker))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(state.clone());
    let all = collection
        .merge(crate::dashboard::routes(&state.cfg.base_path))
        .merge(api.layer(DefaultBodyLimit::max(MAX_API_BODY)))
        .route(
            "/api/v1/{*rest}",
            axum::routing::any(|| async { crate::api::ApiError::not_found("endpoint") }),
        )
        .route(
            "/api/v1/",
            axum::routing::any(|| async { crate::api::ApiError::not_found("endpoint") }),
        );
    let base = state.cfg.base_path.clone();
    let mounted = if base.is_empty() {
        all
    } else {
        Router::new()
            .nest(&base, all)
            .merge(crate::dashboard::base_alias(&base))
    };
    mounted
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn_with_state(state.clone(), observe))
}

/// Web hardening headers (§10). The collection endpoints and the tracker
/// keep their CORS headers; these don't affect them.
async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(
            "default-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ));
    h.entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    h.entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    h.entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    resp
}

/// Record request latency per route.
async fn observe(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let base = state.cfg.base_path.as_str();
    let path = req.uri().path();
    let route: &'static str = match path.strip_prefix(base).unwrap_or(path) {
        "/api/event" => "/api/event",
        "/api/pixel.gif" => "/api/pixel.gif",
        "/p.js" => "/p.js",
        "/healthz" => "/healthz",
        "/readyz" => "/readyz",
        p if p.starts_with("/api/v1/") => "/api/v1",
        p if p == "/mcp" || p.starts_with("/mcp/") => "/mcp",
        _ => "other",
    };
    let started = Instant::now();
    let resp = next.run(req).await;
    state.metrics.http_route(route).observe(started.elapsed());
    resp
}

fn cors(resp: &mut Response) {
    let h = resp.headers_mut();
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST, OPTIONS"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type"),
    );
    h.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
}

async fn preflight() -> Response {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    cors(&mut resp);
    resp
}

/// The collection payload (§4.4). Unknown fields are ignored.
#[derive(Debug, Deserialize)]
struct EventBody {
    s: String,
    k: String,
    u: Option<String>,
    r: Option<String>,
    t: Option<String>,
    w: Option<f64>,
    l: Option<String>,
    n: Option<String>,
    g: Option<serde_json::Value>,
}

fn parse_kind(k: &str) -> Option<Kind> {
    match k {
        "pv" => Some(Kind::Pageview),
        "ev" => Some(Kind::Event),
        _ => None,
    }
}

fn width(w: Option<f64>) -> Option<u32> {
    w.filter(|w| w.is_finite() && *w >= 1.0 && *w < 100_000.0)
        .map(|w| w as u32)
}

fn truthy(v: &Option<serde_json::Value>) -> bool {
    matches!(v, Some(serde_json::Value::Bool(true)))
        || matches!(v, Some(serde_json::Value::Number(n)) if n.as_i64() == Some(1))
}

async fn collect(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(b) = serde_json::from_slice::<EventBody>(&body) else {
        return bad_request();
    };
    let Some(kind) = parse_kind(&b.k) else {
        return bad_request();
    };
    let raw = RawHit {
        site: b.s,
        kind: Some(kind),
        url: b.u,
        referrer: b.r,
        title: b.t,
        name: b.n,
        width: width(b.w),
        language: b.l,
        gpc: truthy(&b.g),
    };
    let meta = request_meta(&state.cfg, peer, &headers, true);
    let _ = state.ingestor.submit(raw, &meta);
    let mut resp = StatusCode::ACCEPTED.into_response();
    cors(&mut resp);
    resp
}

fn bad_request() -> Response {
    let mut resp = StatusCode::BAD_REQUEST.into_response();
    cors(&mut resp);
    resp
}

#[derive(Debug, Deserialize)]
struct PixelQuery {
    s: Option<String>,
    k: Option<String>,
    u: Option<String>,
    r: Option<String>,
    t: Option<String>,
    w: Option<f64>,
    l: Option<String>,
    n: Option<String>,
}

async fn pixel(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    query: Result<Query<PixelQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    if let Ok(Query(q)) = query
        && let Some(site) = q.s
    {
        // Without `u`, the page is the Referer (often just the origin, under
        // the default referrer policy).
        let url =
            q.u.or_else(|| header_str(&headers, header::REFERER).map(String::from));
        let raw = RawHit {
            site,
            kind: parse_kind(q.k.as_deref().unwrap_or("pv")),
            url,
            referrer: q.r,
            title: q.t,
            name: q.n,
            width: width(q.w),
            language: q.l,
            gpc: false,
        };
        let meta = request_meta(&state.cfg, peer, &headers, false);
        let _ = state.ingestor.submit(raw, &meta);
    }
    (
        [
            (header::CONTENT_TYPE, "image/gif"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        PIXEL_GIF,
    )
        .into_response()
}

async fn tracker(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let etag = state.tracker_etag.as_ref();
    if header_str(&headers, header::IF_NONE_MATCH)
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag.to_string())]).into_response();
    }
    let mut resp = Response::new(Body::from(TRACKER_JS));
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    h.insert(header::ETAG, HeaderValue::from_str(etag).unwrap());
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

async fn healthz() -> &'static str {
    "ok\n"
}

async fn readyz(State(state): State<AppState>) -> Response {
    if state.ingestor.ready() {
        (StatusCode::OK, "ready\n").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not ready\n").into_response()
    }
}

fn header_str(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<&str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
}

/// The client IP: the socket peer, or with proxy trust the configured
/// header or the last `X-Forwarded-For` entry (§12.1).
pub fn client_ip(cfg: &ServeConfig, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    if !cfg.trust_proxy {
        return peer.ip();
    }
    // The proxy adds its entry last: either appended to the client's header
    // or as a header line of its own after the client's, so take the last
    // entry of the last line (an earlier one could be the client's own).
    let name = cfg.client_ip_header.as_deref().unwrap_or("x-forwarded-for");
    headers
        .get_all(name)
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next_back())
        .and_then(parse_ip)
        .unwrap_or(peer.ip())
}

fn parse_ip(s: &str) -> Option<IpAddr> {
    let s = s.trim();
    s.parse::<IpAddr>()
        .ok()
        .or_else(|| s.parse::<SocketAddr>().ok().map(|a| a.ip()))
}

fn request_meta(
    cfg: &ServeConfig,
    peer: SocketAddr,
    headers: &HeaderMap,
    use_origin: bool,
) -> RequestMeta {
    let purpose = |name: &str| {
        header_str(headers, name).is_some_and(|v| {
            let v = v.to_ascii_lowercase();
            v.contains("prefetch") || v.contains("prerender")
        })
    };
    let cdn_country = if cfg.trust_proxy {
        CDN_COUNTRY_HEADERS
            .iter()
            .find_map(|h| header_str(headers, *h))
            .map(String::from)
    } else {
        None
    };
    RequestMeta {
        ip: Some(client_ip(cfg, peer, headers)),
        user_agent: header_str(headers, header::USER_AGENT)
            .unwrap_or("")
            .to_string(),
        origin: if use_origin {
            header_str(headers, header::ORIGIN).map(String::from)
        } else {
            None
        },
        prefetch: purpose("sec-purpose") || purpose("purpose") || purpose("x-moz"),
        gpc: header_str(headers, "sec-gpc") == Some("1"),
        accept_language: header_str(headers, header::ACCEPT_LANGUAGE).map(String::from),
        ch_ua: header_str(headers, "sec-ch-ua").map(String::from),
        ch_mobile: header_str(headers, "sec-ch-ua-mobile").map(String::from),
        ch_platform: header_str(headers, "sec-ch-ua-platform").map(String::from),
        cdn_country,
    }
}

// ---------------------------------------------------------------------------
// Lifecycle

/// A running server. Call [`Running::stop`] to shut it down gracefully.
pub struct Running {
    pub addr: SocketAddr,
    pub metrics_addr: Option<SocketAddr>,
    pub ingestor: Arc<Ingestor>,
    pub metrics: Arc<Metrics>,
    shutdown: tokio::sync::watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    writer: WriterHandle,
    stop_flag: Arc<AtomicBool>,
    /// Ends open MCP streams so shutdown isn't held up by them.
    mcp_shutdown: tokio_util::sync::CancellationToken,
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Running")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl Running {
    /// Stop accepting connections, drain the ingestion queue (10 s budget)
    /// and stop background tasks. Returns false if draining timed out.
    pub async fn stop(self) -> bool {
        let _ = self.shutdown.send(true);
        self.stop_flag.store(true, Ordering::Relaxed);
        self.mcp_shutdown.cancel();
        for t in self.tasks {
            let _ = t.await;
        }
        self.ingestor.close();
        let writer = self.writer;
        tokio::task::spawn_blocking(move || writer.join(DRAIN_BUDGET))
            .await
            .unwrap_or(false)
    }
}

/// Open the database, start the writer and background jobs, and bind the
/// listeners.
pub async fn start(cfg: ServeConfig) -> Result<Running, BoxError> {
    let cfg = Arc::new(cfg);
    let conn = crate::db::open(&cfg.db)?;
    if let Some(token) = crate::accounts::ensure_setup_token(&conn, &cfg.db)? {
        tracing::warn!(
            setup_token = %token,
            file = %crate::accounts::setup_token_path(&cfg.db).display(),
            "no users yet: open the dashboard and claim this instance with the setup token"
        );
    }
    let sites = Arc::new(Registry::new(crate::sites::load_all(&conn)?));
    let mut config_version = crate::sites::config_version(&conn)?;
    let geo = Arc::new(match &cfg.geoip {
        Some(path) => Geo::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?,
        None => Geo::none(),
    });
    let metrics = Arc::new(Metrics::default());
    let geo_dbip = geo.is_dbip();
    let (ingestor, writer) = Ingestor::start(
        cfg.db.clone(),
        sites.clone(),
        geo,
        metrics.clone(),
        cfg.queue_size,
    )?;

    let (shutdown, shutdown_rx) = tokio::sync::watch::channel(false);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let mut tasks = Vec::new();

    // Reload site settings when the CLI (or, later, the dashboard) changes them.
    {
        let sites = sites.clone();
        let mut rx = shutdown_rx.clone();
        let conn = Arc::new(std::sync::Mutex::new(conn));
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = rx.changed() => break,
                }
                let conn = conn.clone();
                let prev = config_version;
                let res = tokio::task::spawn_blocking(
                    move || -> rusqlite::Result<Option<(i64, Vec<crate::sites::Site>)>> {
                        let c = conn.lock().unwrap_or_else(|e| e.into_inner());
                        let v = crate::sites::config_version(&c)?;
                        if v == prev {
                            return Ok(None);
                        }
                        Ok(Some((v, crate::sites::load_all(&c)?)))
                    },
                )
                .await;
                match res {
                    Ok(Ok(Some((v, list)))) => {
                        config_version = v;
                        tracing::info!(sites = list.len(), "site settings reloaded");
                        sites.replace(list);
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => tracing::warn!(error = %e, "reloading site settings failed"),
                    Err(e) => tracing::warn!(error = %e, "reloading site settings failed"),
                }
            }
        }));
    }

    // Compaction and the daily retention job (§6), on their own thread.
    {
        let db = cfg.db.clone();
        let sites = sites.clone();
        let stop = stop_flag.clone();
        std::thread::Builder::new()
            .name("pagemeter-maintenance".into())
            .spawn(move || maintenance_loop(&db, &sites, &stop))?;
    }

    let state = AppState {
        ingestor: ingestor.clone(),
        metrics: metrics.clone(),
        tracker_etag: format!(
            "\"{}\"",
            &blake3::hash(TRACKER_JS.as_bytes()).to_hex()[..16]
        )
        .into(),
        cfg: cfg.clone(),
    };
    let api_state = crate::api::ApiState {
        pool: Arc::new(crate::api::Pool::new(cfg.db.clone())),
        cfg: cfg.clone(),
        ingestor: ingestor.clone(),
        limits: Arc::new(crate::api::Limits::default()),
        dbip: geo_dbip,
        mailer: match (&cfg.smtp_url, &cfg.smtp_from, &cfg.public_url) {
            (Some(url), Some(from), Some(public)) => {
                Some(Arc::new(crate::mail::Mailer::new(url, from, public)?))
            }
            (Some(_), _, _) => return Err("--smtp-url needs --smtp-from and --public-url".into()),
            _ => None,
        },
    };
    // The MCP server (§11.2) at /mcp: Bearer token with the read scope.
    let mcp_shutdown = tokio_util::sync::CancellationToken::new();
    let mcp = Router::new()
        .nest_service(
            "/mcp",
            crate::mcp::http_service(api_state.pool.clone(), mcp_shutdown.clone()),
        )
        .layer(middleware::from_fn_with_state(
            api_state.clone(),
            crate::mcp::authenticate,
        ));
    let (api, _) = crate::api::routes(api_state);
    let api = api.merge(mcp);
    let app = router(state, api).into_make_service_with_connect_info::<SocketAddr>();
    let listener = tokio::net::TcpListener::bind(cfg.listen).await?;
    let addr = listener.local_addr()?;
    {
        let mut rx = shutdown_rx.clone();
        tasks.push(tokio::spawn(async move {
            let res = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.wait_for(|v| *v).await;
                })
                .await;
            if let Err(e) = res {
                tracing::error!(error = %e, "HTTP server failed");
            }
        }));
    }

    let mut metrics_addr = None;
    if let Some(listen) = cfg.metrics_listen {
        let m = metrics.clone();
        let db = cfg.db.clone();
        let app = Router::new().route(
            "/metrics",
            get(move || {
                let m = m.clone();
                let db = db.clone();
                async move {
                    (
                        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
                        m.render(crate::db::size_on_disk(&db)),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(listen).await?;
        metrics_addr = Some(listener.local_addr()?);
        let mut rx = shutdown_rx.clone();
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.wait_for(|v| *v).await;
                })
                .await;
        }));
    }

    Ok(Running {
        addr,
        metrics_addr,
        ingestor,
        metrics,
        shutdown,
        tasks,
        writer,
        stop_flag,
        mcp_shutdown,
    })
}

/// Compaction runs this long after UTC midnight at the earliest, so the
/// live view's 30-minute window never needs the day just closed.
const COMPACTION_GRACE: i64 = 3600;

/// The UTC day before which every day is closed and may be compacted.
pub fn compactable_before(now: i64) -> i64 {
    (now - COMPACTION_GRACE).div_euclid(crate::segment::DAY)
}

/// Background maintenance: compact closed days every 5 minutes and apply
/// retention daily, on its own connection.
fn maintenance_loop(db: &std::path::Path, sites: &Registry, stop: &AtomicBool) {
    let mut next_compaction = Instant::now() + Duration::from_secs(5);
    let mut next_retention = Instant::now() + Duration::from_secs(60);
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(500));
        let now = Instant::now();
        if now >= next_compaction {
            next_compaction = now + Duration::from_secs(300);
            let today = compactable_before(jiff::Timestamp::now().as_second());
            let result = crate::db::open_existing(db)
                .map_err(|e| e.to_string())
                .and_then(|conn| crate::segment::compact(&conn, today).map_err(|e| e.to_string()));
            match result {
                Ok(0) => {}
                Ok(n) => tracing::info!(days = n, "compacted closed days into segments"),
                Err(e) => tracing::warn!(error = %e, "compaction failed"),
            }
        }
        if now >= next_retention {
            next_retention = now + Duration::from_secs(24 * 3600);
            let result = crate::db::open_existing(db).and_then(|conn| {
                Ok(crate::ingest::apply_retention(
                    &conn,
                    &sites.all(),
                    jiff::Timestamp::now(),
                )?)
            });
            match result {
                Ok(0) => {}
                Ok(n) => tracing::info!(deleted = n, "retention applied"),
                Err(e) => tracing::warn!(error = %e, "retention job failed"),
            }
        }
    }
}

/// Run until SIGINT or SIGTERM, then shut down gracefully.
pub async fn run(cfg: ServeConfig) -> Result<(), BoxError> {
    let base = cfg.base_path.clone();
    let running = start(cfg).await?;
    tracing::info!(addr = %running.addr, base_path = %base, "listening");
    if let Some(m) = running.metrics_addr {
        tracing::info!(addr = %m, "metrics listening");
    }
    shutdown_signal().await;
    tracing::info!("shutting down; draining the ingestion queue");
    if running.stop().await {
        tracing::info!("stopped");
    } else {
        tracing::warn!("ingestion queue didn't drain within 10 s; some hits were lost");
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_ip_from_proxy_headers() {
        let mut cfg = ServeConfig::new("x.db".into());
        let peer: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.1.1.1, 203.0.113.5"),
        );
        h.insert("x-real-ip", HeaderValue::from_static("198.51.100.9"));
        assert_eq!(
            client_ip(&cfg, peer, &h),
            peer.ip(),
            "headers ignored without trust"
        );
        cfg.trust_proxy = true;
        assert_eq!(client_ip(&cfg, peer, &h).to_string(), "203.0.113.5");
        cfg.client_ip_header = Some("x-real-ip".into());
        assert_eq!(client_ip(&cfg, peer, &h).to_string(), "198.51.100.9");
        cfg.client_ip_header = Some("x-missing".into());
        assert_eq!(client_ip(&cfg, peer, &h), peer.ip());

        // A proxy that adds its own header line after the client's: the
        // client's spoofed line comes first and must not win.
        cfg.client_ip_header = None;
        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", HeaderValue::from_static("6.6.6.6"));
        h.append("x-forwarded-for", HeaderValue::from_static("203.0.113.7"));
        assert_eq!(client_ip(&cfg, peer, &h).to_string(), "203.0.113.7");
        h.append("x-forwarded-for", HeaderValue::from_static("garbage"));
        assert_eq!(client_ip(&cfg, peer, &h), peer.ip());
    }

    #[test]
    fn pixel_is_a_valid_gif() {
        assert_eq!(&PIXEL_GIF[..6], b"GIF89a");
        assert_eq!(*PIXEL_GIF.last().unwrap(), 0x3b);
    }
}
