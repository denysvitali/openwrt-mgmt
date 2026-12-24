//! Sign in with Google: OpenID Connect with the authorization code flow and PKCE.
//!
//! The server asks Google for the token itself, so it does not need to check
//! its signature (OpenID Connect Core, 3.1.3.7). This is the only connection
//! the server makes besides the one to its database.

use crate::auth::{cookie, hash, set_cookie, start_session};
use crate::events::{self, About};
use crate::http::Result;
use crate::{App, hex, random};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use openwrt_mgmt_proto::portal::EventKind;
use serde::Deserialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LOGIN: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const CALLBACK: &str = "/api/login/google/callback";
/// Holds the secret that ties the answer to this browser.
const COOKIE: &str = "__Host-login";
const LOGIN_TIME: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
pub struct Google {
    pub client_id: String,
    pub client_secret: String,
    /// Another address only for tests.
    pub token_url: String,
}

impl Google {
    pub fn new(client_id: String, client_secret: String) -> Self {
        Self {
            client_id,
            client_secret,
            token_url: TOKEN.into(),
        }
    }
}

/// Different values from one secret, none of which gives away the others.
fn derive(secret: &str, what: &str) -> String {
    hex(&hash(&format!("{what} {secret}")))
}

/// GET /api/login/google
pub async fn start(State(app): State<App>, headers: HeaderMap) -> Response {
    let Some(google) = &app.0.google else {
        return Redirect::to("/").into_response();
    };
    let secret = hex(&random::<32>());
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(hash(&derive(&secret, "verifier")));
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &google.client_id)
        .append_pair("redirect_uri", &redirect_uri(&app, &headers))
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email profile")
        .append_pair("state", &derive(&secret, "state"))
        .append_pair("nonce", &derive(&secret, "nonce"))
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("prompt", "select_account")
        .finish();
    // Not Strict: Google sends the browser back here.
    let cookie = set_cookie(COOKIE, &secret, LOGIN_TIME, "Lax");
    let headers = AppendHeaders([(header::SET_COOKIE, cookie)]);
    (headers, Redirect::to(&format!("{LOGIN}?{query}"))).into_response()
}

/// The address the browser uses, if it is one of ours.
fn redirect_uri(app: &App, headers: &HeaderMap) -> String {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let internal = app.0.internal_origin.as_deref();
    let internal = internal.filter(|o| o.strip_prefix("https://") == host);
    format!("{}{CALLBACK}", internal.unwrap_or(&app.0.origin))
}

#[derive(Deserialize)]
pub struct Answer {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
}

/// GET /api/login/google/callback
pub async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(answer): Query<Answer>,
) -> Result<Response> {
    let gone = (
        header::SET_COOKIE,
        set_cookie(COOKIE, "", Duration::ZERO, "Lax"),
    );
    // The portal explains it.
    let sorry = |why: &str| {
        let gone = AppendHeaders([gone.clone()]);
        (gone, Redirect::to(&format!("/?login={why}"))).into_response()
    };
    let Some(google) = app.0.google.clone() else {
        return Ok(sorry("failed"));
    };
    let secret = cookie(&headers, COOKIE).unwrap_or_default();
    if secret.is_empty() || answer.code.is_empty() || answer.state != derive(secret, "state") {
        return Ok(sorry("failed"));
    }
    // Anyone can get this far, and each request waits for Google.
    let Ok(_permit) = app.0.google_requests.try_acquire() else {
        return Ok(sorry("failed"));
    };
    let verifier = derive(secret, "verifier");
    let redirect_uri = redirect_uri(&app, &headers);
    let client_id = google.client_id.clone();
    let code = answer.code;
    let claims =
        tokio::task::spawn_blocking(move || exchange(&google, &code, &verifier, &redirect_uri));
    let claims = match claims.await? {
        Ok(claims) => claims,
        Err(e) => {
            tracing::error!("Google login failed: {e}");
            return Ok(sorry("failed"));
        }
    };
    if let Err(e) = claims.check(&client_id, &derive(secret, "nonce")) {
        tracing::warn!("Google login refused: {e}");
        return Ok(sorry("failed"));
    }
    let Some(account) = find_account(&app, &claims).await? else {
        tracing::info!("someone without access tried to log in");
        return Ok(sorry("refused"));
    };
    let session = start_session(&app, Some(account)).await?;
    let cookies = AppendHeaders([gone, (header::SET_COOKIE, session)]);
    Ok((cookies, Redirect::to("/")).into_response())
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    exp: u64,
    nonce: String,
    sub: String,
    email: String,
    #[serde(default)]
    email_verified: bool,
    #[serde(default)]
    name: String,
}

impl Claims {
    fn check(&self, client_id: &str, nonce: &str) -> std::result::Result<(), &'static str> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(u64::MAX, |t| t.as_secs());
        if !["https://accounts.google.com", "accounts.google.com"].contains(&self.iss.as_str()) {
            return Err("not from Google");
        }
        if self.aud != client_id {
            return Err("meant for another application");
        }
        if self.exp <= now {
            return Err("expired");
        }
        if self.nonce != nonce {
            return Err("for another login");
        }
        if !self.email_verified || self.sub.is_empty() {
            return Err("the address is not verified");
        }
        Ok(())
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn exchange(
    google: &Google,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> std::result::Result<Claims, BoxError> {
    #[derive(Deserialize)]
    struct Tokens {
        id_token: String,
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .build()
        .into();
    let body = agent
        .post(&google.token_url)
        .send_form([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &google.client_id),
            ("client_secret", &google.client_secret),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ])?
        .body_mut()
        .read_to_string()?;
    let tokens: Tokens = serde_json::from_str(&body)?;
    let payload = tokens.id_token.split('.').nth(1).ok_or("not a token")?;
    let payload = BASE64_URL_SAFE_NO_PAD.decode(payload)?;
    Ok(serde_json::from_slice(&payload)?)
}

/// The account of this person, if they are allowed in.
async fn find_account(app: &App, claims: &Claims) -> Result<Option<i64>> {
    let email = claims.email.trim().to_lowercase();
    let name: String = claims.name.chars().take(100).collect();
    let operator = app.0.admin_emails.contains(&email);
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    // The address has a new owner. The old one keeps their orgs, but nothing
    // that comes with the address.
    sqlx::query("UPDATE account SET email = NULL WHERE email = $1 AND google_id <> $2")
        .bind(&email)
        .bind(&claims.sub)
        .execute(&mut *tx)
        .await?;
    let account: i64 = sqlx::query_scalar(
        "INSERT INTO account (google_id, email, name, last_login) VALUES ($1, $2, $3, now())
         ON CONFLICT (google_id) DO UPDATE SET email = $2, name = $3, last_login = now()
         RETURNING id",
    )
    .bind(&claims.sub)
    .bind(&email)
    .bind(&name)
    .fetch_one(&mut *tx)
    .await?;
    let has_org: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM member WHERE account_id = $1)")
            .bind(account)
            .fetch_one(&mut *tx)
            .await?;
    if !has_org && !operator {
        let kind = match app.0.sign_ups {
            true => EventKind::OrgAdded,
            false => EventKind::MemberJoined,
        };
        let joined: Vec<i64> = if app.0.sign_ups {
            // Not the org of an invitation: it could be a stranger's who hopes
            // that this person takes it for their own.
            let org = if name.trim().is_empty() {
                &email
            } else {
                &name
            };
            sqlx::query_scalar(
                "WITH new AS (INSERT INTO org (name) VALUES ($2) RETURNING id)
                 INSERT INTO member (org_id, account_id, role) SELECT id, $1, 'admin' FROM new
                 RETURNING org_id",
            )
            .bind(account)
            .bind(crate::device::clean(org))
            .fetch_all(&mut *tx)
            .await?
        } else {
            // They are here because of the invitation, so there is no need to ask.
            sqlx::query_scalar(
                "WITH used AS (DELETE FROM invitation WHERE email = $2 RETURNING org_id, role)
                 INSERT INTO member (org_id, account_id, role) SELECT org_id, $1, role FROM used
                 RETURNING org_id",
            )
            .bind(account)
            .bind(&email)
            .fetch_all(&mut *tx)
            .await?
        };
        if joined.is_empty() {
            return Ok(None);
        }
        for org in joined {
            events::record(&mut tx, About::Org(org), kind, &email, "").await?;
        }
    }
    tx.commit().await?;
    Ok(Some(account))
}

/// Lets only one change at a time decide who has access to what. These are rare.
pub async fn lock_accounts(db: &mut sqlx::PgConnection) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(2)")
        .execute(db)
        .await?;
    Ok(())
}
