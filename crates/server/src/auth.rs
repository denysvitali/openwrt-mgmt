//! Who is asking, and for which org.
//!
//! People log in with Google or another provider, or with one password without any.
//! Programs use API keys. Each request is about one org, and what it names has
//! to belong to that org: handlers get ids only as [`SiteId`] and [`DeviceId`],
//! which check it.
//!
//! Some people only have access to some sites of an org. They are refused every
//! route that is not in [`FOR_SOME_SITES`], and the ids of everything else do not
//! exist for them.

use crate::http::{Body, Error, Proto, Result, forbid, missing, refuse};
use crate::{App, hex, random};
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, MatchedPath, RawPathParams, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{AppendHeaders, IntoResponse, Response};
use openwrt_mgmt_proto::portal::{
    Invitation, LoginMethod, LoginRequest, LogoutRequest, Membership, Role, Session, SiteRole,
};
use ring::{digest, hmac};
use std::collections::BTreeMap;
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

/// What people with access to only some sites may use, if they have the role for it
/// there. What is missing here is refused, so think of these before adding a route:
///
/// - Handlers have to take a [`SiteId`] or [`DeviceId`], or else keep to
///   [`Access::sites`]. That goes for other ids in the path or the body too.
/// - Neither the answer nor an error may say anything about other sites, not even
///   that there are any.
/// - No change may reach a router elsewhere, see `rollout::check_own`.
const FOR_SOME_SITES: [(Method, &str); 57] = [
    (Method::GET, "/api/overview"),
    (Method::GET, "/api/clients"),
    (Method::GET, "/api/events"),
    (Method::GET, "/api/outages/{hours}"),
    (Method::GET, "/api/tokens"),
    (Method::DELETE, "/api/tokens/{id}"),
    (Method::POST, "/api/apply"),
    (Method::GET, "/api/sites/{id}"),
    (Method::PUT, "/api/sites/{id}"),
    (Method::GET, "/api/sites/{id}/preview"),
    (Method::GET, "/api/sites/{id}/channels"),
    (Method::POST, "/api/sites/{id}/channels"),
    (Method::POST, "/api/sites/{id}/token"),
    (Method::PUT, "/api/sites/{id}/auto-update"),
    (Method::DELETE, "/api/sites/{id}/auto-update"),
    (Method::PUT, "/api/sites/{id}/rolling-updates"),
    (Method::DELETE, "/api/sites/{id}/rolling-updates"),
    (Method::PUT, "/api/sites/{id}/window"),
    (Method::DELETE, "/api/sites/{id}/window"),
    (Method::GET, "/api/sites/{id}/outages/{hours}"),
    (Method::GET, "/api/sites/{id}/daily"),
    (Method::GET, "/api/sites/{id}/traffic/{hours}"),
    (Method::GET, "/api/sites/{id}/clients/{mac}/metrics/{hours}"),
    (Method::GET, "/api/devices/{id}"),
    (Method::DELETE, "/api/devices/{id}"),
    (Method::POST, "/api/devices/{id}/approve"),
    (Method::PUT, "/api/devices/{id}/settings"),
    (Method::GET, "/api/devices/{id}/import"),
    (Method::POST, "/api/devices/{id}/import"),
    (Method::POST, "/api/devices/{id}/cancel"),
    (Method::POST, "/api/devices/{id}/update"),
    (Method::POST, "/api/devices/{id}/restart"),
    (Method::POST, "/api/devices/{id}/log"),
    (Method::POST, "/api/devices/{id}/scan"),
    (Method::POST, "/api/devices/{id}/openwrt"),
    (Method::POST, "/api/devices/{id}/openwrt/install"),
    (Method::GET, "/api/devices/{id}/metrics/{hours}"),
    (Method::GET, "/api/devices/{id}/daily"),
    (Method::GET, "/api/devices/{id}/events"),
    (Method::GET, "/api/devices/{id}/outages/{hours}"),
    (Method::POST, "/api/devices/{id}/clients/{mac}/disconnect"),
    (Method::GET, "/api/devices/{id}/revisions/{number}"),
    (Method::POST, "/api/devices/{id}/revisions/{number}/restore"),
    (Method::POST, "/api/devices/{id}/revisions/{number}/start"),
    (
        Method::POST,
        "/api/devices/{id}/revisions/{number}/continue",
    ),
    (Method::POST, "/api/devices/{id}/revisions/{number}/keep"),
    (Method::POST, "/api/devices/{id}/revisions/{number}/undo"),
    (Method::GET, "/api/devices/{id}/switches"),
    (Method::POST, "/api/devices/{id}/switches"),
    (Method::PUT, "/api/devices/{id}/switches/{switch}"),
    (Method::DELETE, "/api/devices/{id}/switches/{switch}"),
    (Method::GET, "/api/devices/{id}/switches/{switch}/changes"),
    (
        Method::GET,
        "/api/devices/{id}/switches/{switch}/metrics/{hours}",
    ),
    (Method::GET, "/api/devices/{id}/replace/{old}"),
    (Method::POST, "/api/devices/{id}/replace/{old}"),
    (Method::GET, "/api/devices/{id}/move/{site}"),
    (Method::POST, "/api/devices/{id}/move/{site}"),
];

/// Where a role counts.
#[derive(Clone)]
enum Scope {
    Org(Role),
    /// By site. Never empty.
    Sites(BTreeMap<i64, Role>),
}

const VIEW_ONLY: &str = "You can look at everything here, but not change it";

/// What an actor may do in the org the request is about.
#[derive(Clone)]
pub struct Access {
    pub org: i64,
    scope: Scope,
    pub actor: Actor,
}

impl Access {
    /// Whether they may know and decide who has access. Never an API key, or a
    /// leaked one could make itself permanent.
    pub fn is_admin(&self) -> bool {
        self.actor.key.is_none() && matches!(self.scope, Scope::Org(Role::Admin))
    }

    /// The only sites they may know about. `None` for all of the org.
    pub fn sites(&self) -> Option<Vec<i64>> {
        match &self.scope {
            Scope::Org(_) => None,
            Scope::Sites(roles) => Some(roles.keys().copied().collect()),
        }
    }

    /// Whether they may know about a site of the org.
    pub fn sees(&self, site: i64) -> bool {
        match &self.scope {
            Scope::Org(_) => true,
            Scope::Sites(roles) => roles.contains_key(&site),
        }
    }

    pub fn may_edit(&self, site: i64) -> bool {
        let role = match &self.scope {
            Scope::Org(role) => Some(role),
            Scope::Sites(roles) => roles.get(&site),
        };
        role.is_some_and(|role| *role >= Role::Editor)
    }

    /// For what is in a site of the org, or in none.
    pub fn check(&self, site: Option<i64>, change: bool, what: &str) -> Result<()> {
        let is_known = site.map_or(self.sites().is_none(), |site| self.sees(site));
        if !is_known {
            return Err(missing(what));
        }
        if change && !site.is_none_or(|site| self.may_edit(site)) {
            return Err(forbid(VIEW_ONLY));
        }
        Ok(())
    }

    /// For another router than the one in the path. Whether it is in the org is up to
    /// the caller.
    pub async fn check_device(&self, app: &App, id: i64, change: bool) -> Result<()> {
        if self.sites().is_none() {
            return Ok(());
        }
        let site: Option<i64> = sqlx::query_scalar("SELECT site_id FROM device WHERE id = $1")
            .bind(id)
            .fetch_optional(&app.0.db)
            .await?;
        self.check(site, change, "router")
    }

    #[cfg(test)]
    pub fn for_tests(org: i64) -> Self {
        let actor = Actor {
            account: None,
            name: "admin".into(),
            operator: true,
            key: None,
        };
        let scope = Scope::Org(Role::Admin);
        Self { org, scope, actor }
    }

    /// As an editor of one site.
    #[cfg(test)]
    pub fn for_tests_at(org: i64, site: i64) -> Self {
        Self {
            scope: Scope::Sites(BTreeMap::from([(site, Role::Editor)])),
            ..Self::for_tests(org)
        }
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
async fn memberships(app: &App, actor: &Actor) -> Result<Vec<(i64, String, Scope)>> {
    if let Some((org, role)) = actor.key {
        let name = sqlx::query_scalar("SELECT name FROM org WHERE id = $1")
            .bind(org)
            .fetch_one(&app.0.db)
            .await?;
        return Ok(vec![(org, name, Scope::Org(role))]);
    }
    type Found = (i64, String, Option<String>, Vec<i64>, Vec<String>);
    let rows: Vec<Found> = sqlx::query_as(
        "SELECT org.id, org.name, CASE WHEN $2 THEN 'admin' ELSE role END, sites, roles FROM org
         LEFT JOIN member ON org_id = org.id AND account_id = $1
         CROSS JOIN LATERAL (
             SELECT coalesce(array_agg(site_id), '{}') AS sites,
                 coalesce(array_agg(site_member.role), '{}') AS roles
             FROM site_member JOIN site ON site.id = site_id
             WHERE site_member.account_id = $1 AND site.org_id = org.id) limited
         WHERE $2 OR role IS NOT NULL OR sites <> '{}' ORDER BY org.name, org.id",
    )
    .bind(actor.account)
    .bind(actor.operator)
    .fetch_all(&app.0.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, role, sites, roles)| {
            let roles = roles.iter().map(|role| parse_role(role));
            let scope = match role {
                Some(role) => Scope::Org(parse_role(&role)),
                None => Scope::Sites(sites.into_iter().zip(roles).collect()),
            };
            (id, name, scope)
        })
        .collect())
}

pub async fn require_login(
    State(app): State<App>,
    request: Request,
    next: Next,
) -> std::result::Result<Response, Response> {
    // All of it comes first. Whoever sends it slowly would otherwise keep the access they
    // had when they began, for as long as they like.
    let (mut parts, body) = request.into_parts();
    let body = Request::from_parts(parts.clone(), body);
    let body = Bytes::from_request(body, &app).await;
    let body = body.map_err(IntoResponse::into_response)?;
    let actor = identify(&app, &parts.headers).await;
    let actor = actor.and_then(|actor| {
        actor.ok_or_else(|| Error::Refused(StatusCode::UNAUTHORIZED, "Log in first".into()))
    });
    let actor = actor.map_err(IntoResponse::into_response)?;
    parts.extensions.insert(actor);
    Ok(next.run(Request::from_parts(parts, body.into())).await)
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
    let (org, _, scope) = found.ok_or_else(|| forbid("You have no access to this organization"))?;
    let highest = match scope {
        Scope::Org(role) => *role,
        Scope::Sites(roles) => {
            let path = request.extensions().get().map(MatchedPath::as_str);
            let mut open = FOR_SOME_SITES.iter();
            if !open.any(|(method, known)| method == request.method() && path == Some(known)) {
                return Err(forbid(
                    "This takes access to the whole organization. Ask one of its admins.",
                ));
            }
            roles.values().max().copied().unwrap_or_default()
        }
    };
    if !request.method().is_safe() && highest < Role::Editor {
        return Err(forbid(VIEW_ONLY));
    }
    let (org, scope) = (*org, scope.clone());
    (request.extensions_mut()).insert(Access { org, scope, actor });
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
        let query = "SELECT id, id FROM site WHERE id = $1 AND org_id = $2";
        Ok(Self(owned(parts, app, query, "site").await?))
    }
}

impl FromRequestParts<App> for BlueprintId {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let query = "SELECT id, NULL::bigint FROM blueprint WHERE id = $1 AND org_id = $2";
        Ok(Self(owned(parts, app, query, "blueprint").await?))
    }
}

impl FromRequestParts<App> for DeviceId {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let query = "SELECT id, site_id FROM device WHERE id = $1 AND org_id = $2";
        Ok(Self(owned(parts, app, query, "router").await?))
    }
}

/// The path parameter `id`, if it is something of this org, and in a site where they
/// may do this. The query also says in which one it is.
async fn owned(parts: &mut Parts, app: &App, query: &'static str, what: &str) -> Result<i64> {
    let params = RawPathParams::from_request_parts(parts, app).await?;
    let id = params.iter().find(|(name, _)| *name == "id");
    let id: Option<i64> = id.and_then(|(_, id)| id.parse().ok());
    let access = access(parts)?;
    let found: Option<(i64, Option<i64>)> = sqlx::query_as(query)
        .bind(id)
        .bind(access.org)
        .fetch_optional(&app.0.db)
        .await?;
    let (id, site) = found.ok_or_else(|| missing(what))?;
    access.check(site, !parts.method.is_safe(), what)?;
    Ok(id)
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
            .map(|(id, name, scope)| {
                let (role, sites) = match scope {
                    Scope::Org(role) => (role, Vec::new()),
                    Scope::Sites(roles) => (Role::Unspecified, site_roles(roles)),
                };
                Membership {
                    id,
                    name,
                    role: role.into(),
                    sites,
                }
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

pub fn site_roles(roles: impl IntoIterator<Item = (i64, Role)>) -> Vec<SiteRole> {
    let role = |(site_id, role): (i64, Role)| SiteRole {
        site_id,
        role: role.into(),
    };
    roles.into_iter().map(role).collect()
}

pub fn new_key() -> String {
    format!("{KEY_PREFIX}{}", hex(&random::<24>()))
}
