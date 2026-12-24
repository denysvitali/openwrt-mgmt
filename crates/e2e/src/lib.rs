//! A scripted stand-in for the server, used to test the real agent binary.

use openwrt_mgmt_proto::Message as _;
use openwrt_mgmt_proto::v1::{
    AgentMessage, Apply, Challenge, Confirm, Option as ConfigOption, Report, ScanWifi, Section,
    ServerMessage, Status, Upgrade, UpgradeStep, Welcome, WifiScan, agent_message, option::Value,
    server_message::Body,
};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

#[derive(Default)]
struct State {
    desired: Option<Apply>,
    confirm: bool,
    statuses: Vec<Status>,
    report: Option<Report>,
    upgrade: Option<String>,
    said: Option<Body>,
    steps: Vec<UpgradeStep>,
    scan: bool,
    scanned: Option<WifiScan>,
}

/// Sends the desired revision to an agent that does not have it, and confirms
/// it if told to.
pub struct FakeServer {
    pub port: u16,
    pub ca_pem: String,
    state: Arc<Mutex<State>>,
}

impl FakeServer {
    /// `name` is what the agent connects to: an IP address or host name.
    pub fn start(name: &str) -> Self {
        let (tls, ca_pem) = tls_config(name);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            ca_pem,
            state: Arc::default(),
        };
        let (tls, state) = (Arc::new(tls), server.state.clone());
        spawn(move || {
            for tcp in listener.incoming().flatten() {
                let (tls, state) = (tls.clone(), state.clone());
                // Errors are agents going away, which the tests do on purpose.
                spawn(move || serve(tcp, tls, &state).ok());
            }
        });
        server
    }

    /// Sets the desired revision and forgets earlier statuses.
    pub fn desire(&self, apply: Apply, confirm: bool) {
        let mut state = self.state.lock().unwrap();
        state.desired = Some(apply);
        state.confirm = confirm;
        state.statuses.clear();
    }

    /// Tells the agent once to upgrade.
    pub fn upgrade(&self, version: &str) {
        self.state.lock().unwrap().upgrade = Some(version.into());
    }

    /// Sends the agent something once.
    pub fn say(&self, body: Body) {
        self.state.lock().unwrap().said = Some(body);
    }

    /// Has the agent look for other Wi-Fi networks.
    pub fn scan(&self, timeout: Duration) -> WifiScan {
        self.state.lock().unwrap().scan = true;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(found) = self.state.lock().unwrap().scanned.take() {
                return found;
            }
            assert!(Instant::now() < deadline, "no answer to a scan");
            sleep(Duration::from_millis(50));
        }
    }

    /// The steps of upgrades so far.
    pub fn upgrade_steps(&self) -> Vec<UpgradeStep> {
        self.state.lock().unwrap().steps.clone()
    }

    /// Waits until the latest report is as it should be.
    pub fn wait_for_report(&self, timeout: Duration, matches: impl Fn(&Report) -> bool) -> Report {
        let deadline = Instant::now() + timeout;
        loop {
            let report = self.state.lock().unwrap().report.clone();
            if let Some(report) = report.clone().filter(&matches) {
                return report;
            }
            assert!(Instant::now() < deadline, "timed out; got {report:#?}");
            sleep(Duration::from_millis(50));
        }
    }

    /// Waits for a status received since the last `desire`.
    pub fn wait_for(&self, timeout: Duration, matches: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + timeout;
        loop {
            let state = self.state.lock().unwrap();
            if let Some(status) = state.statuses.iter().find(|s| matches(s)) {
                return status.clone();
            }
            assert!(
                Instant::now() < deadline,
                "timed out; got {:#?}",
                state.statuses
            );
            drop(state);
            sleep(Duration::from_millis(50));
        }
    }
}

/// A certificate for `name` and the CA to trust it with, as PEM.
pub fn tls_config(name: &str) -> (ServerConfig, String) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new([name.to_string()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    #[expect(deprecated, reason = "the same provider as the agent")]
    let provider = rustls::crypto::ring::default_provider();
    let tls = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    (tls, ca_cert.pem())
}

fn serve(
    tcp: TcpStream,
    tls: Arc<ServerConfig>,
    state: &Mutex<State>,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = StreamOwned::new(ServerConnection::new(tls)?, tcp);
    let mut ws = tungstenite::accept(stream).map_err(|e| e.to_string())?;
    ws.get_ref()
        .sock
        .set_read_timeout(Some(Duration::from_millis(100)))?;
    // Who the agent is does not matter here. The real server checks that.
    let challenge = Body::Challenge(Challenge { nonce: vec![0; 32] });
    send(&mut ws, challenge)?;
    // Makes it send reports.
    send(&mut ws, Body::Welcome(Welcome { approved: true }))?;
    let mut latest: Option<Status> = None;
    let mut sent = 0;
    loop {
        match ws.read() {
            Ok(Message::Binary(bytes)) => {
                let status = match AgentMessage::decode(bytes)?.body {
                    Some(agent_message::Body::Hello(hello)) => hello.status.unwrap_or_default(),
                    Some(agent_message::Body::Status(status)) => status,
                    Some(agent_message::Body::Report(report)) => {
                        state.lock().unwrap().report = Some(*report);
                        continue;
                    }
                    Some(agent_message::Body::WifiScan(scan)) => {
                        state.lock().unwrap().scanned = Some(scan);
                        continue;
                    }
                    Some(agent_message::Body::UpgradeProgress(progress)) => {
                        state.lock().unwrap().steps.push(progress.step());
                        continue;
                    }
                    _ => continue,
                };
                state.lock().unwrap().statuses.push(status.clone());
                // Like the real server, which sends what is missing after each.
                sent = 0;
                latest = Some(status);
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
        let Some(status) = &latest else { continue };
        let upgrade = state.lock().unwrap().upgrade.take();
        if let Some(version) = upgrade {
            send(&mut ws, Body::Upgrade(Upgrade { version }))?;
        }
        let said = state.lock().unwrap().said.take();
        if let Some(body) = said {
            send(&mut ws, body)?;
        }
        if std::mem::take(&mut state.lock().unwrap().scan) {
            send(&mut ws, Body::ScanWifi(ScanWifi {}))?;
        }
        let body = {
            let state = state.lock().unwrap();
            let Some(desired) = &state.desired else {
                continue;
            };
            let revision = desired.revision;
            let failed = status.last_failure.as_ref().map_or(0, |f| f.revision);
            if sent == revision || status.applied_revision.max(failed) >= revision {
                continue;
            }
            match status.pending_revision {
                Some(pending) if pending == revision && state.confirm => {
                    Body::Confirm(Confirm { revision })
                }
                Some(_) => continue,
                None => Body::Apply(desired.clone()),
            }
        };
        sent = state
            .lock()
            .unwrap()
            .desired
            .as_ref()
            .map_or(0, |d| d.revision);
        send(&mut ws, body)?;
    }
}

fn send(
    ws: &mut WebSocket<StreamOwned<ServerConnection, TcpStream>>,
    body: Body,
) -> tungstenite::Result<()> {
    let message = ServerMessage { body: Some(body) };
    ws.send(Message::binary(message.encode_to_vec()))
}

pub fn section(kind: &str, name: &str, options: &[(&str, &str)]) -> Section {
    Section {
        r#type: kind.into(),
        name: name.into(),
        adopt: false,
        fingerprint: Vec::new(),
        options: options
            .iter()
            .map(|(name, value)| ConfigOption {
                name: name.to_string(),
                value: Some(Value::Scalar(value.to_string())),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}
