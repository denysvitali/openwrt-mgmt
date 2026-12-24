//! Blocking WebSocket over TLS, carrying one protobuf message per frame.

use crate::identity::Identity;
use openwrt_mgmt_proto::Message as _;
use openwrt_mgmt_proto::v1::{AgentMessage, ServerMessage, Status, agent_message, server_message};
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::cell::RefCell;
use std::error::Error;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket, http::Uri};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const MAX_MESSAGE: usize = 1024 * 1024;
const POLL: Duration = Duration::from_secs(1);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const PING_AFTER: Duration = Duration::from_secs(30);
const DEAD_AFTER: Duration = Duration::from_secs(90);

pub struct Endpoint {
    uri: Uri,
    host: String,
    port: u16,
    tls: Arc<ClientConfig>,
    /// Addresses that did not work, in the order to try them, after all others.
    failed: RefCell<Vec<SocketAddr>>,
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
            failed: Default::default(),
        })
    }

    /// Its name, or an address without brackets.
    pub fn host(&self) -> &str {
        self.host.trim_matches(['[', ']'])
    }

    /// Connects and says hello. The timeout is for all addresses together.
    pub fn connect(
        &self,
        timeout: Duration,
        identity: &Identity,
        status: Status,
    ) -> Result<Connection> {
        let addresses = (self.host(), self.port).to_socket_addrs()?.collect();
        let (mut connection, nonce) = self.open_any(addresses, Instant::now() + timeout)?;
        let hello = identity.hello(&self.host, &nonce, status);
        connection.send_body(agent_message::Body::Hello(hello))?;
        Ok(connection)
    }

    /// An address works once the server's challenge arrived over it. A broken
    /// line may well let TCP through, but not the larger packets of TLS.
    fn open_any(
        &self,
        mut addresses: Vec<SocketAddr>,
        deadline: Instant,
    ) -> Result<(Connection, Vec<u8>)> {
        let mut failed = self.failed.borrow_mut();
        failed.retain(|a| addresses.contains(a));
        addresses.sort_by_key(|a| failed.iter().position(|f| f == a));
        let mut last: Box<dyn Error> = "the server name has no addresses".into();
        for (i, address) in addresses.iter().enumerate() {
            let left = deadline.saturating_duration_since(Instant::now());
            // The others need a chance too.
            let share = match i + 1 == addresses.len() {
                true => left,
                false => left / 2,
            };
            let opened = self.open(address, Instant::now() + share);
            failed.retain(|a| a != address);
            match opened {
                Ok(opened) => return Ok(opened),
                Err(e) => last = format!("{address}: {e}").into(),
            }
            failed.push(*address);
        }
        if !failed.is_empty() {
            failed.rotate_left(1);
        }
        Err(last)
    }

    /// Returns the connection and the nonce of the challenge.
    fn open(&self, address: &SocketAddr, deadline: Instant) -> Result<(Connection, Vec<u8>)> {
        let tcp = TcpStream::connect_timeout(address, time_left(deadline)?)?;
        tcp.set_nodelay(true)?;
        let name = ServerName::try_from(self.host().to_string())?;
        let tls = ClientConnection::new(self.tls.clone(), name)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let socket = Socket {
            tcp,
            deadline: Some(deadline),
        };
        let stream = StreamOwned::new(tls, socket);
        let (ws, _) =
            tungstenite::client::client_with_config(self.uri.clone(), stream, Some(config))
                .map_err(|e| e.to_string())?;
        let now = Instant::now();
        let mut connection = Connection {
            ws,
            heard: now,
            pinged: now,
            approved: false,
        };
        while Instant::now() < deadline {
            if let Some(server_message::Body::Challenge(challenge)) = connection.poll()? {
                let socket = &mut connection.ws.get_mut().sock;
                socket.deadline = None;
                socket.tcp.set_read_timeout(Some(POLL))?;
                socket.tcp.set_write_timeout(Some(WRITE_TIMEOUT))?;
                return Ok((connection, challenge.nonce));
            }
        }
        Err("the server sent no challenge".into())
    }
}

fn time_left(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| ErrorKind::TimedOut.into())
}

/// Many reads and writes make a connection. Together, they end at the deadline.
struct Socket {
    tcp: TcpStream,
    deadline: Option<Instant>,
}

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            self.tcp.set_read_timeout(Some(time_left(deadline)?))?;
        }
        self.tcp.read(buffer)
    }
}

impl Write for Socket {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            self.tcp.set_write_timeout(Some(time_left(deadline)?))?;
        }
        self.tcp.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

#[expect(
    deprecated,
    reason = "aws-lc-rs has no mipsel support; ring only lacks post-quantum"
)]
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub struct Connection {
    ws: WebSocket<StreamOwned<ClientConnection, Socket>>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_e2e::FakeServer;
    use std::net::TcpListener;

    #[test]
    fn one_bad_address_does_not_matter() {
        let server = FakeServer::start("localhost");
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, &server.ca_pem).unwrap();
        let endpoint = Endpoint::new("wss://localhost/", &ca).unwrap();
        let good = SocketAddr::from(([127, 0, 0, 1], server.port));
        // Takes connections, and then nothing gets through.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let bad = silent.local_addr().unwrap();
        let try_for = |addresses: &[SocketAddr], time| {
            let started = Instant::now();
            let result = endpoint.open_any(addresses.into(), started + time);
            (result.is_ok(), started.elapsed())
        };

        let time = Duration::from_secs(4);
        let (works, took) = try_for(&[bad, good], time);
        assert!(works && took < time, "{took:?}");
        // It remembers which one that was.
        let (works, took) = try_for(&[bad, good], time);
        assert!(works && took < time / 2, "{took:?}");

        // More of them take no longer.
        let time = Duration::from_secs(1);
        let (works, took) = try_for(&[bad, bad, bad], time);
        assert!(!works && took < time * 2, "{took:?}");

        // Each comes first at some point, and has the most time then.
        let other = SocketAddr::from(([127, 0, 0, 2], bad.port()));
        for next in [[bad, other], [other, bad]] {
            try_for(&[bad, other], Duration::ZERO);
            assert_eq!(*endpoint.failed.borrow(), next);
        }
    }
}
