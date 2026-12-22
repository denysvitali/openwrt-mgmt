//! Connections from routers.

use crate::{App, random};
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::response::Response;
use openwrt_mgmt_proto::v1::{
    AgentMessage, Challenge, Hello, ServerMessage, Status, Welcome, agent_message, server_message,
};
use openwrt_mgmt_proto::{Message as _, signed_content};
use ring::digest;
use ring::signature::{ED25519, UnparsedPublicKey};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, timeout};

const MAX_MESSAGE: usize = 64 * 1024;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Agents ping after 30 seconds of silence.
const DEAD_AFTER: Duration = Duration::from_secs(90);
const SEEN_INTERVAL: Duration = Duration::from_secs(60);

type Error = Box<dyn std::error::Error + Send + Sync>;

/// The live connection of each router. Dropping the sender ends it.
#[derive(Default)]
pub struct Online {
    connections: Mutex<HashMap<i64, (u64, mpsc::UnboundedSender<Event>)>>,
    next: AtomicU64,
}

pub enum Event {
    Approved,
}

impl Online {
    /// Replaces an older connection of the same router, which may be half dead.
    fn add(&self, device: i64) -> (u64, mpsc::UnboundedReceiver<Event>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::unbounded_channel();
        self.connections
            .lock()
            .unwrap()
            .insert(device, (id, sender));
        (id, receiver)
    }

    fn remove(&self, device: i64, id: u64) {
        let mut connections = self.connections.lock().unwrap();
        if connections.get(&device).is_some_and(|(i, _)| *i == id) {
            connections.remove(&device);
        }
    }

    pub fn contains(&self, device: i64) -> bool {
        self.connections.lock().unwrap().contains_key(&device)
    }

    pub fn send(&self, device: i64, event: Event) {
        if let Some((_, sender)) = self.connections.lock().unwrap().get(&device) {
            let _ = sender.send(event);
        }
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
            let device = match timeout(HELLO_TIMEOUT, greet(&app, &mut socket)).await {
                Ok(Ok(Some(device))) => device,
                Ok(Ok(None)) => return refuse(socket, "unknown router, or invalid token").await,
                Ok(Err(e)) => return tracing::info!("handshake failed: {e}"),
                Err(_) => return tracing::info!("handshake timed out"),
            };
            let (id, events) = app.0.online.add(device);
            tracing::info!(device, "connected");
            let end = serve(&app, &mut socket, device, events).await;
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

/// Finds out which router this is. `None` if it may not connect.
async fn greet(app: &App, socket: &mut WebSocket) -> Result<Option<i64>, Error> {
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

    let known = update(app, &hello).await?;
    if known.is_some() || hello.enrollment_token.is_empty() {
        return Ok(known);
    }
    let token = digest::digest(&digest::SHA256, hello.enrollment_token.as_bytes());
    let added = sqlx::query(
        "INSERT INTO device (org_id, site_id, public_key)
         SELECT org_id, site_id, $2 FROM enrollment_token
         WHERE sha256 = $1 AND expires_at > now()
         ON CONFLICT (public_key) DO NOTHING",
    )
    .bind(token.as_ref())
    .bind(&hello.public_key)
    .execute(&app.0.db)
    .await?;
    if added.rows_affected() == 0 {
        return Ok(None);
    }
    update(app, &hello).await
}

/// Stores what a known router says about itself and returns its id.
async fn update(app: &App, hello: &Hello) -> Result<Option<i64>, Error> {
    let info = hello.device.clone().unwrap_or_default();
    let device = sqlx::query_scalar(
        "UPDATE device SET hostname = $2, model = $3, openwrt_release = $4, openwrt_target = $5
         WHERE public_key = $1 RETURNING id",
    )
    .bind(&hello.public_key)
    .bind(clean(&info.hostname))
    .bind(clean(&info.model))
    .bind(clean(&info.openwrt_release))
    .bind(clean(&info.openwrt_target))
    .fetch_optional(&app.0.db)
    .await?;
    if let (Some(device), Some(status)) = (device, &hello.status) {
        store_status(app, device, status).await?;
    }
    Ok(device)
}

async fn store_status(app: &App, device: i64, status: &Status) -> Result<(), Error> {
    sqlx::query(
        "UPDATE device SET last_seen = now(), agent_version = $2, protocol_version = $3,
         applied_revision = $4 WHERE id = $1",
    )
    .bind(device)
    .bind(clean(&status.agent_version))
    .bind(i64::from(status.protocol_version))
    .bind(i64::try_from(status.applied_revision)?)
    .execute(&app.0.db)
    .await?;
    Ok(())
}

/// Returns why the server ends the connection.
async fn serve(
    app: &App,
    socket: &mut WebSocket,
    device: i64,
    mut events: mpsc::UnboundedReceiver<Event>,
) -> Result<&'static str, Error> {
    // Read only now that events reach us, so that no approval or removal is missed.
    let approved: Option<bool> = sqlx::query_scalar("SELECT approved FROM device WHERE id = $1")
        .bind(device)
        .fetch_optional(&app.0.db)
        .await?;
    let Some(approved) = approved else {
        return Ok("removed");
    };
    send(socket, server_message::Body::Welcome(Welcome { approved })).await?;

    let mut seen = interval(SEEN_INTERVAL);
    seen.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            body = receive(socket) => {
                heard = tokio::time::Instant::now();
                if let Some(agent_message::Body::Status(status)) = body? {
                    store_status(app, device, &status).await?;
                }
            }
            event = events.recv() => match event {
                Some(Event::Approved) => {
                    let welcome = Welcome { approved: true };
                    send(socket, server_message::Body::Welcome(welcome)).await?;
                }
                None => return Ok("removed or connected again"),
            },
            _ = seen.tick() => {
                sqlx::query("UPDATE device SET last_seen = now() WHERE id = $1")
                    .bind(device)
                    .execute(&app.0.db)
                    .await?;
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
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(128).collect()
}
