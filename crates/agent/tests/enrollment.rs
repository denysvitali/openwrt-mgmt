//! The real agent against the real server, driven through the portal.
//! Needs Postgres: set DATABASE_URL to a role that may create databases.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use openwrt_mgmt_e2e::tls_config;
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{AddSiteRequest, EnrollmentToken, LoginRequest, Overview};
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
const INTERNAL: &str = "https://internal.example";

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
        let app = App::new(db.clone(), &origin(port), Some(INTERNAL), PASSWORD).unwrap();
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
        let login = server.login(PASSWORD).await;
        assert_eq!(login.status(), StatusCode::NO_CONTENT);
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

    async fn send(&self, method: Method, path: &str, message: impl Message) -> Response<Body> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::ORIGIN, origin(self.port))
            .header(header::COOKIE, &self.cookie)
            .body(Body::from(message.encode_to_vec()))
            .unwrap();
        self.request(request).await
    }

    async fn login(&self, password: &str) -> Response<Body> {
        let password = password.into();
        self.send(Method::POST, "/api/login", LoginRequest { password })
            .await
    }

    async fn overview(&self) -> Overview {
        decode(self.send(Method::GET, "/api/overview", ()).await).await
    }

    async fn has_no_devices(&self) -> bool {
        self.overview().await.devices.is_empty()
    }

    async fn add_site_and_token(&self) -> String {
        let name = "Home".into();
        self.send(Method::POST, "/api/sites", AddSiteRequest { name })
            .await;
        let site = self.overview().await.sites[0].id;
        let path = format!("/api/sites/{site}/token");
        let added: EnrollmentToken = decode(self.send(Method::POST, &path, ()).await).await;
        assert_eq!(added.url, format!("wss://localhost:{}/agent", self.port));
        added.token
    }

    /// Waits until the only router is in this state, and returns its id.
    async fn wait_for_device(&self, what: &str, online: bool, approved: bool) -> i64 {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let devices = self.overview().await.devices;
            if let [device] = devices.as_slice()
                && device.online == online
                && device.approved == approved
            {
                return device.id;
            }
            assert!(Instant::now() < deadline, "not {what}: {devices:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn origin(port: u16) -> String {
    format!("https://localhost:{port}")
}

async fn decode<T: Message + Default>(response: Response<Body>) -> T {
    assert_eq!(response.status(), StatusCode::OK);
    T::decode(response.into_body().collect().await.unwrap().to_bytes()).unwrap()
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

#[sqlx::test(migrator = "MIGRATOR")]
async fn router_enrolls_and_reconnects(db: PgPool) {
    let (server, dir) = setup(db).await;
    let token = server.add_site_and_token().await;
    let agent = Agent::start(dir, server.port, &token);
    let id = server.wait_for_device("pending", true, false).await;
    let path = format!("/api/devices/{id}/approve");
    server.send(Method::POST, &path, ()).await;
    server.wait_for_device("approved", true, true).await;

    let server = server.restart().await;
    server
        .wait_for_device("back after a server restart", true, true)
        .await;

    // Without the token: the key is enough from now on.
    let dir = agent.stop();
    server.wait_for_device("offline", false, true).await;
    let agent = Agent::start(dir, server.port, "");
    server
        .wait_for_device("back after a router restart", true, true)
        .await;

    let path = format!("/api/devices/{id}");
    server.send(Method::DELETE, &path, ()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(server.has_no_devices().await);
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn invalid_tokens_do_not_enroll(db: PgPool) {
    let (server, mut dir) = setup(db.clone()).await;
    let token = server.add_site_and_token().await;
    sqlx::query("UPDATE enrollment_token SET expires_at = now()")
        .execute(&db)
        .await
        .unwrap();
    for token in [token.as_str(), "wrong", ""] {
        let agent = Agent::start(dir, server.port, token);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(server.has_no_devices().await);
        dir = agent.stop();
    }
    // The router itself is fine: it only lacked a valid token.
    let token = server.add_site_and_token().await;
    let agent = Agent::start(dir, server.port, &token);
    server.wait_for_device("pending", true, false).await;
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn portal_is_closed_to_strangers(db: PgPool) {
    let (mut server, _dir) = setup(db).await;
    let wrong = server.login("guess").await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    assert!(!wrong.headers().contains_key(header::SET_COOKIE));

    let evil = AddSiteRequest {
        name: "Evil".into(),
    };
    let foreign = Request::post("/api/sites")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::COOKIE, &server.cookie)
        .body(Body::from(evil.encode_to_vec()))
        .unwrap();
    assert_eq!(
        server.request(foreign).await.status(),
        StatusCode::FORBIDDEN
    );

    let internal = Request::post("/api/login")
        .header(header::ORIGIN, INTERNAL)
        .body(Body::from(
            LoginRequest {
                password: PASSWORD.into(),
            }
            .encode_to_vec(),
        ))
        .unwrap();
    assert_eq!(
        server.request(internal).await.status(),
        StatusCode::NO_CONTENT
    );

    let forged = format!("__Host-session=99999999999.{}", "0".repeat(64));
    let valid = server.cookie.clone();
    for cookie in [String::new(), forged] {
        server.cookie = cookie;
        for (method, path) in [
            (Method::GET, "/api/overview"),
            (Method::POST, "/api/sites"),
            (Method::POST, "/api/sites/1/token"),
            (Method::POST, "/api/devices/1/approve"),
            (Method::DELETE, "/api/devices/1"),
        ] {
            let response = server.send(method, path, evil.clone()).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }
    server.cookie = valid;
    assert!(server.overview().await.sites.is_empty());
}
