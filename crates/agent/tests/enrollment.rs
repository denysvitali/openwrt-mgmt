//! The real agent against the real server, driven through the portal.
//! Needs Postgres: set DATABASE_URL to a role that may create databases.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use openwrt_mgmt_e2e::{section, tls_config};
use openwrt_mgmt_proto::portal::apply_request::Item;
use openwrt_mgmt_proto::portal::{
    AddSiteRequest, AgentUpdate, ApplyRequest, ConfigState, CreateApiKeyRequest, CreatedApiKey,
    Device, DeviceDetail, EnrollmentToken, EventKind, Events, Import, ImportRequest,
    InstallOpenwrtRequest, LoginRequest, Metrics, Neighborhood, OutageCause, Outages, Overview,
    Preview, RestoreRequest, RevisionDetail, RevisionState, Role, RolloutState, SaveSiteRequest,
    SaveSwitchRequest, SaveWebhookRequest, Series, SiteDetail, SwitchState, Switches, Traffic,
    Webhook,
};
use openwrt_mgmt_proto::settings::{
    Action, Band, BlockedDevice, DeviceSettings, Edit, Hours, Network, OwnNetwork, Radio, Security,
    SiteSettings, WebhookFormat, Wifi, WifiPassword,
};
use openwrt_mgmt_proto::v1::{
    AccessPoint, AgentMessage, DeviceInfo, FirmwareStatus, FirmwareStep, Hello, InstalledPackage,
    Interface, Option as UciOption, Report, ServerMessage, Station, Status, SwitchProblem,
    SwitchReport, System, SystemLog, UpgradeFailure, UpgradeProgress, UpgradeStep, agent_message,
    option::Value, server_message,
};
use openwrt_mgmt_proto::{Message, signed_content};
use openwrt_mgmt_server::{
    App, Config, MIGRATOR, change_key, check_backup, metrics, migrate, router, watch_rollouts,
};
use ring::digest::{SHA256, digest};
use ring::signature::{Ed25519KeyPair, KeyPair};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::fs;
use std::net::{Shutdown, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const KEY: &str = "5a";
const INTERNAL: &str = "https://internal.example";
/// Newer than the release this is, and older than the next.
const ROLLING: &str = concat!(env!("CARGO_PKG_VERSION"), ".4");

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
    metrics: Router,
    cookie: String,
    task: JoinHandle<()>,
    watch: JoinHandle<()>,
    sockets: Sockets,
}

impl Server {
    async fn start(db: PgPool, tls: TlsAcceptor, port: u16) -> Self {
        Self::start_with(db, tls, port, Some(KEY), None).await
    }

    async fn start_with(
        db: PgPool,
        tls: TlsAcceptor,
        port: u16,
        key: Option<&str>,
        old_key: Option<&str>,
    ) -> Self {
        let deadline = Instant::now() + Duration::from_secs(5);
        let listener = loop {
            match TcpListener::bind(("127.0.0.1", port)).await {
                Ok(listener) => break listener,
                // A program that another test is starting right now has a copy of
                // the old one for a moment.
                Err(e) => assert!(Instant::now() < deadline, "{e}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let port = listener.local_addr().unwrap().port();
        let config = Config {
            encryption_key: key.map(|k| k.repeat(32)),
            old_encryption_key: old_key.map(|k| k.repeat(32)),
            ..config(port)
        };
        let app = App::new(db.clone(), config).unwrap();
        check_backup(&app).await.unwrap();
        if old_key.is_some() {
            change_key(app.clone()).await;
        }
        let every = Duration::from_millis(200);
        let watch = tokio::spawn(watch_rollouts(app.clone(), every));
        let (router, metrics) = (router(app.clone()), metrics(app));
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
            metrics,
            cookie: String::new(),
            task,
            watch,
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
        let (db, tls, port) = self.stop().await;
        Self::start(db, tls, port).await
    }

    async fn stop(self) -> (PgPool, TlsAcceptor, u16) {
        let Self { port, tls, db, .. } = self;
        self.task.abort();
        self.watch.abort();
        let _ = self.task.await;
        // Connections run in tasks of their own, which outlive the listener.
        for socket in self.sockets.lock().unwrap().drain(..) {
            // The router may have closed it already.
            let _ = socket.shutdown(Shutdown::Both);
        }
        (db, tls, port)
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

fn config(port: u16) -> Config {
    Config {
        public_url: origin(port),
        internal_url: Some(INTERNAL.into()),
        admin_password: Some(PASSWORD.into()),
        encryption_key: Some(KEY.repeat(32)),
        rolling_agent: Some(ROLLING.into()),
        ..Default::default()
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
        // Tests can put programs of a router there.
        let programs = format!(
            "{}:{}",
            path("bin").display(),
            std::env::var("PATH").unwrap()
        );
        let process = Command::new(env!("CARGO_BIN_EXE_openwrt-mgmt-agent"))
            .env("PATH", programs)
            .env("ENROLLMENT_TOKEN", token)
            .args(["run", "--url", &format!("wss://localhost:{port}/agent")])
            .arg("--ca")
            .arg(path("ca.pem"))
            .arg("--state-dir")
            .arg(path("state"))
            .arg("--config-dir")
            .arg(path("config"))
            .arg("--run-dir")
            .arg(path("run"))
            .args(["--reload-cmd", "/bin/true", "--settle-secs", "0"])
            .spawn()
            .unwrap();
        Self {
            dir,
            process: Process(process),
        }
    }

    fn signal(&self, signal: &str) {
        let pid = self.process.0.id().to_string();
        let sent = Command::new("kill").args([signal, &pid]).status();
        assert!(sent.unwrap().success());
    }

    fn stop(self) -> TempDir {
        drop(self.process);
        self.dir
    }
}

/// A router that only does what the test says. Hangs up when dropped.
struct Scripted {
    say: mpsc::Sender<agent_message::Body>,
    heard: Arc<Mutex<Vec<server_message::Body>>>,
}

impl Scripted {
    fn connect(server: &Server, ca: &TempDir, token: &str, status: Status) -> Self {
        Self::connect_as(7, server, ca, token, status)
    }

    /// With a key of its own, for tests with several.
    fn connect_as(key: u8, server: &Server, ca: &TempDir, token: &str, status: Status) -> Self {
        let mut roots = rustls::RootCertStore::empty();
        let ca = CertificateDer::from_pem_file(ca.path().join("ca.pem")).unwrap();
        roots.add(ca).unwrap();
        #[expect(deprecated, reason = "the same provider as the agent")]
        let provider = rustls::crypto::ring::default_provider();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tls = rustls::ClientConnection::new(Arc::new(tls), "localhost".try_into().unwrap());
        let (port, token) = (server.port, token.to_string());
        let (say, said) = mpsc::channel();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let log = heard.clone();
        std::thread::spawn(move || {
            let tcp = std::net::TcpStream::connect(("localhost", port)).unwrap();
            let stream = rustls::StreamOwned::new(tls.unwrap(), tcp);
            let url = format!("wss://localhost:{port}/agent");
            let (mut ws, _) = tungstenite::client(url, stream).unwrap();
            let quick = Some(Duration::from_millis(50));
            ws.get_ref().sock.set_read_timeout(quick).unwrap();
            let encode = |body| {
                let message = AgentMessage { body: Some(body) };
                tungstenite::Message::binary(message.encode_to_vec())
            };
            loop {
                match said.try_recv() {
                    Ok(body) => ws.send(encode(body)).unwrap(),
                    Err(mpsc::TryRecvError::Disconnected) => return,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                // Nothing for a moment, or the server is gone.
                let Ok(tungstenite::Message::Binary(bytes)) = ws.read() else {
                    continue;
                };
                let body = ServerMessage::decode(bytes).unwrap().body.unwrap();
                if let server_message::Body::Challenge(challenge) = &body {
                    let key = Ed25519KeyPair::from_seed_unchecked(&[key; 32]).unwrap();
                    let signature = key.sign(&signed_content("localhost", &challenge.nonce));
                    let hello = Hello {
                        public_key: key.public_key().as_ref().into(),
                        signature: signature.as_ref().into(),
                        enrollment_token: token.clone(),
                        status: Some(status.clone()),
                        device: Some(DeviceInfo {
                            hostname: "scripted".into(),
                            openwrt_release: "25.12.7".into(),
                            ..Default::default()
                        }),
                    };
                    ws.send(encode(agent_message::Body::Hello(hello))).unwrap();
                }
                log.lock().unwrap().push(body);
            }
        });
        Self { say, heard }
    }

    fn say(&self, body: agent_message::Body) {
        self.say.send(body).unwrap();
    }

    fn step(&self, step: UpgradeStep) {
        let progress = UpgradeProgress { step: step.into() };
        self.say(agent_message::Body::UpgradeProgress(progress));
    }

    /// Has a radio, so that there is something to configure.
    fn report(&self, upgrade_failure: Option<UpgradeFailure>) {
        self.report_with(&[], upgrade_failure);
    }

    /// With these clients on its Wi-Fi.
    fn report_with(&self, clients: &[&str], upgrade_failure: Option<UpgradeFailure>) {
        let station = |mac: &&str| Station {
            mac: mac.to_string(),
            ..Default::default()
        };
        let options = [("type", "mac80211"), ("band", "5g"), ("channel", "36")];
        let report = Report {
            radios: vec![section("wifi-device", "radio0", &options)],
            lan_device: "br-lan".into(),
            access_points: vec![AccessPoint {
                stations: clients.iter().map(station).collect(),
                ..Default::default()
            }],
            upgrade_failure,
            ..Default::default()
        };
        self.say(agent_message::Body::Report(Box::new(report)));
    }

    /// The revisions it got.
    fn configs(&self) -> Vec<u64> {
        let heard = self.heard.lock().unwrap();
        let revision = |body: &server_message::Body| match body {
            server_message::Body::Apply(apply) => Some(apply.revision),
            _ => None,
        };
        heard.iter().filter_map(revision).collect()
    }

    async fn wait(&self, matches: impl Fn(&server_message::Body) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.heard.lock().unwrap().iter().any(&matches) {
            assert!(Instant::now() < deadline, "{:?}", self.heard);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_for_config(&self, revision: u64) {
        let is_it = |a: &server_message::Body| matches!(a, server_message::Body::Apply(a) if a.revision == revision);
        self.wait(is_it).await;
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
            (Method::GET, "/api/sites/1"),
            (Method::PUT, "/api/sites/1"),
            (Method::GET, "/api/sites/1/preview"),
            (Method::POST, "/api/apply"),
            (Method::GET, "/api/devices/1"),
            (Method::PUT, "/api/devices/1/settings"),
            (Method::GET, "/api/devices/1/import"),
            (Method::POST, "/api/devices/1/import"),
            (Method::GET, "/api/devices/1/revisions/1"),
            (Method::POST, "/api/devices/1/revisions/1/restore"),
            (Method::POST, "/api/devices/1/update"),
            (Method::POST, "/api/devices/1/scan"),
            (Method::POST, "/api/devices/1/restart"),
            (Method::POST, "/api/devices/1/log"),
            (Method::POST, "/api/devices/1/openwrt"),
            (Method::POST, "/api/devices/1/openwrt/install"),
            (Method::GET, "/api/devices/1/metrics/1"),
            (Method::GET, "/api/sites/1/clients/x/metrics/1"),
            (Method::PUT, "/api/sites/1/auto-update"),
            (Method::PUT, "/api/sites/1/rolling-updates"),
            (Method::GET, "/api/clients"),
            (Method::GET, "/api/members"),
            (Method::PUT, "/api/members"),
            (Method::GET, "/api/keys"),
            (Method::POST, "/api/keys"),
            (Method::POST, "/api/orgs"),
        ] {
            let response = server.send(method, path, evil.clone()).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }
    server.cookie = valid;
    assert!(server.overview().await.sites.is_empty());
}

const NETWORK: &str = "config device\n\toption name 'br-lan'\n\toption type 'bridge'\n\nconfig interface 'lan'\n\toption device 'br-lan'\n\toption ipaddr '192.168.1.1'\n\toption netmask '255.255.255.0'\n";
const WIRELESS: &str = "config wifi-device 'radio0'\n\toption type 'mac80211'\n\toption band '5g'\n\toption channel '36'\n\toption htmode 'HE80'\n\toption disabled '1'\n\nconfig wifi-iface 'default_radio0'\n\toption device 'radio0'\n\toption ssid 'OpenWrt'\n\toption encryption 'none'\n";

/// The lines of a config, for when their order does not matter.
fn sorted(text: &str) -> Vec<&str> {
    let mut lines: Vec<_> = text.lines().filter(|l| !l.is_empty()).collect();
    lines.sort();
    lines
}

/// A directory of its own for one more router that trusts the same server.
fn router_dir(ca: &TempDir, wireless: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::copy(ca.path().join("ca.pem"), dir.path().join("ca.pem")).unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    fs::write(dir.path().join("config/network"), NETWORK).unwrap();
    fs::write(dir.path().join("config/wireless"), wireless).unwrap();
    dir
}

impl Agent {
    fn config(&self, name: &str) -> String {
        fs::read_to_string(self.dir.path().join("config").join(name)).unwrap()
    }
}

fn add_program(router: &TempDir, name: &str, script: &str) {
    let programs = router.path().join("bin");
    fs::create_dir_all(&programs).unwrap();
    fs::write(programs.join(name), script).unwrap();
    fs::set_permissions(programs.join(name), fs::Permissions::from_mode(0o755)).unwrap();
}

impl Server {
    async fn change(&self, method: Method, path: &str, message: impl Message) {
        let response = self.send(method, path, message).await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(status, StatusCode::NO_CONTENT, "{path}: {body:?}");
    }

    async fn enroll(&self, dir: TempDir) -> (Agent, i64) {
        let known: Vec<i64> = self.overview().await.devices.iter().map(|d| d.id).collect();
        let agent = Agent::start(dir, self.port, &self.add_site_and_token().await);
        let new = |d: &Device| !known.contains(&d.id);
        let id = self.wait(|all| all.iter().any(new)).await;
        let id = id.iter().find(|d| new(d)).unwrap().id;
        let path = format!("/api/devices/{id}/approve");
        self.change(Method::POST, &path, ()).await;
        (agent, id)
    }

    async fn wait(&self, matches: impl Fn(&[Device]) -> bool) -> Vec<Device> {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let devices = self.overview().await.devices;
            if matches(&devices) {
                return devices;
            }
            assert!(Instant::now() < deadline, "{devices:#?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_config(&self, id: i64, config: ConfigState) -> Device {
        let matches = |d: &Device| d.id == id && d.config() == config;
        let devices = self.wait(|all| all.iter().any(matches)).await;
        devices.into_iter().find(matches).unwrap()
    }

    async fn save_wifi(&self, ssid: &str, password: &str) {
        let site = self.overview().await.sites[0].id;
        let path = format!("/api/sites/{site}");
        let detail: SiteDetail = decode(self.send(Method::GET, &path, ()).await).await;
        let old = detail.settings.unwrap();
        assert!(old.wifi.iter().all(|w| w.password.is_empty()));
        let wifi = Wifi {
            id: old.wifi.first().map_or(0, |w| w.id),
            ssid: ssid.into(),
            password: password.into(),
            security: Security::Wpa2.into(),
            bands: vec![Band::Band5g.into()],
            ..Default::default()
        };
        let save = SaveSiteRequest {
            name: detail.name,
            version: detail.version,
            settings: Some(SiteSettings {
                wifi: vec![wifi],
                ..old
            }),
        };
        self.change(Method::PUT, &path, save.clone()).await;
        let stale = self.send(Method::PUT, &path, save).await;
        assert_eq!(stale.status(), StatusCode::BAD_REQUEST);
    }

    async fn change_wifi(&self, change: impl FnOnce(&mut Wifi)) {
        self.change_site(|s| change(&mut s.wifi[0])).await;
    }

    async fn change_site(&self, change: impl FnOnce(&mut SiteSettings)) {
        let site = self.overview().await.sites[0].id;
        let path = format!("/api/sites/{site}");
        let detail: SiteDetail = decode(self.send(Method::GET, &path, ()).await).await;
        let mut settings = detail.settings.unwrap();
        change(&mut settings);
        let save = SaveSiteRequest {
            name: detail.name,
            version: detail.version,
            settings: Some(settings),
        };
        self.change(Method::PUT, &path, save).await;
    }

    async fn preview(&self) -> Preview {
        let site = self.overview().await.sites[0].id;
        let path = format!("/api/sites/{site}/preview");
        decode(self.send(Method::GET, &path, ()).await).await
    }

    /// Looks at the changes again if a router has reported another config since.
    async fn apply(&self, overwrite: bool) {
        self.apply_for(0, overwrite).await;
    }

    /// Goes back after some minutes, unless someone keeps it.
    async fn apply_for(&self, undo_minutes: u32, overwrite: bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let items = self.preview().await.changes.into_iter();
            let items = items.map(|change| {
                assert_eq!(change.problem, "");
                Item {
                    device_id: change.device_id,
                    digest: change.digest,
                    overwrite,
                }
            });
            let request = ApplyRequest {
                items: items.collect(),
                undo_minutes,
                ..Default::default()
            };
            let response = self.send(Method::POST, "/api/apply", request).await;
            if response.status() == StatusCode::NO_CONTENT {
                return;
            }
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let is_outdated = body.starts_with(b"The settings changed in the meantime");
            assert!(is_outdated && Instant::now() < deadline, "{body:?}");
        }
    }

    async fn go_back(&self, id: i64, number: i64, overwrite: bool) {
        let path = format!("/api/devices/{id}/revisions/{number}/restore");
        self.change(Method::POST, &path, RestoreRequest { overwrite })
            .await;
    }

    async fn scrape(&self) -> String {
        let request = Request::get("/metrics").body(Body::empty()).unwrap();
        let metrics = self.metrics.clone().oneshot(request).await.unwrap();
        let metrics = metrics.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(metrics.to_vec()).unwrap()
    }

    /// What Prometheus gets about a router.
    async fn gauge(&self, name: &str, id: i64) -> f64 {
        let metrics = self.scrape().await;
        let start = format!("{name}{{id=\"{id}\",");
        let line = metrics.lines().find(|l| l.starts_with(&start));
        let value = line.and_then(|l| l.rsplit(' ').next()).unwrap();
        value.parse().unwrap()
    }

    async fn detail(&self, id: i64) -> DeviceDetail {
        decode(
            self.send(Method::GET, &format!("/api/devices/{id}"), ())
                .await,
        )
        .await
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn settings_reach_the_router(db: PgPool) {
    let (server, ca) = setup(db).await;
    let (agent, id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;

    server.save_wifi("Home", "first password").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    let preview = format!("{:?}", server.preview().await);
    assert!(preview.contains("Home") && !preview.contains("first password"));
    assert_eq!(agent.config("wireless"), WIRELESS);

    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(wireless.contains("option key 'first password'"));
    assert!(wireless.contains("option type 'mac80211'"));
    // The dormant open network did not come up with the radio.
    let default = wireless.split("'default_radio0'").nth(1).unwrap();
    assert!(default.contains("option disabled '1'"), "{wireless}");

    // Restarts lose nothing, and what is applied stays unchanged.
    let server = server.restart().await;
    server.wait_for_device("back", true, true).await;
    assert!(server.preview().await.changes.is_empty());

    // Without a new password, the old one stays.
    server.save_wifi("Home 2", "").await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(wireless.contains("Home 2") && wireless.contains("first password"));

    // Edits on the router are not lost without asking.
    let edited = wireless.replace("Home 2", "Edited");
    fs::write(agent.dir.path().join("config/wireless"), &edited).unwrap();
    server.save_wifi("Home 3", "").await;
    server.apply(false).await;
    let failed = server.wait_for_config(id, ConfigState::Failed).await;
    assert!(failed.config_message.contains("changed on the router"));
    assert_eq!(agent.config("wireless"), edited);
    server.apply(true).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(agent.config("wireless").contains("Home 3"));

    // An older revision can come back, and then differs from the settings.
    let edited = agent.config("wireless").replace("Home 3", "Edited");
    fs::write(agent.dir.path().join("config/wireless"), &edited).unwrap();
    let revisions = server.detail(id).await.revisions;
    assert!(revisions.iter().all(|r| r.author == "admin"));
    let (first, last) = (revisions.last().unwrap().number, revisions[0].number);
    server.go_back(id, first, false).await;
    let refused = async || {
        let newest = server.detail(id).await.revisions.swap_remove(0);
        newest.number > last && newest.state() == RevisionState::Failed
    };
    while !refused().await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(agent.config("wireless"), edited);
    server.go_back(id, first, true).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    assert!(agent.config("wireless").contains("ssid 'Home'"));

    // Removing everything leaves the radio in place, without our networks.
    let without = DeviceSettings {
        without_wifi: true,
        ..Default::default()
    };
    let path = format!("/api/devices/{id}/settings");
    server.change(Method::PUT, &path, without).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(wireless.contains("'radio0'") && !wireless.contains("mgw"));
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_radio_keeps_options_we_do_not_know(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let wireless = WIRELESS.replace("\toption band", "\toption noscan '1'\n\toption band");
    let (agent, id) = server.enroll(router_dir(&ca, &wireless)).await;
    server.save_wifi("Home", "first password").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;

    let settings = DeviceSettings {
        radios: vec![Radio {
            name: "radio0".into(),
            channel: "100".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let path = format!("/api/devices/{id}/settings");
    server.change(Method::PUT, &path, settings).await;
    assert_eq!(
        server.preview().await.changes[0].summary,
        ["Sets the 5 GHz radio to channel 100"]
    );
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let changed = agent.config("wireless");
    assert!(changed.contains("channel '100'") && changed.contains("noscan '1'"));
    assert!(changed.contains("ssid 'Home'"));

    server.go_back(id, 0, false).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    assert_eq!(sorted(&agent.config("wireless")), sorted(&wireless));
    let _dir = agent.stop();
    server.wait_for_device("offline", false, true).await;

    // Older agents would replace the whole radio.
    sqlx::query("UPDATE device SET protocol_version = 2")
        .execute(&db)
        .await
        .unwrap();
    let blocked = server.wait_for_config(id, ConfigState::Blocked).await;
    assert!(blocked.config_message.contains("Update the agent"));
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn old_agents_get_no_options_they_refuse(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (agent, id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server.save_wifi("Guests", "first password").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;

    server.change_wifi(|w| w.isolate = true).await;
    let changes = server.preview().await.changes;
    assert_eq!(
        changes[0].summary,
        ["Changes the isolation of the Wi-Fi Guests"]
    );
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(wireless.contains("bridge_isolate '1'"), "{wireless}");

    server.change_wifi(|w| w.fast_roaming = true).await;
    let change = server.preview().await.changes.remove(0);
    assert_eq!(
        change.summary,
        ["Changes the fast roaming of the Wi-Fi Guests"]
    );
    assert!(change.warnings[0].contains("older devices"));
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(agent.config("wireless").contains("ieee80211r '1'"));

    server
        .change_site(|s| {
            s.blocked = vec![BlockedDevice {
                name: "phone".into(),
                mac: "02:00:00:00:00:01".into(),
                ..Default::default()
            }];
        })
        .await;
    let change = server.preview().await.changes.remove(0);
    assert_eq!(change.summary, ["Keeps phone off its Wi-Fi"]);
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(wireless.contains("option macfilter 'deny'"), "{wireless}");
    assert!(wireless.contains("list maclist '02:00:00:00:00:01'"));

    let _dir = agent.stop();
    server.wait_for_device("offline", false, true).await;
    sqlx::query("UPDATE device SET protocol_version = 4")
        .execute(&db)
        .await
        .unwrap();
    let change = server.preview().await.changes.remove(0);
    assert!(change.warnings[0].starts_with("Blocked devices can still join"));
    let diff: Vec<_> = (change.diff.iter())
        .map(|l| (l.added, l.text.as_str()))
        .collect();
    assert_eq!(
        diff,
        [
            (false, "wireless.mgw1_radio0.bridge_isolate='1'"),
            (false, "wireless.mgw1_radio0.macfilter='deny'"),
            (false, "wireless.mgw1_radio0.maclist='02:00:00:00:00:01'"),
        ]
    );
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn old_agents_do_not_pause_for_good(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let dir = router_dir(&ca, WIRELESS);
    let network = format!("{NETWORK}\nconfig interface 'wan'\n\toption proto 'dhcp'\n");
    fs::write(dir.path().join("config/network"), network).unwrap();
    let zone = |name| format!("config zone\n\toption name '{name}'\n\tlist network '{name}'\n\n");
    // It must not reach the clock of this machine.
    add_program(&dir, "hwclock", "#!/bin/sh\n");
    let firewall = zone("lan") + &zone("wan");
    fs::write(dir.path().join("config/firewall"), firewall).unwrap();
    let (agent, id) = server.enroll(dir).await;
    server
        .change_site(|s| {
            s.paused = vec![BlockedDevice {
                mac: "02:00:00:00:00:01".into(),
                hours: vec![Hours {
                    days: vec![6, 7],
                    start: 22 * 60,
                    end: 23 * 60,
                }],
                ..Default::default()
            }];
        })
        .await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let firewall = agent.config("firewall");
    assert!(
        firewall.contains("option start_time '22:00:00'"),
        "{firewall}"
    );
    assert!(firewall.contains("option weekdays 'Saturday Sunday'"));

    let _dir = agent.stop();
    server.wait_for_device("offline", false, true).await;
    sqlx::query("UPDATE device SET protocol_version = 9")
        .execute(&db)
        .await
        .unwrap();
    let blocked = server.wait_for_config(id, ConfigState::Blocked).await;
    assert!(blocked.config_message.contains("Update the agent"));
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn one_wifi_has_several_passwords(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (agent, id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server.save_wifi("Home", "first password").await;
    server
        .change_wifi(|w| {
            w.security = Security::Wpa2.into();
            w.passwords = vec![WifiPassword {
                name: "Anna".into(),
                password: "one of Anna".into(),
                ..Default::default()
            }];
        })
        .await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(wireless.contains("config wifi-station 'mgk"), "{wireless}");
    assert!(wireless.contains("option key 'one of Anna'"), "{wireless}");

    // The portal does not know it, and changes something else.
    server
        .change_wifi(|w| {
            assert_eq!(w.passwords[0].password, "");
            w.passwords[0].name = "Anna's phone".into();
        })
        .await;
    assert!(server.preview().await.changes.is_empty());

    // Hers leads to another network now, which older agents would get wrong.
    server
        .change_site(|s| {
            s.networks = vec![Network {
                name: "Cameras".into(),
                vlan: 30,
                address: "10.0.30.1/24".into(),
                ..Default::default()
            }];
        })
        .await;
    server
        .change_site(|s| s.wifi[0].passwords[0].network = Some(s.networks[0].id))
        .await;
    let change = |to: i32| {
        let query = format!("UPDATE device SET protocol_version = {to}");
        sqlx::query(sqlx::AssertSqlSafe(query)).execute(&db)
    };
    // The second one knows them, but refuses an option they need by now.
    for version in [10, 11] {
        change(version).await.unwrap();
        let blocked = server.wait_for_config(id, ConfigState::Blocked).await;
        let problem = blocked.config_message;
        assert!(
            problem.contains("networks for single passwords"),
            "{problem}"
        );
    }
    change(12).await.unwrap();
    // The last report may be from before the update, which said nothing about the radios.
    let report_of = |version: &str| {
        let query = format!("UPDATE device SET reported_version = {version}");
        sqlx::query(sqlx::AssertSqlSafe(query)).execute(&db)
    };
    report_of("'0.6.0.1'").await.unwrap();
    let blocked = server.wait_for_config(id, ConfigState::Blocked).await;
    let problem = blocked.config_message;
    assert!(problem.contains("not said yet"), "{problem}");
    report_of("agent_version").await.unwrap();
    server.wait_for_config(id, ConfigState::Changed).await;
    // Nobody can guess a password with it.
    let changes = server.preview().await.changes;
    let mut lines = changes[0].diff.iter().map(|line| &line.text);
    let digest = lines.find(|line| line.contains(".nasid=")).unwrap();
    assert!(digest.ends_with("'(hidden)'"), "{digest}");
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(wireless.contains("config wifi-vlan 'mgy"), "{wireless}");
    assert_eq!(wireless.matches("option vid '4001'").count(), 2);
    assert!(wireless.contains("option dynamic_vlan '1'"), "{wireless}");

    server.change_wifi(|w| w.passwords.clear()).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    assert!(
        !["wifi-station", "wifi-vlan", "nasid", "dynamic_vlan"]
            .iter()
            .any(|o| wireless.contains(o))
    );
}

const FIREWALL: &str = "config defaults\n\toption input 'REJECT'\n\nconfig rule\n\toption name 'Allow-Ping'\n\toption src 'wan'\n\toption target 'ACCEPT'\n\toption extra 'x'\n";

fn option(name: &str, value: &str) -> UciOption {
    UciOption {
        name: name.into(),
        value: Some(Value::Scalar(value.into())),
        ..Default::default()
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn the_routers_own_config_can_be_changed(db: PgPool) {
    let (server, ca) = setup(db).await;
    let dir = router_dir(&ca, WIRELESS);
    fs::write(dir.path().join("config/firewall"), FIREWALL).unwrap();
    let network = format!(
        "{NETWORK}\nconfig interface 'wan'\n\toption proto 'pppoe'\n\toption username 'me'\n\toption password 'old secret'\n"
    );
    fs::write(dir.path().join("config/network"), &network).unwrap();
    let (agent, id) = server.enroll(dir).await;
    server
        .wait(|all| all.iter().any(|d| d.summary.is_some()))
        .await;

    let detail = server.detail(id).await;
    assert!(detail.full_control);
    assert!(!format!("{detail:?}").contains("old secret"));
    let report = detail.report.unwrap();
    let sections = |name: &str| {
        let package = report.config.iter().find(|p| p.name == name).unwrap();
        package.sections.clone()
    };
    let rule = &sections("firewall")[1];
    assert!(rule.options.iter().any(|o| o.name == "extra" && o.hidden));

    let change = |package: &str, kind: &str, options| Edit {
        action: Action::Change.into(),
        package: package.into(),
        r#type: kind.into(),
        options,
        ..Default::default()
    };
    let settings = DeviceSettings {
        edits: vec![
            Edit {
                origin: rule.fingerprint.clone(),
                label: "Allow-Ping".into(),
                ..change("firewall", "rule", vec![option("target", "DROP")])
            },
            Edit {
                name: "wan".into(),
                ..change(
                    "network",
                    "interface",
                    vec![option("password", "new secret")],
                )
            },
        ],
        ..Default::default()
    };
    let path = format!("/api/devices/{id}/settings");
    server.change(Method::PUT, &path, settings).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    let preview = format!("{:?}", server.preview().await);
    assert!(preview.contains("(Allow-Ping).target='DROP'"), "{preview}");
    assert!(preview.contains("wan.password='(hidden)'") && !preview.contains("secret"));
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let firewall = agent.config("firewall");
    assert!(firewall.contains("option extra 'x'") && firewall.contains("target 'DROP'"));
    assert!(firewall.starts_with("config defaults\n\toption input 'REJECT'"));
    let network = agent.config("network");
    assert!(network.contains("username 'me'") && network.contains("password 'new secret'"));
    assert!(server.preview().await.changes.is_empty());

    // Nobody told the server the old password.
    let undo = format!("/api/devices/{id}/revisions/0");
    let undo: RevisionDetail = decode(server.send(Method::GET, &undo, ()).await).await;
    assert!(undo.summary[0].contains("Allow-Ping: target ACCEPT instead of DROP"));
    assert!(undo.summary[1].contains("No longer manages the network wan"));
    assert!(undo.warnings[0].contains("The password of the network wan stays"));

    // What the portal sends back without the password keeps it.
    let settings = server.detail(id).await.settings.unwrap();
    assert!(!format!("{settings:?}").contains("secret"));
    server.change(Method::PUT, &path, settings).await;
    let server = server.restart().await;
    server.wait_for_device("back", true, true).await;
    assert!(server.preview().await.changes.is_empty());

    // Only what the server changed counts as edited on the router.
    let other = network.replace("username 'me'", "username 'you'");
    fs::write(agent.dir.path().join("config/network"), other).unwrap();
    let agent = Agent::start(agent.stop(), server.port, "");
    let back = |d: &Device| d.online && d.summary.is_some();
    let devices = server.wait(|all| all.iter().any(back)).await;
    assert_eq!(devices[0].local_changes, 0);
    agent.stop();
}

#[derive(Debug)]
enum Written {
    Scalar(&'static str),
}

/// What agents reported before they had a key: a hash that anyone can compute.
fn plain_hash(kind: &str, options: &[(&'static str, &'static str)]) -> Vec<u8> {
    let options: BTreeMap<_, _> = (options.iter())
        .map(|(name, value)| (*name, Written::Scalar(value)))
        .collect();
    let text = format!("{kind} {options:?}");
    assert!(options.values().all(|Written::Scalar(v)| text.contains(v)));
    digest(&SHA256, text.as_bytes()).as_ref().into()
}

const PPPOE: [(&str, &str); 3] = [
    ("proto", "pppoe"),
    ("username", "me"),
    ("password", "old secret"),
];

/// The router gets an agent with a key while the server knows it from before, and later loses
/// the key.
#[sqlx::test(migrator = "MIGRATOR")]
async fn nobody_can_try_passwords_on_a_report(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let dir = router_dir(&ca, WIRELESS);
    let wan = PPPOE.map(|(name, value)| format!("\toption {name} '{value}'\n"));
    let wan = format!("{NETWORK}\nconfig interface 'wan'\n{}", wan.concat());
    fs::write(dir.path().join("config/network"), &wan).unwrap();
    let ping = "config rule\n\toption name 'Ping'\n\toption extra 'x'\n";
    fs::write(dir.path().join("config/firewall"), ping).unwrap();
    let (agent, id) = server.enroll(dir).await;
    let report = async || {
        let query = "SELECT inventory FROM device WHERE id = $1";
        let query = sqlx::query_scalar::<_, Option<Vec<u8>>>(query).bind(id);
        let bytes = query.fetch_one(&db).await.unwrap();
        Report::decode(&*bytes.unwrap_or_default()).unwrap()
    };
    let reported = async || {
        let said = |all: &[Device]| all.iter().any(|d| d.online && d.summary.is_some());
        server.wait(said).await;
        report().await
    };
    let old = [
        plain_hash("interface", &PPPOE),
        plain_hash("rule", &[("name", "Ping"), ("extra", "x")]),
    ];
    let has_old = |report: &Report| {
        let mut all = report.config.iter().flat_map(|p| &p.sections);
        all.any(|s| old.contains(&s.fingerprint))
    };
    let first = reported().await;
    assert!(!has_old(&first));

    // As if the agent before had reported it, and the router gets the key with the next one.
    let go_back_in_time = async || {
        let mut before = report().await;
        for section in before.config.iter_mut().flat_map(|p| &mut p.sections) {
            match (section.r#type.as_str(), section.name.as_str()) {
                (_, "wan") => section.fingerprint.clone_from(&old[0]),
                ("rule", _) => section.fingerprint.clone_from(&old[1]),
                _ => {}
            }
        }
        assert!(has_old(&before));
        let query = sqlx::query("UPDATE device SET inventory = $1").bind(before.encode_to_vec());
        query.execute(&db).await.unwrap();
    };
    let offline = async || {
        server.wait(|all| all.iter().all(|d| !d.online)).await;
    };
    let dir = agent.stop();
    offline().await;
    go_back_in_time().await;
    fs::remove_file(dir.path().join("state/fingerprint.key")).unwrap();
    assert!(server.preview().await.changes.is_empty());
    let detail = server.detail(id).await;
    let config = detail.report.unwrap().config;
    let rules = config.iter().find(|p| p.name == "firewall").unwrap();
    let edit = |package: &str, kind: &str, name: &str, options| Edit {
        action: Action::Change.into(),
        package: package.into(),
        r#type: kind.into(),
        name: name.into(),
        options,
        ..Default::default()
    };
    let on_wan = edit(
        "network",
        "interface",
        "wan",
        vec![option("username", "you")],
    );
    let on_rule = Edit {
        origin: rules.sections[0].fingerprint.clone(),
        label: "Ping".into(),
        ..edit("firewall", "rule", "", vec![option("target", "DROP")])
    };
    let path = format!("/api/devices/{id}/settings");
    let settings = |edits: &[&Edit]| DeviceSettings {
        edits: edits.iter().map(|e| (*e).clone()).collect(),
        ..Default::default()
    };
    server
        .change(Method::PUT, &path, settings(&[&on_wan, &on_rule]))
        .await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Queued).await;

    // What was queued works, the old hashes are gone, and nothing else has changed.
    let agent = Agent::start(dir, server.port, "");
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(agent.config("network").contains("username 'you'"));
    assert!(agent.config("firewall").contains("target 'DROP'"));
    assert!(!has_old(&reported().await));
    assert!(server.preview().await.changes.is_empty());
    let key = fs::read(agent.dir.path().join("state/fingerprint.key")).unwrap();
    let detail = server.detail(id).await;
    assert_eq!(server.overview().await.devices[0].local_changes, 0);
    let is_in = |bytes: &[u8]| bytes.windows(16).any(|w| w == &key[..16]);
    assert!(!is_in(&report().await.encode_to_vec()) && !is_in(&detail.encode_to_vec()));

    // Back to before the first change, and forth again.
    server.go_back(id, 0, false).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    let network = agent.config("network");
    assert!(network.contains("username 'me'") && network.contains("password 'old secret'"));
    assert!(!agent.config("firewall").contains("DROP"));
    server.go_back(id, 1, false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(agent.config("network").contains("username 'you'"));

    // With a key cut short, a change of something else is refused once, as it is about what the
    // router said before.
    let dir = agent.stop();
    offline().await;
    fs::write(dir.path().join("state/fingerprint.key"), &key[..9]).unwrap();
    let lan = edit("network", "interface", "lan", vec![option("mtu", "1400")]);
    let on_rule = server.detail(id).await.settings.unwrap().edits.remove(1);
    let new = settings(&[&on_wan, &on_rule, &lan]);
    server.change(Method::PUT, &path, new).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    let agent = Agent::start(dir, server.port, "");
    let failed = server.wait_for_config(id, ConfigState::Failed).await;
    assert!(
        failed.config_message.contains("'lan' was changed"),
        "{failed:?}"
    );
    reported().await;
    assert!(!agent.config("network").contains("1400"));
    assert_eq!(server.overview().await.devices[0].local_changes, 0);
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(agent.config("network").contains("mtu '1400'"));
    assert!(server.preview().await.changes.is_empty());

    // The database comes back from a backup that is older than the key.
    let dir = agent.stop();
    offline().await;
    go_back_in_time().await;
    let elsewhere = "COMMENT ON TABLE server_run IS '1 00000001 2'";
    sqlx::query(elsewhere).execute(&db).await.unwrap();
    let server = server.restart().await;
    let agent = Agent::start(dir, server.port, "");
    let said = |all: &[Device]| all.iter().any(|d| d.online && d.summary.is_some());
    server.wait(said).await;
    assert!(!has_old(&report().await));
    assert!(server.preview().await.changes.is_empty());
    let detail = server.detail(id).await;
    let config = detail.report.unwrap().config;
    let mut all = config.iter().flat_map(|p| &p.sections);
    let bridge = all.find(|s| s.r#type == "device").unwrap();
    let mut new = detail.settings.unwrap();
    new.edits.push(Edit {
        origin: bridge.fingerprint.clone(),
        ..edit("network", "device", "", vec![option("mtu", "1400")])
    });
    server.change(Method::PUT, &path, new).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert_eq!(agent.config("network").matches("mtu '1400'").count(), 2);
}

/// Has one package to offer.
const APK: &str = r#"#!/bin/sh
installed="${0%/bin/apk}/installed"
case "$*" in
"info -e sqm-scripts") [ -e "$installed" ] ;;
*update) ;;
*"add sqm-scripts") touch "$installed" ;;
*) exit 1 ;;
esac"#;
const STORAGE: &str = r#"#!/bin/sh
[ "$2 $3" != "system info" ] || echo '{"root": {"total": 20000, "avail": 9000}}'"#;

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_router_shapes_its_traffic(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let dir = router_dir(&ca, WIRELESS);
    add_program(&dir, "apk", APK);
    add_program(&dir, "ubus", STORAGE);
    let (agent, id) = server.enroll(dir).await;
    server
        .wait(|all| all.iter().any(|d| d.summary.is_some()))
        .await;
    assert!(server.detail(id).await.can_install);
    let options = [
        ("interface", "wan"),
        ("download", "50000"),
        ("upload", "10000"),
        ("script", "piece_of_cake.qos"),
    ];
    let settings = DeviceSettings {
        edits: vec![Edit {
            action: Action::Add.into(),
            package: "sqm".into(),
            r#type: "queue".into(),
            options: options.map(|(k, v)| option(k, v)).into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let path = format!("/api/devices/{id}/settings");
    server.change(Method::PUT, &path, settings).await;
    let set = async |protocol: &str| {
        let query = format!("UPDATE device SET protocol_version = {protocol}");
        let query = sqlx::AssertSqlSafe(query);
        sqlx::query(query).execute(&db).await.unwrap();
    };
    // It would refuse this.
    set("8").await;
    let blocked = server.wait_for_config(id, ConfigState::Blocked).await;
    assert!(blocked.config_message.contains("Update the agent"));
    set("9").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(agent.dir.path().join("installed").exists());
    assert!(agent.config("sqm").contains("option download '50000'"));

    server.go_back(id, 0, false).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    assert!(!agent.config("sqm").contains("queue"));
}

/// As OpenWrt comes with it, but shorter, and with a port that is free here too.
const UHTTPD: &str = "# Server configuration\nconfig uhttpd main\n\n\t# HTTP listen addresses, multiple allowed\n\tlist listen_http\t0.0.0.0:80\n\tlist listen_http\t[::]:80\n\n\tlist listen_https\t0.0.0.0:1\n\tlist listen_https\t[::]:1\n\n\t# Redirect HTTP requests to HTTPS if possible\n\toption redirect_https\t0\n\n\toption home\t\t/www\n\tlist lua_prefix\t\t\"/cgi-bin/luci=/usr/lib/lua/luci/sgi/uhttpd.lua\"\n#\toption realm\tOpenWrt\n\n\toption cert\t\t/etc/uhttpd.crt\n\toption key\t\t/etc/uhttpd.key\n\nconfig cert defaults\n\toption commonname\t'OpenWrt'\n";

/// Lists LuCI, which has HTTPS once there is a certificate.
const UBUS: &str = r#"#!/bin/sh
[ "$2 $3" = "service list" ] || exit 1
[ -e "${0%/bin/ubus}/uhttpd.crt" ] && https='"-s", "[::]:1", '
echo '{"uhttpd": {"instances": {"instance1": {"command": ['"$https"'"-p", "[::]:80"]}}}}'
"#;

#[sqlx::test(migrator = "MIGRATOR")]
async fn luci_gets_https_without_any_settings(db: PgPool) {
    let (server, ca) = setup(db).await;
    let dir = router_dir(&ca, WIRELESS);
    fs::write(dir.path().join("config/uhttpd"), UHTTPD).unwrap();
    add_program(&dir, "ubus", UBUS);
    let (agent, id) = server.enroll(dir).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    let change = server.preview().await.changes.swap_remove(0);
    assert!(change.summary[0].starts_with("Turns on HTTPS"));
    let text = format!("{change:?}");
    assert!(text.contains("uhttpd.main.redirect_https='1'") && !text.contains("/www"));

    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let luci = agent.config("uhttpd");
    let certificate = UHTTPD.split_once("config cert").unwrap().1;
    assert!(luci.ends_with(certificate), "{luci}");
    for line in [
        "option redirect_https '1'",
        "list listen_https '0.0.0.0:1'\n\tlist listen_https '[::]:1'",
        "option home '/www'",
        "list lua_prefix '/cgi-bin/luci=/usr/lib/lua/luci/sgi/uhttpd.lua'",
    ] {
        assert!(luci.contains(line), "{luci}");
    }
    for made in ["uhttpd.key", "uhttpd.crt"] {
        assert!(agent.dir.path().join(made).exists(), "no {made}");
    }

    // Without a word from the server, it would stay as it is.
    let site = server.overview().await.sites[0].id;
    let path = format!("/api/sites/{site}");
    let detail: SiteDetail = decode(server.send(Method::GET, &path, ()).await).await;
    let save = SaveSiteRequest {
        name: detail.name,
        version: detail.version,
        settings: Some(SiteSettings {
            without_https: true,
            ..Default::default()
        }),
    };
    server.change(Method::PUT, &path, save).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let without = luci.replace("redirect_https '1'", "redirect_https '0'");
    assert_eq!(agent.config("uhttpd"), without);
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_router_brings_its_config_to_the_site(db: PgPool) {
    let (server, ca) = setup(db).await;
    // Someone gave the LAN another name.
    let network = NETWORK.replace("'lan'", "'home'");
    let wireless = WIRELESS
        .replace("\toption disabled '1'\n", "")
        .replace(
            "'none'",
            "'psk2'\n\toption key 'from the router'\n\toption network 'home'",
        )
        .replace("OpenWrt", "Home");
    // Two that need more than a site offers.
    let more = |name: &str, extra: &str| {
        format!(
            "\nconfig wifi-iface '{name}'\n\toption device 'radio0'\n\toption ssid '{name}'\n\toption encryption 'psk2'\n\toption network 'home'\n{extra}"
        )
    };
    let wireless = wireless
        + &more("Filtered", "\toption macfilter 'allow'\n")
        + &more(
            "Family",
            "\nconfig wifi-station\n\tlist iface 'Other'\n\tlist iface 'Family'\n\toption key 'only for the tv'\n",
        );
    let dir = router_dir(&ca, &wireless);
    let host = "config host\n\toption name 'tv'\n\toption mac '02:00:00:aa:bb:cc'\n\toption ip '192.168.1.20'\n";
    fs::write(dir.path().join("config/dhcp"), host).unwrap();
    fs::write(dir.path().join("config/network"), network).unwrap();
    let (agent, id) = server.enroll(dir).await;
    server
        .wait(|all| all.iter().any(|d| d.summary.is_some()))
        .await;

    let path = format!("/api/devices/{id}/import");
    let found: Import = decode(server.send(Method::GET, &path, ()).await).await;
    let mut items = found.items;
    let reasons: Vec<_> = (items.extract_if(.., |i| ["Family", "Filtered"].contains(&&*i.name)))
        .map(|i| i.problem)
        .collect();
    assert!(reasons[0].contains("passwords per device") && reasons[1].contains("MAC filter"));
    let keys: Vec<String> = items.into_iter().map(|i| i.key).collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    let request = ImportRequest { keys };
    // First, it has to be clear where the site's Wi-Fi goes.
    let refused = server.send(Method::POST, &path, request.clone()).await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let detail = server.detail(id).await;
    assert!(detail.networks[0].problem.contains("no network called lan"));
    let settings = DeviceSettings {
        own_networks: vec![OwnNetwork {
            network: 0,
            interface: "home".into(),
        }],
        ..detail.settings.unwrap()
    };
    let settings_path = format!("/api/devices/{id}/settings");
    server.change(Method::PUT, &settings_path, settings).await;
    assert_eq!(server.detail(id).await.networks[0].problem, "");
    server.change(Method::POST, &path, request).await;
    let found: Import = decode(server.send(Method::GET, &path, ()).await).await;
    assert_eq!(found.items.len(), reasons.len());
    assert_eq!(
        server.preview().await.changes[0].summary,
        [
            "Replaces the router's own Wi-Fi Home with that of the site, on 5 GHz",
            "Replaces the router's own fixed address of tv with that of the site",
        ]
    );

    // Nothing happens on the router before it is applied.
    let original = agent.config("wireless");
    assert_eq!(original, wireless);
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let wireless = agent.config("wireless");
    let (own, sites) = wireless.split_once("'mgw").unwrap();
    assert!(own.contains("option disabled '1'") && own.contains("from the router"));
    assert!(sites.contains("ssid 'Home'") && sites.contains("key 'from the router'"));
    assert!(sites.contains("network 'home'"), "{sites}");
    let dhcp = agent.config("dhcp");
    assert_eq!(dhcp.matches("192.168.1.20").count(), 1, "{dhcp}");

    // Before the first change, it had its own.
    let path = format!("/api/devices/{id}/revisions/0");
    let before: RevisionDetail = decode(server.send(Method::GET, &path, ()).await).await;
    assert_eq!(
        before.summary,
        [
            "Replaces the site's Wi-Fi Home with the router's own",
            "Replaces the site's fixed address of tv with that of the router",
        ]
    );
    for _ in 0..2 {
        server.go_back(id, 0, false).await;
        server.wait_for_config(id, ConfigState::Changed).await;
        assert_eq!(sorted(&agent.config("wireless")), sorted(&original));
        let dhcp = agent.config("dhcp");
        assert!(dhcp.contains("192.168.1.20") && !dhcp.contains("mgh"));
        // The settings are still there.
        server.apply(false).await;
        server.wait_for_config(id, ConfigState::Unspecified).await;
        assert_eq!(agent.config("wireless"), wireless);
    }
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_router_decides_what_the_server_may_do(db: PgPool) {
    let (server, ca) = setup(db).await;
    let wireless = (WIRELESS.replace("\toption disabled '1'\n", ""))
        .replace("'none'", "'psk2'\n\toption key 'only here'");
    let dir = router_dir(&ca, &wireless);
    let limit = |config: &std::path::Path, limits: &[&str]| {
        let limits: String = (limits.iter())
            .map(|l| format!("\toption {l} '1'\n"))
            .collect();
        let text = format!("config agent 'agent'\n\toption enabled '1'\n{limits}");
        fs::write(config.join("config/openwrt-mgmt"), text).unwrap();
    };
    limit(dir.path(), &["only_monitor", "no_wifi_passwords"]);
    let (agent, id) = server.enroll(dir).await;
    let limits = async || server.detail(id).await.report.and_then(|r| r.limits);
    server
        .wait(|all| all.iter().any(|d| d.summary.is_some()))
        .await;
    assert!(limits().await.unwrap().only_monitor);
    server.wait_for_config(id, ConfigState::OnlyMonitored).await;
    server.save_wifi("Home", "correct horse").await;
    server.wait_for_config(id, ConfigState::OnlyMonitored).await;
    assert!(
        server.preview().await.changes[0]
            .problem
            .contains("only allows monitoring")
    );
    let path = format!("/api/devices/{id}/restart");
    let refused = server.send(Method::POST, &path, ()).await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let path = format!("/api/devices/{id}/import");
    let found: Import = decode(server.send(Method::GET, &path, ()).await).await;
    assert!(found.items[0].problem.contains("passwords"));

    // The server does not know about new limits yet, so the router has to refuse.
    limit(agent.dir.path(), &[]);
    let agent = Agent::start(agent.stop(), server.port, "");
    server.wait_for_config(id, ConfigState::Changed).await;
    limit(agent.dir.path(), &["only_monitor"]);
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::OnlyMonitored).await;
    let last = &server.detail(id).await.revisions[0];
    assert_eq!(last.state(), RevisionState::Failed);
    assert!(last.reason.contains("only allows monitoring"), "{last:?}");
    assert_eq!(agent.config("wireless"), wireless);
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_failure_stops_the_rollout(db: PgPool) {
    let (server, ca) = setup(db).await;
    // The agent does not touch what somebody else called like a section of the site.
    let bad = format!("{WIRELESS}\nconfig wifi-iface 'mgw1_radio0'\n\toption ssid 'Other'\n");
    let (bad, bad_id) = server.enroll(router_dir(&ca, &bad)).await;
    let (good, good_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    for id in [bad_id, good_id] {
        server.wait_for_config(id, ConfigState::Unspecified).await;
    }
    server.save_wifi("Home", "first password").await;
    // Routers with the same name come in the order they were added.
    server
        .wait(|all| all.iter().all(|d| d.config() == ConfigState::Changed))
        .await;
    server.apply(false).await;
    server.wait_for_config(bad_id, ConfigState::Failed).await;
    server.wait_for_config(good_id, ConfigState::Changed).await;
    let cancelled = server.detail(good_id).await.revisions[0].state();
    assert_eq!(cancelled, RevisionState::Cancelled);
    assert_eq!(good.config("wireless"), WIRELESS);

    // Once the bad one is out of the way, the other gets it.
    server
        .change(Method::DELETE, &format!("/api/devices/{bad_id}"), ())
        .await;
    server.apply(false).await;
    server
        .wait_for_config(good_id, ConfigState::Unspecified)
        .await;
    assert!(good.config("wireless").contains("Home"));
    bad.stop();
    good.stop();
}

/// The installation restarts the agent, which would undo a config that is being
/// tested at that moment.
#[sqlx::test(migrator = "MIGRATOR")]
async fn a_config_waits_until_the_agent_is_updated(db: PgPool) {
    use server_message::Body::{Upgrade, Welcome};
    let (server, ca) = setup(db.clone()).await;
    let set = async |change: &str| {
        let query = sqlx::AssertSqlSafe(format!("UPDATE device SET {change}"));
        sqlx::query(query).execute(&db).await.unwrap();
    };
    let apply = async |ssid: &str| {
        server.save_wifi(ssid, "first password").await;
        server.apply(false).await;
    };
    let moment = async || tokio::time::sleep(Duration::from_secs(1)).await;
    let mut status = Status {
        protocol_version: 4,
        agent_version: "0.0.1".into(),
        ..Default::default()
    };
    let token = server.add_site_and_token().await;
    let router = Scripted::connect(&server, &ca, &token, status.clone());
    let id = server.wait_for_device("pending", true, false).await;
    let approve = format!("/api/devices/{id}/approve");
    server.change(Method::POST, &approve, ()).await;
    router.wait(|b| matches!(b, Welcome(w) if w.approved)).await;
    router.report(None);
    router.wait(|b| matches!(b, Upgrade(_))).await;

    apply("One").await;
    moment().await;
    assert!(router.configs().is_empty(), "it was just told to update");
    server.wait_for_config(id, ConfigState::Queued).await;
    router.step(UpgradeStep::Downloading);
    set("update_sent_at = now() - interval '10 minutes'").await;
    router.report(None);
    moment().await;
    assert!(router.configs().is_empty(), "it is still downloading");

    // The new agent says where the update is right after it connected.
    drop(router);
    status.agent_version = env!("CARGO_PKG_VERSION").into();
    let router = Scripted::connect(&server, &ca, "", status.clone());
    router.wait(|b| matches!(b, Welcome(_))).await;
    moment().await;
    assert!(router.configs().is_empty(), "it has not said anything yet");
    router.step(UpgradeStep::Installing);
    router.report(None);
    moment().await;
    assert!(router.configs().is_empty(), "the old one may come back");
    router.step(UpgradeStep::Unspecified);
    router.wait_for_config(1).await;
    status.applied_revision = 1;
    router.say(agent_message::Body::Status(status.clone()));
    server.wait_for_config(id, ConfigState::Unspecified).await;

    // One that failed is over.
    set("update_sent = '9.9.9', update_sent_at = now()").await;
    apply("Two").await;
    moment().await;
    assert_eq!(router.configs(), [1]);
    router.report(Some(UpgradeFailure {
        version: "9.9.9".into(),
        reason: "no luck".into(),
        ..Default::default()
    }));
    router.wait_for_config(2).await;
    status.applied_revision = 2;
    router.say(agent_message::Body::Status(status));
    server.wait_for_config(id, ConfigState::Unspecified).await;

    // One that hangs does not hold up the config forever.
    set("update_sent_at = now(), update_error = ''").await;
    router.step(UpgradeStep::Downloading);
    apply("Three").await;
    moment().await;
    assert_eq!(router.configs(), [1, 2]);
    set("update_sent_at = now() - interval '31 minutes'").await;
    router.report(None);
    router.wait_for_config(3).await;
}

/// Trying again must not look as if it had worked, or nobody gets an alert.
#[sqlx::test(migrator = "MIGRATOR")]
async fn an_update_fails_until_it_works(db: PgPool) {
    use server_message::Body::{Upgrade, Welcome};
    let (server, ca) = setup(db.clone()).await;
    let set = async |change: &str| {
        let query = sqlx::AssertSqlSafe(format!("UPDATE device SET {change}"));
        sqlx::query(query).execute(&db).await.unwrap();
    };
    let moment = async || tokio::time::sleep(Duration::from_secs(1)).await;
    let mut status = Status {
        protocol_version: 4,
        agent_version: "0.0.1".into(),
        ..Default::default()
    };
    let token = server.add_site_and_token().await;
    let router = Scripted::connect(&server, &ca, &token, status.clone());
    let id = server.wait_for_device("pending", true, false).await;
    let approve = format!("/api/devices/{id}/approve");
    server.change(Method::POST, &approve, ()).await;
    router.wait(|b| matches!(b, Welcome(w) if w.approved)).await;
    router.report(None);
    router.wait(|b| matches!(b, Upgrade(_))).await;
    let failing = "openwrt_mgmt_router_agent_update_failing_seconds";
    assert_eq!(server.gauge(failing, id).await, 0.0);

    let failure = UpgradeFailure {
        version: env!("CARGO_PKG_VERSION").into(),
        reason: "no space".into(),
        ..Default::default()
    };
    router.report(Some(failure.clone()));
    moment().await;
    set("update_sent_at = now() - interval '11 minutes'").await;
    router.heard.lock().unwrap().clear();
    router.report(Some(failure.clone()));
    router.wait(|b| matches!(b, Upgrade(_))).await;
    set("update_failing_since = now() - interval '2 hours'").await;
    router.report(None);
    moment().await;
    let device = server.overview().await.devices.remove(0);
    assert_eq!(device.agent_update(), AgentUpdate::Running);
    assert!(server.gauge(failing, id).await > 7000.0);
    router.report(Some(failure));
    moment().await;
    assert!(server.gauge(failing, id).await > 7000.0);

    drop(router);
    status.agent_version = env!("CARGO_PKG_VERSION").into();
    let router = Scripted::connect(&server, &ca, "", status);
    router.wait(|b| matches!(b, Welcome(_))).await;
    router.report(None);
    moment().await;
    // The next version starts from zero.
    set("agent_version = '0.0.1'").await;
    assert_eq!(server.gauge(failing, id).await, 0.0);
}

/// Old agents download the new version each time before they notice.
#[sqlx::test(migrator = "MIGRATOR")]
async fn an_old_agent_only_updates_with_enough_flash(db: PgPool) {
    use server_message::Body::{Upgrade, Welcome};
    let (server, ca) = setup(db.clone()).await;
    let status = Status {
        protocol_version: 4,
        agent_version: "0.0.1".into(),
        ..Default::default()
    };
    let token = server.add_site_and_token().await;
    let router = Scripted::connect(&server, &ca, &token, status);
    let id = server.wait_for_device("pending", true, false).await;
    let approve = format!("/api/devices/{id}/approve");
    server.change(Method::POST, &approve, ()).await;
    router.wait(|b| matches!(b, Welcome(w) if w.approved)).await;
    let has_free = |storage_available| {
        let system = System {
            storage_total: 8_000_000,
            storage_available,
            ..Default::default()
        };
        router.say(agent_message::Body::Report(Box::new(Report {
            system: Some(system),
            ..Default::default()
        })));
    };
    has_free(1_528_000);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let is_told = |b: &server_message::Body| matches!(b, Upgrade(_));
    assert!(!router.heard.lock().unwrap().iter().any(is_told));
    let device = server.overview().await.devices.remove(0);
    assert_eq!(device.agent_update(), AgentUpdate::Failed);
    let message = device.agent_update_message;
    assert!(
        message.contains("1.52 MB, and this version needs 2.5 MB"),
        "{message}"
    );

    has_free(3_000_000);
    router.wait(is_told).await;
}

/// Edits a file of a router that is not connected.
fn edit(dir: &TempDir, name: &str, from: &str, to: &str) -> String {
    let path = dir.path().join("config").join(name);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{text}");
    fs::write(&path, text.replace(from, to)).unwrap();
    text.replace(from, to)
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_queued_config_does_not_undo_later_edits(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (agent, id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server.save_wifi("Home", "first password").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    let dir = agent.stop();
    server.wait_for_device("offline", false, true).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Queued).await;
    let edited = edit(
        &dir,
        "wireless",
        "option channel '36'",
        "option channel '100'",
    );

    // Without the right key, the router stays online but gets nothing.
    sqlx::query("UPDATE revision SET config = 'garbage that is long enough'")
        .execute(&db)
        .await
        .unwrap();
    let agent = Agent::start(dir, server.port, "");
    server.wait_for_device("online", true, true).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    server.wait_for_device("still online", true, true).await;
    server
        .change(Method::POST, &format!("/api/devices/{id}/cancel"), ())
        .await;
    server.wait_for_config(id, ConfigState::Changed).await;

    let dir = agent.stop();
    server.wait_for_device("offline", false, true).await;
    server.apply(false).await;
    let edited = edited.replace("'100'", "'104'");
    edit(&dir, "wireless", "'100'", "'104'");
    let agent = Agent::start(dir, server.port, "");
    let failed = server.wait_for_config(id, ConfigState::Failed).await;
    assert!(failed.config_message.contains("changed on the router"));
    assert_eq!(agent.config("wireless"), edited);

    // Looking at it again takes the edit into account.
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(agent.config("wireless").contains("option channel '104'"));
    agent.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_restored_backup_does_not_hide_what_a_router_has(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (agent, id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    let run = async |query: &'static str| sqlx::query(query).execute(&db).await.unwrap();
    server.save_wifi("Home", "first password").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    run("CREATE TABLE backup AS SELECT settings FROM site").await;
    server.save_wifi("New", "first password").await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(server.preview().await.changes.is_empty());

    // The router has just said that it works, and that is not stored yet.
    run("UPDATE revision SET state = 'sent' WHERE number = 2").await;
    server.wait_for_config(id, ConfigState::Sent).await;
    assert!(server.preview().await.changes.is_empty());

    // The backup is from before that, and another change was about to be sent.
    run("UPDATE site SET settings = (SELECT settings FROM backup)").await;
    run("UPDATE revision SET state = 'queued', config = 'another one' WHERE number = 2").await;
    let server = server.restart().await;
    server.wait_for_config(id, ConfigState::Changed).await;
    assert_eq!(server.preview().await.changes[0].warnings.len(), 1);
    // Also if the backup knows nothing of it.
    run("DELETE FROM revision WHERE number = 2").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    assert!(agent.config("wireless").contains("New"));
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    assert!(!agent.config("wireless").contains("New"));
    assert!(server.preview().await.changes.is_empty());
    agent.stop();
}

/// The README says the same.
const BACKUP: &str = r#"pg_dump --format=custom "$DATABASE_URL" >openwrt-mgmt.dump"#;
const RESTORE: &str = r#"pg_restore --no-owner --exit-on-error --single-transaction --dbname="$DATABASE_URL" <openwrt-mgmt.dump"#;

/// Runs a command of the README on the database of the test.
fn in_shell(command: &str, dir: &TempDir, db: &PgPool) {
    let readme = include_str!("../../../README.md");
    assert!(readme.contains(command), "not in the README: {command}");
    let server = std::env::var("DATABASE_URL").unwrap();
    let name = db.connect_options().get_database().unwrap().to_string();
    let url = format!("{}/{name}", server.rsplit_once('/').unwrap().0);
    let mut shell = Command::new("sh");
    let shell = shell.args(["-c", command]).current_dir(dir.path());
    assert!(shell.env("DATABASE_URL", url).status().unwrap().success());
}

/// The database is gone, and an older one takes its place.
async fn lose_and_restore(db: PgPool, dir: &TempDir) -> PgPool {
    let options = db.connect_options().as_ref().clone();
    let name = options.get_database().unwrap().to_string();
    db.close().await;
    let server = std::env::var("DATABASE_URL").unwrap();
    let admin = PgPool::connect(&server).await.unwrap();
    for query in [
        format!("DROP DATABASE \"{name}\" WITH (FORCE)"),
        format!("CREATE DATABASE \"{name}\""),
    ] {
        let query = sqlx::query(sqlx::AssertSqlSafe(query));
        query.execute(&admin).await.unwrap();
    }
    admin.close().await;
    let db = PgPool::connect_with(options).await.unwrap();
    in_shell(RESTORE, dir, &db);
    migrate(&db).await.unwrap();
    db
}

/// Everything that is encrypted.
async fn stored(db: &PgPool) -> Vec<Vec<u8>> {
    let query = "SELECT settings FROM site WHERE settings IS NOT NULL UNION ALL
         SELECT sealed FROM webhook UNION ALL
         (SELECT config FROM revision ORDER BY device_id, number)";
    sqlx::query_scalar(query).fetch_all(db).await.unwrap()
}

impl Server {
    /// Asks like a program. `None` if the key is not known.
    async fn overview_with(&self, key: &str) -> Option<Overview> {
        let request = Request::get("/api/overview")
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .body(Body::empty());
        let response = self.request(request.unwrap()).await;
        match response.status() {
            StatusCode::UNAUTHORIZED => None,
            _ => Some(decode(response).await),
        }
    }

    async fn create_key(&self, name: &str) -> String {
        let request = CreateApiKeyRequest {
            name: name.into(),
            role: Role::Editor.into(),
            ..Default::default()
        };
        let created = self.send(Method::POST, "/api/keys", request).await;
        decode::<CreatedApiKey>(created).await.key
    }

    async fn site(&self) -> SiteDetail {
        let site = self.overview().await.sites[0].id;
        decode(
            self.send(Method::GET, &format!("/api/sites/{site}"), ())
                .await,
        )
        .await
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
#[ignore = "needs pg_dump and pg_restore of the same version as Postgres: mise run restore"]
async fn a_lost_database_comes_back_from_a_backup(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (agent, id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server.save_wifi("One", "first password").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply(false).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let hook = SaveWebhookRequest {
        format: WebhookFormat::Ntfy.into(),
        url: "https://ntfy.example/secret".into(),
    };
    let saved = server.send(Method::PUT, "/api/webhook", hook).await;
    assert_eq!(saved.status(), StatusCode::OK);
    let known_key = server.create_key("before").await;

    // When the backup is made, one change goes back unless someone keeps it, and another
    // one waits for a router that is offline.
    server.save_wifi("Two", "").await;
    server.apply_for(15, false).await;
    let on_trial = |all: &[Device]| {
        let rollout = all[0].rollout.as_ref();
        rollout.is_some_and(|r| r.state() == RolloutState::Trial)
    };
    server.wait(on_trial).await;
    let token = server.add_site_and_token().await;
    let away = Scripted::connect(&server, &ca, &token, new_agent(0));
    let devices = server.wait(|all| all.len() == 2).await;
    let away_id = devices.iter().find(|d| d.id != id).unwrap().id;
    let approve = format!("/api/devices/{away_id}/approve");
    server.change(Method::POST, &approve, ()).await;
    away.wait(|b| matches!(b, server_message::Body::Welcome(w) if w.approved))
        .await;
    away.report(None);
    server.wait_for_config(away_id, ConfigState::Changed).await;
    drop(away);
    server
        .wait(|all| all.iter().any(|d| d.id == away_id && !d.online))
        .await;
    server.apply(false).await;
    server.wait_for_config(away_id, ConfigState::Queued).await;
    in_shell(BACKUP, &ca, &db);

    // Life goes on: what was open is decided, and there are another change, key and router.
    let path = format!("/api/devices/{id}/revisions/2/keep");
    server.change(Method::POST, &path, ()).await;
    let path = format!("/api/devices/{away_id}/cancel");
    server.change(Method::POST, &path, ()).await;
    server.save_wifi("Three", "").await;
    server.apply(false).await;
    let applied = async |server: &Server, id: i64, ssid: &str, agent: &Agent| {
        server.wait_for_config(id, ConfigState::Unspecified).await;
        let wireless = agent.config("wireless");
        assert!(wireless.contains(&format!("option ssid '{ssid}'")));
        assert!(wireless.contains("option key 'first password'"));
        wireless
    };
    let wireless = applied(&server, id, "Three", &agent).await;
    let lost_key = server.create_key("after").await;
    let (newcomer, newcomer_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server
        .wait_for_config(newcomer_id, ConfigState::Changed)
        .await;
    server.apply(false).await;
    applied(&server, newcomer_id, "Three", &newcomer).await;

    let cookie = server.cookie.clone();
    let (db, tls, port) = server.stop().await;
    let db = lose_and_restore(db, &ca).await;
    // It is from yesterday.
    sqlx::query("UPDATE rollout SET undo_at = undo_at - interval '1 day'")
        .execute(&db)
        .await
        .unwrap();
    let before = stored(&db).await;
    assert_eq!(before.len(), 5);

    // Without the right key, the routers are there, and nothing gets lost.
    let mut db = db;
    let mut tls = tls;
    for key in [None, Some("a5")] {
        let server = Server::start_with(db, tls, port, key, None).await;
        server
            .wait(|all| all.iter().any(|d| d.id == id && d.online))
            .await;
        server.wait_for_config(id, ConfigState::Blocked).await;
        let site = server.site().await;
        assert!(site.unavailable.contains("ENCRYPTION_KEY"), "{site:?}");
        let save = SaveSiteRequest {
            name: site.name,
            version: site.version,
            settings: Some(SiteSettings::default()),
        };
        let path = format!("/api/sites/{}", server.overview().await.sites[0].id);
        let refused = server.send(Method::PUT, &path, save).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert_eq!(stored(&server.db).await, before);
        assert_eq!(agent.config("wireless"), wireless);
        (db, tls, _) = server.stop().await;
    }

    // The key was changed after the backup, so it takes both, and later only the new one.
    let server = Server::start_with(db, tls, port, Some("a5"), Some(KEY)).await;
    let (db, tls, port) = server.stop().await;
    let mut server = Server::start_with(db, tls, port, Some("a5"), None).await;

    // Everyone has to log in again, but programs from before the backup still work.
    let valid = std::mem::replace(&mut server.cookie, cookie);
    let ended = server.send(Method::GET, "/api/overview", ()).await;
    assert_eq!(ended.status(), StatusCode::UNAUTHORIZED);
    server.cookie = valid;
    let events: Events = decode(server.send(Method::GET, "/api/events", ()).await).await;
    let restored = events.events.iter();
    let restored = restored.filter(|e| e.kind() == EventKind::DatabaseRestored);
    let restored: Vec<&str> = restored.map(|e| &*e.detail).collect();
    assert_eq!(
        restored,
        ["Changes that waited: 1 cancelled. Changes on trial: 1 kept"]
    );
    assert_eq!(server.overview().await.devices.len(), 2);
    assert!(server.overview_with(&known_key).await.is_some());
    assert!(server.overview_with(&lost_key).await.is_none());
    let site = server.site().await;
    assert_eq!(site.unavailable, "");
    assert_eq!(site.settings.unwrap().wifi[0].ssid, "Two");
    let hook: Webhook = decode(server.send(Method::GET, "/api/webhook", ()).await).await;
    assert_eq!(hook.format(), WebhookFormat::Ntfy);

    // The router is back by itself, and keeps what it has. Nobody knows that here.
    server
        .wait(|all| all.iter().any(|d| d.id == id && d.online))
        .await;
    server.wait_for_config(id, ConfigState::Changed).await;
    let changes = server.preview().await.changes;
    let change = |id: i64| changes.iter().find(|c| c.device_id == id).unwrap();
    assert!(change(id).warnings[0].contains("a backup was restored"));
    // The other one may have any config until it says so.
    assert!(change(away_id).problem.contains("not been online since"));
    let away = Scripted::connect(&server, &ca, "", new_agent(0));
    server.wait_for_config(away_id, ConfigState::Changed).await;
    away.report(None);
    // More than enough for what was open in the backup.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(agent.config("wireless"), wireless);
    assert_eq!(away.configs(), Vec::<u64>::new());
    assert!(
        server
            .overview()
            .await
            .devices
            .iter()
            .all(|d| d.rollout.is_none())
    );

    // A change gets a number that neither has seen: one had 3, the other maybe 1.
    server.apply(false).await;
    away.wait_for_config(2).await;
    away.say(agent_message::Body::Status(new_agent(2)));
    applied(&server, id, "Two", &agent).await;
    server
        .wait_for_config(away_id, ConfigState::Unspecified)
        .await;
    assert_eq!(server.detail(id).await.revisions[0].number, 4);

    // The one from after the backup still works, and joins again with a new token.
    assert!(newcomer.config("wireless").contains("Three"));
    let (newcomer, newcomer_id) = server.enroll(newcomer.stop()).await;
    server
        .wait_for_config(newcomer_id, ConfigState::Changed)
        .await;
    let changes = server.preview().await.changes;
    assert!(changes[0].warnings[0].contains("a backup was restored"));
    server.apply(false).await;
    applied(&server, newcomer_id, "Two", &newcomer).await;
    // The test only knows of the connections to the lost one.
    server.stop().await.0.close().await;
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_stopped_rollout_reaches_nobody(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (first, first_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    let (late, late_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server.save_wifi("Home", "first password").await;
    server
        .wait(|all| all.iter().all(|d| d.config() == ConfigState::Changed))
        .await;
    let late = late.stop();
    server
        .wait(|all| all.iter().any(|d| d.id == late_id && !d.online))
        .await;
    server.apply(false).await;
    server
        .wait_for_config(first_id, ConfigState::Unspecified)
        .await;
    server.wait_for_config(late_id, ConfigState::Queued).await;

    // As if it had been sent over a dead connection, and then cancelled.
    sqlx::query("UPDATE revision SET state = 'sent' WHERE state = 'queued'")
        .execute(&db)
        .await
        .unwrap();
    server
        .change(Method::POST, &format!("/api/devices/{late_id}/cancel"), ())
        .await;
    let late = Agent::start(late, server.port, "");
    server.wait(|all| all.iter().all(|d| d.online)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(late.config("wireless"), WIRELESS);

    // Nobody waits for a first router that is gone.
    let first = first.stop();
    let late = late.stop();
    server.wait(|all| all.iter().all(|d| !d.online)).await;
    server.save_wifi("Home 2", "").await;
    server.apply(false).await;
    server.wait_for_config(late_id, ConfigState::Queued).await;
    server
        .change(Method::DELETE, &format!("/api/devices/{first_id}"), ())
        .await;
    server.wait_for_config(late_id, ConfigState::Changed).await;
    drop((first, late));
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_router_restarts_when_nothing_else_is_going_on(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let router = router_dir(&ca, WIRELESS);
    let here = |name: &str| router.path().join(name).display().to_string();
    let ubus = format!("#!/bin/sh\ncat {}\n", here("info"));
    add_program(&router, "ubus", &ubus);
    let reboot = format!("#!/bin/sh\necho \"$@\" >>{}\n", here("reboots"));
    add_program(&router, "reboot", &reboot);
    fs::write(here("info"), r#"{"uptime": 200}"#).unwrap();
    let (agent, id) = server.enroll(router).await;
    server.wait_for_config(id, ConfigState::Unspecified).await;
    let path = format!("/api/devices/{id}/restart");
    let refused = async |why: &str| {
        let response = server.send(Method::POST, &path, ()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body).into_owned();
        assert!(body.contains(why), "{body}");
    };
    refused("only just started").await;
    let file = |name: &str| agent.dir.path().join(name);
    fs::write(file("info"), r#"{"uptime": 400}"#).unwrap();

    let update = |change: &'static str| sqlx::query(change).execute(&db);
    update("INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, state, config) SELECT org_id, id, 9, 1, true, false, 'sent', '' FROM device").await.unwrap();
    refused("testing a config").await;
    update("DELETE FROM revision").await.unwrap();
    update("UPDATE device SET protocol_version = 5")
        .await
        .unwrap();
    refused("Update the agent").await;
    update("UPDATE device SET protocol_version = 6")
        .await
        .unwrap();
    // The agent looks for itself too. This is what the other process leaves.
    fs::write(file("run/step"), "2").unwrap();
    refused("agent is being updated").await;
    assert!(!file("reboots").exists());
    fs::remove_file(file("run/step")).unwrap();

    server.change(Method::POST, &path, ()).await;
    let asked =
        "SELECT count(*) FROM event WHERE kind = 'EVENT_KIND_RESTART_REQUESTED' AND actor <> ''";
    let asked: i64 = sqlx::query_scalar(asked).fetch_one(&db).await.unwrap();
    assert!(asked > 0);
    // It answers before the program has run.
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(file("reboots")).unwrap_or_default() != "-d 2\n" {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    agent.stop();
    server.wait(|all| all.iter().all(|d| !d.online)).await;
    refused("offline").await;
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn shows_the_log_of_a_router(db: PgPool) {
    let (server, ca) = setup(db).await;
    let router = router_dir(&ca, WIRELESS);
    let logread = r#"#!/bin/sh
[ "$*" = "-l 500" ] && printf 'netifd: \033[1mWAN is up\nkernel: %s\n' "$(printf '%0900d' 1)""#;
    add_program(&router, "logread", logread);
    fs::create_dir(router.path().join("run")).unwrap();
    let kept = SystemLog {
        before_revert: vec!["netifd: WAN is down".into()],
        reverted_revision: 7,
        ..Default::default()
    };
    fs::write(router.path().join("run/reverted.log"), kept.encode_to_vec()).unwrap();
    let (_agent, id) = server.enroll(router).await;
    server.wait_for_device("online", true, true).await;
    let path = format!("/api/devices/{id}/log");
    let log: SystemLog = decode(server.send(Method::POST, &path, ()).await).await;
    assert_eq!(log.lines[0], "netifd: [1mWAN is up");
    assert_eq!((log.lines.len(), log.lines[1].len()), (2, 400));
    assert_eq!(log.before_revert, kept.before_revert);
    assert_eq!(log.reverted_revision, 7);
}

/// Two routers of a site with a Wi-Fi that both can have, and a client on the second.
struct Pair {
    server: Server,
    ca: TempDir,
    /// With their ids.
    routers: Vec<(Scripted, i64)>,
}

fn new_agent(applied: u64) -> Status {
    Status {
        protocol_version: 5,
        agent_version: env!("CARGO_PKG_VERSION").into(),
        applied_revision: applied,
        ..Default::default()
    }
}

impl Pair {
    async fn start(db: PgPool) -> Self {
        let (server, ca) = setup(db).await;
        let mut routers: Vec<(Scripted, i64)> = Vec::new();
        for key in 1..=2 {
            let token = server.add_site_and_token().await;
            let router = Scripted::connect_as(key, &server, &ca, &token, new_agent(0));
            let is_new = |d: &Device| routers.iter().all(|(_, id)| *id != d.id);
            let devices = server.wait(|all| all.iter().any(is_new)).await;
            let id = devices.iter().find(|d| is_new(d)).unwrap().id;
            let approve = format!("/api/devices/{id}/approve");
            server.change(Method::POST, &approve, ()).await;
            router
                .wait(|b| matches!(b, server_message::Body::Welcome(w) if w.approved))
                .await;
            routers.push((router, id));
        }
        let pair = Self {
            server,
            ca,
            routers,
        };
        pair.report(0, &[]);
        pair.report(1, &["phone"]);
        pair.server.save_wifi("One", "first password").await;
        let changed = |d: &Device| d.config() == ConfigState::Changed;
        pair.server.wait(|all| all.iter().all(changed)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        pair
    }

    fn report(&self, router: usize, clients: &[&str]) {
        self.routers[router].0.report_with(clients, None);
    }

    /// The router gets this revision, and it works.
    async fn takes(&self, router: usize, revision: u64) {
        let (router, id) = &self.routers[router];
        router.wait_for_config(revision).await;
        router.say(agent_message::Body::Status(new_agent(revision)));
        let applied = async || -> i64 {
            let query = "SELECT count(*) FROM revision
                 WHERE device_id = $1 AND number = $2 AND state = 'applied'";
            let query = sqlx::query_scalar(query).bind(id).bind(revision as i64);
            query.fetch_one(&self.server.db).await.unwrap()
        };
        while applied().await == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_for(&self, states: [RolloutState; 2]) {
        let has = |d: &Device| {
            let router = self.routers.iter().position(|(_, id)| *id == d.id);
            let state = d.rollout.as_ref().map(|r| r.state());
            state.unwrap_or_default() == states[router.unwrap()]
        };
        self.server.wait(|all| all.iter().all(has)).await;
    }

    async fn set(&self, change: &str) {
        let query = sqlx::AssertSqlSafe(format!("UPDATE rollout SET {change}"));
        sqlx::query(query).execute(&self.server.db).await.unwrap();
    }

    /// Presses a button about the last change of a router.
    async fn decide(&self, router: usize, revision: u64, what: &str) -> StatusCode {
        let id = self.routers[router].1;
        let path = format!("/api/devices/{id}/revisions/{revision}/{what}");
        self.server.send(Method::POST, &path, ()).await.status()
    }

    async fn is_refused(&self) -> bool {
        let items = self.server.preview().await.changes.into_iter();
        let item = |c: openwrt_mgmt_proto::portal::PlannedChange| Item {
            device_id: c.device_id,
            digest: c.digest,
            overwrite: false,
        };
        let request = ApplyRequest {
            items: items.map(item).collect(),
            ..Default::default()
        };
        assert!(!request.items.is_empty());
        let response = self.server.send(Method::POST, "/api/apply", request).await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        status == StatusCode::BAD_REQUEST && body.starts_with(b"The last change may still go back")
    }

    /// The server forgets what it has in memory, and one of the routers is gone.
    async fn restart(self, applied: [Option<u64>; 2]) -> Self {
        let ids: Vec<i64> = self.routers.iter().map(|(_, id)| *id).collect();
        drop(self.routers);
        let server = self.server.restart().await;
        let mut pair = Self {
            server,
            ca: self.ca,
            routers: Vec::new(),
        };
        for ((key, id), applied) in (1..).zip(ids).zip(applied) {
            pair.connect(key, id, applied).await;
        }
        pair
    }

    async fn connect(&mut self, key: u8, id: i64, applied: Option<u64>) {
        let Some(applied) = applied else {
            let (say, _) = mpsc::channel();
            let heard = Default::default();
            return self.routers.push((Scripted { say, heard }, id));
        };
        let router = Scripted::connect_as(key, &self.server, &self.ca, "", new_agent(applied));
        router
            .wait(|b| matches!(b, server_message::Body::Welcome(_)))
            .await;
        self.routers.push((router, id));
    }
}

const NOTHING: RolloutState = RolloutState::Unspecified;

async fn moment() {
    tokio::time::sleep(Duration::from_secs(1)).await;
}

/// A router stays online with a Wi-Fi that nobody can join, and so would the others.
#[sqlx::test(migrator = "MIGRATOR")]
async fn the_others_wait_for_the_clients_of_the_first(db: PgPool) {
    use RolloutState::{Paused, Waiting};
    let pair = Pair::start(db).await;
    pair.server.apply(false).await;
    // The one with clients goes first, although it was added later.
    pair.takes(1, 1).await;
    pair.wait_for([Waiting, Waiting]).await;
    // It can join another router, which still has the old config.
    pair.report(0, &["phone"]);
    moment().await;
    assert!(pair.routers[0].0.configs().is_empty());
    let id = pair.routers[1].1;
    let device = pair.server.overview().await.devices;
    let device = device.iter().find(|d| d.id == id).unwrap();
    let clients = device.returned_clients.as_ref().unwrap();
    assert_eq!((clients.before, clients.back, clients.here), (1, 1, 0));
    assert_eq!(device.rollout.as_ref().unwrap().first, id);
    let gauge = "openwrt_mgmt_router_rollout_waits";
    assert_eq!(pair.server.gauge(gauge, id).await, 0.0);

    pair.set("works_since = now() - interval '6 minutes'").await;
    pair.wait_for([Paused, Paused]).await;
    assert_eq!(pair.server.gauge(gauge, id).await, 1.0);
    let pair = pair.restart([Some(0), Some(1)]).await;
    pair.report(1, &["stranger"]);
    moment().await;
    assert!(pair.routers[0].0.configs().is_empty());
    pair.wait_for([Paused, Paused]).await;

    pair.report(1, &["phone"]);
    pair.takes(0, 1).await;
    pair.wait_for([NOTHING, NOTHING]).await;
    assert_eq!(pair.server.gauge(gauge, id).await, 0.0);
}

/// It was offline, or the server has just started.
#[sqlx::test(migrator = "MIGRATOR")]
async fn the_first_says_who_is_there_before_it_changes(db: PgPool) {
    use RolloutState::Waiting;
    let pair = Pair::start(db).await;
    let pair = pair.restart([Some(0), Some(0)]).await;
    pair.server.apply(false).await;
    moment().await;
    assert!(pair.routers.iter().all(|(r, _)| r.configs().is_empty()));
    pair.report(1, &[]);
    pair.report(0, &["phone"]);
    pair.takes(0, 1).await;
    pair.wait_for([Waiting, Waiting]).await;
    assert!(pair.routers[1].0.configs().is_empty());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn an_admin_decides_about_a_paused_rollout(db: PgPool) {
    use RolloutState::{Undoing, Waiting};
    let pair = Pair::start(db).await;
    pair.server.apply(false).await;
    assert_eq!(pair.decide(1, 1, "continue").await, StatusCode::BAD_REQUEST);
    pair.takes(1, 1).await;
    pair.wait_for([Waiting, Waiting]).await;

    // Another change for the first router: what the others wait for is over.
    let id = pair.routers[1].1;
    pair.server.go_back(id, 1, false).await;
    pair.wait_for([NOTHING, NOTHING]).await;
    pair.takes(1, 2).await;
    pair.report(1, &["phone"]);
    moment().await;
    assert!(pair.routers[0].0.configs().is_empty());

    pair.server.save_wifi("Two", "").await;
    pair.server.apply(false).await;
    pair.takes(1, 3).await;
    pair.wait_for([Waiting, Waiting]).await;
    // Whichever router they look at, and twice.
    for router in [0, 1] {
        let revision = [2, 3][router];
        let done = pair.decide(router, revision, "continue").await;
        assert_eq!(done, StatusCode::NO_CONTENT);
    }
    pair.takes(0, 2).await;
    pair.wait_for([NOTHING, NOTHING]).await;
    // This one is for the history.
    assert_eq!(pair.decide(1, 3, "undo").await, StatusCode::BAD_REQUEST);

    // The clients still have to be back, so going back is possible here.
    pair.report(1, &["phone"]);
    moment().await;
    pair.server.save_wifi("Three", "").await;
    pair.server.apply(false).await;
    pair.takes(1, 4).await;
    // Until it has said what it has now, the server cannot tell what to change.
    let pair = pair.restart([Some(2), Some(4)]).await;
    for _ in 0..2 {
        let done = pair.decide(1, 4, "undo").await;
        assert_eq!(done, StatusCode::NO_CONTENT);
    }
    assert_eq!(pair.decide(1, 4, "continue").await, StatusCode::BAD_REQUEST);
    pair.wait_for([NOTHING, Undoing]).await;
    pair.report(1, &[]);
    pair.takes(1, 5).await;
    pair.wait_for([NOTHING, NOTHING]).await;
    assert!(pair.routers[0].0.configs().is_empty());
    let revisions = pair.server.detail(id).await.revisions;
    assert_eq!((revisions.len(), revisions[0].number), (5, 5));
    let apply = {
        let heard = pair.routers[1].0.heard.lock().unwrap();
        let apply = heard.iter().find_map(|b| match b {
            server_message::Body::Apply(apply) => Some(format!("{apply:?}")),
            _ => None,
        });
        apply.unwrap()
    };
    assert!(apply.contains("\"Two\"") && !apply.contains("\"Three\""));
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_change_goes_back_unless_someone_keeps_it(db: PgPool) {
    use RolloutState::{Trial, Undoing};
    let pair = Pair::start(db).await;
    pair.server.apply_for(15, false).await;
    pair.takes(1, 1).await;
    pair.report(1, &["phone"]);
    pair.takes(0, 1).await;
    pair.wait_for([Trial, Trial]).await;
    let left = async |pair: &Pair| {
        let device = pair.server.overview().await.devices.remove(0);
        device.rollout.unwrap().seconds_left.unwrap()
    };
    assert!((850..=900).contains(&left(&pair).await));

    // What would it go back to?
    pair.server.save_wifi("Two", "").await;
    assert!(pair.is_refused().await);
    let restore = format!("/api/devices/{}/revisions/0/restore", pair.routers[0].1);
    let restore = pair
        .server
        .send(Method::POST, &restore, RestoreRequest::default());
    assert_eq!(restore.await.status(), StatusCode::BAD_REQUEST);
    for _ in 0..2 {
        let kept = pair.decide(0, 1, "keep").await;
        assert_eq!(kept, StatusCode::NO_CONTENT);
    }
    assert_eq!(pair.decide(0, 1, "undo").await, StatusCode::BAD_REQUEST);
    pair.wait_for([NOTHING, NOTHING]).await;

    pair.server.apply_for(15, false).await;
    pair.takes(1, 2).await;
    pair.report(1, &["phone"]);
    pair.takes(0, 2).await;
    // The server was away, so nobody could keep it. One router is offline.
    pair.server.wait(|all| all.iter().all(|d| d.online)).await;
    let mut pair = pair;
    pair.server.watch.abort();
    pair.set("undo_at = now() - interval '1 hour'").await;
    pair = pair.restart([None, Some(2)]).await;
    pair.report(1, &["phone"]);
    moment().await;
    pair.wait_for([Trial, Trial]).await;
    assert!((250..=300).contains(&left(&pair).await));

    pair.set("undo_at = now()").await;
    pair.takes(1, 3).await;
    pair.wait_for([Undoing, NOTHING]).await;
    let revisions = pair.server.detail(pair.routers[1].1).await.revisions;
    assert_eq!(revisions[0].author, "Nobody kept it");
    assert_eq!(pair.decide(1, 2, "keep").await, StatusCode::BAD_REQUEST);
    let id = pair.routers.remove(0).1;
    pair.connect(1, id, Some(2)).await;
    pair.routers.reverse();
    pair.report(0, &[]);
    pair.takes(0, 3).await;
    // The settings stay, so there is something to apply again.
    let changed = |d: &Device| d.config() == ConfigState::Changed && d.rollout.is_none();
    pair.server.wait(|all| all.iter().all(changed)).await;
}

/// The real agent, and one where nobody knows what was there before.
#[sqlx::test(migrator = "MIGRATOR")]
async fn going_back_brings_the_old_config_or_says_why_not(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (agent, id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    let undo = async |revision: i64| {
        let path = format!("/api/devices/{id}/revisions/{revision}/undo");
        server.change(Method::POST, &path, ()).await;
    };
    let state = async |state: RolloutState| {
        let has = |d: &Device| d.rollout.as_ref().is_some_and(|r| r.state() == state);
        server.wait(|all| all.iter().all(has)).await.remove(0)
    };
    server.save_wifi("Home", "first password").await;
    server.wait_for_config(id, ConfigState::Changed).await;
    server.apply_for(60, false).await;
    state(RolloutState::Trial).await;
    assert!(agent.config("wireless").contains("Home"));
    undo(1).await;
    server.wait_for_config(id, ConfigState::Changed).await;
    let changed = |d: &Device| d.config() == ConfigState::Changed && d.rollout.is_none();
    server.wait(|all| all.iter().all(changed)).await;
    assert_eq!(sorted(&agent.config("wireless")), sorted(WIRELESS));

    server.apply_for(60, false).await;
    state(RolloutState::Trial).await;
    sqlx::query("DELETE FROM revision WHERE number < 3")
        .execute(&db)
        .await
        .unwrap();
    undo(3).await;
    let device = state(RolloutState::Stuck).await;
    let problem = &device.rollout.as_ref().unwrap().problem;
    assert!(problem.starts_with("Cannot go back: "), "{problem}");
    let gauge = "openwrt_mgmt_router_rollout_waits";
    assert_eq!(server.gauge(gauge, id).await, 1.0);
    assert!(agent.config("wireless").contains("Home"));
    agent.stop();
}

/// A radio with two networks, and a client on one of them.
const IW: &str = r#"#!/bin/sh
case "$*" in
dev) printf 'phy#1
\tInterface phy1-ap0
\t\tssid Home
\t\ttype AP
\t\tchannel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz
\tInterface phy1-ap1
\t\tssid Guests
\t\ttype AP
\t\tchannel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz
' ;;
*scan*) printf 'BSS 02:00:00:00:00:09(on phy1-ap0)
\tfreq: 5180.0
\tcapability: ESS Privacy (0x0011)
\tsignal: -70.00 dBm
\tSSID: Next door
' ;;
*survey*) printf 'Survey data from phy1-ap0
\tfrequency:\t\t\t5180 MHz [in use]
\tnoise:\t\t\t\t-92 dBm
\tchannel active time:\t\t600000 ms
\tchannel busy time:\t\t300000 ms
' ;;
*phy1-ap0*) printf 'Station 02:00:00:00:00:01 (on phy1-ap0)
\trx bytes:\t90
\ttx bytes:\t9000
\ttx packets:\t6000
\ttx retries:\t600
\ttx failed:\t120
\tsignal:  \t-51 [-53, -55] dBm
\ttx bitrate:\t866.7 MBit/s VHT-MCS 9 80MHz short GI VHT-NSS 2
' ;;
esac
"#;

#[sqlx::test(migrator = "MIGRATOR")]
async fn metrics_are_kept_for_a_while(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let router = router_dir(&ca, WIRELESS);
    add_program(&router, "iw", IW);
    let calls = router.path().join("calls");
    let ubus = format!(
        "#!/bin/sh\n[ \"$3\" != del_client ] || echo \"$*\" >>{}\n",
        calls.display()
    );
    add_program(&router, "ubus", &ubus);
    let (agent, id) = server.enroll(router).await;
    let known = |d: &Device| {
        let summary = d.summary.unwrap_or_default();
        summary.uptime_secs > 0.0 && summary.memory_total > 0.0
    };
    server.wait(|all| all.iter().any(known)).await;
    let path = format!("/api/devices/{id}/scan");
    let found: Neighborhood = decode(server.send(Method::POST, &path, ()).await).await;
    let networks = found.scan.unwrap().networks;
    assert_eq!(networks.len(), 1);
    assert_eq!(networks[0].ssid, "Next door");
    assert!(found.routers.is_empty());
    let disconnect = |mac: &str| format!("/api/devices/{id}/clients/{mac}/disconnect");
    let here = disconnect("02:00:00:00:00:01");
    server.change(Method::POST, &here, ()).await;
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "call hostapd.phy1-ap0 del_client {\"addr\":\"02:00:00:00:00:01\",\"reason\":5,\"deauth\":true}\n"
    );
    for other in ["02:00:00:00:00:02", "nope"] {
        let gone = server.send(Method::POST, &disconnect(other), ()).await;
        assert_eq!(gone.status(), StatusCode::BAD_REQUEST);
    }
    // Everyone gets their own answer.
    let gone = disconnect("02:00:00:00:00:02");
    let (first, second, third) = tokio::join!(
        server.send(Method::POST, &here, ()),
        server.send(Method::POST, &gone, ()),
        server.send(Method::POST, &here, ()),
    );
    let answers = [first, second, third].map(|r| r.status());
    let (done, refused) = (StatusCode::NO_CONTENT, StatusCode::BAD_REQUEST);
    assert_eq!(answers, [done, refused, done]);
    agent.stop();
    server.wait(|all| all.iter().all(|d| !d.online)).await;
    let offline = server.send(Method::POST, &path, ()).await;
    assert_eq!(offline.status(), StatusCode::BAD_REQUEST);

    // The same counters a minute earlier, and something too old.
    for table in ["sample", "client_sample"] {
        let query = format!(
            "INSERT INTO {table} SELECT device_id, at - interval '1 minute', series,
                 (SELECT array_agg(v - 60) FROM unnest(value) v) FROM {table}
             UNION ALL SELECT device_id, at - interval '31 days', series, value FROM {table}"
        );
        let query = sqlx::AssertSqlSafe(query);
        sqlx::query(query).execute(&db).await.unwrap();
    }
    let metrics =
        async |path: String| -> Metrics { decode(server.send(Method::GET, &path, ()).await).await };
    let hour = metrics(format!("/api/devices/{id}/metrics/1")).await;
    let find = |name: &str| hour.series.iter().find(|s| s.name == name).unwrap();
    let memory = find("system.memory.usage");
    assert_eq!(memory.attributes["system.memory.state"], "used");
    assert_eq!(find("system.uptime").value.len(), 2);
    assert_eq!(find("system.network.io").value, [1.0]);

    // Both networks are on one radio.
    let noise = hour.series.iter().filter(|s| s.name == "wifi.noise");
    let noise: Vec<_> = noise.collect();
    assert_eq!(noise.len(), 1);
    assert_eq!(noise[0].value, [-152.0, -92.0]);
    assert_eq!(noise[0].attributes["wifi.radio"], "phy1");
    assert_eq!(find("wifi.signal.lowest").value[1], -51.0);
    assert_eq!(find("wifi.channel.time").value, [1.0]);
    let about_clients = |s: &Series| s.name.starts_with("wifi.client.");
    assert!(!hour.series.iter().any(about_clients));

    let site = server.overview().await.sites[0].id;
    let client = async |mac: &str| {
        let path = format!("/api/sites/{site}/clients/{mac}/metrics/1");
        metrics(path).await.series
    };
    let series = client("02:00:00:00:00:01").await;
    assert!(series.iter().all(|s| about_clients(s) && s.device_id == id));
    let find = |name: &str| series.iter().find(|s| s.name == name).unwrap();
    assert_eq!(find("wifi.client.signal").value, [-111.0, -51.0]);
    assert_eq!(find("wifi.client.losses").value, [1.0]);
    assert_eq!(find("wifi.client.transmit").value, [1.0]);
    assert!(client("02:00:00:00:00:02").await.is_empty());
    // It connected again a moment ago, and has received 5 since.
    sqlx::query(
        "INSERT INTO client_sample SELECT device_id, at + interval '1 minute', series,
             array_fill(5::float8, ARRAY[cardinality(series)]) FROM client_sample
         ORDER BY at DESC LIMIT 1",
    )
    .execute(&db)
    .await
    .unwrap();
    let path = format!("/api/sites/{site}/traffic/24");
    let used: Traffic = decode(server.send(Method::GET, &path, ()).await).await;
    let used: Vec<_> = (used.clients.iter())
        .map(|c| (c.mac.as_str(), c.downloaded_bytes, c.uploaded_bytes))
        .collect();
    assert_eq!(used, [("02:00:00:00:00:01", 65, 65)]);

    let app = App::new(db.clone(), config(server.port)).unwrap();
    let cleaner = tokio::spawn(openwrt_mgmt_server::clean_up(app));
    let count = async || -> i64 {
        let query = "SELECT (SELECT count(*) FROM sample) + (SELECT count(*) FROM client_sample)";
        sqlx::query_scalar(query).fetch_one(&db).await.unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while count().await != 5 {
        assert!(Instant::now() < deadline, "the old sample is still there");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    cleaner.abort();
}

const PORT_FORWARD: &str = "config zone\n\toption name 'wan'\n\toption network 'wan'\n\toption input 'REJECT'\n\nconfig redirect\n\toption src 'wan'\n\toption proto 'tcp'\n\toption src_dport '443'\n\toption dest_ip '192.168.1.20'\n";

#[sqlx::test(migrator = "MIGRATOR")]
async fn prometheus_has_what_the_alerts_use(db: PgPool) {
    let (server, ca) = setup(db).await;
    let dir = router_dir(&ca, WIRELESS);
    let wan = format!("{NETWORK}\nconfig interface 'wan'\n\toption proto 'dhcp'\n");
    fs::write(dir.path().join("config/network"), wan).unwrap();
    fs::write(dir.path().join("config/firewall"), PORT_FORWARD).unwrap();
    let (_agent, id) = server.enroll(dir).await;
    let opens = |d: &Device| !d.openings.is_empty();
    let devices = server.wait(|all| all.iter().any(opens)).await;
    let opening = &devices[0].openings[0].text;
    assert!(opening.starts_with("Lets the internet reach 192.168.1.20 on TCP 443"));
    let metrics = server.scrape().await;
    let online = format!("openwrt_mgmt_router_online{{id=\"{id}\",org=\"Default\",site=\"Home\",");
    let online = metrics.lines().find(|l| l.starts_with(&online));
    assert!(online.unwrap().ends_with("} 1"), "{metrics}");
    let mut open = metrics.lines().filter(|l| l.contains("_open_to_internet{"));
    assert!(open.next().unwrap().ends_with("} 1"), "{metrics}");
    let alerts = include_str!("../../../charts/openwrt-mgmt/templates/monitoring.yaml");
    let mut names = 0;
    for part in alerts.split("(openwrt_mgmt_").skip(1) {
        let name = part.split('{').next().unwrap();
        assert!(metrics.contains(&format!("# TYPE openwrt_mgmt_{name} gauge\n")));
        names += 1;
    }
    assert_eq!(names, alerts.matches("- alert:").count() - 1);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_router_lost_in_an_update_holds_back_the_others(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (lost, lost_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    let (other, other_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    let set = async |change: &str| {
        let query = sqlx::AssertSqlSafe(format!("UPDATE device SET {change}"));
        sqlx::query(query).execute(&db).await.unwrap();
    };
    let site = server.overview().await.sites[0].id;
    let auto = format!("/api/sites/{site}/auto-update");
    let is_told = async || -> bool {
        server.change(Method::PUT, &auto, ()).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let query = "SELECT update_sent_at > now() - interval '1 minute' FROM device WHERE id = $1";
        let told: Option<bool> = (sqlx::query_scalar(query).bind(other_id))
            .fetch_one(&db)
            .await
            .unwrap();
        told.unwrap_or(false)
    };
    // It would fail at once, as there is no package manager here.
    other.signal("-STOP");
    lost.stop();
    server
        .wait(|all| all.iter().any(|d| d.id == lost_id && !d.online))
        .await;

    // It was still there while it got the new version, and then went silent.
    let latest = server.overview().await.latest_agent;
    let told = "update_sent_at = now() - interval '2 hours'";
    let seen = "last_seen = now() - interval '115 minutes'";
    set("agent_version = '0.0.1'").await;
    set(&format!(
        "update_sent = '{latest}', {told}, {seen} WHERE id = {lost_id}"
    ))
    .await;
    assert!(!is_told().await);
    let devices = server.overview().await.devices;
    let state = |id| devices.iter().find(|d| d.id == id).unwrap().agent_update();
    assert_eq!(state(lost_id), AgentUpdate::Silent);
    assert_eq!(state(other_id), AgentUpdate::Available);
    let gauge = "openwrt_mgmt_router_agent_update_silent";
    assert_eq!(server.gauge(gauge, lost_id).await, 1.0);
    assert_eq!(server.gauge(gauge, other_id).await, 0.0);
    // One that is connected did come back, even if that is not noted yet.
    set(&format!(
        "update_sent = '{latest}', {told}, {seen} WHERE id = {other_id}"
    ))
    .await;
    assert_eq!(server.gauge(gauge, other_id).await, 0.0);
    set(&format!(
        "update_sent = '', update_sent_at = NULL, last_seen = now() WHERE id = {other_id}"
    ))
    .await;
    // The next version may have the same problem.
    set(&format!("update_sent = '0.0.2' WHERE id = {lost_id}")).await;
    assert!(!is_told().await);
    // Also if that comes out right after it was told.
    let just_told = "update_sent_at = now() - interval '10 minutes'";
    set(&format!("{just_told} WHERE id = {lost_id}")).await;
    assert!(!is_told().await);
    set(&format!("{told} WHERE id = {lost_id}")).await;

    // An admin can go on anyway.
    let path = format!("/api/devices/{other_id}/update");
    server.change(Method::POST, &path, ()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(is_told().await);

    // It was only away for a while, and has its old version.
    set(&format!(
        "update_sent = '', update_sent_at = NULL WHERE id = {other_id}"
    ))
    .await;
    assert!(!is_told().await);
    set(&format!("last_seen = now() WHERE id = {lost_id}")).await;
    assert!(is_told().await);
    other.stop();
}

/// It may still trip over its first report, and then goes back a few minutes later.
#[sqlx::test(migrator = "MIGRATOR")]
async fn a_new_agent_works_once_it_has_reported(db: PgPool) {
    use server_message::Body::{Upgrade, Welcome};
    let (server, ca) = setup(db.clone()).await;
    let (other, other_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    server
        .wait_for_config(other_id, ConfigState::Unspecified)
        .await;
    // It would fail at once, as there is no package manager here.
    other.signal("-STOP");
    let set = async |change: &str| {
        let query = sqlx::AssertSqlSafe(format!("UPDATE device SET {change}"));
        sqlx::query(query).execute(&db).await.unwrap();
    };
    let site = server.overview().await.sites[0].id;
    let auto = format!("/api/sites/{site}/auto-update");
    let is_told = async || -> bool {
        server.change(Method::PUT, &auto, ()).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let query = "SELECT update_sent <> '' FROM device WHERE id = $1";
        let query = sqlx::query_scalar(query).bind(other_id);
        query.fetch_one(&db).await.unwrap()
    };
    let mut status = Status {
        protocol_version: 4,
        agent_version: "0.0.1".into(),
        ..Default::default()
    };
    let token = server.add_site_and_token().await;
    let first = Scripted::connect(&server, &ca, &token, status.clone());
    let devices = server.wait(|all| all.len() == 2).await;
    let first_id = devices.iter().find(|d| d.id != other_id).unwrap().id;
    let approve = format!("/api/devices/{first_id}/approve");
    server.change(Method::POST, &approve, ()).await;
    first.wait(|b| matches!(b, Welcome(w) if w.approved)).await;
    first.report(None);
    first.wait(|b| matches!(b, Upgrade(_))).await;
    set(&format!(
        "agent_version = '0.0.1', reported_version = '0.0.1' WHERE id = {other_id}"
    ))
    .await;

    drop(first);
    status.agent_version = env!("CARGO_PKG_VERSION").into();
    let first = Scripted::connect(&server, &ca, "", status.clone());
    first.wait(|b| matches!(b, Welcome(_))).await;
    assert!(!is_told().await, "it has only connected");

    // Then it dies, and is not seen again.
    drop(first);
    let gone = |d: &Device| d.id == first_id && !d.online;
    server.wait(|all| all.iter().any(gone)).await;
    set(&format!(
        "update_sent_at = now() - interval '2 hours', last_seen = now() - interval '115 minutes'
         WHERE id = {first_id}"
    ))
    .await;
    assert!(!is_told().await);
    let gauge = "openwrt_mgmt_router_agent_update_silent";
    assert_eq!(server.gauge(gauge, first_id).await, 1.0);

    let first = Scripted::connect(&server, &ca, "", status);
    first.wait(|b| matches!(b, Welcome(_))).await;
    first.report(None);
    assert!(is_told().await);
    other.stop();
}

/// Who is told to update, and when. The installation is tested in the VM.
#[sqlx::test(migrator = "MIGRATOR")]
async fn agents_update_one_after_the_other(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let (a, a_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    let (b, b_id) = server.enroll(router_dir(&ca, WIRELESS)).await;
    let set = async |change: &str| {
        let query = format!("UPDATE device SET {change}");
        let query = sqlx::AssertSqlSafe(query);
        sqlx::query(query).execute(&db).await.unwrap();
    };
    let states = async || {
        let mut devices = server.overview().await.devices;
        devices.sort_by_key(|d| d.id);
        [devices[0].agent_update(), devices[1].agent_update()]
    };
    let site = server.overview().await.sites[0].id;
    let auto = format!("/api/sites/{site}/auto-update");
    let turn_on = async || {
        server.change(Method::PUT, &auto, ()).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    use AgentUpdate::{Available, Failed, Manual, Unspecified as Latest};
    assert_eq!(states().await, [Latest, Latest]);
    server.change(Method::DELETE, &auto, ()).await;
    set("agent_version = '0.0.1', protocol_version = 1").await;
    assert_eq!(states().await, [Manual, Manual]);
    set("protocol_version = 2").await;
    assert_eq!(states().await, [Available, Available]);

    // Connected, but without an answer: they would fail at once, as there is no
    // package manager here, and the outcome would depend on who is faster.
    for agent in [&a, &b] {
        agent.signal("-STOP");
    }
    let told = async || -> Vec<i64> {
        let query = "SELECT id FROM device WHERE update_sent <> '' ORDER BY id";
        sqlx::query_scalar(query).fetch_all(&db).await.unwrap()
    };

    // One goes first, and the other waits for it.
    turn_on().await;
    let first = told().await;
    assert_eq!(first.len(), 1);
    turn_on().await;
    assert_eq!(told().await, first);
    set(&format!(
        "update_error = 'not there' WHERE id = {}",
        first[0]
    ))
    .await;
    let states_now = states().await;
    assert!(states_now.contains(&Available) && states_now.contains(&Failed));

    // It had to go back, so the other one keeps what it has unless asked to.
    let latest = server.overview().await.latest_agent;
    let first = first[0];
    // Long ago, so that only the failure holds up the other one.
    let undone = "update_sent_at = now() - interval '2 hours', update_error = 'no luck'";
    set(&format!(
        "update_failed = '{latest}', {undone} WHERE id = {first}"
    ))
    .await;
    turn_on().await;
    assert_eq!(told().await, [first]);
    let other = if first == a_id { b_id } else { a_id };
    let path = format!("/api/devices/{other}/update");
    server.change(Method::POST, &path, ()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(told().await, [a_id, b_id]);

    // A failed download is tried again soon, unlike an update that is under way.
    let since = async || -> Vec<i64> {
        let query = "SELECT id FROM device WHERE update_sent_at > now() - interval '5 minutes'";
        sqlx::query_scalar(query).fetch_all(&db).await.unwrap()
    };
    let earlier = "update_sent_at = now() - interval '15 minutes'";
    set(&format!("update_failed = '', update_error = '', {earlier}")).await;
    turn_on().await;
    assert!(since().await.is_empty());
    set(&format!(
        "update_error = 'not there yet', {earlier}, update_failed = ''"
    ))
    .await;
    turn_on().await;
    assert_eq!(since().await.len(), 1);

    // Once it works on one, everyone gets it.
    set("update_failed = '', update_error = '', update_sent = ''").await;
    set(&format!("agent_version = '{latest}' WHERE id = {first}")).await;
    turn_on().await;
    assert_eq!(told().await, [other]);

    // Those that do not wait for releases get what comes after, one by one again.
    set(&format!("agent_version = '{latest}', update_sent = ''")).await;
    let rolling = format!("/api/sites/{site}/rolling-updates");
    server.change(Method::PUT, &rolling, ()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(told().await.is_empty(), "too old for these versions");
    set("protocol_version = 3").await;
    turn_on().await;
    let first = told().await;
    assert_eq!(first.len(), 1);
    let new = async || server.overview().await.devices[0].new_agent.clone();
    assert_eq!(new().await, ROLLING);
    set(&format!("agent_version = '{ROLLING}'")).await;
    assert_eq!(states().await, [Latest, Latest]);
    // Nobody goes back to a release that is older.
    server.change(Method::DELETE, &rolling, ()).await;
    assert_eq!(states().await, [Latest, Latest]);
    set("agent_version = '0.0.1'").await;
    assert_eq!(new().await, latest);
    a.stop();
    b.stop();
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_router_tells_why_it_was_away(db: PgPool) {
    let (server, ca) = setup(db.clone()).await;
    let run = "INSERT INTO server_run (started_at) VALUES (now() - interval '1 day')";
    sqlx::query(run).execute(&db).await.unwrap();
    let status = Status {
        protocol_version: 4,
        agent_version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    };
    let report = |uptime_secs, address: &str| Report {
        interfaces: vec![Interface {
            addresses: vec![format!("{address}/24")],
            gateways: vec!["192.0.2.1".into()],
            ..Default::default()
        }],
        system: Some(System {
            uptime_secs,
            ..Default::default()
        }),
        ..Default::default()
    };
    let token = server.add_site_and_token().await;
    let mut router = Scripted::connect(&server, &ca, &token, status.clone());
    let id = server.wait_for_device("pending", true, false).await;
    let approve = format!("/api/devices/{id}/approve");
    server.change(Method::POST, &approve, ()).await;

    // It was running for longer than it was away, and then for less.
    for (uptime, cause, address) in [
        (5000, OutageCause::Line, "192.0.2.7"),
        (60, OutageCause::Power, "192.0.2.9"),
    ] {
        drop(router);
        server.wait_for_device("offline", false, true).await;
        let earlier = "UPDATE device SET last_seen = now() - interval '10 minutes';
            UPDATE outage SET started_at = started_at - interval '1 hour',
                ended_at = ended_at - interval '1 hour'";
        sqlx::raw_sql(earlier).execute(&db).await.unwrap();
        router = Scripted::connect(&server, &ca, "", status.clone());
        server.wait_for_device("back", true, true).await;
        let report = agent_message::Body::Report(Box::new(report(uptime, address)));
        router.say(report);
        let path = format!("/api/devices/{id}/outages/24");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let found: Outages = decode(server.send(Method::GET, &path, ()).await).await;
            let last = found.outages[0];
            if last.cause() == cause {
                assert!((595..=620).contains(&(last.ended_at.unwrap() - last.started_at)));
                break;
            }
            assert!(Instant::now() < deadline, "not {cause:?}: {last:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    router = {
        drop(router);
        server.wait_for_device("offline", false, true).await;
        let old = Status {
            agent_version: "0.0.1".into(),
            ..status
        };
        Scripted::connect(&server, &ca, "", old)
    };
    server.wait_for_device("back", true, true).await;
    let path = format!("/api/devices/{id}/events");
    let events: Events = decode(server.send(Method::GET, &path, ()).await).await;
    let seen = events.events.iter();
    let seen: Vec<_> = seen.map(|e| (e.kind(), e.detail.as_str())).collect();
    let version = format!("{} → 0.0.1", env!("CARGO_PKG_VERSION"));
    let expected = [
        (EventKind::Updated, version.as_str()),
        (EventKind::NewAddress, "192.0.2.7 → 192.0.2.9"),
        (EventKind::Restarted, ""),
        (EventKind::Approved, ""),
        (EventKind::Enrolled, ""),
    ];
    assert_eq!(seen, expected);
    assert!(events.events.iter().all(|e| e.name == "scripted"));
    drop(router);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn openwrt_is_upgraded_one_router_at_a_time(db: PgPool) {
    use server_message::Body::{FindFirmware, InstallFirmware, Welcome};
    let (server, ca) = setup(db.clone()).await;
    let set = async |change: &str| {
        let query = sqlx::AssertSqlSafe(format!("UPDATE device SET {change}"));
        sqlx::query(query).execute(&db).await.unwrap();
    };
    let status = |protocol_version| Status {
        protocol_version,
        agent_version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    };
    let join = async |key, count| {
        let token = server.add_site_and_token().await;
        let router = Scripted::connect_as(key, &server, &ca, &token, status(7));
        let devices = server.wait(|all| all.len() == count).await;
        let id = devices.iter().map(|d| d.id).max().unwrap();
        let approve = format!("/api/devices/{id}/approve");
        server.change(Method::POST, &approve, ()).await;
        router.wait(|b| matches!(b, Welcome(w) if w.approved)).await;
        (router, id)
    };
    let (router, id) = join(7, 1).await;
    let (other, other_id) = join(8, 2).await;
    let with =
        |router: &Scripted, step: FirmwareStep, failure: &str, package: &str, later: &str| {
            let firmware = FirmwareStatus {
                step: step.into(),
                version: "25.12.7".into(),
                image: "ab".into(),
                failure: failure.into(),
                later: later.split_whitespace().map(String::from).collect(),
                ..Default::default()
            };
            let packages = package.split_whitespace().map(|name| InstalledPackage {
                name: name.into(),
                ..Default::default()
            });
            let options = [("type", "mac80211"), ("band", "5g"), ("channel", "36")];
            let report = Report {
                radios: vec![section("wifi-device", "radio0", &options)],
                lan_device: "br-lan".into(),
                firmware: Some(firmware),
                packages: packages.collect(),
                ..Default::default()
            };
            router.say(agent_message::Body::Report(Box::new(report)));
        };
    let say = |router: &Scripted, step: FirmwareStep, failure: &str| {
        with(router, step, failure, "busybox", "");
    };
    let has_step = async |id, step| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let report = server.detail(id).await.report.unwrap_or_default();
            if report.firmware.unwrap_or_default().step() == step {
                return;
            }
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let has_problem = async |wanted: bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while server.detail(id).await.openwrt_problem.is_empty() == wanted {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let install = async |id, image: &str| {
        let request = InstallOpenwrtRequest {
            version: "25.12.7".into(),
            image: image.into(),
        };
        let path = format!("/api/devices/{id}/openwrt/install");
        let response = server.send(Method::POST, &path, request).await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&body).into_owned()
    };
    let has_event = async |kind: EventKind, detail: &str| {
        let query = "SELECT EXISTS (SELECT FROM event WHERE kind = $1 AND detail = $2)";
        let query = sqlx::query_scalar(query).bind(kind.as_str_name());
        let found: bool = query.bind(detail).fetch_one(&db).await.unwrap();
        assert!(found, "{kind:?} {detail}");
    };
    let open = async || {
        let devices = server.overview().await.devices;
        let device = devices.iter().find(|d| d.id == id).unwrap();
        (device.openwrt_upgrade.clone(), device.openwrt_silent)
    };

    let path = format!("/api/devices/{id}/openwrt");
    say(&router, FirmwareStep::Newest, "");
    has_step(id, FirmwareStep::Newest).await;
    server.change(Method::POST, &path, ()).await;
    router.wait(|b| matches!(b, FindFirmware(_))).await;
    has_event(EventKind::OpenwrtChecked, "").await;
    assert!(install(id, "ab").await.contains("look again"));
    for (router, id) in [(&router, id), (&other, other_id)] {
        say(router, FirmwareStep::Ready, "");
        has_step(id, FirmwareStep::Ready).await;
    }
    assert!(install(id, "cd").await.contains("look again"));
    set("protocol_version = 6").await;
    assert!(install(id, "ab").await.contains("Update the agent"));
    set("protocol_version = 7").await;

    // Its programs are on a disk, which did not go well.
    with(&router, FirmwareStep::Ready, "", "busybox", "vim");
    has_problem(true).await;
    assert!(install(id, "ab").await.contains("on a disk"));
    let response = server.send(Method::POST, &path, ()).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    say(&router, FirmwareStep::Ready, "");
    has_problem(false).await;

    // Once it is told, nothing else happens to it, or to others.
    assert_eq!(install(id, "ab").await, "");
    let told = |b: &server_message::Body| matches!(b, InstallFirmware(i) if i.version == "25.12.7" && i.image == "ab");
    router.wait(told).await;
    has_event(EventKind::OpenwrtRequested, "25.12.7").await;
    assert_eq!(open().await, ("25.12.7".into(), false));
    assert!(
        install(other_id, "ab")
            .await
            .contains("One router at a time")
    );
    let restart = format!("/api/devices/{id}/restart");
    let response = server.send(Method::POST, &restart, ()).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    server.save_wifi("Home", "secret-password").await;
    server.apply(false).await;
    // Said before it has heard of it.
    say(&router, FirmwareStep::Ready, "");
    say(&router, FirmwareStep::Downloading, "");
    has_step(id, FirmwareStep::Downloading).await;
    assert_eq!(open().await, ("25.12.7".into(), false));
    assert!(router.configs().is_empty());

    // It could not, and gets its config.
    say(&router, FirmwareStep::Unspecified, "Too little memory");
    router.wait_for_config(1).await;
    assert_eq!(open().await, (String::new(), false));
    has_event(EventKind::OpenwrtFailed, "Too little memory").await;
    assert!(!other.heard.lock().unwrap().iter().any(told));

    // The next time, it goes away for good.
    say(&router, FirmwareStep::Ready, "");
    has_step(id, FirmwareStep::Ready).await;
    assert!(install(id, "ab").await.contains("testing a config"));
    sqlx::query("DELETE FROM rollout")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM revision")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(install(id, "ab").await, "");
    say(&router, FirmwareStep::Installing, "");
    has_step(id, FirmwareStep::Installing).await;
    drop(router);
    let gone = |d: &Device| d.id == id && !d.online;
    server.wait(|all| all.iter().any(gone)).await;
    let gauge = "openwrt_mgmt_router_openwrt_upgrade_silent";
    assert_eq!(server.gauge(gauge, id).await, 0.0);
    set(&format!(
        "openwrt_sent_at = now() - interval '20 minutes', openwrt_release = '25.12.5',
         last_seen = now() - interval '16 minutes' WHERE id = {id}"
    ))
    .await;
    assert_eq!(open().await, ("25.12.7".into(), true));
    assert_eq!(server.gauge(gauge, id).await, 1.0);
    assert_eq!(server.gauge(gauge, other_id).await, 0.0);

    // Or not.
    let router = Scripted::connect(&server, &ca, "", status(7));
    router.wait(|b| matches!(b, Welcome(_))).await;
    assert_eq!(open().await, (String::new(), false));
    has_event(EventKind::OpenwrtUpgraded, "25.12.5 → 25.12.7").await;
    let failures = "SELECT count(*) FROM event WHERE kind = 'EVENT_KIND_OPENWRT_FAILED'";
    let failures: i64 = sqlx::query_scalar(failures).fetch_one(&db).await.unwrap();
    assert_eq!(failures, 1);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn reads_switches_next_to_the_router(db: PgPool) {
    let (server, ca) = setup(db).await;
    let token = server.add_site_and_token().await;
    let status = Status {
        protocol_version: 13,
        agent_version: "0.6.0".into(),
        ..Default::default()
    };
    let router = Scripted::connect(&server, &ca, &token, status.clone());
    let id = server.wait_for_device("pending", true, false).await;
    let path = format!("/api/devices/{id}/switches");
    let login = |address: &str, password: &str| SaveSwitchRequest {
        address: address.into(),
        password: password.into(),
    };
    let add = async |address: &str| {
        let added = server.send(Method::POST, &path, login(address, "geheim"));
        added.await.status()
    };
    // Its site is not known to be the right one yet.
    assert_eq!(add("10.1.1.2").await, StatusCode::BAD_REQUEST);
    let approve = format!("/api/devices/{id}/approve");
    server.send(Method::POST, &approve, ()).await;
    assert_eq!(add("10.1.1.2").await, StatusCode::NO_CONTENT);
    assert_eq!(add("10.1.1.2").await, StatusCode::BAD_REQUEST);
    assert_eq!(add("8.8.8.8").await, StatusCode::BAD_REQUEST);

    // The router may still test a config until its first report, so it waits for that.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let watched = |router: &Scripted| {
        let heard = router.heard.lock().unwrap();
        heard.iter().rev().find_map(|body| match body {
            server_message::Body::WatchSwitches(watch) => Some(watch.switches.clone()),
            _ => None,
        })
    };
    assert_eq!(watched(&router), None);
    router.report(None);
    let wait_for = async |router: &Scripted, addresses: &[(&str, &str)]| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let all = watched(router);
            let now = all.as_ref().map(|all| {
                let login = |s: &openwrt_mgmt_proto::v1::SwitchLogin| {
                    (s.address.clone(), s.password.clone())
                };
                all.iter().map(login).collect::<Vec<_>>()
            });
            let wanted = addresses.iter();
            let wanted: Vec<_> = wanted
                .map(|(a, p)| (a.to_string(), p.to_string()))
                .collect();
            if now.as_ref() == Some(&wanted) {
                return all.unwrap();
            }
            assert!(Instant::now() < deadline, "{now:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let first = wait_for(&router, &[("10.1.1.2", "geheim")]).await[0].id;
    assert_eq!(add("10.1.0.2").await, StatusCode::NO_CONTENT);
    let both = wait_for(&router, &[("10.1.1.2", "geheim"), ("10.1.0.2", "geheim")]).await;

    let list = async || -> Switches { decode(server.send(Method::GET, &path, ()).await).await };
    let shows = async |states: [SwitchState; 2]| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let all = list().await.switches;
            if all.iter().map(|s| s.state()).eq(states) {
                return all;
            }
            assert!(Instant::now() < deadline, "{all:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    shows([SwitchState::Unspecified; 2]).await;
    let files = [
        ("sys.b", "{mac:'020000000001',id:'7377',ver:'322e3230'}"),
        ("link.b", "{prt:0x02,en:0x03,lnk:0x01,spd:[0x02,0x07]}"),
    ];
    router.say(agent_message::Body::SwitchReport(SwitchReport {
        id: first,
        files: files.map(|(n, t)| (n.to_string(), t.to_string())).into(),
        ..Default::default()
    }));
    router.say(agent_message::Body::SwitchReport(SwitchReport {
        id: both[1].id,
        problem: SwitchProblem::WrongPassword.into(),
        ..Default::default()
    }));
    let all = shows([SwitchState::Online, SwitchState::WrongPassword]).await;
    assert_eq!((&*all[0].name, all[0].ports[0].speed), ("sw", 1000));

    // Only who knows the password can send it elsewhere.
    let second = format!("{path}/{}", both[1].id);
    let save = async |address: &str, password: &str| {
        let saved = server.send(Method::PUT, &second, login(address, password));
        saved.await.status()
    };
    assert_eq!(save("10.1.0.3", "").await, StatusCode::BAD_REQUEST);
    assert_eq!(save("10.1.0.2", "").await, StatusCode::NO_CONTENT);
    assert_eq!(save("10.1.0.3", "neu").await, StatusCode::NO_CONTENT);
    wait_for(&router, &[("10.1.1.2", "geheim"), ("10.1.0.3", "neu")]).await;
    let removed = server.send(Method::DELETE, &second, ()).await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    wait_for(&router, &[("10.1.1.2", "geheim")]).await;

    // After a while without a connection, it is asked again. An older agent never is.
    drop(router);
    server.wait_for_device("offline", false, true).await;
    let router = Scripted::connect(&server, &ca, "", status.clone());
    server.wait_for_device("back", true, true).await;
    router.report(None);
    wait_for(&router, &[("10.1.1.2", "geheim")]).await;
    drop(router);
    server.wait_for_device("offline", false, true).await;
    let old = Status {
        protocol_version: 12,
        ..status
    };
    let router = Scripted::connect(&server, &ca, "", old);
    server.wait_for_device("back", true, true).await;
    router.report(None);
    let deadline = Instant::now() + Duration::from_secs(10);
    while list().await.problem.is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(watched(&router), None);
}
