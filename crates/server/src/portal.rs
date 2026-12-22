//! The portal's files and the API behind it.

use crate::device::Event;
use crate::{App, config, fleet, random, updates};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{
    AddSiteRequest, ConfigState, Device, EnrollmentToken, LoginRequest, Overview, Site,
};
use ring::{digest, hmac};
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const COOKIE: &str = "__Host-session";
const SESSION: Duration = Duration::from_secs(12 * 60 * 60);

/// Includes a file that `mise run web` builds.
macro_rules! asset {
    ($kind:literal, $name:literal) => {
        get(|| async {
            let content = include_str!(concat!("../../../web/dist/", $name));
            ([(header::CONTENT_TYPE, $kind)], content)
        })
    };
}

pub fn routes(app: App) -> Router<App> {
    Router::new()
        .route("/api/overview", get(overview))
        .route("/api/devices/{id}", delete(remove))
        .route("/api/devices/{id}/approve", post(approve))
        .route("/api/sites", post(add_site))
        .route("/api/sites/{id}/token", post(add_token))
        .merge(config::routes())
        .layer(middleware::from_fn_with_state(app.clone(), require_login))
        .route("/api/login", post(login))
        .route("/", asset!("text/html; charset=utf-8", "index.html"))
        .route("/app.js", asset!("text/javascript", "app.js"))
        .route("/app.css", asset!("text/css", "app.css"))
        .route("/icon.svg", asset!("image/svg+xml", "icon.svg"))
        .layer(middleware::from_fn_with_state(app, protect))
}

pub struct Proto<T>(pub T);

impl<T: Message> IntoResponse for Proto<T> {
    fn into_response(self) -> Response {
        let kind = [(header::CONTENT_TYPE, "application/protobuf")];
        (kind, self.0.encode_to_vec()).into_response()
    }
}

pub fn decode<T: Message + Default>(body: Bytes) -> Result<T> {
    T::decode(body).map_err(|_| Error::BadRequest("Reload the page, the server was updated".into()))
}

pub enum Error {
    Internal(Box<dyn std::error::Error + Send + Sync>),
    BadRequest(Cow<'static, str>),
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        Self::Internal(e.into())
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Internal(e) => {
                tracing::error!("request failed: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong").into_response()
            }
            Self::BadRequest(text) => (StatusCode::BAD_REQUEST, text).into_response(),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Refuses changes requested by other websites, and limits what a page may load.
async fn protect(State(app): State<App>, request: Request, next: Next) -> Response {
    let origin = request.headers().get(header::ORIGIN);
    let same = origin.is_some_and(|o| {
        o.as_bytes() == app.0.origin.as_bytes()
            || (app.0.internal_origin.as_ref()).is_some_and(|i| o.as_bytes() == i.as_bytes())
    });
    if request.method() != Method::GET && request.method() != Method::HEAD && !same {
        return (StatusCode::FORBIDDEN, "Open the portal at its PUBLIC_URL").into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let policy = "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn require_login(State(app): State<App>, request: Request, next: Next) -> Response {
    if logged_in(&app, request.headers()) {
        next.run(request).await
    } else {
        (StatusCode::UNAUTHORIZED, "Log in first").into_response()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

/// The cookie is `<expiry>.<signature>`.
fn session(app: &App, expiry: u64) -> String {
    let tag = hmac::sign(&app.0.key, format!("session {expiry}").as_bytes());
    format!("{expiry}.{}", hex(tag.as_ref()))
}

fn logged_in(app: &App, headers: &HeaderMap) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split("; "))
        .filter_map(|c| c.strip_prefix(COOKIE)?.strip_prefix('='))
        .any(|value| {
            let expiry = value.split('.').next().and_then(|e| e.parse().ok());
            expiry.is_some_and(|expiry| {
                // Comparing MACs of both hides how much of the cookie matched.
                let expected = hmac::sign(&app.0.key, session(app, expiry).as_bytes());
                expiry > now()
                    && hmac::verify(&app.0.key, value.as_bytes(), expected.as_ref()).is_ok()
            })
        })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn login(State(app): State<App>, body: Bytes) -> Result<Response> {
    let request: LoginRequest = decode(body)?;
    let password = request.password.as_bytes();
    if hmac::verify(&app.0.key, password, app.0.password.as_ref()).is_err() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        return Ok((StatusCode::UNAUTHORIZED, "Wrong password").into_response());
    }
    let cookie = format!(
        "{COOKIE}={}; Path=/; Max-Age={}; Secure; HttpOnly; SameSite=Strict",
        session(&app, now() + SESSION.as_secs()),
        SESSION.as_secs()
    );
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

/// Older releases let anyone who reaches the web interface become root
/// (GHSA-788h-w5m4-j5xv).
fn vulnerable(release: &str) -> bool {
    const FIXED: [u32; 3] = [25, 12, 7];
    let parts: Option<Vec<u32>> = release.split('.').map(|p| p.parse().ok()).collect();
    // Snapshots and release candidates do not parse, and we cannot tell.
    parts.is_some_and(|p| p.as_slice() < FIXED.as_slice())
}

#[derive(sqlx::FromRow)]
struct DeviceRow {
    id: i64,
    site_id: i64,
    site: String,
    approved: bool,
    hostname: String,
    model: String,
    openwrt_release: String,
    openwrt_target: String,
    agent_version: String,
    fingerprint: String,
    silent_secs: i64,
}

async fn overview(State(app): State<App>) -> Result<Proto<Overview>> {
    let sites: Vec<(i64, String, bool)> =
        sqlx::query_as("SELECT id, name, auto_update FROM site ORDER BY name")
            .fetch_all(&app.0.db)
            .await?;
    let devices: Vec<DeviceRow> = sqlx::query_as(
        "SELECT device.id, site.id AS site_id, site.name AS site, approved, hostname, model, openwrt_release,
         openwrt_target, agent_version,
         left(encode(sha256(public_key), 'hex'), 16) AS fingerprint,
         extract(epoch FROM now() - last_seen)::bigint AS silent_secs
         FROM device JOIN site ON site.id = device.site_id
         ORDER BY approved, site.name, hostname, device.id",
    )
    .fetch_all(&app.0.db)
    .await?;
    let plans = fleet::plans(&app, None).await?;
    let mut configs: HashMap<i64, (ConfigState, String)> = (plans.iter())
        .map(|plan| (plan.device.id, config::state(plan)))
        .collect();
    let mut updates = updates::states(&app).await?;
    let mut device = |row: DeviceRow| {
        let (config, config_message) = configs.remove(&row.id).unwrap_or_default();
        let report = app.0.online.report(row.id).unwrap_or_default();
        let (agent_update, agent_update_message) = updates.remove(&row.id).unwrap_or_default();
        Device {
            id: row.id,
            site_id: row.site_id,
            config: config.into(),
            config_message,
            summary: app.0.online.summary(row.id),
            agent_update: agent_update.into(),
            agent_update_message,
            local_changes: report.local_changes.len() as u32,
            site: row.site,
            approved: row.approved,
            online: app.0.online.contains(row.id),
            seconds_since_seen: row.silent_secs.clamp(0, u32::MAX.into()) as u32,
            fingerprint: row.fingerprint,
            hostname: row.hostname,
            model: row.model,
            vulnerable: vulnerable(&row.openwrt_release),
            openwrt_release: row.openwrt_release,
            openwrt_target: row.openwrt_target,
            agent_version: row.agent_version,
        }
    };
    Ok(Proto(Overview {
        devices: devices.into_iter().map(&mut device).collect(),
        sites: sites
            .into_iter()
            .map(|(id, name, auto_update)| Site {
                id,
                name,
                auto_update,
            })
            .collect(),
        latest_agent: updates::LATEST.into(),
    }))
}

async fn approve(State(app): State<App>, Path(id): Path<i64>) -> Result<StatusCode> {
    sqlx::query("UPDATE device SET approved = true WHERE id = $1")
        .bind(id)
        .execute(&app.0.db)
        .await?;
    app.0.online.send(id, Event::Approved);
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(State(app): State<App>, Path(id): Path<i64>) -> Result<StatusCode> {
    // Its token has to go as well, or the router would be back at once.
    sqlx::query(
        "WITH removed AS (DELETE FROM device WHERE id = $1 RETURNING enrollment_token)
         DELETE FROM enrollment_token WHERE sha256 IN (SELECT enrollment_token FROM removed)",
    )
    .bind(id)
    .execute(&app.0.db)
    .await?;
    fleet::drop_orphans(&app.0.db).await?;
    app.0.online.disconnect(id);
    Ok(StatusCode::NO_CONTENT)
}

pub fn site_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Error::BadRequest(
            "A site name has 1 to 64 characters".into(),
        ));
    }
    Ok(name)
}

async fn add_site(State(app): State<App>, body: Bytes) -> Result<StatusCode> {
    let request: AddSiteRequest = decode(body)?;
    let name = site_name(&request.name)?;
    // There is one org until org management exists.
    sqlx::query("INSERT INTO site (org_id, name) SELECT id, $1 FROM org ON CONFLICT DO NOTHING")
        .bind(name)
        .execute(&app.0.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_token(
    State(app): State<App>,
    Path(site): Path<i64>,
) -> Result<Proto<EnrollmentToken>> {
    let token = hex(&random::<20>());
    let hash = digest::digest(&digest::SHA256, token.as_bytes());
    sqlx::query("DELETE FROM enrollment_token WHERE expires_at < now()")
        .execute(&app.0.db)
        .await?;
    let added = sqlx::query(
        "INSERT INTO enrollment_token (sha256, org_id, site_id, expires_at)
         SELECT $1, org_id, id, now() + interval '1 hour' FROM site WHERE id = $2",
    )
    .bind(hash.as_ref())
    .bind(site)
    .execute(&app.0.db)
    .await?;
    if added.rows_affected() == 0 {
        return Err(Error::BadRequest("This site does not exist".into()));
    }
    let host = app.0.origin.trim_start_matches("https://");
    Ok(Proto(EnrollmentToken {
        token,
        url: format!("wss://{host}/agent"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_releases_with_the_uhttpd_hole() {
        assert!(vulnerable("24.10.8") && vulnerable("25.12.6"));
        assert!(!vulnerable("25.12.7") && !vulnerable("26.1.0"));
        assert!(!vulnerable("SNAPSHOT") && !vulnerable(""));
    }
}
