use openwrt_mgmt_server::{App, MIGRATOR, clean_up, metrics, router};
use sqlx::PgPool;
use std::error::Error;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "\
The server is configured through environment variables:

  DATABASE_URL    postgres://...
  PUBLIC_URL      https:// address of the reverse proxy in front of this server
  INTERNAL_URL    second https:// address for the portal, not for routers [none]
  ADMIN_PASSWORD  portal login, at least 16 characters
  ENCRYPTION_KEY  protects stored Wi-Fi passwords, needed to configure routers:
                  openssl rand -hex 32
  LISTEN          address to listen on, plain HTTP [127.0.0.1:8080]
  METRICS_LISTEN  address for Prometheus metrics, without a login [none]";

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt().init();
    let var = |name| std::env::var(name).map_err(|_| format!("{name} is not set\n\n{USAGE}"));
    let (database, url, password) = match (|| {
        Ok::<_, String>((
            var("DATABASE_URL")?,
            var("PUBLIC_URL")?,
            var("ADMIN_PASSWORD")?,
        ))
    })() {
        Ok(vars) => vars,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let internal_url = std::env::var("INTERNAL_URL").ok();
    let listen = std::env::var("LISTEN").unwrap_or("127.0.0.1:8080".into());

    let db = PgPool::connect(&database).await?;
    MIGRATOR.run(&db).await?;
    let encryption_key = std::env::var("ENCRYPTION_KEY").ok();
    if encryption_key.is_none() {
        tracing::warn!("ENCRYPTION_KEY is not set, routers cannot be configured");
    }
    let app = App::new(
        db,
        &url,
        internal_url.as_deref(),
        &password,
        encryption_key.as_deref(),
    )?;
    tokio::spawn(clean_up(app.clone()));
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
