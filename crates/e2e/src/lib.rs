//! A scripted stand-in for the server, used to test the real agent binary.

use openwrt_mgmt_proto::Message as _;
use openwrt_mgmt_proto::v1::{
    AgentMessage, Apply, Confirm, Option as ConfigOption, Section, ServerMessage, Status,
    agent_message, option::Value, server_message::Body,
};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};
use tungstenite::Message;

#[derive(Default)]
struct State {
    desired: Option<Apply>,
    confirm: bool,
    statuses: Vec<Status>,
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

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            ca_pem: ca_cert.pem(),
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
    let mut latest: Option<Status> = None;
    let mut sent = 0;
    loop {
        match ws.read() {
            Ok(Message::Binary(bytes)) => {
                let Some(agent_message::Body::Status(status)) = AgentMessage::decode(bytes)?.body
                else {
                    continue;
                };
                state.lock().unwrap().statuses.push(status.clone());
                latest = Some(status);
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
        let Some(status) = &latest else { continue };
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
        let message = ServerMessage { body: Some(body) };
        ws.send(Message::binary(message.encode_to_vec()))?;
    }
}

pub fn section(kind: &str, name: &str, options: &[(&str, &str)]) -> Section {
    Section {
        r#type: kind.into(),
        name: name.into(),
        adopt: false,
        options: options
            .iter()
            .map(|(name, value)| ConfigOption {
                name: name.to_string(),
                value: Some(Value::Scalar(value.to_string())),
            })
            .collect(),
    }
}
