//! Who is asking, and for which org.
//!
//! People log in with Google or another provider, or with one password without any.
//! Programs use API keys. Each request is about one org, and what it names has
//! to belong to that org: handlers get ids only as [`SiteId`] and [`DeviceId`],
//! which check it.

use crate::http::{Body, Error, Proto, Result, forbid, missing, refuse};
use crate::{App, hex, random};
use axum::Extension;
use axum::extract::{FromRequestParts, RawPathParams, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{AppendHeaders, IntoResponse, Response};
use openwrt_mgmt_proto::portal::{
    Invitation, LoginMethod, LoginRequest, LogoutRequest, Membership, Role, Session,
};
use ring::{digest, hmac};
use std::time::Duration;

const COOKIE: &str = "__Host-session";
const SESSION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Makes leaked keys easy to find.
const KEY_PREFIX: &str = "owm_";

/// Someone who proved who they are.
#[derive(Clone)]
pub struct Actor {
    pub account: Option<i64>,
    pub name: String,
    /// May manage all orgs. Comes from the server's settings, not the database.
    pub operator: bool,
    /// The org and role of an API key.
    key: Option<(i64, Role)>,
}

/// What an actor may do in the org the request is about.
#[derive(Clone)]
pub struct Access {
    pub org: i64,
    pub role: Role,
    pub actor: Actor,
}

impl Access {
    /// Whether they may know and decide who has access. Never an API key, or a
    /// leaked one could make itself permanent.
    pub fn is_admin(&self) -> bool {
        self.actor.key.is_none() && self.role == Role::Admin
    }

    #[cfg(test)]
    pub fn for_tests(org: i64) -> Self {
        let actor = Actor {
            account: None,
            name: "admin".into(),
            operator: true,
            key: None,
        };
        let role = Role::Admin;
        Self { org, role, actor }
    }
}

pub fn hash(secret: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, secret.as_bytes())
        .as_ref()
        .into()
}

pub fn role_name(role: Role) -> Option<&'static str> {
    match role {
        Role::Unspecified => None,
        Role::Viewer => Some("viewer"),
        Role::Editor => Some("editor"),
        Role::Admin => Some("admin"),
    }
}

pub fn parse_role(name: &str) -> Role {
    match name {
        "viewer" => Role::Viewer,
        "editor" => Role::Editor,
        "admin" => Role::Admin,
        _ => Role::Unspecified,
    }
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let all = headers.get_all(header::COOKIE).iter();
    all.filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split("; "))
        .find_map(|c| c.strip_prefix(name)?.strip_prefix('='))
}

async fn identify(app: &App, headers: &HeaderMap) -> Result<Option<Actor>> {
    // An API key counts alone, so that a browser's cookie cannot help it.
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let key = value.to_str().ok().and_then(|v| v.strip_prefix("Bearer "));
        return match key {
            Some(key) => identify_key(app, key).await,
            None => Ok(None),
        };
    }
    let Some(token) = cookie(headers, COOKIE) else {
        return Ok(None);
    };
    type Found = Option<(Option<i64>, String, Option<String>, String)>;
    let session: Found = sqlx::query_as(
        "SELECT account_id, coalesce(google_id, ''), email,
             coalesce(email, nullif(name, ''), 'Someone') FROM session
         LEFT JOIN account ON account.id = account_id WHERE sha256 = $1 AND expires_at > now()",
    )
    .bind(session_hash(app, token))
    .fetch_optional(&app.0.db)
    .await?;
    let provider = app.0.provider.as_ref();
    Ok(match session {
        Some((Some(account), key, email, name)) if provider.is_some_and(|p| p.knows(&key)) => {
            Some(Actor {
                account: Some(account),
                operator: email.is_some_and(|e| app.0.admin_emails.contains(&e)),
                name,
                key: None,
            })
        }
        Some((None, ..)) if provider.is_none() => Some(Actor {
            account: None,
            name: "admin".into(),
            operator: true,
            key: None,
        }),
        // From before the way to log in was changed.
        _ => None,
    })
}

async fn identify_key(app: &App, key: &str) -> Result<Option<Actor>> {
    let found: Option<(i64, i64, String, String)> = sqlx::query_as(
        "SELECT id, org_id, name, role FROM api_key
         WHERE sha256 = $1 AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(hash(key))
    .fetch_optional(&app.0.db)
    .await?;
    let Some((id, org, name, role)) = found else {
        return Ok(None);
    };
    sqlx::query(
        "UPDATE api_key SET last_used = now() WHERE id = $1
         AND (last_used IS NULL OR last_used < now() - interval '1 minute')",
    )
    .bind(id)
    .execute(&app.0.db)
    .await?;
    Ok(Some(Actor {
        account: None,
        name: format!("API key {name}"),
        operator: false,
        key: Some((org, parse_role(&role))),
    }))
}

/// The orgs someone can work with, and as what.
async fn memberships(app: &App, actor: &Actor) -> Result<Vec<(i64, String, Role)>> {
    if let Some((org, role)) = actor.key {
        let name = sqlx::query_scalar("SELECT name FROM org WHERE id = $1")
            .bind(org)
            .fetch_one(&app.0.db)
            .await?;
        return Ok(vec![(org, name, role)]);
    }
    let rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT org.id, org.name, CASE WHEN $2 THEN 'admin' ELSE role END FROM org
         LEFT JOIN member ON org_id = org.id AND account_id = $1
         WHERE $2 OR role IS NOT NULL ORDER BY org.name, org.id",
    )
    .bind(actor.account)
    .bind(actor.operator)
    .fetch_all(&app.0.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, role)| (id, name, parse_role(&role)))
        .collect())
}

pub async fn require_login(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> Result<Response> {
    let actor = identify(&app, request.headers()).await?;
    let actor =
        actor.ok_or_else(|| Error::Refused(StatusCode::UNAUTHORIZED, "Log in first".into()))?;
    request.extensions_mut().insert(actor);
    Ok(next.run(request).await)
}

/// Finds out which org this is about, from the header `Org` or because there is
/// only one. Inside of `require_login`.
pub async fn require_org(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    mut request: Request,
    next: Next,
) -> Result<Response> {
    let wanted = match request.headers().get("org") {
        Some(id) => {
            let id = id.to_str().ok().and_then(|id| id.parse::<i64>().ok());
            Some(id.ok_or_else(|| refuse("The header Org is the id of an organization"))?)
        }
        None => None,
    };
    let orgs = memberships(&app, &actor).await?;
    let found = match (wanted, orgs.as_slice()) {
        (Some(id), _) => orgs.iter().find(|(org, ..)| *org == id),
        (None, [only]) => Some(only),
        (None, []) => None,
        (None, _) => return Err(refuse("Choose an organization with the header Org")),
    };
    let &(org, _, role) = found.ok_or_else(|| forbid("You have no access to this organization"))?;
    if !request.method().is_safe() && role < Role::Editor {
        return Err(forbid("You can look at everything here, but not change it"));
    }
    (request.extensions_mut()).insert(Access { org, role, actor });
    Ok(next.run(request).await)
}

fn access(parts: &Parts) -> Result<&Access> {
    let found = parts.extensions.get();
    found.ok_or_else(|| Error::Internal("a route without require_org".into()))
}

/// Someone who may decide who has access.
pub struct OrgAdmin(pub Access);

impl FromRequestParts<App> for OrgAdmin {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &App) -> Result<Self> {
        let access = access(parts)?;
        if !access.is_admin() {
            return Err(forbid("Only admins of the organization can do this"));
        }
        Ok(Self(access.clone()))
    }
}

/// Someone who may manage all orgs.
pub struct Operator;

impl FromRequestParts<App> for Operator {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &App) -> Result<Self> {
        let actor: Option<&Actor> = parts.extensions.get();
        if !actor.is_some_and(|a| a.operator) {
            return Err(forbid("Only admins of this server can do this"));
        }
        Ok(Self)
    }
}

/// A site of the org the request is about.
pub struct SiteId(pub i64);

/// A blueprint of the org the request is about.
pub struct BlueprintId(pub i64);

/// A router of the org the request is about.
pub struct DeviceId(pub i64);

impl FromRequestParts<App> for SiteId {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let query = "SELECT id FROM site WHERE id = $1 AND org_id = $2";
        Ok(Self(owned(parts, app, query, "site").await?))
    }
}

impl FromRequestParts<App> for BlueprintId {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let query = "SELECT id FROM blueprint WHERE id = $1 AND org_id = $2";
        Ok(Self(owned(parts, app, query, "blueprint").await?))
    }
}

impl FromRequestParts<App> for DeviceId {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let query = "SELECT id FROM device WHERE id = $1 AND org_id = $2";
        Ok(Self(owned(parts, app, query, "router").await?))
    }
}

/// The path parameter `id`, if it is something of this org.
async fn owned(parts: &mut Parts, app: &App, query: &'static str, what: &str) -> Result<i64> {
    let params = RawPathParams::from_request_parts(parts, app).await?;
    let id = params.iter().find(|(name, _)| *name == "id");
    let id: Option<i64> = id.and_then(|(_, id)| id.parse().ok());
    let found: Option<i64> = sqlx::query_scalar(query)
        .bind(id)
        .bind(access(parts)?.org)
        .fetch_optional(&app.0.db)
        .await?;
    found.ok_or_else(|| missing(what))
}

/// Without a provider, sessions end when the password changes.
fn session_hash(app: &App, token: &str) -> Vec<u8> {
    match (&app.0.provider, &app.0.session_salt) {
        (None, Some(salt)) => hash(&format!("{token} {salt}")),
        _ => hash(token),
    }
}

/// Creates a session. Returns the header that hands it to the browser.
pub async fn start_session(app: &App, account: Option<i64>) -> Result<String> {
    let token = hex(&random::<32>());
    sqlx::query(
        "INSERT INTO session (sha256, account_id, expires_at)
         VALUES ($1, $2, now() + make_interval(secs => $3))",
    )
    .bind(session_hash(app, &token))
    .bind(account)
    .bind(SESSION.as_secs_f64())
    .execute(&app.0.db)
    .await?;
    Ok(set_cookie(COOKIE, &token, SESSION, "Strict"))
}

pub fn set_cookie(name: &str, value: &str, age: Duration, same_site: &str) -> String {
    let age = age.as_secs();
    format!("{name}={value}; Path=/; Max-Age={age}; Secure; HttpOnly; SameSite={same_site}")
}

/// POST /api/login
pub async fn login(
    State(app): State<App>,
    Body(request): Body<LoginRequest>,
) -> Result<impl IntoResponse> {
    if let Some(provider) = &app.0.provider {
        return Err(refuse(format!("Log in with {}", provider.name)));
    }
    let password = app.0.password.as_ref();
    let password = password.ok_or_else(|| refuse("There is no password"))?;
    if hmac::verify(&app.0.key, request.password.as_bytes(), password.as_ref()).is_err() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        return Err(Error::Refused(
            StatusCode::UNAUTHORIZED,
            "Wrong password".into(),
        ));
    }
    let cookie = start_session(&app, None).await?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]))
}

/// POST /api/logout
pub async fn logout(
    State(app): State<App>,
    headers: HeaderMap,
    Body(request): Body<LogoutRequest>,
) -> Result<impl IntoResponse> {
    if let Some(token) = cookie(&headers, COOKIE) {
        // Sessions without an account are those of the password.
        sqlx::query(
            "DELETE FROM session USING session mine
             WHERE mine.sha256 = $1 AND mine.expires_at > now() AND (session.sha256 = $1
                 OR $2 AND session.account_id IS NOT DISTINCT FROM mine.account_id)",
        )
        .bind(session_hash(&app, token))
        .bind(request.everywhere)
        .execute(&app.0.db)
        .await?;
    }
    let gone = set_cookie(COOKIE, "", Duration::ZERO, "Strict");
    Ok((
        StatusCode::NO_CONTENT,
        AppendHeaders([(header::SET_COOKIE, gone)]),
    ))
}

/// GET /api/session, also for those who are not logged in.
pub async fn session(State(app): State<App>, headers: HeaderMap) -> Result<Proto<Session>> {
    let provider = app.0.provider.as_ref();
    let method = match provider {
        Some(provider) if provider.is_google() => LoginMethod::Google,
        Some(_) => LoginMethod::Provider,
        None => LoginMethod::Password,
    };
    let mut session = Session {
        method: method.into(),
        provider: provider.map(|p| p.name.clone()).unwrap_or_default(),
        ..Default::default()
    };
    if let Some(actor) = identify(&app, &headers).await? {
        let orgs = memberships(&app, &actor).await?.into_iter();
        session.orgs = orgs
            .map(|(id, name, role)| Membership {
                id,
                name,
                role: role.into(),
            })
            .collect();
        // Only after a login since then, which proves that the address is theirs.
        let invitations: Vec<(i64, String)> = sqlx::query_as(
            "SELECT invitation.id, org.name FROM invitation JOIN org ON org.id = org_id
             JOIN account ON account.email = invitation.email AND last_login > created_at
             WHERE account.id = $1 ORDER BY org.name",
        )
        .bind(actor.account)
        .fetch_all(&app.0.db)
        .await?;
        session.invitations = (invitations.into_iter())
            .map(|(id, org)| Invitation {
                id,
                org,
                ..Default::default()
            })
            .collect();
        session.user = actor.name;
        session.operator = actor.operator;
    }
    Ok(Proto(session))
}

pub fn new_key() -> String {
    format!("{KEY_PREFIX}{}", hex(&random::<24>()))
}
