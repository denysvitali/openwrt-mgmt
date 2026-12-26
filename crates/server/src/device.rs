//! Connections from routers.

use crate::events::{self, About};
use crate::pace::Pace;
use crate::silent::OnAir;
use crate::switches::{self, Heard, Sight};
use crate::{App, awaited, cables, firmware, fleet, hex, outages, random, telemetry, updates};
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::response::Response;
use openwrt_mgmt_proto::portal::{EventKind, Summary};
use openwrt_mgmt_proto::v1::{
    AgentMessage, Challenge, DisconnectClient, Hello, ReadLog, ReadWifi, Report, Restart, ScanWifi,
    Section, ServerMessage, Status, System, SystemLog, UpgradeStep, Welcome, WifiScan, WifiSecrets,
    WireGuardStatus, agent_message, option::Value, server_message,
};
use openwrt_mgmt_proto::{Message as _, policy, signed_content};
use ring::digest;
use ring::signature::{ED25519, UnparsedPublicKey};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};

const MAX_MESSAGE: usize = 256 * 1024;
/// Of one org.
const MAX_DEVICES: i64 = 2000;
/// In a minute. Routers send one, and another right after something went wrong.
const MAX_REPORTS: u32 = 10;
/// Routers send one after each config and each update. More wait, and only the
/// last one counts.
const STATUSES: u32 = 20;
const STATUS_EVERY: Duration = Duration::from_secs(2);
/// Of switches, in a minute. Routers read each of theirs once.
const MAX_SWITCH_REPORTS: u32 = 30;
const MAX_REVISION: u64 = 1 << 40;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Agents ping after 30 seconds of silence.
const DEAD_AFTER: Duration = Duration::from_secs(90);
const SEEN_INTERVAL: Duration = Duration::from_secs(60);

type Error = Box<dyn std::error::Error + Send + Sync>;

/// The live connection of each router. Dropping the sender ends it.
#[derive(Default)]
pub struct Online {
    connections: Mutex<HashMap<i64, Live>>,
    next: AtomicU64,
}

struct Live {
    id: u64,
    events: mpsc::UnboundedSender<Event>,
    report: Option<Report>,
    /// Its Wi-Fi, for `silent.rs`.
    on_air: OnAir,
    summary: Option<Summary>,
    upgrade_step: UpgradeStep,
    /// There is a revision to send once the agent is updated.
    config_waits: bool,
    /// `None` until it was told which ones to read.
    switches: Option<Heard>,
}

pub enum Event {
    Approved,
    /// An admin wants the agent to be updated.
    Update,
    /// There may be a revision to send.
    Config,
    /// An admin moves its Wi-Fi to the site, which needs the passwords.
    ReadWifi(oneshot::Sender<WifiSecrets>),
    /// An admin wants to know what other networks there are.
    ScanWifi(oneshot::Sender<WifiScan>),
    /// An admin wants to see its system log.
    ReadLog(oneshot::Sender<SystemLog>),
    /// An admin wants the router to restart. The answer is why it does not, if so.
    Restart(oneshot::Sender<String>),
    /// An admin takes a device off the Wi-Fi. Answered in the same way.
    Disconnect(String, oneshot::Sender<String>),
    /// An admin asks for an upgrade of OpenWrt. The answer is in the reports.
    Firmware(server_message::Body),
    /// It should read other switches than before.
    Switches,
}

impl Online {
    /// Replaces an older connection of the same router, which may be half dead.
    fn add(&self, device: i64) -> (u64, mpsc::UnboundedReceiver<Event>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (events, receiver) = mpsc::unbounded_channel();
        let live = Live {
            id,
            events,
            report: None,
            on_air: OnAir::default(),
            summary: None,
            upgrade_step: UpgradeStep::Unspecified,
            config_waits: false,
            switches: None,
        };
        self.connections.lock().unwrap().insert(device, live);
        (id, receiver)
    }

    /// As if the router was connected. Returns what it should do.
    #[cfg(test)]
    pub fn pretend(&self, device: i64, report: Report) -> mpsc::UnboundedReceiver<Event> {
        let (_, events) = self.add(device);
        self.set_report(device, report);
        events
    }

    fn remove(&self, device: i64, id: u64) {
        let mut connections = self.connections.lock().unwrap();
        if connections.get(&device).is_some_and(|live| live.id == id) {
            connections.remove(&device);
        }
    }

    pub fn contains(&self, device: i64) -> bool {
        self.connections.lock().unwrap().contains_key(&device)
    }

    pub fn send(&self, device: i64, event: Event) {
        if let Some(live) = self.connections.lock().unwrap().get(&device) {
            let _ = live.events.send(event);
        }
    }

    fn set_report(&self, device: i64, report: Report) {
        if let Some(live) = self.connections.lock().unwrap().get_mut(&device) {
            live.on_air.hear(&report);
            live.report = Some(report);
        }
    }

    /// What the router said last, if it is connected.
    pub fn report(&self, device: i64) -> Option<Report> {
        let connections = self.connections.lock().unwrap();
        connections.get(&device)?.report.clone()
    }

    pub fn system(&self, device: i64) -> Option<System> {
        let connections = self.connections.lock().unwrap();
        connections.get(&device)?.report.as_ref()?.system.clone()
    }

    /// What was on the air since it connected.
    pub fn on_air(&self, device: i64) -> Option<OnAir> {
        let connections = self.connections.lock().unwrap();
        Some(connections.get(&device)?.on_air.clone())
    }

    fn set_summary(&self, device: i64, summary: Summary) {
        if let Some(live) = self.connections.lock().unwrap().get_mut(&device) {
            live.summary = Some(summary);
        }
    }

    pub fn summary(&self, device: i64) -> Option<Summary> {
        self.connections.lock().unwrap().get(&device)?.summary
    }

    fn set_upgrade_step(&self, device: i64, step: UpgradeStep) {
        if let Some(live) = self.connections.lock().unwrap().get_mut(&device) {
            live.upgrade_step = step;
        }
    }

    /// `None` if the router is not connected.
    pub fn upgrade_step(&self, device: i64) -> Option<UpgradeStep> {
        let connections = self.connections.lock().unwrap();
        Some(connections.get(&device)?.upgrade_step)
    }

    pub fn set_config_waits(&self, device: i64, waits: bool) {
        if let Some(live) = self.connections.lock().unwrap().get_mut(&device) {
            live.config_waits = waits;
        }
    }

    fn config_waits(&self, device: i64) -> bool {
        let connections = self.connections.lock().unwrap();
        connections.get(&device).is_some_and(|l| l.config_waits)
    }

    /// Forgets what it said about others.
    pub fn watch_switches(&self, device: i64, ids: &HashSet<i64>) {
        if let Some(live) = self.connections.lock().unwrap().get_mut(&device) {
            let mut old = live.switches.take().unwrap_or_default();
            let known = |id: &i64| (*id, old.remove(id).flatten());
            live.switches = Some(ids.iter().map(known).collect());
        }
    }

    pub fn see_switch(&self, device: i64, id: i64, sight: Sight) {
        let mut connections = self.connections.lock().unwrap();
        let live = connections.get_mut(&device);
        let switches = live.and_then(|live| live.switches.as_mut());
        // It may have been removed meanwhile.
        if let Some(known) = switches.and_then(|s| s.get_mut(&id)) {
            *known = Some(sight);
        }
    }

    pub fn switches(&self, device: i64) -> Option<Heard> {
        let connections = self.connections.lock().unwrap();
        connections.get(&device)?.switches.clone()
    }

    pub fn disconnect(&self, device: i64) {
        self.connections.lock().unwrap().remove(&device);
    }
}

pub async fn connect(State(app): State<App>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(async move |mut socket| {
            let hello = match timeout(HELLO_TIMEOUT, greet(&app, &mut socket)).await {
                Ok(Ok(hello)) => hello,
                Ok(Err(e)) => return tracing::info!("handshake failed: {e}"),
                Err(_) => return tracing::info!("handshake timed out"),
            };
            // From here on, it waits for us. If a slow database made us hang up, it would have to
            // start over, and go back if it tests a config.
            let mut early = None;
            let admitted = admit(&app, &mut socket, hello, &mut early);
            let admitted = timeout(DEAD_AFTER, admitted).await;
            let (Known { device, away }, status) = match admitted {
                Ok(Ok(Some(greeted))) => greeted,
                Ok(Ok(None)) => return refuse(socket, "unknown router, or invalid token").await,
                Ok(Err(e)) => return tracing::info!("handshake failed: {e}"),
                Err(_) => return tracing::info!("handshake timed out"),
            };
            let (id, events) = app.0.online.add(device);
            tracing::info!(device, "connected");
            let end = serve(&app, &mut socket, device, away, status, early, events).await;
            app.0.online.remove(device, id);
            match end {
                Ok(reason) => {
                    tracing::info!(device, reason, "disconnected");
                    refuse(socket, reason).await;
                }
                Err(e) => tracing::info!(device, "disconnected: {e}"),
            }
        })
}

async fn refuse(mut socket: WebSocket, reason: &'static str) {
    let frame = CloseFrame {
        code: close_code::POLICY,
        reason: reason.into(),
    };
    // The router may be gone already.
    let _ = timeout(HELLO_TIMEOUT, socket.send(Message::Close(Some(frame)))).await;
}

/// A router that may connect.
struct Known {
    device: i64,
    /// For how many seconds the server did not hear from it.
    away: f64,
}

/// Has the router prove that it has its key.
async fn greet(app: &App, socket: &mut WebSocket) -> Result<Hello, Error> {
    let nonce = random::<32>();
    let challenge = Challenge {
        nonce: nonce.to_vec(),
    };
    send(socket, server_message::Body::Challenge(challenge)).await?;
    let hello = loop {
        match receive(socket).await? {
            Some(agent_message::Body::Hello(hello)) => break hello,
            Some(_) => return Err("expected hello".into()),
            None => {}
        }
    };
    UnparsedPublicKey::new(&ED25519, &hello.public_key)
        .verify(&signed_content(&app.0.host, &nonce), &hello.signature)
        .map_err(|_| "bad signature; does the router use the host name in PUBLIC_URL?")?;
    Ok(hello)
}

/// Finds out which router this is. `None` if it may not connect. `early` is what it said
/// before it was its turn.
async fn admit(
    app: &App,
    socket: &mut WebSocket,
    hello: Hello,
    early: &mut Option<agent_message::Body>,
) -> Result<Option<(Known, Status)>, Error> {
    let pace = app.0.handshakes.of(&hello.public_key);
    let turn = async {
        let mut pace = pace.lock().await;
        pace.wait().await;
        pace
    };
    tokio::pin!(turn);
    let _pace = loop {
        tokio::select! {
            // First, as those that gave up must not take the time of the one that is still there.
            biased;
            body = receive(socket), if early.is_none() => *early = body?,
            pace = &mut turn => break pace,
        }
    };

    let status = hello.status.clone().unwrap_or_default();
    let known = update(app, &hello)
        .await?
        .map(|known| (known, status.clone()));
    if known.is_some() {
        return Ok(known);
    }
    // After restoring a backup, this says which ones have to be added again.
    let key = digest::digest(&digest::SHA256, &hello.public_key);
    let key = hex(&key.as_ref()[..8]);
    let name = clean(hello.device.as_ref().map_or("", |d| &d.hostname));
    tracing::info!(key, name, "a router that is not in the database");
    if hello.enrollment_token.is_empty() {
        return Ok(None);
    }
    let token = digest::digest(&digest::SHA256, hello.enrollment_token.as_bytes());
    let mut tx = app.0.db.begin().await?;
    let added: Option<i64> = sqlx::query_scalar(
        "WITH used AS (UPDATE enrollment_token t SET routers = routers + 1
             WHERE sha256 = $1 AND expires_at > now()
             AND (max_routers IS NULL OR routers < max_routers)
             AND $3 > (SELECT count(*) FROM device WHERE device.org_id = t.org_id)
             AND NOT EXISTS (SELECT FROM refused_key WHERE token = $1 AND public_key = $2)
             RETURNING org_id, site_id, sha256)
         INSERT INTO device (org_id, site_id, public_key, enrollment_token, hostname)
         SELECT org_id, site_id, $2, sha256, $4 FROM used
         ON CONFLICT (public_key) DO NOTHING RETURNING id",
    )
    .bind(token.as_ref())
    .bind(&hello.public_key)
    .bind(MAX_DEVICES)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(added) = added else {
        return Ok(None);
    };
    events::record(&mut tx, About::Device(added), EventKind::Enrolled, "", "").await?;
    tx.commit().await?;
    Ok(update(app, &hello).await?.map(|known| (known, status)))
}

/// Stores what a known router says about itself.
async fn update(app: &App, hello: &Hello) -> Result<Option<Known>, Error> {
    let info = hello.device.clone().unwrap_or_default();
    let release = clean(&info.openwrt_release);
    let mut tx = app.0.db.begin().await?;
    let found: Option<(i64, String)> = sqlx::query_as(
        "UPDATE device SET hostname = $2, model = $3, openwrt_release = $4, openwrt_target = $5
         FROM (SELECT id, openwrt_release FROM device WHERE public_key = $1
             AND archived_at IS NULL FOR UPDATE) before
         WHERE device.id = before.id RETURNING before.id, before.openwrt_release",
    )
    .bind(&hello.public_key)
    .bind(clean(&info.hostname))
    .bind(clean(&info.model))
    .bind(&release)
    .bind(clean(&info.openwrt_target))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((device, old)) = found else {
        return Ok(None);
    };
    if !old.is_empty() && !release.is_empty() && old != release {
        firmware::changed(&mut tx, device, &old, &release).await?;
    }
    tx.commit().await?;
    let away = match &hello.status {
        Some(status) => store_status(app, device, status).await?,
        None => 0.0,
    };
    Ok(Some(Known { device, away }))
}

/// Returns for how many seconds the server did not hear from the router.
async fn store_status(app: &App, device: i64, status: &Status) -> Result<f64, Error> {
    let failed = status.last_failure.as_ref().map_or(0, |f| f.revision);
    // The next revision gets a higher number, which has to exist.
    if status.applied_revision.max(failed) > MAX_REVISION {
        return Err("implausible revision".into());
    }
    let mut tx = app.0.db.begin().await?;
    let version = clean(&status.agent_version);
    let before: Option<(f64, String)> = sqlx::query_as(
        "UPDATE device SET last_seen = now(), agent_version = $2, protocol_version = $3,
         applied_revision = $4, failed_revision = $5
         FROM (SELECT id, last_seen, agent_version FROM device WHERE id = $1 FOR UPDATE) before
         WHERE device.id = before.id
         RETURNING extract(epoch FROM now() - before.last_seen)::float8, before.agent_version",
    )
    .bind(device)
    .bind(&version)
    .bind(i64::from(status.protocol_version))
    .bind(i64::try_from(status.applied_revision)?)
    .bind(i64::try_from(failed)?)
    .fetch_optional(&mut *tx)
    .await?;
    let (away, old) = before.unwrap_or_default();
    if !old.is_empty() && old != version {
        let what = format!("{old} → {version}");
        events::record(
            &mut tx,
            About::Device(device),
            EventKind::Updated,
            "",
            &what,
        )
        .await?;
    }
    outages::end(&mut tx, device, away).await?;
    tx.commit().await?;
    Ok(away)
}

/// The IPv4 address towards the internet, or the gateway in front.
fn uplink_address(report: &Report) -> Option<&str> {
    let uplinks = report.interfaces.iter().filter(|i| !i.gateways.is_empty());
    let uplink = uplinks.max_by_key(|i| i.device == report.uplink_device)?;
    let address = uplink.addresses.iter().find(|a| a.contains('.'))?;
    address.split('/').next()
}

async fn store_address(app: &App, device: i64, address: &str) -> Result<(), sqlx::Error> {
    let mut tx = app.0.db.begin().await?;
    let old: Option<String> = sqlx::query_scalar(
        "UPDATE device SET uplink_address = $2
         FROM (SELECT id, uplink_address FROM device WHERE id = $1 FOR UPDATE) before
         WHERE device.id = before.id AND before.uplink_address <> $2
         RETURNING before.uplink_address",
    )
    .bind(device)
    .bind(address)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(old) = old.filter(|old| !old.is_empty()) {
        let what = format!("{old} → {address}");
        events::record(
            &mut tx,
            About::Device(device),
            EventKind::NewAddress,
            "",
            &what,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn store_report(app: &App, device: i64, agent: &str, report: Report) -> Result<(), Error> {
    // Kept for when the router is offline.
    let inventory = Report {
        radios: report.radios.clone(),
        other_wifi: report.other_wifi.clone(),
        lan_device: report.lan_device.clone(),
        lan_address: report.lan_address.clone(),
        uplink_device: report.uplink_device.clone(),
        config: report.config.clone(),
        packages: report.packages.clone(),
        https: report.https,
        radio_channels: report.radio_channels.clone(),
        limits: report.limits,
        wireguard: (report.wireguard.as_ref()).map(|tunnel| WireGuardStatus {
            public_key: tunnel.public_key.clone(),
            // They change all the time.
            peers: Vec::new(),
        }),
        ..Default::default()
    };
    sqlx::query(
        "UPDATE device SET inventory = $2, reported_version = $3
         WHERE id = $1 AND (inventory, reported_version) IS DISTINCT FROM ($2, $3)",
    )
    .bind(device)
    .bind(inventory.encode_to_vec())
    .bind(clean(agent))
    .execute(&app.0.db)
    .await?;
    awaited::seen(&app.0.db, device, &report).await?;
    cables::seen(&app.0.db, device, &report).await?;
    app.0.online.set_report(device, report);
    Ok(())
}

/// Limits and cleans what a router says. The names of sections and options end
/// up in the config that is sent back to it.
fn sanitize(mut report: Report) -> Report {
    let word = |text: &str| {
        (1..=64).contains(&text.len())
            && (text.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    let sections = |sections: &mut Vec<Section>, kind: &str| {
        sections.retain(|s| {
            let named = word(&s.name) || kind == "wifi-iface" && s.name.is_empty();
            s.r#type == kind
                && named
                && s.fingerprint.len() <= 32
                && s.options.iter().all(|o| word(&o.name))
        });
        sections.truncate(32);
        for option in sections.iter_mut().flat_map(|s| &mut s.options) {
            match &mut option.value {
                Some(Value::Scalar(value)) => *value = clean(value),
                Some(Value::List(list)) => {
                    list.values.truncate(64);
                    list.values.iter_mut().for_each(|v| *v = clean(v));
                }
                None => {}
            }
        }
    };
    sections(&mut report.radios, "wifi-device");
    sanitize_state(&mut report);
    sections(&mut report.other_wifi, "wifi-iface");
    report.radio_channels.truncate(32);
    for radio in &mut report.radio_channels {
        radio.radio = clean(&radio.radio);
        radio.country = clean(&radio.country);
        radio.channels.truncate(200);
        radio.radar.truncate(200);
    }
    report.lan_device = clean(&report.lan_device);
    report.uplink_device = clean(&report.uplink_device);
    report.lan_address = clean(&report.lan_address);
    report.local_changes.truncate(200);
    (report.local_changes.iter_mut()).for_each(|c| *c = clean(c));
    report.access_points.truncate(64);
    for ap in &mut report.access_points {
        ap.interface = clean(&ap.interface);
        ap.ssid = clean(&ap.ssid);
        ap.stations.truncate(500);
        for station in &mut ap.stations {
            station.mac = clean(&station.mac);
            station.interface = clean(&station.interface);
        }
    }
    report.leases.truncate(500);
    for lease in &mut report.leases {
        lease.mac = clean(&lease.mac);
        lease.ip = clean(&lease.ip);
        lease.hostname = clean(&lease.hostname);
    }
    report
}

/// The rest of the report, which is there since protocol version 3.
fn sanitize_state(report: &mut Report) {
    fn all(list: &mut Vec<String>, max: usize) {
        list.truncate(max);
        list.iter_mut().for_each(|v| *v = clean(v));
    }
    let fix = |text: &mut String| *text = clean(text);

    // Unlike names, they can have a dash, such as bridge-vlan.
    let is_type = |kind: &str| policy::is_section_name(&kind.replace('-', "_"));
    let mut left = 1500;
    report.config.truncate(8);
    for package in &mut report.config {
        fix(&mut package.name);
        package.sections.retain(|s| {
            is_type(&s.r#type)
                && (s.name.is_empty() || policy::is_section_name(&s.name))
                && s.name.len().max(s.r#type.len()) <= 64
                && s.fingerprint.len() <= 32
                && s.options.len() <= 200
                && (s.options.iter())
                    .all(|o| o.name.len() <= 64 && policy::is_section_name(&o.name))
        });
        package.sections.truncate(left);
        left -= package.sections.len();
        for section in &mut package.sections {
            // The router is trusted with this as little as with the rest.
            policy::redact(&package.name, section);
            for option in &mut section.options {
                let good = |v: &String| v.len() <= 256 && !v.chars().any(char::is_control);
                let good = match &option.value {
                    Some(Value::Scalar(value)) => good(value),
                    Some(Value::List(list)) => {
                        list.values.len() <= 64 && list.values.iter().all(good)
                    }
                    None => true,
                };
                // Showing just a part would lose the rest when it is edited.
                if !good {
                    option.value = None;
                    option.hidden = true;
                }
            }
        }
    }
    if let Some(system) = &mut report.system {
        fix(&mut system.kernel);
        fix(&mut system.processor);
        fix(&mut system.board);
        system.load.truncate(3);
    }
    report.interfaces.truncate(64);
    for interface in &mut report.interfaces {
        fix(&mut interface.name);
        fix(&mut interface.proto);
        fix(&mut interface.device);
        all(&mut interface.addresses, 32);
        all(&mut interface.gateways, 8);
        all(&mut interface.dns, 16);
        all(&mut interface.errors, 8);
    }
    report.devices.truncate(64);
    for device in &mut report.devices {
        fix(&mut device.name);
        fix(&mut device.r#type);
        fix(&mut device.mac);
        all(&mut device.members, 64);
    }
    report.neighbors.truncate(500);
    for neighbor in &mut report.neighbors {
        fix(&mut neighbor.ip);
        fix(&mut neighbor.mac);
        fix(&mut neighbor.device);
        fix(&mut neighbor.port);
    }
    report.services.truncate(200);
    (report.services.iter_mut()).for_each(|s| fix(&mut s.name));
    report.packages.truncate(1000);
    for package in &mut report.packages {
        fix(&mut package.name);
        fix(&mut package.version);
    }
    if let Some(firmware) = &mut report.firmware {
        fix(&mut firmware.version);
        fix(&mut firmware.image);
        firmware.failure = shorten(&firmware.failure, 400);
        all(&mut firmware.missing, 500);
        all(&mut firmware.without, 500);
        all(&mut firmware.later, 500);
    }
    if let Some(software) = &mut report.software {
        fix(&mut software.progress);
        fix(&mut software.problem);
    }
    if let Some(failure) = &mut report.upgrade_failure {
        fix(&mut failure.version);
        fix(&mut failure.reason);
    }
    if let Some(tunnel) = &mut report.wireguard {
        let is_key = policy::is_wireguard_key;
        if !is_key(&tunnel.public_key) {
            tunnel.public_key.clear();
        }
        tunnel.peers.retain(|p| is_key(&p.public_key));
        tunnel.peers.truncate(300);
    }
    if let Some(tailscale) = &mut report.tailscale {
        fix(&mut tailscale.version);
        fix(&mut tailscale.state);
        fix(&mut tailscale.name);
        fix(&mut tailscale.tailnet);
        fix(&mut tailscale.progress);
        // With what programs have said, which can be longer.
        tailscale.problems.truncate(10);
        for text in tailscale
            .problems
            .iter_mut()
            .chain([&mut tailscale.failure])
        {
            *text = shorten(text, 400);
        }
        // The portal makes a link of it.
        let url = &tailscale.auth_url;
        if !url.starts_with("https://") || url.len() > 512 || url.contains(char::is_whitespace) {
            tailscale.auth_url.clear();
        }
        all(&mut tailscale.addresses, 8);
        let networks = |routes: &mut Vec<String>| {
            routes.retain(|r| policy::is_network(r));
            routes.truncate(32);
        };
        networks(&mut tailscale.routes);
        tailscale.peers.truncate(100);
        for peer in &mut tailscale.peers {
            fix(&mut peer.name);
            fix(&mut peer.address);
            fix(&mut peer.os);
            networks(&mut peer.routes);
        }
    }
}

fn sanitize_scan(mut scan: WifiScan) -> WifiScan {
    scan.networks.truncate(500);
    for network in &mut scan.networks {
        network.bssid = clean(&network.bssid).to_lowercase();
        network.ssid = clean(&network.ssid);
    }
    scan.failed.truncate(16);
    scan.failed.iter_mut().for_each(|f| *f = clean(f));
    scan
}

fn sanitize_log(mut log: SystemLog) -> SystemLog {
    for lines in [&mut log.lines, &mut log.before_revert] {
        lines.truncate(500);
        for line in lines {
            let text = line.chars().filter(|c| !c.is_control());
            *line = text.take(400).collect();
        }
    }
    log
}

/// Returns why the server ends the connection.
async fn serve(
    app: &App,
    socket: &mut WebSocket,
    device: i64,
    away: f64,
    mut status: Status,
    mut early: Option<agent_message::Body>,
    mut events: mpsc::UnboundedReceiver<Event>,
) -> Result<&'static str, Error> {
    // Read only now that events reach us, so that no approval or removal is missed.
    let approved: Option<bool> = sqlx::query_scalar("SELECT approved FROM device WHERE id = $1")
        .bind(device)
        .fetch_optional(&app.0.db)
        .await?;
    let Some(mut approved) = approved else {
        return Ok("removed");
    };
    send(socket, server_message::Body::Welcome(Welcome { approved })).await?;

    let mut seen = interval(SEEN_INTERVAL);
    seen.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let connected = Instant::now();
    let mut heard = connected;
    let mut busy = false;
    // The router answers a revision with a new status, or a new connection.
    let mut check = approved;
    let mut update = false;
    let mut recorder = telemetry::Recorder::default();
    let mut uplink = String::new();
    let mut asked: Option<oneshot::Sender<WifiSecrets>> = None;
    let mut reading: Vec<oneshot::Sender<SystemLog>> = Vec::new();
    let mut restarting: Option<oneshot::Sender<String>> = None;
    // Agents answer in the same order.
    let mut disconnecting: VecDeque<oneshot::Sender<String>> = VecDeque::new();
    let mut scanning: Vec<oneshot::Sender<WifiScan>> = Vec::new();
    // Since the last tick of `seen`, which comes every minute.
    let mut reports = 0;
    let mut switch_reports = 0;
    let mut counters = HashMap::new();
    // Which switches to read is only sent after its first report. Before that, it may
    // only listen for whether its config is confirmed.
    let mut listens = false;
    let mut watch = false;
    // Until its first report.
    let mut unexplained = true;
    let mut address = String::new();
    let mut pace = Pace::new(STATUSES, STATUS_EVERY);
    let mut news: Option<Status> = None;
    loop {
        if news.is_some()
            && pace.take()
            && let Some(new) = news.take()
        {
            store_status(app, device, &new).await?;
            status = new;
            busy = false;
            check = approved;
        }
        if std::mem::take(&mut check)
            && let Some(body) = fleet::react(app, device, &status).await?
        {
            busy = matches!(body, server_message::Body::Apply(_));
            send(socket, body).await?;
        }
        if std::mem::take(&mut update)
            && approved
            && !busy
            && !firmware::is_running(app, device).await?
            && let Some(body) = updates::next(app, device).await?
        {
            send(socket, body).await?;
        }
        if listens && std::mem::take(&mut watch) {
            let body = switches::to_watch(app, device).await?;
            send(socket, server_message::Body::WatchSwitches(body)).await?;
        }
        tokio::select! {
            body = next(&mut early, socket) => {
                heard = Instant::now();
                match body? {
                    Some(agent_message::Body::Status(new)) => news = Some(new),
                    Some(agent_message::Body::Report(report))
                        if approved && reports < MAX_REPORTS => {
                        reports += 1;
                        let report = sanitize(*report);
                        uplink.clone_from(&report.uplink_device);
                        let uptime = report.system.as_ref().map(|s| s.uptime_secs as f64);
                        if let Some(uptime) = uptime.filter(|_| std::mem::take(&mut unexplained)) {
                            outages::explain(app, device, uptime).await?;
                            if uptime < away + connected.elapsed().as_secs_f64() {
                                let mut db = app.0.db.acquire().await?;
                                let kind = EventKind::Restarted;
                                events::record(&mut db, About::Device(device), kind, "", "").await?;
                            }
                        }
                        if let Some(now) = uplink_address(&report).filter(|a| *a != address) {
                            store_address(app, device, now).await?;
                            address = now.into();
                        }
                        updates::store_failure(app, device, report.upgrade_failure.as_ref())
                            .await?;
                        if let Some(status) = &report.firmware {
                            firmware::store(app, device, status).await?;
                        }
                        store_report(app, device, &status.agent_version, report).await?;
                        if !listens && status.protocol_version >= switches::SINCE_VERSION {
                            (listens, watch) = (true, true);
                        }
                        update = true;
                        check = !busy && app.0.online.config_waits(device);
                    }
                    Some(agent_message::Body::SwitchReport(report))
                        if listens && switch_reports < MAX_SWITCH_REPORTS =>
                    {
                        switch_reports += 1;
                        switches::store(app, device, report, &mut counters).await?;
                    }
                    Some(agent_message::Body::WifiSecrets(secrets)) => {
                        if let Some(asked) = asked.take() {
                            // Whoever asked may have given up.
                            let _ = asked.send(secrets);
                        }
                    }
                    Some(agent_message::Body::WifiScan(scan)) => {
                        let scan = sanitize_scan(scan);
                        for asked in scanning.drain(..) {
                            let _ = asked.send(scan.clone());
                        }
                    }
                    Some(agent_message::Body::SystemLog(log)) if !reading.is_empty() => {
                        let log = sanitize_log(log);
                        for asked in reading.drain(..) {
                            let _ = asked.send(log.clone());
                        }
                    }
                    Some(agent_message::Body::RestartAnswer(answer)) => {
                        if let Some(asked) = restarting.take() {
                            let _ = asked.send(clean(&answer.problem));
                        }
                    }
                    Some(agent_message::Body::DisconnectAnswer(answer)) => {
                        if let Some(asked) = disconnecting.pop_front() {
                            let _ = asked.send(clean(&answer.problem));
                        }
                    }
                    Some(agent_message::Body::UpgradeProgress(progress)) if approved => {
                        app.0.online.set_upgrade_step(device, progress.step());
                        // Otherwise, the next report does it.
                        check = !busy && app.0.online.config_waits(device) && pace.take();
                    }
                    Some(agent_message::Body::Metrics(metrics)) if approved => {
                        let recorded = recorder.record(app, device, &uplink, &metrics).await?;
                        if let Some(summary) = recorded {
                            app.0.online.set_summary(device, summary);
                        }
                    }
                    _ => {}
                }
            }
            event = events.recv() => match event {
                Some(Event::Approved) => {
                    approved = true;
                    check = !busy;
                    let welcome = Welcome { approved };
                    send(socket, server_message::Body::Welcome(welcome)).await?;
                }
                Some(Event::Update) => update = true,
                Some(Event::Switches) => watch = true,
                Some(Event::ReadWifi(answer)) if approved => {
                    asked = Some(answer);
                    send(socket, server_message::Body::ReadWifi(ReadWifi {})).await?;
                }
                Some(Event::ScanWifi(answer)) if approved => {
                    scanning.retain(|a| !a.is_closed());
                    // Everyone gets the result of the one that is running.
                    if scanning.is_empty() {
                        send(socket, server_message::Body::ScanWifi(ScanWifi {})).await?;
                    }
                    scanning.push(answer);
                }
                Some(Event::ReadLog(answer)) if approved => {
                    reading.retain(|a| !a.is_closed());
                    if reading.is_empty() {
                        send(socket, server_message::Body::ReadLog(ReadLog {})).await?;
                    }
                    reading.push(answer);
                }
                Some(Event::Restart(answer)) if approved && !busy => {
                    restarting = Some(answer);
                    send(socket, server_message::Body::Restart(Restart {})).await?;
                }
                Some(Event::Disconnect(mac, answer)) if approved => {
                    disconnecting.push_back(answer);
                    let body = server_message::Body::DisconnectClient(DisconnectClient { mac });
                    send(socket, body).await?;
                }
                Some(Event::Firmware(body)) if approved => send(socket, body).await?,
                Some(Event::Restart(answer)) => {
                    let _ = answer.send("It is testing a config".into());
                }
                Some(
                    Event::ReadWifi(_)
                    | Event::ScanWifi(_)
                    | Event::ReadLog(_)
                    | Event::Disconnect(..)
                    | Event::Firmware(_),
                ) => {}
                Some(Event::Config) => check = approved && !busy,
                None => return Ok("removed or connected again"),
            },
            // Goes on with it above.
            _ = tokio::time::sleep_until(pace.next()), if news.is_some() => {}
            _ = seen.tick() => {
                (reports, switch_reports) = (0, 0);
                let mut tx = telemetry::begin_unhurried(app).await?;
                // It may be gone already, which takes a while to notice.
                sqlx::query(
                    "UPDATE device SET last_seen = greatest(last_seen, now() - make_interval(secs => $2))
                     WHERE id = $1",
                )
                    .bind(device)
                    .bind(heard.elapsed().as_secs_f64())
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
            }
            _ = tokio::time::sleep_until(heard + DEAD_AFTER) => return Err("silent".into()),
        }
    }
}

async fn next(
    early: &mut Option<agent_message::Body>,
    socket: &mut WebSocket,
) -> Result<Option<agent_message::Body>, Error> {
    match early.take() {
        Some(body) => Ok(Some(body)),
        None => receive(socket).await,
    }
}

/// `None` for messages without content for us, such as pings.
async fn receive(socket: &mut WebSocket) -> Result<Option<agent_message::Body>, Error> {
    match socket.recv().await.ok_or("closed")?? {
        Message::Binary(bytes) => Ok(AgentMessage::decode(bytes)?.body),
        Message::Close(_) => Err("closed".into()),
        _ => Ok(None),
    }
}

async fn send(socket: &mut WebSocket, body: server_message::Body) -> Result<(), Error> {
    let message = ServerMessage { body: Some(body) };
    let bytes = message.encode_to_vec().into();
    timeout(HELLO_TIMEOUT, socket.send(Message::Binary(bytes))).await??;
    Ok(())
}

/// Routers are not trusted to send sensible text. Postgres rejects NUL.
pub fn clean(text: &str) -> String {
    shorten(text, 128)
}

/// For what programs have said, which can be longer.
pub fn shorten(text: &str, limit: usize) -> String {
    (text.chars())
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::net::{SocketAddr, TcpStream};
    use std::sync::Arc;
    use tokio::task::spawn_blocking;

    /// Without the list of VLANs of a bridge, a network would be offered that cannot work.
    #[test]
    fn keeps_all_kinds_of_sections() {
        let router = crate::samples::gateway();
        let kinds = |report: &Report| -> Vec<String> {
            let sections = report.config.iter().flat_map(|p| &p.sections);
            sections.map(|s| s.r#type.clone()).collect()
        };
        assert!(kinds(&router).contains(&"bridge-vlan".to_string()));
        let mut odd = router.clone();
        for kind in ["", "a b", "a\nb", "a'b"] {
            let section = crate::samples::section(kind, "x", &[]);
            odd.config[0].sections.push(section);
        }
        assert_eq!(kinds(&sanitize(odd)), kinds(&router));
    }

    /// Whatever text a report can have, also in fields that are new.
    #[test]
    fn no_text_of_a_report_stays_as_it_was() {
        use openwrt_mgmt_proto::{DESCRIPTORS, Name};
        use prost_reflect::{DescriptorPool, DynamicMessage, Kind, MapKey, ReflectMessage, Value};

        const BAD: &str = "bad\n\u{1b}[31m";
        fn fill(message: &mut DynamicMessage, depth: usize) {
            for field in message.descriptor().fields() {
                let value = match field.kind() {
                    Kind::String => Value::String(BAD.repeat(200)),
                    Kind::Message(kind) if depth < 6 => {
                        let mut inner = DynamicMessage::new(kind);
                        fill(&mut inner, depth + 1);
                        Value::Message(inner)
                    }
                    _ => continue,
                };
                let value = match field.is_list() {
                    true => Value::List(vec![value; 2]),
                    false => value,
                };
                message.set_field(&field, value);
            }
        }
        fn check(value: &Value, path: &str) {
            match value {
                Value::String(text) => {
                    assert!(!text.contains(char::is_control), "{path}");
                    assert!(text.chars().count() <= 512, "{path}");
                }
                Value::Message(message) => {
                    for (field, value) in message.fields() {
                        check(value, &format!("{path}.{}", field.name()));
                    }
                }
                Value::List(all) => all.iter().for_each(|value| check(value, path)),
                Value::Map(all) => {
                    for (key, value) in all {
                        if let MapKey::String(key) = key {
                            check(&Value::String(key.clone()), path);
                        }
                        check(value, path);
                    }
                }
                _ => {}
            }
        }

        let pool = DescriptorPool::decode(DESCRIPTORS).unwrap();
        let kind = pool.get_message_by_name(&Report::full_name()).unwrap();
        let mut report = DynamicMessage::new(kind.clone());
        fill(&mut report, 0);
        let report = sanitize(report.transcode_to().unwrap());
        let mut clean = DynamicMessage::new(kind);
        clean.transcode_from(&report).unwrap();
        check(&Value::Message(clean), "report");
    }

    #[sqlx::test]
    async fn archived_routers_stay_out(db: sqlx::PgPool) {
        let (app, _) = crate::samples::app_with_router(&db).await;
        let hello = Hello::default();
        assert!(update(&app, &hello).await.unwrap().is_some());
        let archive = "UPDATE device SET approved = false, archived_at = now()";
        sqlx::query(archive).execute(&db).await.unwrap();
        assert!(update(&app, &hello).await.unwrap().is_none());
    }

    /// An approved router. Returns its id and key.
    async fn add_router(db: &sqlx::PgPool, name: &str) -> (i64, Arc<Ed25519KeyPair>) {
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let query = "INSERT INTO device (org_id, site_id, public_key, approved, hostname)
             SELECT org_id, id, $1, true, $2 FROM site RETURNING id";
        let query = sqlx::query_scalar(query).bind(key.public_key().as_ref());
        let id = query.bind(name).fetch_one(db).await.unwrap();
        (id, Arc::new(key))
    }

    type Client = tungstenite::WebSocket<TcpStream>;

    /// Connects like an agent does, and does not wait for the answer.
    fn say_hello(server: SocketAddr, key: &Ed25519KeyPair, status: Status) -> Client {
        join(server, key, status, "")
    }

    fn join(server: SocketAddr, key: &Ed25519KeyPair, status: Status, token: &str) -> Client {
        let stream = TcpStream::connect(server).unwrap();
        let (mut client, _) = tungstenite::client(format!("ws://{server}/agent"), stream).unwrap();
        let Some(server_message::Body::Challenge(challenge)) = hear(&mut client) else {
            panic!("no challenge");
        };
        let content = signed_content("portal.example", &challenge.nonce);
        let hello = Hello {
            public_key: key.public_key().as_ref().into(),
            signature: key.sign(&content).as_ref().into(),
            status: Some(status),
            enrollment_token: token.into(),
            ..Default::default()
        };
        tell(&mut client, agent_message::Body::Hello(hello));
        client
    }

    fn tell(client: &mut Client, body: agent_message::Body) {
        let message = AgentMessage { body: Some(body) };
        let message = tungstenite::Message::binary(message.encode_to_vec());
        client.send(message).unwrap();
    }

    /// `None` once the server has closed the connection.
    fn hear(client: &mut Client) -> Option<server_message::Body> {
        match client.read() {
            Ok(tungstenite::Message::Binary(bytes)) => ServerMessage::decode(bytes).unwrap().body,
            _ => None,
        }
    }

    /// Runs a server and counts how often it writes about a router.
    async fn run_server(db: &sqlx::PgPool) -> SocketAddr {
        let count = "CREATE TABLE writes (device bigint);
            CREATE FUNCTION count_write() RETURNS trigger LANGUAGE plpgsql AS
                'BEGIN INSERT INTO writes VALUES (NEW.id); RETURN NULL; END';
            CREATE TRIGGER count AFTER UPDATE ON device FOR EACH ROW EXECUTE FUNCTION count_write()";
        sqlx::raw_sql(count).execute(db).await.unwrap();
        let (app, _) = crate::samples::app_with_router(db).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, crate::router(app)).await });
        address
    }

    async fn writes(db: &sqlx::PgPool, device: i64) -> i64 {
        let query = "SELECT count(*) FROM writes WHERE device = $1";
        let query = sqlx::query_scalar(query).bind(device);
        query.fetch_one(db).await.unwrap()
    }

    #[sqlx::test]
    async fn a_token_is_only_good_for_so_many_routers(db: sqlx::PgPool) {
        let server = run_server(&db).await;
        let add = async |token: &str, name: &str, max: Option<i32>| {
            let query = "INSERT INTO enrollment_token (sha256, org_id, site_id, expires_at, name, max_routers)
                SELECT $1, org_id, id, now() + interval '1 hour', $2, $3 FROM site";
            let query = sqlx::query(query).bind(crate::auth::hash(token));
            query.bind(name).bind(max).execute(&db).await.unwrap();
        };
        let key = || {
            let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
            Arc::new(Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap())
        };
        let gets_in = async |key: &Arc<Ed25519KeyPair>, token: &'static str| {
            let key = key.clone();
            let answer = spawn_blocking(move || {
                let mut client = join(server, &key, Status::default(), token);
                hear(&mut client)
            });
            answer.await.unwrap().is_some()
        };
        // As an admin does it, who does not want this router.
        let remove = async |key: &Arc<Ed25519KeyPair>| {
            let query = "SELECT id FROM device WHERE public_key = $1";
            let query = sqlx::query_scalar(query).bind(key.public_key().as_ref());
            let id: i64 = query.fetch_one(&db).await.unwrap();
            let mut db = db.acquire().await.unwrap();
            crate::tokens::remove_router(&mut db, id).await.unwrap();
        };

        add("image", "Image", Some(2)).await;
        let [first, second, third] = [key(), key(), key()];
        assert!(gets_in(&first, "image").await);
        // Known by its key from now on.
        assert!(gets_in(&first, "image").await);
        assert!(gets_in(&second, "image").await);
        assert!(!gets_in(&third, "image").await);
        remove(&first).await;
        let more = "UPDATE enrollment_token SET max_routers = NULL";
        sqlx::query(more).execute(&db).await.unwrap();
        assert!(!gets_in(&first, "image").await, "it was removed");
        assert!(gets_in(&third, "image").await, "the others still can");

        // For a single router, it is gone as well. That one may try again with another one.
        add("now", "", None).await;
        assert!(gets_in(&first, "now").await);
        remove(&first).await;
        assert!(!gets_in(&key(), "now").await);
    }

    #[sqlx::test]
    async fn too_many_statuses_wait_and_the_last_one_counts(db: sqlx::PgPool) {
        let server = run_server(&db).await;
        let (id, key) = add_router(&db, "busy").await;
        let client = spawn_blocking(move || {
            let mut client = say_hello(server, &key, Status::default());
            for applied_revision in 1..=500 {
                let status = Status {
                    applied_revision,
                    ..Default::default()
                };
                tell(&mut client, agent_message::Body::Status(status));
            }
            client
        });
        let _client = client.await.unwrap();
        let last = async {
            let query = "SELECT applied_revision FROM device WHERE id = $1";
            let query = || sqlx::query_scalar::<_, i64>(query).bind(id).fetch_one(&db);
            while query().await.unwrap() != 500 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        timeout(Duration::from_secs(20), last).await.unwrap();
        let writes = writes(&db, id).await;
        assert!(writes < 50, "{writes}");
    }

    #[sqlx::test]
    async fn handshakes_of_one_router_leave_room_for_others(db: sqlx::PgPool) {
        let server = run_server(&db).await;
        let (busy, key) = add_router(&db, "busy").await;
        let flood = move || -> Vec<Client> {
            let hello = |_| say_hello(server, &key, Status::default());
            (0..400).map(hello).collect()
        };
        let _flood = spawn_blocking(flood).await.unwrap();

        let (_, key) = add_router(&db, "other").await;
        let started = Instant::now();
        let other = move || hear(&mut say_hello(server, &key, Status::default()));
        let welcome = spawn_blocking(other).await.unwrap();
        assert!(matches!(welcome, Some(server_message::Body::Welcome(_))));
        assert!(started.elapsed() < Duration::from_secs(3));
        tokio::time::sleep(Duration::from_secs(2)).await;
        // Each writes twice, and once more when it is there.
        let writes = writes(&db, busy).await;
        assert!(writes < 250, "{writes}");
    }

    /// It would start over again and again, and go back if it tests a config.
    #[sqlx::test]
    async fn a_slow_database_turns_nobody_away(db: sqlx::PgPool) {
        let server = run_server(&db).await;
        let (id, key) = add_router(&db, "patient").await;
        let mut slow = db.begin().await.unwrap();
        let lock = sqlx::query("SELECT FROM device WHERE id = $1 FOR UPDATE").bind(id);
        lock.execute(&mut *slow).await.unwrap();
        let hello = move || hear(&mut say_hello(server, &key, Status::default()));
        let welcome = spawn_blocking(hello);
        tokio::time::sleep(HELLO_TIMEOUT + Duration::from_secs(1)).await;
        slow.commit().await.unwrap();
        let welcome = welcome.await.unwrap();
        assert!(matches!(welcome, Some(server_message::Body::Welcome(_))));
    }

    /// The other side: a router that tests a config over a bad line connects
    /// again and again, together with all others after a restart of the server.
    #[sqlx::test]
    async fn everyone_gets_through_who_tests_a_config(db: sqlx::PgPool) {
        let server = run_server(&db).await;
        let mut routers = Vec::new();
        for i in 0..40 {
            let (id, key) = add_router(&db, &format!("router {i}")).await;
            let sent = "INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, state, config)
                 SELECT org_id, id, 1, 1, true, false, 'sent', '' FROM device WHERE id = $1";
            sqlx::query(sent).bind(id).execute(&db).await.unwrap();
            routers.push(key);
        }
        let status = Status {
            pending_revision: Some(1),
            ..Default::default()
        };
        let started = Instant::now();
        let tests: Vec<_> = (routers.into_iter())
            .map(|key| {
                let status = status.clone();
                spawn_blocking(move || {
                    // As often as in the whole two minutes, but all at once.
                    for _ in 0..50 {
                        drop(say_hello(server, &key, status.clone()));
                    }
                    let mut client = say_hello(server, &key, status);
                    while let Some(body) = hear(&mut client) {
                        if matches!(body, server_message::Body::Confirm(_)) {
                            return true;
                        }
                    }
                    false
                })
            })
            .collect();
        for test in tests {
            assert!(test.await.unwrap());
        }
        assert!(started.elapsed() < Duration::from_secs(60));
    }
}
