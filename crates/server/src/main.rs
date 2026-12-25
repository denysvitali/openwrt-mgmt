use openwrt_mgmt_server::{
    App, Config, Provider, change_key, check_backup, clean_up, metrics, migrate, router,
    watch_alerts, watch_outages, watch_rollouts,
};
use sqlx::PgPool;
use std::error::Error;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "\
The server is configured through environment variables:

  DATABASE_URL          postgres://...
  PUBLIC_URL            https:// address of the reverse proxy in front of this server
  INTERNAL_URL          second https:// address for the portal, not for routers [none]
  GOOGLE_CLIENT_ID      log in with Google, with an OAuth client that may redirect to
  GOOGLE_CLIENT_SECRET  PUBLIC_URL/api/login/google/callback, and the same for INTERNAL_URL
  OIDC_ISSUER           or with another OpenID Connect provider, with a client that may
  OIDC_CLIENT_ID        redirect to PUBLIC_URL/api/login/oidc/callback, and the same for
  OIDC_CLIENT_SECRET    INTERNAL_URL
  OIDC_NAME             what the portal calls it [the host of the issuer]
  OIDC_TRUST_EMAILS     true if nobody can choose their own address there, for providers
                        that do not say which ones they have checked [false]
  ADMIN_EMAILS          accounts that may manage everything, separated by commas
  SIGN_UPS              true lets anyone with an account there in, with their own
                        organization [false]
  ADMIN_PASSWORD        without a provider: the login, at least 16 characters
  ENCRYPTION_KEY        protects stored Wi-Fi passwords, needed to configure routers:
                        openssl rand -hex 32
  ENCRYPTION_KEY_OLD    the one before, to change it. The log says when it can go [none]
  LISTEN                address to listen on, plain HTTP [127.0.0.1:8080]
  METRICS_LISTEN        address for Prometheus metrics, without a login [none]
  ROLLING_AGENT         agent version for sites with rolling updates. The image built
                        from main sets it [none]";

/// `None` if it is not set, or empty as in some deployments.
fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn flag(name: &str) -> Result<bool, String> {
    match var(name).as_deref() {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(format!("{name} is true or false")),
    }
}

fn config() -> Result<(String, Config), String> {
    let need = |name| var(name).ok_or(format!("{name} is not set\n\n{USAGE}"));
    let google = match (var("GOOGLE_CLIENT_ID"), var("GOOGLE_CLIENT_SECRET")) {
        (Some(id), Some(secret)) => Some(Provider::google(id, secret)),
        (None, None) => None,
        _ => return Err("GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET go together".into()),
    };
    let oidc = ["OIDC_ISSUER", "OIDC_CLIENT_ID", "OIDC_CLIENT_SECRET"].map(var);
    let provider = match (google, oidc) {
        (google, [None, None, None]) => google,
        (None, [Some(issuer), Some(id), Some(secret)]) => {
            let mut provider =
                Provider::new(issuer, id, secret).map_err(|e| format!("OIDC_ISSUER: {e}"))?;
            provider.trust_emails = flag("OIDC_TRUST_EMAILS")?;
            if let Some(name) = var("OIDC_NAME") {
                provider.name = name;
            }
            Some(provider)
        }
        (None, _) => {
            return Err("OIDC_ISSUER, OIDC_CLIENT_ID and OIDC_CLIENT_SECRET go together".into());
        }
        (Some(_), _) => return Err("there is one login: GOOGLE_* or OIDC_*".into()),
    };
    let emails = var("ADMIN_EMAILS").unwrap_or_default();
    let emails = emails.split([',', ' ', '\n']).filter(|e| !e.is_empty());
    let config = Config {
        public_url: need("PUBLIC_URL")?,
        internal_url: var("INTERNAL_URL"),
        admin_password: var("ADMIN_PASSWORD"),
        provider,
        admin_emails: emails.map(String::from).collect(),
        sign_ups: flag("SIGN_UPS")?,
        encryption_key: var("ENCRYPTION_KEY"),
        old_encryption_key: var("ENCRYPTION_KEY_OLD"),
        rolling_agent: var("ROLLING_AGENT"),
    };
    Ok((need("DATABASE_URL")?, config))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt().init();
    let (database, config) = config().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    if config.encryption_key.is_none() {
        tracing::warn!("ENCRYPTION_KEY is not set, routers cannot be configured");
    }
    let is_new_key = config.old_encryption_key.is_some();
    let listen = std::env::var("LISTEN").unwrap_or("127.0.0.1:8080".into());

    let db = PgPool::connect(&database).await?;
    migrate(&db).await?;
    let app = App::new(db, config)?;
    check_backup(&app).await?;
    if is_new_key {
        tokio::spawn(change_key(app.clone()));
    }
    tokio::spawn(clean_up(app.clone()));
    tokio::spawn(watch_rollouts(app.clone(), Duration::from_secs(5)));
    tokio::spawn(watch_outages(app.clone()));
    tokio::spawn(watch_alerts(app.clone()));
    if let Ok(address) = std::env::var("METRICS_LISTEN") {
        let listener = TcpListener::bind(&address).await?;
        let metrics = metrics(app.clone());
        tokio::spawn(async move { axum::serve(listener, metrics).await });
    }
    let listener = TcpListener::bind(&listen).await?;
    tracing::info!("listening on {listen}");

    // Routers reconnect by themselves, so there is nothing to drain on exit.
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = async { axum::serve(listener, router(app)).await } => result?,
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
