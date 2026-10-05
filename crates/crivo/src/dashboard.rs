//! The web dashboard: a JSON API under `/api` and the frontend, embedded in
//! the binary from `web/dist`.
//!
//! Every `/api` route except `/api/login` needs a session cookie. The cookie
//! is `HttpOnly` (scripts can't read it) and `SameSite=Strict` (other sites
//! can't make the browser send it), which together with JSON-only request
//! bodies protects the API from cross-site requests.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, patch, post};
use axum::{Json, Router};
use futures_util::Stream;
use rusqlite::Connection;
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::sync::broadcast::error::RecvError;
use tracing::{error, info, warn};

use crate::auth::{self, LoginLimiter, SESSION_TTL, Sessions};
use crate::companies::Companies;
use crate::lists::Lists;
use crate::live::Live;
use crate::stats;
use crate::storage::{self, Logger, now_ms};

const COOKIE: &str = "crivo_session";
const HOUR_MS: i64 = 3_600_000;
/// Password checks allowed to run at the same time.
const MAX_CONCURRENT_VERIFIES: usize = 2;

/// The built frontend. Missing until `npm run build` has run in `web/`; the
/// dashboard then explains how to build it instead of failing to compile.
#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct Assets;

pub struct Dashboard {
    db: PathBuf,
    password_hash: String,
    retention_days: u32,
    lists: Arc<Lists>,
    logger: Logger,
    companies: Live<Companies>,
    sessions: Sessions,
    limiter: LoginLimiter,
    verify_permits: Arc<Semaphore>,
}

impl Dashboard {
    pub fn new(
        db: PathBuf,
        password_hash: String,
        retention_days: u32,
        lists: Arc<Lists>,
        logger: Logger,
        companies: Live<Companies>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            password_hash,
            retention_days,
            lists,
            logger,
            companies,
            sessions: Sessions::default(),
            limiter: LoginLimiter::default(),
            verify_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_VERIFIES)),
        })
    }
}

pub fn router(state: Arc<Dashboard>) -> Router {
    let api = Router::new()
        .route("/api/session", get(|| async { StatusCode::NO_CONTENT }))
        .route("/api/logout", post(logout))
        .route("/api/summary", get(summary))
        .route("/api/devices", get(devices))
        .route(
            "/api/devices/{client}",
            get(device).put(rename_device).delete(clear_device_name),
        )
        .route("/api/top-blocked", get(top_blocked))
        .route("/api/feed", get(feed))
        .route("/api/companies", get(companies))
        .route(
            "/api/tracker-data",
            get(|State(state): State<Arc<Dashboard>>| async move {
                Json(json!({ "duckduckgo": state.companies.get().from_duckduckgo() }))
            }),
        )
        .route("/api/devices/{client}/report", get(report))
        .route("/api/lists", get(lists).post(add_list))
        .route("/api/lists/{id}", patch(update_list).delete(remove_list))
        .route("/api/lists/{id}/refresh", post(refresh_list))
        .route("/api/allowlist", post(allow))
        .route("/api/allowlist/{domain}", axum::routing::delete(disallow))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    Router::new()
        .route("/api/login", post(login))
        .merge(api)
        .route(
            "/api/{*rest}",
            any(|| async { ApiError::new(StatusCode::NOT_FOUND, "no such endpoint") }),
        )
        .fallback(static_asset)
        .layer(middleware::map_response(security_headers))
        .with_state(state)
}

/// Serves the dashboard until the process exits.
pub async fn serve(listener: TcpListener, state: Arc<Dashboard>) -> std::io::Result<()> {
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app).await
}

/// An error answered as `{"error": "..."}`.
#[derive(Debug)]
struct ApiError(StatusCode, String);

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(status, message.into())
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn internal(e: impl std::fmt::Display) -> Self {
        error!("dashboard request failed: {e}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error, see the server log",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

/// List-management errors are about what the user asked for (a bad URL, a
/// download that failed), so they are shown to them.
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        warn!("dashboard request rejected: {e:#}");
        Self::bad_request(format!("{e:#}"))
    }
}

type ApiResult<T> = Result<T, ApiError>;

/// Runs `f` on a blocking thread with a database connection.
async fn with_db<T: Send + 'static>(
    state: &Dashboard,
    f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
) -> ApiResult<T> {
    let path = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let conn = storage::open(&path).map_err(ApiError::internal)?;
        f(&conn).map_err(ApiError::internal)
    })
    .await
    .map_err(ApiError::internal)?
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| {
            c.trim()
                .strip_prefix(COOKIE)
                .and_then(|c| c.strip_prefix('='))
        })
}

async fn require_session(
    State(state): State<Arc<Dashboard>>,
    request: Request,
    next: Next,
) -> Response {
    let valid = session_token(request.headers())
        .is_some_and(|t| state.sessions.is_valid(t, Instant::now()));
    if valid {
        next.run(request).await
    } else {
        ApiError::new(StatusCode::UNAUTHORIZED, "not logged in").into_response()
    }
}

#[derive(Deserialize)]
struct LoginRequest {
    password: String,
}

async fn login(
    State(state): State<Arc<Dashboard>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(body): Json<LoginRequest>,
) -> ApiResult<Response> {
    let ip: IpAddr = peer.ip();
    if let Err(wait) = state.limiter.attempt(ip, Instant::now()) {
        let mut response = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "too many failed logins; try again in {} minutes",
                wait.as_secs().div_ceil(60)
            ),
        )
        .into_response();
        if let Ok(value) = HeaderValue::from_str(&wait.as_secs().to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return Ok(response);
    }
    // Argon2 is deliberately slow and uses about 19 MiB per check. Run it off
    // the async threads, and only a couple at a time, so a flood of logins
    // queues up instead of exhausting memory.
    // The permit moves into the blocking task: if the client disconnects,
    // the check still runs to the end and keeps its slot until then.
    let permit = state
        .verify_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(ApiError::internal)?;
    let hash = state.password_hash.clone();
    let ok = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        auth::verify_password(&hash, &body.password)
    })
    .await
    .map_err(ApiError::internal)?;
    if !ok {
        warn!(%ip, "failed dashboard login");
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "wrong password"));
    }
    state.limiter.succeeded(ip);
    let token = state
        .sessions
        .create(Instant::now())
        .map_err(ApiError::internal)?;
    info!(%ip, "dashboard login");
    let cookie = format!(
        "{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        SESSION_TTL.as_secs()
    );
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(ApiError::internal)?,
    );
    Ok(response)
}

async fn logout(State(state): State<Arc<Dashboard>>, headers: HeaderMap) -> Response {
    if let Some(token) = session_token(&headers) {
        state.sessions.remove(token);
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    let expired =
        HeaderValue::from_static("crivo_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
    response.headers_mut().insert(header::SET_COOKIE, expired);
    response
}

#[derive(Deserialize)]
struct Window {
    hours: Option<u32>,
    limit: Option<u32>,
}

impl Window {
    /// Start of the window in Unix ms. Defaults to 24 hours and never
    /// reaches past the retention period, where individual rows are gone.
    fn since(&self, state: &Dashboard, now: i64) -> i64 {
        let max = state.retention_days.saturating_mul(24);
        let hours = self.hours.unwrap_or(24).clamp(1, max.max(1));
        now - i64::from(hours) * HOUR_MS
    }

    fn limit(&self) -> u32 {
        self.limit.unwrap_or(20).clamp(1, 100)
    }
}

async fn summary(
    State(state): State<Arc<Dashboard>>,
    Query(w): Query<Window>,
) -> ApiResult<Json<stats::Summary>> {
    let now = now_ms();
    let since = w.since(&state, now);
    Ok(Json(
        with_db(&state, move |c| stats::summary(c, since, now)).await?,
    ))
}

async fn devices(
    State(state): State<Arc<Dashboard>>,
    Query(w): Query<Window>,
) -> ApiResult<Json<Vec<stats::Device>>> {
    let since = w.since(&state, now_ms());
    Ok(Json(
        with_db(&state, move |c| stats::devices(c, since)).await?,
    ))
}

fn parse_client(client: &str) -> ApiResult<String> {
    client
        .parse::<IpAddr>()
        .map(|ip| ip.to_string())
        .map_err(|_| ApiError::bad_request("not an IP address"))
}

async fn device(
    State(state): State<Arc<Dashboard>>,
    Path(client): Path<String>,
    Query(w): Query<Window>,
) -> ApiResult<Json<stats::DeviceDetail>> {
    let client = parse_client(&client)?;
    let now = now_ms();
    let (since, limit) = (w.since(&state, now), w.limit());
    let companies = state.companies.get();
    with_db(&state, move |c| {
        stats::device(c, &client, since, now, limit, &companies)
    })
    .await?
    .map(Json)
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "no queries from this device in this period",
        )
    })
}

/// Server-Sent Events: one `query` event per answered query, as it happens.
/// A viewer that falls behind gets a `missed` event with how many it lost.
/// The stream ends when its session does (logout or expiry).
async fn feed(
    State(state): State<Arc<Dashboard>>,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let token = session_token(&headers).unwrap_or_default().to_string();
    let rx = state.logger.subscribe();
    let stream =
        futures_util::stream::unfold((rx, state, token), |(mut rx, state, token)| async move {
            let event = match rx.recv().await {
                Ok(entry) => Event::default().event("query").json_data(&entry).ok()?,
                Err(RecvError::Lagged(missed)) => {
                    Event::default().event("missed").data(missed.to_string())
                }
                Err(RecvError::Closed) => return None,
            };
            if !state.sessions.is_valid(&token, Instant::now()) {
                return None;
            }
            Some((Ok(event), (rx, state, token)))
        });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct RenameRequest {
    name: String,
}

async fn rename_device(
    State(state): State<Arc<Dashboard>>,
    Path(client): Path<String>,
    Json(body): Json<RenameRequest>,
) -> ApiResult<StatusCode> {
    let client = parse_client(&client)?;
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::bad_request("names must be 1 to 64 characters"));
    }
    with_db(&state, move |c| {
        stats::set_device_name(c, &client, Some(&name))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_device_name(
    State(state): State<Arc<Dashboard>>,
    Path(client): Path<String>,
) -> ApiResult<StatusCode> {
    let client = parse_client(&client)?;
    with_db(&state, move |c| stats::set_device_name(c, &client, None)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn top_blocked(
    State(state): State<Arc<Dashboard>>,
    Query(w): Query<Window>,
) -> ApiResult<Json<Vec<stats::DomainCount>>> {
    let (since, limit) = (w.since(&state, now_ms()), w.limit());
    let mut rows = with_db(&state, move |c| {
        stats::top_domains(c, since, None, true, limit)
    })
    .await?;
    stats::label_companies(&mut rows, &state.companies.get());
    Ok(Json(rows))
}

/// Tracking companies contacted in the window, across all devices, and
/// where the company data comes from (for the required credit).
async fn companies(
    State(state): State<Arc<Dashboard>>,
    Query(w): Query<Window>,
) -> ApiResult<Json<serde_json::Value>> {
    let now = now_ms();
    let (since, limit) = (w.since(&state, now), w.limit());
    let companies = state.companies.get();
    let duckduckgo = companies.from_duckduckgo();
    let list = with_db(&state, move |c| {
        stats::companies(
            c,
            since,
            now + 1,
            None,
            &companies,
            usize::try_from(limit).unwrap_or(20),
        )
    })
    .await?;
    Ok(Json(json!({ "companies": list, "duckduckgo": duckduckgo })))
}

/// A device's privacy report for the last 7 days, compared with the 7
/// before.
async fn report(
    State(state): State<Arc<Dashboard>>,
    Path(client): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let client = parse_client(&client)?;
    let companies = state.companies.get();
    let duckduckgo = companies.from_duckduckgo();
    let report = with_db(&state, move |c| {
        stats::report(c, &client, now_ms(), &companies)
    })
    .await?;
    Ok(Json(json!({ "report": report, "duckduckgo": duckduckgo })))
}

async fn lists(State(state): State<Arc<Dashboard>>) -> ApiResult<Json<serde_json::Value>> {
    let lists = &state.lists;
    let files: Vec<String> = lists
        .config_files()
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    Ok(Json(json!({
        "domains": lists.blocked_domains(),
        "files": files,
        "urls": lists.url_lists()?,
        "allowlist": lists.allowlist()?,
    })))
}

#[derive(Deserialize)]
struct AddListRequest {
    url: String,
}

async fn add_list(
    State(state): State<Arc<Dashboard>>,
    Json(body): Json<AddListRequest>,
) -> ApiResult<impl IntoResponse> {
    let list = state.lists.add_url(&body.url).await?;
    Ok((StatusCode::CREATED, Json(list)))
}

#[derive(Deserialize)]
struct UpdateListRequest {
    enabled: bool,
}

async fn update_list(
    State(state): State<Arc<Dashboard>>,
    Path(id): Path<i64>,
    Json(body): Json<UpdateListRequest>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(state.lists.set_enabled(id, body.enabled).await?))
}

async fn remove_list(
    State(state): State<Arc<Dashboard>>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.lists.remove(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn refresh_list(
    State(state): State<Arc<Dashboard>>,
    Path(id): Path<i64>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(state.lists.refresh(id).await?))
}

#[derive(Deserialize)]
struct AllowRequest {
    domain: String,
}

async fn allow(
    State(state): State<Arc<Dashboard>>,
    Json(body): Json<AllowRequest>,
) -> ApiResult<impl IntoResponse> {
    let domain = state.lists.allow(&body.domain).await?;
    Ok((StatusCode::CREATED, Json(json!({ "domain": domain }))))
}

async fn disallow(
    State(state): State<Arc<Dashboard>>,
    Path(domain): Path<String>,
) -> ApiResult<StatusCode> {
    state.lists.disallow(&domain).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Serves a file from the embedded frontend. Paths without an extension are
/// client-side routes and get `index.html`.
async fn static_asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let file = Assets::get(path).map(|f| (path, f)).or_else(|| {
        (!path.contains('.')).then(|| Assets::get("index.html").map(|f| ("index.html", f)))?
    });
    let Some((path, file)) = file else {
        if Assets::get("index.html").is_none() {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "The dashboard frontend is not built. Run `npm ci && npm run build` in web/, then rebuild Crivo.",
            )
                .into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    };
    // Vite puts a content hash in every file name under assets/.
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, content_type(path)),
            (header::CACHE_CONTROL, cache),
        ],
        file.data,
    )
        .into_response()
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("json" | "webmanifest") => "application/json",
        _ => "application/octet-stream",
    }
}

async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    let set = [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
             frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    for (name, value) in set {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_token_is_read_from_any_cookie_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("theme=dark; crivo_session=abc123"),
        );
        assert_eq!(session_token(&headers), Some("abc123"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("crivo_sessionx=nope"),
        );
        assert_eq!(session_token(&headers), None);
    }

    #[test]
    fn content_types_by_extension() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("assets/app-1a2b.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("unknown.bin"), "application/octet-stream");
    }
}
