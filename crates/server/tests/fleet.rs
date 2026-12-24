//! How much one server carries: `mise run fleet` prints a few numbers.
//!
//! The server is the real program, with a database of its own. The routers are
//! threads that say what an agent would, and measure how long they wait.

use openwrt_mgmt_proto::otel::{
    AggregationTemporality, AnyValue, KeyValue, Metric, MetricsData, NumberDataPoint,
    ResourceMetrics, ScopeMetrics, Sum, any_value, metric, number_data_point,
};
use openwrt_mgmt_proto::portal::{
    ApplyRequest, Overview, Preview, SaveSiteRequest, SiteDetail, apply_request::Item,
};
use openwrt_mgmt_proto::settings::{Band, Security, SiteSettings, Wifi};
use openwrt_mgmt_proto::v1::{
    AccessPoint, AgentMessage, DeviceInfo, Hello, InstalledPackage, Lease, Option as UciOption,
    Package, Report, Section, ServerMessage, Station, Status, System, agent_message, option::Value,
    server_message,
};
use openwrt_mgmt_proto::{Message, signed_content};
use openwrt_mgmt_server::MIGRATOR;
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use sqlx::PgPool;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

const HOST: &str = "portal.example";
const KEY: &str = "owm_fleet";
const SITES: usize = 50;
/// They have a month of measurements, and the others none.
const OLD: i32 = 5;
const MINUTE: Duration = Duration::from_secs(60);

/// What a router waited for, and for how long.
enum Took {
    /// Until the server let it in, since the server is back.
    Welcome(Duration),
    /// Until a config was confirmed, since it connected with that. Routers go back
    /// after two minutes.
    Confirm(Duration),
}

type Socket = tungstenite::WebSocket<TcpStream>;

fn send(socket: &mut Socket, body: agent_message::Body) -> Option<()> {
    let message = AgentMessage { body: Some(body) };
    let message = tungstenite::Message::binary(message.encode_to_vec());
    socket.send(message).ok()
}

struct Router {
    number: usize,
    key: Ed25519KeyPair,
    server: SocketAddr,
    applied: u64,
    pending: Option<u64>,
    /// When it sends its next measurements.
    due: Instant,
    took: Sender<Took>,
}

impl Router {
    fn status(&self) -> Status {
        Status {
            protocol_version: 8,
            agent_version: env!("CARGO_PKG_VERSION").into(),
            applied_revision: self.applied,
            pending_revision: self.pending,
            ..Default::default()
        }
    }

    /// Until the connection ends.
    fn connect(&mut self, since: Instant) -> Option<()> {
        let stream = TcpStream::connect(self.server).ok()?;
        let url = format!("ws://{}/agent", self.server);
        let (mut socket, _) = tungstenite::client(url, stream).ok()?;
        let connected = Instant::now();
        loop {
            let wait = self.due.saturating_duration_since(Instant::now());
            let wait = wait.max(Duration::from_millis(1));
            socket.get_ref().set_read_timeout(Some(wait)).ok()?;
            let body = match socket.read() {
                Ok(tungstenite::Message::Binary(bytes)) => ServerMessage::decode(bytes).ok()?.body,
                Ok(_) => None,
                Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    send(&mut socket, agent_message::Body::Report(self.report()))?;
                    let metrics = agent_message::Body::Metrics(self.metrics());
                    send(&mut socket, metrics)?;
                    self.due = Instant::now() + MINUTE;
                    None
                }
                Err(_) => return None,
            };
            match body {
                Some(server_message::Body::Challenge(challenge)) => {
                    let content = signed_content(HOST, &challenge.nonce);
                    let hello = Hello {
                        public_key: self.key.public_key().as_ref().into(),
                        signature: self.key.sign(&content).as_ref().into(),
                        device: Some(DeviceInfo {
                            hostname: format!("router-{}", self.number),
                            openwrt_release: "25.12.7".into(),
                            ..Default::default()
                        }),
                        status: Some(self.status()),
                        ..Default::default()
                    };
                    send(&mut socket, agent_message::Body::Hello(hello))?;
                }
                Some(server_message::Body::Welcome(_)) => {
                    let _ = self.took.send(Took::Welcome(since.elapsed()));
                    send(&mut socket, agent_message::Body::Report(self.report()))?;
                }
                Some(server_message::Body::Apply(apply)) => {
                    // It tests the config with a new connection.
                    self.pending = Some(apply.revision);
                    return None;
                }
                Some(server_message::Body::Confirm(confirm)) => {
                    let _ = self.took.send(Took::Confirm(connected.elapsed()));
                    self.applied = confirm.revision;
                    self.pending = None;
                    let status = agent_message::Body::Status(self.status());
                    send(&mut socket, status)?;
                }
                _ => {}
            }
        }
    }

    /// About as large as that of a real router.
    fn report(&self) -> Box<Report> {
        let section = |kind: &str, name: &str, options: &[(&str, &str)]| Section {
            r#type: kind.into(),
            name: name.into(),
            options: (options.iter())
                .map(|(name, value)| UciOption {
                    name: name.to_string(),
                    value: Some(Value::Scalar(value.to_string())),
                    ..Default::default()
                })
                .collect(),
            fingerprint: vec![7; 32],
            ..Default::default()
        };
        let radio = |name, band, channel| {
            let options = [
                ("type", "mac80211"),
                ("band", band),
                ("channel", channel),
                ("country", "CH"),
            ];
            section("wifi-device", name, &options)
        };
        let lan = [
            ("device", "br-lan"),
            ("proto", "static"),
            ("ipaddr", "192.168.1.1"),
            ("netmask", "255.255.255.0"),
        ];
        let rules = (0..30).map(|i| {
            let port = i.to_string();
            let options = [("src", "lan"), ("dest", "wan"), ("dest_port", &port)];
            section("rule", &format!("rule{i}"), &options)
        });
        let zones = [("lan", "0"), ("wan", "1")].map(|(name, masq)| {
            section(
                "zone",
                name,
                &[("name", name), ("network", name), ("masq", masq)],
            )
        });
        let mac = |i: usize| {
            format!(
                "02:00:00:{:02x}:{:02x}:{i:02x}",
                self.number / 256,
                self.number % 256
            )
        };
        let station = |i| Station {
            mac: mac(i),
            signal_dbm: -60,
            ..Default::default()
        };
        Box::new(Report {
            radios: vec![radio("radio0", "2g", "1"), radio("radio1", "5g", "36")],
            lan_device: "br-lan".into(),
            uplink_device: "wan".into(),
            access_points: vec![AccessPoint {
                interface: "phy0-ap0".into(),
                ssid: "Home".into(),
                stations: (0..5).map(station).collect(),
                ..Default::default()
            }],
            leases: (0..20)
                .map(|i| Lease {
                    mac: mac(i),
                    ip: format!("192.168.1.{}", 100 + i),
                    hostname: format!("device-{i}"),
                })
                .collect(),
            config: vec![
                Package {
                    name: "network".into(),
                    sections: vec![
                        section(
                            "device",
                            "bridge",
                            &[("name", "br-lan"), ("type", "bridge")],
                        ),
                        section("interface", "lan", &lan),
                        section("interface", "wan", &[("device", "wan"), ("proto", "dhcp")]),
                    ],
                },
                Package {
                    name: "firewall".into(),
                    sections: zones.into_iter().chain(rules).collect(),
                },
            ],
            packages: (0..150)
                .map(|i| InstalledPackage {
                    name: format!("package-{i}"),
                    version: "1.2.3-r1".into(),
                })
                .collect(),
            system: Some(System {
                uptime_secs: 1_000_000,
                memory_total: 256 << 20,
                memory_available: 128 << 20,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    /// 200 of the router, and 8 for each of 5 clients.
    fn metrics(&self) -> Vec<u8> {
        let attribute = |(key, value): (&str, String)| KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(value)),
            }),
            ..Default::default()
        };
        let point = |attributes: Vec<(&str, String)>| NumberDataPoint {
            attributes: attributes.into_iter().map(attribute).collect(),
            value: Some(number_data_point::Value::AsDouble(
                self.due.elapsed().as_secs_f64() + 1e6,
            )),
            ..Default::default()
        };
        let counter = |name: String, data_points| Metric {
            name,
            data: Some(metric::Data::Sum(Sum {
                data_points,
                aggregation_temporality: AggregationTemporality::Cumulative.into(),
                is_monotonic: true,
            })),
            ..Default::default()
        };
        let interfaces = (0..100).flat_map(|i| {
            let name = if i == 0 {
                "wan".into()
            } else {
                format!("eth{i}")
            };
            ["receive", "transmit"].map(|direction| {
                vec![
                    ("network.interface.name", name.clone()),
                    ("network.io.direction", direction.to_string()),
                ]
            })
        });
        let clients = (0..8).map(|kind| {
            let points = (0..5).map(|i| {
                let mac = format!("02:00:00:00:{:02x}:{i:02x}", self.number % 256);
                point(vec![("wifi.client.mac", mac)])
            });
            counter(format!("wifi.client.test{kind}"), points.collect())
        });
        let io = counter("system.network.io".into(), interfaces.map(point).collect());
        let scope = ScopeMetrics {
            metrics: std::iter::once(io).chain(clients).collect(),
            ..Default::default()
        };
        let resource = ResourceMetrics {
            scope_metrics: vec![scope],
            ..Default::default()
        };
        let data = MetricsData {
            resource_metrics: vec![resource],
        };
        data.encode_to_vec()
    }
}

struct Server {
    child: Child,
    address: SocketAddr,
}

impl Server {
    /// Returns once it answers.
    fn start(address: SocketAddr, database: &str) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_openwrt-mgmt-server"))
            .env("DATABASE_URL", database)
            .env("PUBLIC_URL", format!("https://{HOST}"))
            .env("ADMIN_PASSWORD", "correct horse battery")
            .env("ENCRYPTION_KEY", "07".repeat(32))
            .env("LISTEN", address.to_string())
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let server = Self { child, address };
        while ureq::get(server.url("/healthz")).call().is_err() {
            thread::sleep(Duration::from_millis(20));
        }
        server
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    /// Seconds of processor time, and MiB of memory.
    fn used(&self) -> (f64, u64) {
        let read = |file: &str| {
            let path = format!("/proc/{}/{file}", self.child.id());
            std::fs::read_to_string(path).unwrap()
        };
        let stat = read("stat");
        let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split(' ').collect();
        // In hundredths of a second.
        let ticks: u64 = (fields[12..14].iter())
            .map(|t| t.parse::<u64>().unwrap())
            .sum();
        let status = read("status");
        let memory = status
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))
            .unwrap();
        let kib: u64 = memory.trim().trim_end_matches(" kB").parse().unwrap();
        (ticks as f64 / 100.0, kib / 1024)
    }

    /// Asks like the portal. Returns the answer and how long it took.
    fn ask<T: Message + Default>(&self, path: &str) -> (T, Duration) {
        let start = Instant::now();
        let request = ureq::get(self.url(path)).header("Authorization", format!("Bearer {KEY}"));
        let mut answer = request.call().unwrap_or_else(|e| panic!("{path}: {e}"));
        let body = answer.body_mut().with_config().limit(1 << 30).read_to_vec();
        let took = start.elapsed();
        (T::decode(&*body.unwrap()).unwrap(), took)
    }

    fn change(&self, method: &str, path: &str, message: &impl Message) {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(self.url(path))
            .header("Authorization", format!("Bearer {KEY}"))
            .body(message.encode_to_vec());
        let answer = ureq::run(request.unwrap());
        answer.unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Prints the median and the slowest.
fn show(what: &str, mut all: Vec<Duration>) {
    all.sort();
    let [Some(median), Some(slowest)] = [all.get(all.len() / 2), all.last()] else {
        return println!("{what}: never");
    };
    println!(
        "{what}: {median:.2?}, slowest {slowest:.2?} ({})",
        all.len()
    );
}

/// Waits for so many of one kind.
fn wait(
    took: &Receiver<Took>,
    count: usize,
    wanted: fn(&Took) -> Option<Duration>,
) -> Vec<Duration> {
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut all = Vec::new();
    while all.len() < count {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(next) = took.recv_timeout(left) else {
            break;
        };
        all.extend(wanted(&next));
    }
    assert_eq!(all.len(), count, "some routers did not get through");
    all
}

fn welcome(took: &Took) -> Option<Duration> {
    match took {
        Took::Welcome(time) => Some(*time),
        Took::Confirm(_) => None,
    }
}

fn confirm(took: &Took) -> Option<Duration> {
    match took {
        Took::Confirm(time) => Some(*time),
        Took::Welcome(_) => None,
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
#[ignore = "takes minutes, and says something only as a release build"]
async fn how_much_one_server_carries(db: PgPool) {
    let count: usize = std::env::var("ROUTERS").map_or(500, |n| n.parse().unwrap());
    let name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&db)
        .await
        .unwrap();
    let database = std::env::var("DATABASE_URL").unwrap();
    let database = format!("{}/{name}", database.rsplit_once('/').unwrap().0);
    let keys: Vec<Ed25519KeyPair> = (0..count)
        .map(|_| {
            let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
            Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap()
        })
        .collect();
    sqlx::query(
        "INSERT INTO api_key (org_id, sha256, name, role, created_by)
         SELECT id, $1, 'fleet', 'editor', '' FROM org",
    )
    .bind(digest(&SHA256, KEY.as_bytes()).as_ref())
    .execute(&db)
    .await
    .unwrap();
    let sites: Vec<i64> = sqlx::query_scalar(
        "INSERT INTO site (org_id, name) SELECT id, 'Site ' || n FROM org, generate_series(1, $1) n
         RETURNING id",
    )
    .bind(SITES as i32)
    .fetch_all(&db)
    .await
    .unwrap();
    let public: Vec<&[u8]> = keys.iter().map(|k| k.public_key().as_ref()).collect();
    let devices: Vec<i64> = sqlx::query_scalar(
        "INSERT INTO device (org_id, site_id, public_key, approved, hostname)
         SELECT site.org_id, site.id, key, true, 'router-' || n
         FROM unnest($1::bytea[]) WITH ORDINALITY AS k (key, n)
         JOIN site ON site.id = ($2::bigint[])[1 + n % $3] ORDER BY n RETURNING id",
    )
    .bind(&public)
    .bind(&sites)
    .bind(SITES as i64)
    .fetch_all(&db)
    .await
    .unwrap();
    let start = Instant::now();
    sqlx::query(
        "WITH added AS (INSERT INTO series (device_id, name, attributes, counter)
             SELECT device, 'old.value', 'n=' || n, n % 2 = 0
             FROM unnest($1::bigint[]) device, generate_series(1, 200) n RETURNING id, device_id),
         ids AS (SELECT device_id, array_agg(id ORDER BY id) AS ids FROM added GROUP BY device_id)
         INSERT INTO sample (device_id, at, series, value)
         SELECT device_id, now() - make_interval(mins => m), ids,
             (SELECT array_agg((43200 - m) * 60.0 * n + n) FROM generate_series(1, 200) n)
         FROM ids, generate_series(2, 43200) m",
    )
    .bind(&devices[..OLD as usize])
    .execute(&db)
    .await
    .unwrap();
    println!(
        "a month of {OLD} routers written in {:.0?}",
        start.elapsed()
    );

    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = free.local_addr().unwrap();
    drop(free);
    let mut server = Server::start(address, &database);
    let (send, took) = channel();
    let begin = Instant::now();
    for (number, key) in keys.into_iter().enumerate() {
        let mut router = Router {
            number,
            key,
            server: address,
            applied: 0,
            pending: None,
            due: begin + MINUTE * number as u32 / count as u32,
            took: send.clone(),
        };
        let thread = thread::Builder::new().stack_size(512 * 1024);
        let live = move || {
            let mut since = Instant::now();
            loop {
                let connected = Instant::now();
                router.connect(since);
                // The server was there until now, or is still away.
                if connected.elapsed() > Duration::from_millis(500) || router.pending.is_some() {
                    since = Instant::now();
                }
                if router.pending.is_none() {
                    thread::sleep(Duration::from_millis(200));
                }
            }
        };
        thread.spawn(live).unwrap();
    }
    show("first connection", wait(&took, count, welcome));

    // Everyone is known, and has measured something.
    thread::sleep(MINUTE + Duration::from_secs(5));
    let (before, _) = server.used();
    let size = async || -> i64 {
        let size =
            "SELECT pg_total_relation_size('sample') + pg_total_relation_size('client_sample')";
        sqlx::query_scalar(size).fetch_one(&db).await.unwrap()
    };
    let (rows, at) = (size().await, Instant::now());
    thread::sleep(MINUTE);
    let (after, memory) = server.used();
    println!(
        "a quiet minute: {:.1}% of one processor, {memory} MiB of memory, {} KiB more in the database",
        (after - before) / at.elapsed().as_secs_f64() * 100.0,
        (size().await - rows) / 1024,
    );

    let overview = |server: &Server| server.ask::<Overview>("/api/overview").1;
    println!("overview, planned anew: {:.2?}", overview(&server));
    show("overview", (0..20).map(|_| overview(&server)).collect());
    let month = |device: i64| {
        let path = format!("/api/devices/{device}/metrics/720");
        let (_, took) = server.ask::<openwrt_mgmt_proto::portal::Metrics>(&path);
        took
    };
    let old = &devices[..OLD as usize];
    show("chart of a month", old.iter().map(|d| month(*d)).collect());

    for site in &sites {
        let path = format!("/api/sites/{site}");
        let (detail, _) = server.ask::<SiteDetail>(&path);
        let settings = SiteSettings {
            country: "CH".into(),
            wifi: vec![Wifi {
                ssid: "Fleet".into(),
                password: "correct horse".into(),
                security: Security::Wpa2.into(),
                bands: vec![Band::Band2g.into(), Band::Band5g.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let save = SaveSiteRequest {
            name: detail.name,
            settings: Some(settings),
            version: detail.version,
        };
        server.change("PUT", &path, &save);
    }
    let mut items = Vec::new();
    for site in &sites {
        let (preview, _) = server.ask::<Preview>(&format!("/api/sites/{site}/preview"));
        for change in preview.changes {
            assert_eq!(change.problem, "");
            items.push(Item {
                device_id: change.device_id,
                digest: change.digest,
                overwrite: false,
            });
        }
    }
    assert_eq!(items.len(), count);
    let apply = ApplyRequest {
        items,
        ..Default::default()
    };
    let start = Instant::now();
    server.change("POST", "/api/apply", &apply);
    println!(
        "apply to everyone at once: {:.2?} until it is queued",
        start.elapsed()
    );
    // Nobody presses "Continue" for the clients of the first one.
    let first = wait(&took, 1, confirm);
    show("first router confirmed", first);
    let first: (i64, i64) = sqlx::query_as("SELECT device_id, number FROM revision WHERE first")
        .fetch_one(&db)
        .await
        .unwrap();
    let path = format!("/api/devices/{}/revisions/{}/continue", first.0, first.1);
    thread::sleep(Duration::from_secs(1));
    let start = Instant::now();
    server.change("POST", &path, &());
    show("the others confirmed", wait(&took, count - 1, confirm));
    println!("all have the change after {:.1?}", start.elapsed());

    while took.try_recv().is_ok() {}
    drop(server);
    thread::sleep(Duration::from_secs(3));
    server = Server::start(address, &database);
    show(
        "back after a restart that takes 3 s",
        wait(&took, count, welcome),
    );
    println!("overview right after it: {:.2?}", overview(&server));
}
