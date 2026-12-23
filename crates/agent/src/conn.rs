//! Blocking WebSocket over TLS, carrying one protobuf message per frame.

use crate::identity::Identity;
use openwrt_mgmt_proto::Message as _;
use openwrt_mgmt_proto::v1::{AgentMessage, ServerMessage, Status, agent_message, server_message};
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::error::Error;
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket, http::Uri};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const MAX_MESSAGE: usize = 1024 * 1024;
const POLL: Duration = Duration::from_secs(1);
const PING_AFTER: Duration = Duration::from_secs(30);
const DEAD_AFTER: Duration = Duration::from_secs(90);

pub struct Endpoint {
    uri: Uri,
    host: String,
    port: u16,
    tls: Arc<ClientConfig>,
}

impl Endpoint {
    pub fn new(url: &str, ca: &Path) -> Result<Self> {
        let uri: Uri = url.parse()?;
        if uri.scheme_str() != Some("wss") {
            return Err("the server URL must start with wss://".into());
        }
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(CertificateDer::pem_file_iter(ca)?.flatten());
        if roots.is_empty() {
            return Err(format!("no CA certificates in {}", ca.display()).into());
        }
        let tls = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            host: uri.host().ok_or("the server URL has no host")?.into(),
            port: uri.port_u16().unwrap_or(443),
            uri,
            tls: Arc::new(tls),
        })
    }

    /// Its name, or an address without brackets.
    pub fn host(&self) -> &str {
        self.host.trim_matches(['[', ']'])
    }

    /// Connects and says hello.
    pub fn connect(
        &self,
        timeout: Duration,
        identity: &Identity,
        status: Status,
    ) -> Result<Connection> {
        let mut connection = self.open(timeout)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(server_message::Body::Challenge(challenge)) = connection.poll()? {
                let hello = identity.hello(&self.host, &challenge.nonce, status);
                connection.send_body(agent_message::Body::Hello(hello))?;
                return Ok(connection);
            }
        }
        Err("the server sent no challenge".into())
    }

    fn open(&self, timeout: Duration) -> Result<Connection> {
        let host = self.host();
        let mut last: Box<dyn Error> = "the server name has no addresses".into();
        for addr in (host, self.port).to_socket_addrs()? {
            let tcp = match TcpStream::connect_timeout(&addr, timeout) {
                Ok(tcp) => tcp,
                Err(e) => {
                    last = format!("{addr}: {e}").into();
                    continue;
                }
            };
            tcp.set_read_timeout(Some(timeout))?;
            tcp.set_write_timeout(Some(timeout))?;
            tcp.set_nodelay(true)?;
            let name = ServerName::try_from(host.to_string())?;
            let tls = ClientConnection::new(self.tls.clone(), name)?;
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_MESSAGE))
                .max_frame_size(Some(MAX_MESSAGE));
            let stream = StreamOwned::new(tls, tcp);
            let (ws, _) =
                tungstenite::client::client_with_config(self.uri.clone(), stream, Some(config))
                    .map_err(|e| e.to_string())?;
            ws.get_ref().sock.set_read_timeout(Some(POLL))?;
            let now = Instant::now();
            return Ok(Connection {
                ws,
                heard: now,
                pinged: now,
                approved: false,
            });
        }
        Err(last)
    }
}

#[expect(
    deprecated,
    reason = "aws-lc-rs has no mipsel support; ring only lacks post-quantum"
)]
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub struct Connection {
    ws: WebSocket<StreamOwned<ClientConnection, TcpStream>>,
    heard: Instant,
    pinged: Instant,
    /// An admin approved this router. The server says so after hello.
    pub approved: bool,
}

impl Connection {
    pub fn send(&mut self, status: Status) -> Result<()> {
        self.send_body(agent_message::Body::Status(status))
    }

    pub fn send_body(&mut self, body: agent_message::Body) -> Result<()> {
        let message = AgentMessage { body: Some(body) };
        Ok(self.ws.send(Message::binary(message.encode_to_vec()))?)
    }

    /// Waits about a second. `None` if there was nothing for us.
    pub fn poll(&mut self) -> Result<Option<server_message::Body>> {
        match self.ws.read() {
            Ok(message) => {
                self.heard = Instant::now();
                match message {
                    // An unknown body comes from a newer server and is skipped.
                    Message::Binary(bytes) => {
                        let body = ServerMessage::decode(bytes)?.body;
                        if let Some(server_message::Body::Welcome(welcome)) = &body {
                            self.approved = welcome.approved;
                        }
                        Ok(body)
                    }
                    Message::Close(Some(frame)) => {
                        Err(format!("closed by the server: {}", frame.reason).into())
                    }
                    Message::Close(None) => Err("closed by the server".into()),
                    _ => Ok(None),
                }
            }
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                if self.heard.elapsed() > DEAD_AFTER {
                    return Err("the server went silent".into());
                }
                if self.heard.elapsed() > PING_AFTER && self.pinged.elapsed() > PING_AFTER {
                    self.pinged = Instant::now();
                    self.ws.send(Message::Ping(Default::default()))?;
                }
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
}
