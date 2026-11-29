// SPDX-License-Identifier: MIT OR Apache-2.0

//! `GET /api/v1/sites/{code}/export` (SPEC §11.1, §13.1), streamed.

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderValue, header};
use axum::response::Response;
use bytes::Bytes;
use utoipa::IntoParams;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::sites::readable_site;
use super::stats::Params;
use super::{ApiError, ApiResult, ApiState, Auth};
use crate::export::Format;

pub fn routes() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new().routes(routes!(export))
}

#[derive(Debug, IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub struct ExportParams {
    /// First day to include (YYYY-MM-DD, site time zone); default: all.
    start: Option<String>,
    /// Last day to include (inclusive).
    end: Option<String>,
    /// `csv` (default) or `ndjson`.
    format: Option<String>,
}

/// A `Write` that sends chunks to the response body.
struct ChannelWriter {
    tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
}

impl std::io::Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= 64 * 1024 {
            self.flush()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::take(&mut self.buf));
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client went away"))
    }
}

fn day_bound(date: Option<&str>, tz: &jiff::tz::TimeZone, next: bool) -> ApiResult<Option<i64>> {
    let Some(d) = date else { return Ok(None) };
    let d: jiff::civil::Date = d
        .parse()
        .map_err(|_| ApiError::bad_request(format!("invalid date {d:?}")))?;
    let d = if next {
        d.tomorrow()
            .map_err(|e| ApiError::bad_request(e.to_string()))?
    } else {
        d
    };
    Ok(Some(crate::stats::period::local_midnight(d, tz)?))
}

/// Every stored page view and event of the site, one per row, with every
/// field (docs/data-format.md). CSV cells that look like spreadsheet
/// formulas are prefixed with `'`.
#[utoipa::path(get, path = "/sites/{code}/export", tag = "stats", params(("code" = String, Path), ExportParams),
    responses((status = 200, description = "CSV or NDJSON", content_type = "text/csv"), (status = 404, body = super::Problem)),
    security(("bearer" = []), ("session" = [])))]
async fn export(
    State(s): State<ApiState>,
    Auth(p): Auth,
    Path(code): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Response> {
    let params = Params::parse(raw);
    let format: Format = params
        .get("format")
        .unwrap_or("csv")
        .parse()
        .map_err(ApiError::bad_request)?;
    let site = s
        .pool
        .run(move |conn| {
            let site = readable_site(conn, &p, &code)?;
            if !p.can_read(site.id) {
                return Err(ApiError::forbidden());
            }
            Ok(site)
        })
        .await?;
    let tz = jiff::tz::TimeZone::get(&site.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
    let start = day_bound(params.get("start"), &tz, false)?;
    let end = day_bound(params.get("end"), &tz, true)?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    let path = s.pool.path().to_owned();
    let file = format.file_name(&site.code);
    tokio::task::spawn_blocking(move || {
        let result = crate::db::open_existing(&path)
            .map_err(|e| std::io::Error::other(e.to_string()))
            .and_then(|conn| {
                let mut w = ChannelWriter {
                    tx: tx.clone(),
                    buf: Vec::new(),
                };
                crate::export::export(&conn, &site, start, end, format, &mut w)
                    .map(|_| ())
                    .map_err(|e| std::io::Error::other(e.to_string()))
            });
        if let Err(e) = result {
            tracing::warn!(error = %e, "export failed");
            let _ = tx.blocking_send(Err(e));
        }
    });
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    let mut resp = Response::new(Body::from_stream(stream));
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.content_type()),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{file}\"")).unwrap(),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}
