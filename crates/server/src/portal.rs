//! Pages for the admin.

use crate::device::Event;
use crate::{App, random};
use askama::Template;
use axum::Router;
use axum::extract::{Form, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use ring::{digest, hmac};
use serde::Deserialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const COOKIE: &str = "__Host-session";
const SESSION: Duration = Duration::from_secs(12 * 60 * 60);

pub fn routes(app: App) -> Router<App> {
    Router::new()
        .route("/", get(index))
        .route("/devices", get(devices))
        .route("/devices/{id}/approve", post(approve))
        .route("/devices/{id}/remove", post(remove))
        .route("/sites", post(add_site))
        .route("/sites/{id}/token", post(add_token))
        .layer(middleware::from_fn_with_state(app.clone(), require_login))
        .route("/login", get(login_page).post(login))
        .route(
            "/app.js",
            get(|| asset("text/javascript", include_str!("../assets/app.js"))),
        )
        .route(
            "/style.css",
            get(|| asset("text/css", include_str!("../assets/style.css"))),
        )
        .layer(middleware::from_fn_with_state(app, protect))
}

async fn asset(kind: &'static str, content: &'static str) -> Response {
    ([(header::CONTENT_TYPE, kind)], content).into_response()
}

enum Error {
    Internal(Box<dyn std::error::Error + Send + Sync>),
    BadRequest(&'static str),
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

type Result<T> = std::result::Result<T, Error>;

/// Refuses changes requested by other websites, and limits what a page may load.
async fn protect(State(app): State<App>, request: Request, next: Next) -> Response {
    let origin = request.headers().get(header::ORIGIN);
    let same = origin.is_some_and(|o| o.as_bytes() == app.0.origin.as_bytes());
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
        Redirect::to("/login").into_response()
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

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    failed: bool,
}

async fn login_page() -> Result<Html<String>> {
    Ok(Html(LoginPage { failed: false }.render()?))
}

#[derive(Deserialize)]
struct Login {
    password: String,
}

async fn login(State(app): State<App>, Form(form): Form<Login>) -> Result<Response> {
    let password = form.password.as_bytes();
    if hmac::verify(&app.0.key, password, app.0.password.as_ref()).is_err() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let page = Html(LoginPage { failed: true }.render()?);
        return Ok((StatusCode::UNAUTHORIZED, page).into_response());
    }
    let cookie = format!(
        "{COOKIE}={}; Path=/; Max-Age={}; Secure; HttpOnly; SameSite=Strict",
        session(&app, now() + SESSION.as_secs()),
        SESSION.as_secs()
    );
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response())
}

#[derive(sqlx::FromRow)]
struct Device {
    id: i64,
    site: String,
    approved: bool,
    hostname: String,
    model: String,
    openwrt_release: String,
    openwrt_target: String,
    agent_version: String,
    fingerprint: String,
    silent_secs: i64,
    #[sqlx(skip)]
    online: bool,
}

impl Device {
    fn last_seen(&self) -> String {
        match self.silent_secs {
            ..120 => "just now".into(),
            s @ ..7200 => format!("{} minutes ago", s / 60),
            s @ ..172_800 => format!("{} hours ago", s / 3600),
            s => format!("{} days ago", s / 86400),
        }
    }

    /// Older releases let anyone who reaches the web interface become root
    /// (GHSA-788h-w5m4-j5xv).
    fn vulnerable(&self) -> bool {
        const FIXED: [u32; 3] = [25, 12, 7];
        let parts: Option<Vec<u32>> = self
            .openwrt_release
            .split('.')
            .map(|p| p.parse().ok())
            .collect();
        // Snapshots and release candidates do not parse, and we cannot tell.
        parts.is_some_and(|p| p.as_slice() < FIXED.as_slice())
    }
}

async fn load_devices(app: &App) -> Result<Vec<Device>> {
    let mut devices: Vec<Device> = sqlx::query_as(
        "SELECT device.id, site.name AS site, approved, hostname, model, openwrt_release,
         openwrt_target, agent_version,
         left(encode(sha256(public_key), 'hex'), 16) AS fingerprint,
         extract(epoch FROM now() - last_seen)::bigint AS silent_secs
         FROM device JOIN site ON site.id = device.site_id
         ORDER BY approved, site.name, hostname, device.id",
    )
    .fetch_all(&app.0.db)
    .await?;
    for device in &mut devices {
        device.online = app.0.online.contains(device.id);
    }
    Ok(devices)
}

#[derive(Template)]
#[template(path = "devices.html")]
struct DevicesFragment {
    devices: Vec<Device>,
}

async fn devices(State(app): State<App>) -> Result<Html<String>> {
    let devices = load_devices(&app).await?;
    Ok(Html(DevicesFragment { devices }.render()?))
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage {
    devices: Vec<Device>,
    sites: Vec<(i64, String)>,
}

async fn index(State(app): State<App>) -> Result<Html<String>> {
    let sites = sqlx::query_as("SELECT id, name FROM site ORDER BY name")
        .fetch_all(&app.0.db)
        .await?;
    let devices = load_devices(&app).await?;
    Ok(Html(IndexPage { devices, sites }.render()?))
}

async fn approve(State(app): State<App>, Path(id): Path<i64>) -> Result<Redirect> {
    sqlx::query("UPDATE device SET approved = true WHERE id = $1")
        .bind(id)
        .execute(&app.0.db)
        .await?;
    app.0.online.send(id, Event::Approved);
    Ok(Redirect::to("/"))
}

async fn remove(State(app): State<App>, Path(id): Path<i64>) -> Result<Redirect> {
    sqlx::query("DELETE FROM device WHERE id = $1")
        .bind(id)
        .execute(&app.0.db)
        .await?;
    app.0.online.disconnect(id);
    Ok(Redirect::to("/"))
}

#[derive(Deserialize)]
struct NewSite {
    name: String,
}

async fn add_site(State(app): State<App>, Form(form): Form<NewSite>) -> Result<Redirect> {
    let name = form.name.trim();
    if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
        return Err(Error::BadRequest("A site name has 1 to 64 characters"));
    }
    // There is one org until org management exists.
    sqlx::query("INSERT INTO site (org_id, name) SELECT id, $1 FROM org ON CONFLICT DO NOTHING")
        .bind(name)
        .execute(&app.0.db)
        .await?;
    Ok(Redirect::to("/"))
}

#[derive(Template)]
#[template(path = "token.html")]
struct TokenPage {
    site: String,
    token: String,
    host: String,
}

async fn add_token(State(app): State<App>, Path(site): Path<i64>) -> Result<Html<String>> {
    let token = hex(&random::<20>());
    let hash = digest::digest(&digest::SHA256, token.as_bytes());
    sqlx::query("DELETE FROM enrollment_token WHERE expires_at < now()")
        .execute(&app.0.db)
        .await?;
    let name: Option<String> = sqlx::query_scalar(
        "WITH added AS (
             INSERT INTO enrollment_token (sha256, org_id, site_id, expires_at)
             SELECT $1, org_id, id, now() + interval '1 hour' FROM site WHERE id = $2
             RETURNING site_id
         )
         SELECT name FROM site JOIN added ON added.site_id = site.id",
    )
    .bind(hash.as_ref())
    .bind(site)
    .fetch_optional(&app.0.db)
    .await?;
    let page = TokenPage {
        site: name.ok_or(Error::BadRequest("This site does not exist"))?,
        token,
        host: app.0.origin.trim_start_matches("https://").into(),
    };
    Ok(Html(page.render()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_releases_with_the_uhttpd_hole() {
        let vulnerable = |release: &str| {
            let device = Device {
                id: 0,
                site: String::new(),
                approved: true,
                hostname: String::new(),
                model: String::new(),
                openwrt_release: release.into(),
                openwrt_target: String::new(),
                agent_version: String::new(),
                fingerprint: String::new(),
                silent_secs: 0,
                online: false,
            };
            device.vulnerable()
        };
        assert!(vulnerable("24.10.8") && vulnerable("25.12.6"));
        assert!(!vulnerable("25.12.7") && !vulnerable("26.1.0"));
        assert!(!vulnerable("SNAPSHOT") && !vulnerable(""));
    }
}
