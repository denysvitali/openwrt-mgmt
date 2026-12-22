//! The real agent against the real server, driven through the portal.
//! Needs Postgres: set DATABASE_URL to a role that may create databases.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use openwrt_mgmt_e2e::tls_config;
use openwrt_mgmt_server::{App, MIGRATOR, router};
use sqlx::PgPool;
use std::fs;
use std::net::{Shutdown, SocketAddr};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

/// Second handles to the accepted sockets, to cut them like a dying process.
type Sockets = Arc<Mutex<Vec<std::net::TcpStream>>>;

/// Stands in for the reverse proxy.
struct TlsListener {
    tcp: TcpListener,
    tls: TlsAcceptor,
    sockets: Sockets,
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (tcp, addr) = self.tcp.accept().await.unwrap();
            let tcp = tcp.into_std().unwrap();
            self.sockets.lock().unwrap().push(tcp.try_clone().unwrap());
            let tcp = TcpStream::from_std(tcp).unwrap();
            if let Ok(tls) = self.tls.accept(tcp).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

struct Server {
    port: u16,
    tls: TlsAcceptor,
    db: PgPool,
    router: Router,
    cookie: String,
    task: JoinHandle<()>,
    sockets: Sockets,
}

impl Server {
    async fn start(db: PgPool, tls: TlsAcceptor, port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = App::new(db.clone(), &origin(port), PASSWORD).unwrap();
        let router = router(app);
        let service = router.clone();
        let sockets = Sockets::default();
        let accept = TlsListener {
            tcp: listener,
            tls: tls.clone(),
            sockets: sockets.clone(),
        };
        let task = tokio::spawn(async move { axum::serve(accept, service).await.unwrap() });
        let mut server = Self {
            port,
            tls,
            db,
            router,
            cookie: String::new(),
            task,
            sockets,
        };
        let login = server
            .post(
                "/login",
                &format!("password={}", PASSWORD.replace(' ', "+")),
            )
            .await;
        assert_eq!(login.status(), StatusCode::SEE_OTHER);
        let cookie = login.headers()[header::SET_COOKIE].to_str().unwrap();
        server.cookie = cookie.split(';').next().unwrap().into();
        server
    }

    /// Same address and database, but nothing kept in memory.
    async fn restart(self) -> Self {
        let Self { port, tls, db, .. } = self;
        self.task.abort();
        let _ = self.task.await;
        // Connections run in tasks of their own, which outlive the listener.
        for socket in self.sockets.lock().unwrap().drain(..) {
            // The router may have closed it already.
            let _ = socket.shutdown(Shutdown::Both);
        }
        Self::start(db, tls, port).await
    }

    async fn request(&self, request: Request<Body>) -> Response<Body> {
        self.router.clone().oneshot(request).await.unwrap()
    }

    async fn post(&self, path: &str, form: &str) -> Response<Body> {
        let request = Request::post(path)
            .header(header::ORIGIN, origin(self.port))
            .header(header::COOKIE, &self.cookie)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_string()))
            .unwrap();
        self.request(request).await
    }

    async fn get(&self, path: &str) -> String {
        let request = Request::get(path)
            .header(header::COOKIE, &self.cookie)
            .body(Body::empty())
            .unwrap();
        text(self.request(request).await).await
    }

    async fn add_site_and_token(&self) -> String {
        self.post("/sites", "name=Home").await;
        let site: i64 = sqlx::query_scalar("SELECT id FROM site")
            .fetch_one(&self.db)
            .await
            .unwrap();
        let page = text(self.post(&format!("/sites/{site}/token"), "").await).await;
        let after = page.split("agent.token=").nth(1).unwrap();
        // The template escapes the quotes around the token.
        after
            .split(|c: char| !c.is_ascii_hexdigit())
            .find(|word| word.len() == 40)
            .unwrap()
            .into()
    }

    async fn wait_for_devices(&self, what: &str, matches: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let page = self.get("/devices").await;
            if matches(&page) {
                return;
            }
            assert!(Instant::now() < deadline, "not {what}:\n{page}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn origin(port: u16) -> String {
    format!("https://localhost:{port}")
}

async fn text(response: Response<Body>) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

struct Agent {
    dir: TempDir,
    process: Process,
}

/// Stops with the test, also when that fails.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Agent {
    fn start(dir: TempDir, port: u16, token: &str) -> Self {
        let path = |p: &str| dir.path().join(p);
        fs::create_dir_all(path("config")).unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_openwrt-mgmt-agent"))
            .env("ENROLLMENT_TOKEN", token)
            .args(["run", "--url", &format!("wss://localhost:{port}/agent")])
            .arg("--ca")
            .arg(path("ca.pem"))
            .arg("--state-dir")
            .arg(path("state"))
            .arg("--config-dir")
            .arg(path("config"))
            .spawn()
            .unwrap();
        Self {
            dir,
            process: Process(process),
        }
    }

    fn stop(self) -> TempDir {
        drop(self.process);
        self.dir
    }
}

async fn setup(db: PgPool) -> (Server, TempDir) {
    let (tls, ca) = tls_config("localhost");
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ca.pem"), ca).unwrap();
    let server = Server::start(db, TlsAcceptor::from(Arc::new(tls)), 0).await;
    (server, dir)
}

fn online(page: &str) -> bool {
    page.contains(">Online<")
}

fn pending(page: &str) -> bool {
    page.contains("Waiting for approval")
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn router_enrolls_and_reconnects(db: PgPool) {
    let (server, dir) = setup(db.clone()).await;
    let token = server.add_site_and_token().await;
    let agent = Agent::start(dir, server.port, &token);
    server
        .wait_for_devices("pending", |p| online(p) && pending(p))
        .await;

    let id: i64 = sqlx::query_scalar("SELECT id FROM device")
        .fetch_one(&db)
        .await
        .unwrap();
    server.post(&format!("/devices/{id}/approve"), "").await;
    let approved = |p: &str| online(p) && !pending(p);
    server.wait_for_devices("approved", approved).await;

    let server = server.restart().await;
    server
        .wait_for_devices("back after a server restart", approved)
        .await;

    // Without the token: the key is enough from now on.
    let dir = agent.stop();
    server.wait_for_devices("offline", |p| !online(p)).await;
    let agent = Agent::start(dir, server.port, "");
    server
        .wait_for_devices("back after a router restart", approved)
        .await;

    server.post(&format!("/devices/{id}/remove"), "").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(server.get("/devices").await.contains("No routers yet"));
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn invalid_tokens_do_not_enroll(db: PgPool) {
    let (server, dir) = setup(db.clone()).await;
    let token = server.add_site_and_token().await;
    sqlx::query("UPDATE enrollment_token SET expires_at = now()")
        .execute(&db)
        .await
        .unwrap();
    let mut dir = dir;
    for token in [token.as_str(), "wrong", ""] {
        let agent = Agent::start(dir, server.port, token);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(server.get("/devices").await.contains("No routers yet"));
        dir = agent.stop();
    }
    // The router itself is fine: it only lacked a valid token.
    let token = server.add_site_and_token().await;
    let agent = Agent::start(dir, server.port, &token);
    server.wait_for_devices("pending", pending).await;
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn portal_is_closed_to_strangers(db: PgPool) {
    let (mut server, _dir) = setup(db.clone()).await;
    let wrong = server.post("/login", "password=guess").await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let foreign = Request::post("/sites")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::COOKIE, &server.cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("name=Evil"))
        .unwrap();
    assert_eq!(
        server.request(foreign).await.status(),
        StatusCode::FORBIDDEN
    );

    let forged = format!("__Host-session=99999999999.{}", "0".repeat(64));
    for cookie in [String::new(), forged] {
        server.cookie = cookie;
        for path in ["/sites", "/sites/1/token", "/devices/1/approve"] {
            let response = server.post(path, "name=Evil").await;
            assert_eq!(response.headers()[header::LOCATION], "/login", "{path}");
        }
        assert_eq!(server.get("/devices").await, "");
    }
    let sites: i64 = sqlx::query_scalar("SELECT count(*) FROM site")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(sites, 0);
}
