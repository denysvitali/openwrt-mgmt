//! The portal and the endpoint routers connect to.
//!
//! Runs as a single instance: which routers are online is kept in memory.

mod config;
mod device;
mod fleet;
mod metrics;
mod portal;
pub mod render;
mod telemetry;
mod updates;
mod vault;

use axum::Router;
use axum::http::Uri;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use sqlx::PgPool;
use std::error::Error;
use std::sync::Arc;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Clone)]
pub struct App(Arc<Inner>);

struct Inner {
    db: PgPool,
    /// Scheme and authority that browsers and routers use, such as `https://mgmt.example.com`.
    origin: String,
    host: String,
    /// A second address that serves the portal to browsers, but not to routers.
    internal_origin: Option<String>,
    /// Hashes the password and signs session cookies. New on every start, which
    /// logs everyone out.
    key: hmac::Key,
    password: hmac::Tag,
    online: device::Online,
    /// Without it, the portal only shows routers.
    vault: Option<vault::Vault>,
}

impl App {
    pub fn new(
        db: PgPool,
        public_url: &str,
        internal_url: Option<&str>,
        admin_password: &str,
        encryption_key: Option<&str>,
    ) -> Result<Self, Box<dyn Error>> {
        let (origin, host) = parse_url("PUBLIC_URL", public_url)?;
        let internal_origin = internal_url
            .map(|url| parse_url("INTERNAL_URL", url))
            .transpose()?
            .map(|(origin, _)| origin);
        if admin_password.len() < 16 {
            return Err("ADMIN_PASSWORD needs at least 16 characters".into());
        }
        let key = hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
            .map_err(|_| "no randomness")?;
        Ok(Self(Arc::new(Inner {
            db,
            origin,
            host,
            internal_origin,
            password: hmac::sign(&key, admin_password.as_bytes()),
            key,
            online: Default::default(),
            vault: encryption_key.map(vault::Vault::new).transpose()?,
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

pub use metrics::routes as metrics;
pub use telemetry::clean_up;

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system has no randomness");
    bytes
}
