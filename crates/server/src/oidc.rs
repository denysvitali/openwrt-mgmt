//! Logging in with Google or another provider: OpenID Connect with the
//! authorization code flow and PKCE.
//!
//! The server asks the provider for the token itself, so it does not need to
//! check its signature (OpenID Connect Core, 3.1.3.7).

use crate::auth::{cookie, hash, set_cookie, start_session};
use crate::events::{self, About};
use crate::http::Result;
use crate::{App, hex, orgs, random};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use base64::Engine;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use openwrt_mgmt_proto::portal::EventKind;
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GOOGLE: &str = "https://accounts.google.com";
/// Holds the secret that ties the answer to this browser.
const COOKIE: &str = "__Host-login";
const LOGIN_TIME: Duration = Duration::from_secs(10 * 60);
/// How long to rely on what a provider says about itself.
const DISCOVERY_AGE: Duration = Duration::from_secs(60 * 60);

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Who says who someone is.
#[derive(Clone)]
pub struct Provider {
    /// Without `https://` only for tests.
    pub issuer: String,
    /// What the portal calls it.
    pub name: String,
    pub client_id: String,
    pub client_secret: String,
    /// Addresses are right even if the provider does not say that it checked them.
    pub trust_emails: bool,
    /// Otherwise, the provider is asked.
    pub endpoints: Option<Endpoints>,
    discovered: Arc<Mutex<Option<(Instant, Endpoints)>>>,
}

/// Where a provider can be reached, in the names of OpenID Connect Discovery.
#[derive(Clone, Deserialize)]
pub struct Endpoints {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: Option<String>,
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

impl Provider {
    pub fn google(client_id: String, client_secret: String) -> Self {
        Self {
            issuer: GOOGLE.into(),
            name: "Google".into(),
            client_id,
            client_secret,
            trust_emails: false,
            endpoints: Some(Endpoints {
                issuer: GOOGLE.into(),
                authorization_endpoint: format!("{GOOGLE}/o/oauth2/v2/auth"),
                token_endpoint: "https://oauth2.googleapis.com/token".into(),
                userinfo_endpoint: None,
                token_endpoint_auth_methods_supported: Some(vec!["client_secret_post".into()]),
            }),
            discovered: Default::default(),
        }
    }

    /// Any other one, which has to support discovery.
    pub fn new(
        issuer: String,
        client_id: String,
        client_secret: String,
    ) -> std::result::Result<Self, String> {
        let host = issuer.strip_prefix("https://").unwrap_or_default();
        let host = host.split('/').next().unwrap_or_default();
        if host.is_empty() || issuer.contains([' ', '?', '#']) {
            return Err("the issuer is an https:// address without parameters".into());
        }
        Ok(Self {
            name: host.into(),
            issuer,
            client_id,
            client_secret,
            trust_emails: false,
            endpoints: None,
            discovered: Default::default(),
        })
    }

    pub fn is_google(&self) -> bool {
        same_issuer(&self.issuer, GOOGLE)
    }

    fn callback(&self) -> &'static str {
        // As in the OAuth clients that people have set up.
        match self.endpoints {
            Some(_) => "/api/login/google/callback",
            None => "/api/login/oidc/callback",
        }
    }

    /// How the database knows someone. An id only means something together with
    /// the issuer. The column is called `google_id`, as there was only Google.
    fn account_key(&self, endpoints: &Endpoints, subject: &str) -> String {
        match self.is_google() {
            true => subject.into(),
            false => format!("{} {subject}", endpoints.issuer),
        }
    }

    /// Whether an account is from here, or from another provider before this one.
    pub fn knows(&self, account_key: &str) -> bool {
        match account_key.split_once(' ') {
            Some((issuer, _)) => !self.is_google() && same_issuer(issuer, &self.issuer),
            None => self.is_google(),
        }
    }

    /// Asks the provider, if that was a while ago.
    fn discover(&self) -> std::result::Result<Endpoints, BoxError> {
        if let Some(endpoints) = &self.endpoints {
            return Ok(endpoints.clone());
        }
        let known = self.discovered.lock().unwrap().clone();
        if let Some((at, endpoints)) = known
            && at.elapsed() < DISCOVERY_AGE
        {
            return Ok(endpoints);
        }
        let issuer = self.issuer.trim_end_matches('/');
        let url = format!("{issuer}/.well-known/openid-configuration");
        let body = client().get(&url).call()?.body_mut().read_to_string()?;
        let found: Endpoints = serde_json::from_str(&body)?;
        // Or one provider could speak for another.
        if !same_issuer(&found.issuer, &self.issuer) {
            return Err(format!("{url} is about {}", found.issuer).into());
        }
        let is_safe = |url: &String| url.starts_with("https://") || issuer.starts_with("http://");
        let endpoints = [&found.authorization_endpoint, &found.token_endpoint];
        if !(endpoints.into_iter().chain(&found.userinfo_endpoint)).all(is_safe) {
            return Err("the provider has an address without https://".into());
        }
        *self.discovered.lock().unwrap() = Some((Instant::now(), found.clone()));
        Ok(found)
    }
}

/// People leave out the slash at the end.
fn same_issuer(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn client() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .build()
        .into()
}

/// Different values from one secret, none of which gives away the others.
fn derive(secret: &str, what: &str) -> String {
    hex(&hash(&format!("{what} {secret}")))
}

/// GET /api/login/oidc
pub async fn start(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    let Some(provider) = app.0.provider.clone() else {
        return Ok(Redirect::to("/").into_response());
    };
    let failed = || Ok(Redirect::to("/?login=failed").into_response());
    // Anyone can get this far, and it may have to ask the provider.
    let Ok(_permit) = app.0.provider_requests.try_acquire() else {
        return failed();
    };
    let redirect_uri = redirect_uri(&app, &provider, &headers);
    let client_id = provider.client_id.clone();
    let is_google = provider.is_google();
    let found = tokio::task::spawn_blocking(move || provider.discover()).await?;
    let login = match found {
        Ok(endpoints) => endpoints.authorization_endpoint,
        Err(e) => {
            tracing::error!("cannot reach the login provider: {e}");
            return failed();
        }
    };
    let secret = hex(&random::<32>());
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(hash(&derive(&secret, "verifier")));
    let mut query = form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email profile")
        .append_pair("state", &derive(&secret, "state"))
        .append_pair("nonce", &derive(&secret, "nonce"))
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    if is_google {
        // Others may refuse what they do not know.
        query.append_pair("prompt", "select_account");
    }
    let separator = if login.contains('?') { '&' } else { '?' };
    let url = format!("{login}{separator}{}", query.finish());
    // Not Strict: the provider sends the browser back here.
    let cookie = set_cookie(COOKIE, &secret, LOGIN_TIME, "Lax");
    let headers = AppendHeaders([(header::SET_COOKIE, cookie)]);
    Ok((headers, Redirect::to(&url)).into_response())
}

/// The address the browser uses, if it is one of ours.
fn redirect_uri(app: &App, provider: &Provider, headers: &HeaderMap) -> String {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let internal = app.0.internal_origin.as_deref();
    let internal = internal.filter(|o| o.strip_prefix("https://") == host);
    let origin = internal.unwrap_or(&app.0.origin);
    format!("{origin}{}", provider.callback())
}

#[derive(Deserialize)]
pub struct Answer {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
}

/// GET /api/login/oidc/callback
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
    let Some(provider) = app.0.provider.clone() else {
        return Ok(sorry("failed"));
    };
    let secret = cookie(&headers, COOKIE).unwrap_or_default();
    if secret.is_empty() || answer.code.is_empty() || answer.state != derive(secret, "state") {
        return Ok(sorry("failed"));
    }
    // Anyone can get this far, and each request waits for the provider.
    let Ok(_permit) = app.0.provider_requests.try_acquire() else {
        return Ok(sorry("failed"));
    };
    let verifier = derive(secret, "verifier");
    let nonce = derive(secret, "nonce");
    let redirect_uri = redirect_uri(&app, &provider, &headers);
    let code = answer.code;
    let person = tokio::task::spawn_blocking(move || {
        provider.identify(&code, &verifier, &redirect_uri, &nonce)
    });
    let person = match person.await? {
        Ok(person) => person,
        Err(e) => {
            tracing::error!("login failed: {e}");
            return Ok(sorry("failed"));
        }
    };
    let Some(account) = find_account(&app, &person).await? else {
        tracing::info!("someone without access tried to log in");
        return Ok(sorry("refused"));
    };
    let session = start_session(&app, Some(account)).await?;
    let cookies = AppendHeaders([gone, (header::SET_COOKIE, session)]);
    Ok((cookies, Redirect::to("/")).into_response())
}

/// Someone the provider vouches for.
struct Person {
    account_key: String,
    email: String,
    name: String,
}

/// What the token says about someone.
#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    azp: Option<String>,
    exp: u64,
    nonce: String,
    #[serde(flatten)]
    profile: Profile,
}

/// Some providers only tell the rest of it when asked with the token.
#[derive(Deserialize)]
struct Profile {
    sub: String,
    #[serde(default)]
    email: String,
    /// Some send it as text.
    #[serde(default)]
    email_verified: serde_json::Value,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Claims {
    fn check(
        &self,
        issuer: &str,
        client_id: &str,
        nonce: &str,
    ) -> std::result::Result<(), &'static str> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(u64::MAX, |t| t.as_secs());
        // Google leaves out the scheme at times.
        if self.iss != issuer && !(issuer == GOOGLE && self.iss == "accounts.google.com") {
            return Err("from another provider");
        }
        let is_ours = match &self.aud {
            Audience::One(one) => one == client_id,
            Audience::Many(all) => {
                all.iter().any(|a| a == client_id)
                    && (all.len() == 1 || self.azp.as_deref() == Some(client_id))
            }
        };
        if !is_ours {
            return Err("meant for another application");
        }
        if self.exp <= now {
            return Err("expired");
        }
        if self.nonce != nonce {
            return Err("for another login");
        }
        Ok(())
    }
}

impl Provider {
    /// Exchanges the code of a login for who that is.
    fn identify(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        nonce: &str,
    ) -> std::result::Result<Person, BoxError> {
        #[derive(Deserialize)]
        struct Tokens {
            id_token: String,
            #[serde(default)]
            access_token: String,
        }
        let endpoints = self.discover()?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ];
        let mut request = client().post(&endpoints.token_endpoint);
        // What every provider has to support, unless it says otherwise.
        let methods = endpoints.token_endpoint_auth_methods_supported.as_ref();
        if methods.is_none_or(|m| m.iter().any(|m| m == "client_secret_basic")) {
            let encode = |text: &str| -> String {
                form_urlencoded::byte_serialize(text.as_bytes()).collect()
            };
            let login = [&self.client_id, &self.client_secret].map(|text| encode(text));
            let login = BASE64_STANDARD.encode(login.join(":"));
            request = request.header(header::AUTHORIZATION, format!("Basic {login}"));
        } else {
            form.push(("client_id", &self.client_id));
            form.push(("client_secret", &self.client_secret));
        }
        let body = request.send_form(form)?.body_mut().read_to_string()?;
        let tokens: Tokens = serde_json::from_str(&body)?;
        let payload = tokens.id_token.split('.').nth(1).ok_or("not a token")?;
        let payload = BASE64_URL_SAFE_NO_PAD.decode(payload)?;
        let claims: Claims = serde_json::from_slice(&payload)?;
        claims.check(&endpoints.issuer, &self.client_id, nonce)?;

        let mut profile = claims.profile;
        if profile.email.is_empty()
            && let Some(url) = &endpoints.userinfo_endpoint
        {
            let token = format!("Bearer {}", tokens.access_token);
            let request = client().get(url).header(header::AUTHORIZATION, token);
            let body = request.call()?.body_mut().read_to_string()?;
            let more: Profile = serde_json::from_str(&body)?;
            if more.sub != profile.sub {
                return Err("the provider answered about someone else".into());
            }
            profile = more;
        }
        let Profile { sub, email, .. } = &profile;
        // The database could not take a longer one.
        if sub.is_empty() || sub.len() > 255 {
            return Err("the provider sent no usable id".into());
        }
        if !email.contains('@') {
            return Err("the provider did not send an email address".into());
        }
        let verified = &profile.email_verified;
        if !(self.trust_emails || *verified == true || *verified == "true") {
            return Err(
                "the provider does not say that it checked the email address, \
                        see OIDC_TRUST_EMAILS"
                    .into(),
            );
        }
        Ok(Person {
            account_key: self.account_key(&endpoints, sub),
            email: profile.email,
            name: profile.name,
        })
    }
}

/// The account of this person, if they are allowed in.
async fn find_account(app: &App, person: &Person) -> Result<Option<i64>> {
    let email = person.email.trim().to_lowercase();
    let name: String = person.name.chars().take(100).collect();
    let operator = app.0.admin_emails.contains(&email);
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    // The address has a new owner. The old one keeps their orgs, but nothing
    // that comes with the address.
    sqlx::query("UPDATE account SET email = NULL WHERE email = $1 AND google_id <> $2")
        .bind(&email)
        .bind(&person.account_key)
        .execute(&mut *tx)
        .await?;
    let account: i64 = sqlx::query_scalar(
        "INSERT INTO account (google_id, email, name, last_login) VALUES ($1, $2, $3, now())
         ON CONFLICT (google_id) DO UPDATE SET email = $2, name = $3, last_login = now()
         RETURNING id",
    )
    .bind(&person.account_key)
    .bind(&email)
    .bind(&name)
    .fetch_one(&mut *tx)
    .await?;
    let has_org: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM member WHERE account_id = $1)
             OR EXISTS (SELECT FROM site_member WHERE account_id = $1)",
    )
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
            let query = "SELECT id FROM invitation WHERE email = $1 ORDER BY id";
            let invitations: Vec<i64> = sqlx::query_scalar(query)
                .bind(&email)
                .fetch_all(&mut *tx)
                .await?;
            let mut joined = Vec::new();
            for id in invitations {
                joined.extend(orgs::join(&mut tx, id, account).await?);
            }
            joined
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
