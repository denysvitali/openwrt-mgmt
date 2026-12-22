//! The portal and the endpoint routers connect to.
//!
//! Runs as a single instance: which routers are online is kept in memory.

mod device;
mod portal;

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
    /// Hashes the password and signs session cookies. New on every start, which
    /// logs everyone out.
    key: hmac::Key,
    password: hmac::Tag,
    online: device::Online,
}

impl App {
    pub fn new(db: PgPool, public_url: &str, admin_password: &str) -> Result<Self, Box<dyn Error>> {
        let url: Uri = public_url.parse()?;
        let host = url.host().ok_or("PUBLIC_URL has no host")?;
        let authority = url.authority().ok_or("PUBLIC_URL has no host")?;
        if url.scheme_str() != Some("https") {
            return Err("PUBLIC_URL must start with https://, put a reverse proxy in front".into());
        }
        if url.path() != "/" {
            return Err("PUBLIC_URL must not have a path".into());
        }
        if admin_password.len() < 16 {
            return Err("ADMIN_PASSWORD needs at least 16 characters".into());
        }
        let key = hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
            .map_err(|_| "no randomness")?;
        Ok(Self(Arc::new(Inner {
            db,
            origin: format!("https://{authority}"),
            host: host.into(),
            password: hmac::sign(&key, admin_password.as_bytes()),
            key,
            online: Default::default(),
        })))
    }
}

pub fn router(app: App) -> Router {
    portal::routes(app.clone())
        .route("/agent", axum::routing::any(device::connect))
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .with_state(app)
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system has no randomness");
    bytes
}
