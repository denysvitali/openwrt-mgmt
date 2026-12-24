//! Connections from routers.

use crate::{App, fleet, random, telemetry, updates};
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::response::Response;
use openwrt_mgmt_proto::portal::{ReturnedClients, Summary};
use openwrt_mgmt_proto::v1::{
    AgentMessage, Challenge, Hello, ReadLog, ReadWifi, Report, Restart, ScanWifi, Section,
    ServerMessage, Status, SystemLog, UpgradeStep, Welcome, WifiScan, WifiSecrets, agent_message,
    option::Value, server_message,
};
use openwrt_mgmt_proto::{Message as _, policy, signed_content};
use ring::digest;
use ring::signature::{ED25519, UnparsedPublicKey};
use std::collections::HashMap;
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
const MAX_REVISION: u64 = 1 << 40;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Agents ping after 30 seconds of silence.
const DEAD_AFTER: Duration = Duration::from_secs(90);
const SEEN_INTERVAL: Duration = Duration::from_secs(60);

type Error = Box<dyn std::error::Error + Send + Sync>;

/// When a device that lost its Wi-Fi should be back, and when nobody cares anymore.
pub const BACK_AFTER: Duration = Duration::from_secs(5 * 60);
const FORGET_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The live connection of each router. Dropping the sender ends it.
#[derive(Default)]
pub struct Online {
    connections: Mutex<HashMap<i64, Live>>,
    next: AtomicU64,
    awaited: Mutex<HashMap<i64, Awaited>>,
}

/// Who was on the Wi-Fi of a router before it got a new config. A router only
/// notices by itself if the server is gone, not if a config locks them out.
struct Awaited {
    site: i64,
    /// By MAC address: whether it is back, anywhere at the site.
    back: HashMap<String, bool>,
    /// Since the config works, as far as the router can tell.
    since: Option<Instant>,
}

struct Live {
    id: u64,
    site: i64,
    events: mpsc::UnboundedSender<Event>,
    report: Option<Report>,
    summary: Option<Summary>,
    upgrade_step: UpgradeStep,
    /// There is a revision to send once the agent is updated.
    config_waits: bool,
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
}

impl Online {
    /// Replaces an older connection of the same router, which may be half dead.
    fn add(&self, device: i64, site: i64) -> (u64, mpsc::UnboundedReceiver<Event>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (events, receiver) = mpsc::unbounded_channel();
        let live = Live {
            id,
            site,
            events,
            report: None,
            summary: None,
            upgrade_step: UpgradeStep::Unspecified,
            config_waits: false,
        };
        self.connections.lock().unwrap().insert(device, live);
        (id, receiver)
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
        let mut connections = self.connections.lock().unwrap();
        let Some(live) = connections.get_mut(&device) else {
            return;
        };
        let mut awaited = self.awaited.lock().unwrap();
        awaited.retain(|_, a| a.since.is_none_or(|s| s.elapsed() < FORGET_AFTER));
        let of_site = awaited.values_mut();
        for awaited in of_site.filter(|a| a.site == live.site && a.since.is_some()) {
            for mac in stations(&report) {
                if let Some(back) = awaited.back.get_mut(mac) {
                    *back = true;
                }
            }
        }
        live.report = Some(report);
    }

    /// Remembers who is on the Wi-Fi of a router right before it changes.
    pub fn sending_config(&self, device: i64) {
        let connections = self.connections.lock().unwrap();
        let Some(live) = connections.get(&device) else {
            return;
        };
        let mut awaited = self.awaited.lock().unwrap();
        let awaited = awaited.entry(device).or_insert_with(|| Awaited {
            site: live.site,
            back: HashMap::new(),
            since: None,
        });
        awaited.since = None;
        // Those that are missing since an earlier config still are.
        awaited.back.retain(|_, back| !*back);
        let now = live.report.iter().flat_map(stations);
        awaited.back.extend(now.map(|mac| (mac.into(), false)));
    }

    pub fn config_works(&self, device: i64) {
        if let Some(awaited) = self.awaited.lock().unwrap().get_mut(&device) {
            awaited.since = Some(Instant::now());
        }
    }

    pub fn config_failed(&self, device: i64) {
        self.awaited.lock().unwrap().remove(&device);
    }

    pub fn returned_clients(&self, device: i64) -> Option<ReturnedClients> {
        let awaited = self.awaited.lock().unwrap();
        let awaited = awaited.get(&device).filter(|a| !a.back.is_empty())?;
        Some(ReturnedClients {
            before: awaited.back.len() as u32,
            back: awaited.back.values().filter(|back| **back).count() as u32,
            seconds: awaited.since?.elapsed().as_secs() as u32,
        })
    }

    /// The MAC addresses that should be back at a site by now, and the router
    /// each was on.
    pub fn missing_clients(&self, site: i64) -> Vec<(String, i64)> {
        let awaited = self.awaited.lock().unwrap();
        let late =
            |a: &Awaited| a.site == site && a.since.is_some_and(|s| s.elapsed() > BACK_AFTER);
        let late = awaited.iter().filter(|(_, a)| late(a));
        late.flat_map(|(device, a)| {
            let missing = a.back.iter().filter(|(_, back)| !**back);
            missing.map(|(mac, _)| (mac.clone(), *device))
        })
        .collect()
    }

    /// What the router said last, if it is connected.
    pub fn report(&self, device: i64) -> Option<Report> {
        let connections = self.connections.lock().unwrap();
        connections.get(&device)?.report.clone()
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

    pub fn disconnect(&self, device: i64) {
        self.connections.lock().unwrap().remove(&device);
    }
}

fn stations(report: &Report) -> impl Iterator<Item = &str> {
    let stations = report.access_points.iter().flat_map(|a| &a.stations);
    stations.map(|s| s.mac.as_str())
}

pub async fn connect(State(app): State<App>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(async move |mut socket| {
            let greeted = timeout(HELLO_TIMEOUT, greet(&app, &mut socket)).await;
            let ((device, site), status) = match greeted {
                Ok(Ok(Some(greeted))) => greeted,
                Ok(Ok(None)) => return refuse(socket, "unknown router, or invalid token").await,
                Ok(Err(e)) => return tracing::info!("handshake failed: {e}"),
                Err(_) => return tracing::info!("handshake timed out"),
            };
            let (id, events) = app.0.online.add(device, site);
            tracing::info!(device, "connected");
            let end = serve(&app, &mut socket, device, status, events).await;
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

/// The ids of a router and its site.
type Ids = (i64, i64);

/// Finds out which router this is. `None` if it may not connect.
async fn greet(app: &App, socket: &mut WebSocket) -> Result<Option<(Ids, Status)>, Error> {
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

    let status = hello.status.clone().unwrap_or_default();
    let known = update(app, &hello).await?.map(|ids| (ids, status.clone()));
    if known.is_some() || hello.enrollment_token.is_empty() {
        return Ok(known);
    }
    let token = digest::digest(&digest::SHA256, hello.enrollment_token.as_bytes());
    let added = sqlx::query(
        "INSERT INTO device (org_id, site_id, public_key, enrollment_token)
         SELECT org_id, site_id, $2, sha256 FROM enrollment_token
         WHERE sha256 = $1 AND expires_at > now() AND $3 >
             (SELECT count(*) FROM device WHERE device.org_id = enrollment_token.org_id)
         ON CONFLICT (public_key) DO NOTHING",
    )
    .bind(token.as_ref())
    .bind(&hello.public_key)
    .bind(MAX_DEVICES)
    .execute(&app.0.db)
    .await?;
    if added.rows_affected() == 0 {
        return Ok(None);
    }
    Ok(update(app, &hello).await?.map(|ids| (ids, status)))
}

/// Stores what a known router says about itself.
async fn update(app: &App, hello: &Hello) -> Result<Option<Ids>, Error> {
    let info = hello.device.clone().unwrap_or_default();
    let ids: Option<Ids> = sqlx::query_as(
        "UPDATE device SET hostname = $2, model = $3, openwrt_release = $4, openwrt_target = $5
         WHERE public_key = $1 RETURNING id, site_id",
    )
    .bind(&hello.public_key)
    .bind(clean(&info.hostname))
    .bind(clean(&info.model))
    .bind(clean(&info.openwrt_release))
    .bind(clean(&info.openwrt_target))
    .fetch_optional(&app.0.db)
    .await?;
    if let (Some((device, _)), Some(status)) = (ids, &hello.status) {
        store_status(app, device, status).await?;
    }
    Ok(ids)
}

async fn store_status(app: &App, device: i64, status: &Status) -> Result<(), Error> {
    let failed = status.last_failure.as_ref().map_or(0, |f| f.revision);
    // The next revision gets a higher number, which has to exist.
    if status.applied_revision.max(failed) > MAX_REVISION {
        return Err("implausible revision".into());
    }
    sqlx::query(
        "UPDATE device SET last_seen = now(), agent_version = $2, protocol_version = $3,
         applied_revision = $4, failed_revision = $5 WHERE id = $1",
    )
    .bind(device)
    .bind(clean(&status.agent_version))
    .bind(i64::from(status.protocol_version))
    .bind(i64::try_from(status.applied_revision)?)
    .bind(i64::try_from(failed)?)
    .execute(&app.0.db)
    .await?;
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
        ap.stations.iter_mut().for_each(|s| s.mac = clean(&s.mac));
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

    let mut left = 1500;
    report.config.truncate(8);
    for package in &mut report.config {
        fix(&mut package.name);
        package.sections.retain(|s| {
            policy::is_section_name(&s.r#type)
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
            *text = (text.chars())
                .filter(|c| !c.is_control())
                .take(400)
                .collect();
        }
        // The portal makes a link of it.
        let url = &tailscale.auth_url;
        if !url.starts_with("https://") || url.len() > 512 || url.contains(char::is_whitespace) {
            tailscale.auth_url.clear();
        }
        all(&mut tailscale.addresses, 8);
        tailscale.peers.truncate(100);
        for peer in &mut tailscale.peers {
            fix(&mut peer.name);
            fix(&mut peer.address);
            fix(&mut peer.os);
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
    mut status: Status,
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
    let mut heard = Instant::now();
    let mut busy = false;
    // The router answers a revision with a new status, or a new connection.
    let mut check = approved;
    let mut update = false;
    let mut recorder = telemetry::Recorder::default();
    let mut uplink = String::new();
    let mut asked: Option<oneshot::Sender<WifiSecrets>> = None;
    let mut reading: Vec<oneshot::Sender<SystemLog>> = Vec::new();
    let mut restarting: Option<oneshot::Sender<String>> = None;
    let mut scanning: Vec<oneshot::Sender<WifiScan>> = Vec::new();
    // Since the last tick of `seen`, which comes every minute.
    let mut reports = 0;
    loop {
        if std::mem::take(&mut check)
            && let Some(body) = fleet::react(app, device, &status).await?
        {
            busy = matches!(body, server_message::Body::Apply(_));
            send(socket, body).await?;
        }
        if std::mem::take(&mut update)
            && approved
            && !busy
            && let Some(body) = updates::next(app, device).await?
        {
            send(socket, body).await?;
        }
        tokio::select! {
            body = receive(socket) => {
                heard = Instant::now();
                match body? {
                    Some(agent_message::Body::Status(new)) => {
                        store_status(app, device, &new).await?;
                        status = new;
                        busy = false;
                        check = approved;
                    }
                    Some(agent_message::Body::Report(report))
                        if approved && reports < MAX_REPORTS => {
                        reports += 1;
                        let report = sanitize(*report);
                        uplink.clone_from(&report.uplink_device);
                        updates::store_failure(app, device, report.upgrade_failure.as_ref())
                            .await?;
                        store_report(app, device, &status.agent_version, report).await?;
                        update = true;
                        check = !busy && app.0.online.config_waits(device);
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
                    Some(agent_message::Body::UpgradeProgress(progress)) if approved => {
                        app.0.online.set_upgrade_step(device, progress.step());
                        check = !busy && app.0.online.config_waits(device);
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
                Some(Event::Restart(answer)) => {
                    let _ = answer.send("It is testing a config".into());
                }
                Some(Event::ReadWifi(_) | Event::ScanWifi(_) | Event::ReadLog(_)) => {}
                Some(Event::Config) => check = approved && !busy,
                None => return Ok("removed or connected again"),
            },
            _ = seen.tick() => {
                reports = 0;
                let mut tx = telemetry::begin_unhurried(app).await?;
                sqlx::query("UPDATE device SET last_seen = now() WHERE id = $1")
                    .bind(device)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
            }
            _ = tokio::time::sleep_until(heard + DEAD_AFTER) => return Err("silent".into()),
        }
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
    text.chars().filter(|c| !c.is_control()).take(128).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::v1::{AccessPoint, Station};

    #[tokio::test(start_paused = true)]
    async fn waits_for_devices_to_come_back() {
        let report = |macs: &[&str]| {
            let station = |mac: &&str| Station {
                mac: mac.to_string(),
                ..Default::default()
            };
            let ap = AccessPoint {
                stations: macs.iter().map(station).collect(),
                ..Default::default()
            };
            Report {
                access_points: vec![ap],
                ..Default::default()
            }
        };
        let minutes = |n: u64| tokio::time::advance(Duration::from_secs(n * 60));
        let online = Online::default();
        let _connections = [online.add(1, 7), online.add(2, 7), online.add(3, 8)];
        let count = |device| {
            let clients = online.returned_clients(device)?;
            Some((clients.back, clients.before))
        };

        online.set_report(1, report(&["a", "b"]));
        online.sending_config(1);
        assert_eq!(count(1), None, "it may not even work");
        online.config_works(1);
        assert_eq!(count(1), Some((0, 2)));
        assert!(online.missing_clients(7).is_empty(), "that takes a moment");
        minutes(6).await;
        assert_eq!(online.missing_clients(7).len(), 2);
        assert!(online.missing_clients(8).is_empty());
        // One moves to another router of the site. What others say does not count.
        online.set_report(3, report(&["a", "b"]));
        online.set_report(2, report(&["b", "c"]));
        assert_eq!(count(1), Some((1, 2)));
        assert_eq!(online.missing_clients(7), [("a".into(), 1)]);

        // The next config does not make up for it.
        online.set_report(1, report(&["d"]));
        online.sending_config(1);
        online.config_works(1);
        online.set_report(1, report(&["d"]));
        assert_eq!(count(1), Some((1, 2)));
        minutes(24 * 60).await;
        online.set_report(1, report(&[]));
        assert_eq!(count(1), None);

        // The router went back to what it had.
        online.set_report(1, report(&["a"]));
        online.sending_config(1);
        online.config_failed(1);
        assert_eq!(count(1), None);
    }
}
