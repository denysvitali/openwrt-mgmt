//! The portal and the endpoint routers connect to.
//!
//! Runs as a single instance: which routers are online is kept in memory.

mod alerts;
mod auth;
mod awaited;
mod backup;
mod blueprint;
mod cables;
mod channel_plan;
mod channels;
mod clients;
mod config;
mod connections;
mod daily;
mod device;
mod edits;
mod events;
mod exposure;
mod firmware;
mod fleet;
mod glance;
mod history;
mod http;
mod import;
mod metrics;
mod oidc;
mod orgs;
mod outages;
mod own;
mod pace;
mod place;
mod portal;
mod ports;
mod rekey;
pub mod render;
mod review;
mod rollout;
#[cfg(test)]
mod samples;
mod silent;
mod switches;
mod swos;
mod telemetry;
mod tokens;
mod updates;
mod vault;
mod webhook;
mod window;
mod wireguard;
mod wiring;

use axum::Router;
use axum::http::Uri;
use openwrt_mgmt_proto::parse_version;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use sqlx::PgPool;
use sqlx::migrate::{MigrateError, Migrator};
use std::error::Error;
use std::sync::Arc;
use tokio::sync::Semaphore;

pub static MIGRATOR: Migrator = sqlx::migrate!();

/// Brings the database up to date. One that a newer server has changed is fine,
/// as migrations must leave the server before them working: this is how to get
/// back to it.
pub async fn migrate(db: &PgPool) -> Result<(), MigrateError> {
    let mut migrator = Migrator::with_migrations(MIGRATOR.iter().cloned().collect());
    migrator.set_ignore_missing(true).run(db).await?;
    let known: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
    let query = "SELECT version FROM _sqlx_migrations WHERE version <> ALL ($1) ORDER BY version";
    let newer: Vec<i64> = sqlx::query_scalar(query).bind(known).fetch_all(db).await?;
    if !newer.is_empty() {
        tracing::warn!("a newer server has changed the database, with the migrations {newer:?}");
    }
    Ok(())
}

#[derive(Clone)]
pub struct App(Arc<Inner>);

struct Inner {
    db: PgPool,
    /// Scheme and authority that browsers and routers use, such as `https://mgmt.example.com`.
    origin: String,
    host: String,
    /// A second address that serves the portal to browsers, but not to routers.
    internal_origin: Option<String>,
    /// Hashes the password in memory.
    key: hmac::Key,
    password: Option<hmac::Tag>,
    /// Made from the password.
    session_salt: Option<String>,
    /// How many requests to the provider may run at once.
    provider_requests: Semaphore,
    charts: telemetry::Limits,
    webhooks: webhook::Limits,
    /// Replaces the password.
    provider: Option<Provider>,
    /// People who may manage all orgs, in lower case.
    admin_emails: Vec<String>,
    /// Whether strangers may log in and get an org of their own.
    sign_ups: bool,
    online: device::Online,
    handshakes: pace::Handshakes,
    glances: glance::Glances,
    scans: channel_plan::Scans,
    /// Without it, the portal only shows routers.
    vault: Option<vault::Vault>,
    rolling_agent: Option<String>,
}

/// How to run the server.
#[derive(Default)]
pub struct Config {
    pub public_url: String,
    pub internal_url: Option<String>,
    pub admin_password: Option<String>,
    /// How people log in, instead of with the password.
    pub provider: Option<Provider>,
    pub admin_emails: Vec<String>,
    pub sign_ups: bool,
    pub encryption_key: Option<String>,
    /// The one before, for what is still encrypted with it.
    pub old_encryption_key: Option<String>,
    /// The agent of the commit this server was built from, if there are packages of it.
    pub rolling_agent: Option<String>,
}

impl App {
    pub fn new(db: PgPool, config: Config) -> Result<Self, Box<dyn Error>> {
        let (origin, host) = parse_url("PUBLIC_URL", &config.public_url)?;
        let internal_origin = (config.internal_url.as_deref())
            .map(|url| parse_url("INTERNAL_URL", url))
            .transpose()?
            .map(|(origin, _)| origin);
        if (config.admin_password.as_ref()).is_some_and(|p| p.len() < 16) {
            return Err("ADMIN_PASSWORD needs at least 16 characters".into());
        }
        if config.provider.is_none() && config.admin_password.is_none() {
            return Err(
                "nobody could log in: set OIDC_ISSUER, GOOGLE_CLIENT_ID or ADMIN_PASSWORD".into(),
            );
        }
        if config.provider.is_some() && config.admin_emails.is_empty() {
            return Err("without a password, ADMIN_EMAILS says who is in charge".into());
        }
        if (config.rolling_agent.as_ref()).is_some_and(|v| parse_version(v).is_none()) {
            return Err("ROLLING_AGENT must be a version such as 1.2.3.4".into());
        }
        if config.old_encryption_key.is_some() && config.encryption_key.is_none() {
            return Err("ENCRYPTION_KEY_OLD needs the new one in ENCRYPTION_KEY".into());
        }
        let key = hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
            .map_err(|_| "no randomness")?;
        let password = config.admin_password.as_ref();
        let admin_emails = config.admin_emails.iter();
        Ok(Self(Arc::new(Inner {
            db,
            origin,
            host,
            internal_origin,
            password: password.map(|p| hmac::sign(&key, p.as_bytes())),
            session_salt: password.map(|p| hex(&auth::hash(p))),
            provider_requests: Semaphore::new(8),
            charts: Default::default(),
            webhooks: Default::default(),
            key,
            provider: config.provider,
            admin_emails: admin_emails.map(|e| e.trim().to_lowercase()).collect(),
            sign_ups: config.sign_ups,
            online: Default::default(),
            handshakes: Default::default(),
            glances: Default::default(),
            scans: Default::default(),
            vault: (config.encryption_key.as_deref())
                .map(|key| vault::Vault::new(key, config.old_encryption_key.as_deref()))
                .transpose()?,
            rolling_agent: config.rolling_agent,
        })))
    }
}

/// Returns the origin and the host of an address.
fn parse_url(name: &str, url: &str) -> Result<(String, String), Box<dyn Error>> {
    let url: Uri = url.parse()?;
    let authority = url.authority().ok_or(format!("{name} has no host"))?;
    if url.scheme_str() != Some("https") {
        return Err(
            format!("{name} must start with https://, put a reverse proxy in front").into(),
        );
    }
    if url.path() != "/" {
        return Err(format!("{name} must not have a path").into());
    }
    Ok((format!("https://{authority}"), authority.host().into()))
}

pub fn router(app: App) -> Router {
    portal::routes(app.clone())
        .route("/agent", axum::routing::any(device::connect))
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .with_state(app)
}

pub use alerts::watch as watch_alerts;
pub use backup::check as check_backup;
pub use metrics::routes as metrics;
pub use oidc::Provider;
pub use outages::watch as watch_outages;
pub use rekey::change_key;
pub use rollout::watch as watch_rollouts;
pub use telemetry::clean_up;

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system has no randomness");
    bytes
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test]
    async fn starts_after_a_newer_server(db: PgPool) {
        let newer = "INSERT INTO _sqlx_migrations
            (version, description, success, checksum, execution_time) VALUES (9999, '', true, '', 0)";
        sqlx::query(newer).execute(&db).await.unwrap();
        migrate(&db).await.unwrap();

        // But not if one of its own migrations was another one.
        let other = "UPDATE _sqlx_migrations SET checksum = '' WHERE version = 1";
        sqlx::query(other).execute(&db).await.unwrap();
        let refused = migrate(&db).await;
        assert!(matches!(refused, Err(MigrateError::VersionMismatch(1))));
    }
}
