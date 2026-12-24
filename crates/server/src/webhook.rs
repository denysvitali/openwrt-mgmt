//! Sends messages to the address an org chose, such as a channel in Slack.
//!
//! Tenants are strangers, and must not get to reach what only this server can:
//! only public addresses are used, a name is resolved once and the connection
//! goes to exactly the address that was checked, and nobody learns what came back.

use crate::auth::OrgAdmin;
use crate::events::{self, About};
use crate::http::{Body, Proto, Result, refuse};
use crate::{App, fleet, hex, random};
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::routing::{get, post};
use openwrt_mgmt_proto::portal::{self, EventKind, SaveWebhookRequest, SavedWebhook};
use openwrt_mgmt_proto::settings::{Webhook, WebhookFormat};
use ring::hmac;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const TIMEOUT: Duration = Duration::from_secs(10);
/// To one org in an hour, tests included.
const MAX_MESSAGES: u32 = 60;
const MAX_URL: usize = 1000;

// The same for names that do not exist and for those of private addresses, or
// one could look around in the network of the server.
const NOT_PUBLIC: &str = "This address does not lead to a server on the internet";
const NO_ANSWER: &str = "The server there cannot be reached, or did not answer in time";
const NOT_ACCEPTED: &str = "The server there did not accept the message";

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/webhook", get(show).put(save).delete(remove))
        .route("/api/webhook/test", post(test))
}

/// Everyone shares the threads and the line of the server.
pub struct Limits {
    at_once: Semaphore,
    /// Since when an org got how many.
    sent: Mutex<HashMap<i64, (Instant, u32)>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            at_once: Semaphore::new(16),
            sent: Default::default(),
        }
    }
}

impl Limits {
    /// Whether the org may get another message now.
    pub fn take(&self, org: i64) -> bool {
        let mut sent = self.sent.lock().unwrap();
        sent.retain(|_, (since, _)| since.elapsed() < Duration::from_secs(60 * 60));
        let (_, count) = sent.entry(org).or_insert((Instant::now(), 0));
        *count += 1;
        *count <= MAX_MESSAGES
    }
}

/// Something to tell. Names are untrusted.
pub struct Message {
    /// Only our own words, in ASCII.
    pub title: String,
    /// With `{}` where `about` goes.
    pub text: String,
    /// What it is about, such as routers and their site.
    pub about: String,
    pub link: String,
    /// More for programs.
    pub details: Value,
}

impl Message {
    fn text(&self, escape: impl Fn(&str) -> String) -> String {
        self.text.replacen("{}", &escape(&self.about), 1)
    }
}

struct Post {
    headers: Vec<(&'static str, String)>,
    body: String,
}

/// Nothing that a router or someone else chose may become a mention, a link or
/// a header here.
fn post_for(hook: &Webhook, message: &Message) -> Post {
    let kind = ("Content-Type", "application/json".to_string());
    let Message { title, link, .. } = message;
    match hook.format() {
        WebhookFormat::Ntfy => Post {
            headers: vec![("Title", title.clone()), ("Click", link.clone())],
            body: message.text(str::to_string),
        },
        WebhookFormat::Slack => {
            let escape = |text: &str| {
                let text = text.replace('&', "&amp;").replace('<', "&lt;");
                // Slack makes links of addresses by itself.
                text.replace('>', "&gt;").replace("://", ": //")
            };
            let text = format!("{title}: {}\n<{link}>", message.text(escape));
            let body = json!({
                "text": text, "mrkdwn": false, "unfurl_links": false, "unfurl_media": false,
            });
            Post {
                headers: vec![kind],
                body: body.to_string(),
            }
        }
        WebhookFormat::Discord => {
            let escape = |text: &str| {
                let escaped = |c: char| match c.is_ascii_punctuation() {
                    true => vec!['\\', c],
                    false => vec![c],
                };
                text.chars().flat_map(escaped).collect()
            };
            let text = format!("**{title}**\n{}\n<{link}>", message.text(escape));
            let body = json!({ "content": text, "allowed_mentions": { "parse": [] } });
            Post {
                headers: vec![kind],
                body: body.to_string(),
            }
        }
        WebhookFormat::Json | WebhookFormat::Unspecified => {
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            let mut body = message.details.clone();
            body["title"] = title.as_str().into();
            body["text"] = message.text(str::to_string).into();
            body["url"] = link.as_str().into();
            // So that whoever checks the signature can refuse old ones.
            body["sentAt"] = now.map_or(0, |t| t.as_secs()).into();
            let body = body.to_string();
            let key = hmac::Key::new(hmac::HMAC_SHA256, hook.secret.as_bytes());
            let signature = hex(hmac::sign(&key, body.as_bytes()).as_ref());
            let signature = ("X-Hub-Signature-256", format!("sha256={signature}"));
            Post {
                headers: vec![kind, signature],
                body,
            }
        }
    }
}

/// Sends a message, or says why it did not get through.
pub async fn send(
    app: App,
    hook: Webhook,
    message: Message,
) -> std::result::Result<(), &'static str> {
    let uri = check_url(&hook.url).ok_or(NOT_PUBLIC)?;
    let post = post_for(&hook, &message);
    let _permit = app.0.webhooks.at_once.acquire().await;
    let addresses = resolve(&uri).await?;
    let sent = tokio::task::spawn_blocking(move || deliver(uri, addresses, post));
    sent.await.unwrap_or(Err(NO_ANSWER))
}

fn check_url(url: &str) -> Option<Uri> {
    let uri: Uri = url.parse().ok()?;
    let good = uri.scheme_str() == Some("https")
        && url.len() <= MAX_URL
        && !uri.host()?.is_empty()
        && !uri.authority()?.as_str().contains('@');
    good.then_some(uri)
}

/// The addresses of the server, if all of them are public.
async fn resolve(uri: &Uri) -> std::result::Result<Vec<SocketAddr>, &'static str> {
    let host = uri.host().unwrap_or_default();
    let name = format!("{host}:{}", uri.port_u16().unwrap_or(443));
    let found = tokio::time::timeout(LOOKUP_TIMEOUT, tokio::net::lookup_host(name)).await;
    let found = found.ok().and_then(|f| f.ok()).ok_or(NOT_PUBLIC)?;
    let found: Vec<SocketAddr> = found.take(16).collect();
    if found.is_empty() || !found.iter().all(|a| is_public(a.ip())) {
        return Err(NOT_PUBLIC);
    }
    Ok(found)
}

/// Whether an address belongs to a machine on the internet. Those that contain
/// an IPv4 address, such as of NAT64, never do, as they lead to that one.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let within = |a, b, c, d, bits: u32| {
        (ip.to_bits() ^ Ipv4Addr::new(a, b, c, d).to_bits()) >> (32 - bits) == 0
    };
    !(within(0, 0, 0, 0, 8)
        || within(10, 0, 0, 0, 8)
        // Shared by the customers of a provider.
        || within(100, 64, 0, 0, 10)
        || within(127, 0, 0, 0, 8)
        // Also where clouds hand out credentials.
        || within(169, 254, 0, 0, 16)
        // Azure's own, which only its machines can reach.
        || within(168, 63, 129, 16, 32)
        || within(172, 16, 0, 0, 12)
        || within(192, 0, 0, 0, 24)
        || within(192, 0, 2, 0, 24)
        // 6to4
        || within(192, 88, 99, 0, 24)
        || within(192, 168, 0, 0, 16)
        || within(198, 18, 0, 0, 15)
        || within(198, 51, 100, 0, 24)
        || within(203, 0, 113, 0, 24)
        // Multicast, reserved and broadcast.
        || within(224, 0, 0, 0, 3))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let within = |a: u16, b: u16, bits: u32| {
        (ip.to_bits() ^ Ipv6Addr::new(a, b, 0, 0, 0, 0, 0, 0).to_bits()) >> (128 - bits) == 0
    };
    // All that is given out. Everything special is outside of it but these.
    within(0x2000, 0, 3)
        // Teredo and others.
        && !within(0x2001, 0, 23)
        && !within(0x2001, 0xdb8, 32)
        // 6to4
        && !within(0x2002, 0, 16)
        && !within(0x3fff, 0, 20)
}

/// Knows the addresses already.
#[derive(Debug)]
struct Checked(Vec<SocketAddr>);

impl Resolver for Checked {
    fn resolve(
        &self,
        _: &Uri,
        _: &ureq::config::Config,
        _: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addresses = self.empty();
        self.0.iter().for_each(|a| addresses.push(*a));
        Ok(addresses)
    }
}

fn deliver(
    uri: Uri,
    addresses: Vec<SocketAddr>,
    post: Post,
) -> std::result::Result<(), &'static str> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        // Would lead somewhere that was not checked, as would a proxy.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .http_status_as_error(false)
        .max_response_header_size(16 * 1024)
        .user_agent("openwrt-mgmt")
        .build();
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), Checked(addresses));
    let mut request = agent.post(uri);
    for (name, value) in post.headers {
        request = request.header(name, value);
    }
    // What it says is not read.
    match request.send(post.body) {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(_) => Err(NOT_ACCEPTED),
        Err(_) => Err(NO_ANSWER),
    }
}

pub fn place(org: i64) -> String {
    format!("webhook {org}")
}

pub fn open(app: &App, org: i64, sealed: &[u8]) -> std::result::Result<Webhook, &'static str> {
    let vault = app.0.vault.as_ref().ok_or(fleet::NO_KEY)?;
    vault.open(&place(org), sealed)
}

async fn show(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
) -> Result<Proto<portal::Webhook>> {
    let query = "SELECT sealed, problem FROM webhook WHERE org_id = $1";
    let found: Option<(Vec<u8>, String)> = sqlx::query_as(query)
        .bind(access.org)
        .fetch_optional(&app.0.db)
        .await?;
    let Some((sealed, problem)) = found else {
        return Ok(Proto(Default::default()));
    };
    Ok(Proto(match open(&app, access.org, &sealed) {
        Ok(hook) => portal::Webhook {
            format: hook.format,
            problem,
        },
        // Still there, and can only be replaced.
        Err(problem) => portal::Webhook {
            format: WebhookFormat::Json.into(),
            problem: problem.into(),
        },
    }))
}

async fn save(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Body(request): Body<SaveWebhookRequest>,
) -> Result<Proto<SavedWebhook>> {
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let url = request.url.trim();
    if check_url(url).is_none() {
        return Err(refuse(
            "The address has to start with https://, without a user name in it",
        ));
    }
    let secret = match request.format() {
        WebhookFormat::Unspecified => return Err(refuse("Choose a format")),
        WebhookFormat::Json => hex(&random::<32>()),
        _ => String::new(),
    };
    let hook = Webhook {
        format: request.format,
        url: url.into(),
        secret: secret.clone(),
    };
    let mut tx = app.0.db.begin().await?;
    sqlx::query(
        "INSERT INTO webhook (org_id, sealed) VALUES ($1, $2)
         ON CONFLICT (org_id) DO UPDATE
         SET sealed = $2, failures = 0, problem = '', retry_at = now()",
    )
    .bind(access.org)
    .bind(vault.seal(&place(access.org), &hook))
    .execute(&mut *tx)
    .await?;
    let (about, kind) = (About::Org(access.org), EventKind::WebhookSaved);
    events::record(&mut tx, about, kind, &access.actor.name, "").await?;
    tx.commit().await?;
    Ok(Proto(SavedWebhook { secret }))
}

async fn remove(State(app): State<App>, OrgAdmin(access): OrgAdmin) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let removed = sqlx::query("DELETE FROM webhook WHERE org_id = $1")
        .bind(access.org)
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() > 0 {
        let (about, kind) = (About::Org(access.org), EventKind::WebhookRemoved);
        events::record(&mut tx, about, kind, &access.actor.name, "").await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn test(State(app): State<App>, OrgAdmin(access): OrgAdmin) -> Result<StatusCode> {
    let query = "SELECT sealed, name FROM webhook JOIN org ON id = org_id WHERE org_id = $1";
    let found: Option<(Vec<u8>, String)> = sqlx::query_as(query)
        .bind(access.org)
        .fetch_optional(&app.0.db)
        .await?;
    let (sealed, name) = found.ok_or_else(|| refuse("Set up notifications first"))?;
    let hook = open(&app, access.org, &sealed).map_err(refuse)?;
    if !app.0.webhooks.take(access.org) {
        return Err(refuse("Too many messages, try again in an hour"));
    }
    let message = Message {
        title: "Test".into(),
        text: "Problems with the routers of {} will show up here.".into(),
        details: json!({ "event": "test", "org": &name }),
        about: name,
        link: format!("{}/", app.0.origin),
    };
    send(app.clone(), hook, message).await.map_err(refuse)?;
    // Whatever waits for a second try can come now.
    let works = "UPDATE webhook SET failures = 0, problem = '', retry_at = now() WHERE org_id = $1";
    sqlx::query(works)
        .bind(access.org)
        .execute(&app.0.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn only_public_addresses() {
        for address in [
            "0.0.0.0",
            "10.96.0.1",
            "100.64.0.1",
            "100.100.100.200",
            "127.0.0.1",
            "168.63.129.16",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.192",
            "192.168.1.1",
            "198.19.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::a00:1",
            "2001::1",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        for address in [
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
            "223.255.255.255",
            "2001:4860:4860::8888",
            "2606:4700::1111",
            "2a00:1450::1",
        ] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
    }

    #[tokio::test]
    async fn refuses_other_addresses() {
        for url in [
            "http://example.com/",
            "ftp://example.com/",
            "example.com",
            "/path",
            "https://",
            "https://user@example.com/",
            "https://example.com@10.0.0.1/",
        ] {
            assert!(check_url(url).is_none(), "{url}");
        }
        assert!(check_url(&format!("https://example.com/{}", "a".repeat(1000))).is_none());
        // However it is written.
        for url in [
            "https://localhost/",
            "https://127.1/",
            "https://2130706433:8443/",
            "https://0x7f.0.0.1/",
            "https://[::1]/",
            "https://[::ffff:10.0.0.1]/",
        ] {
            let found = resolve(&check_url(url).unwrap()).await;
            assert_eq!(found, Err(NOT_PUBLIC), "{url}");
        }
        let public = resolve(&check_url("https://1.1.1.1/").unwrap()).await;
        assert_eq!(public, Ok(vec!["1.1.1.1:443".parse().unwrap()]));
    }

    fn message() -> Message {
        Message {
            title: "Router offline".into(),
            text: "{} is offline.".into(),
            about: "<!channel> @everyone [x](https://evil.example) *b* in A&B".into(),
            link: "https://portal.example/#routers/1".into(),
            details: json!({ "event": "problem" }),
        }
    }

    fn hook(format: WebhookFormat) -> Webhook {
        Webhook {
            format: format.into(),
            url: String::new(),
            secret: "secret".into(),
        }
    }

    #[test]
    fn names_are_only_text() {
        let body = |format| -> Value {
            let post = post_for(&hook(format), &message());
            serde_json::from_str(&post.body).unwrap()
        };
        let slack = body(WebhookFormat::Slack);
        assert_eq!(
            slack["text"],
            "Router offline: &lt;!channel&gt; @everyone [x](https: //evil.example) *b* in A&amp;B \
             is offline.\n<https://portal.example/#routers/1>"
        );
        let discord = body(WebhookFormat::Discord);
        assert_eq!(discord["allowed_mentions"], json!({ "parse": [] }));
        let text = discord["content"].as_str().unwrap();
        let escaped = r"\<\!channel\> \@everyone \[x\]\(https\:\/\/evil\.example\) \*b\* in A\&B";
        assert!(text.contains(escaped), "{text}");
        let ntfy = post_for(&hook(WebhookFormat::Ntfy), &message());
        assert_eq!(ntfy.headers[0].1, "Router offline");

        let signed = post_for(&hook(WebhookFormat::Json), &message());
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"secret");
        let expected = hex(hmac::sign(&key, signed.body.as_bytes()).as_ref());
        assert_eq!(signed.headers[1].1, format!("sha256={expected}"));
        let json: Value = serde_json::from_str(&signed.body).unwrap();
        assert_eq!(json["event"], "problem");
        assert!(json["sentAt"].as_u64().unwrap() > 0);
    }

    /// Answers one request, and returns it.
    fn server(answer: &'static str) -> (SocketAddr, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let served = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.ends_with(b"hello") {
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0);
                request.extend(&buffer[..n]);
            }
            stream.write_all(answer.as_bytes()).unwrap();
            drop(stream);
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err(), "another request");
            String::from_utf8(request).unwrap()
        });
        (address, served)
    }

    #[test]
    fn goes_to_the_checked_address_and_nowhere_else() {
        let send = |answer| {
            let (address, served) = server(answer);
            let post = Post {
                headers: vec![("Title", "Test".into())],
                body: "hello".into(),
            };
            // A name that no DNS server knows.
            let uri = format!("http://name.invalid:{}/path", address.port());
            let result = deliver(uri.parse().unwrap(), vec![address], post);
            (result, served.join().unwrap().to_lowercase())
        };
        let (result, request) = send("HTTP/1.1 204 No Content\r\n\r\n");
        assert_eq!(result, Ok(()));
        assert!(request.starts_with("post /path "), "{request}");
        assert!(request.contains("host: name.invalid") && request.contains("title: test"));
        // Endless answers are not waited for.
        let (result, _) = send("HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\nx");
        assert_eq!(result, Ok(()));
        let redirect = "HTTP/1.1 307 Moved\r\nLocation: http://127.0.0.1:1/\r\n\r\n";
        assert_eq!(send(redirect).0, Err(NOT_ACCEPTED));
        assert_eq!(send("HTTP/1.1 404 Not Found\r\n\r\n").0, Err(NOT_ACCEPTED));
        assert_eq!(send("nonsense\r\n\r\n").0, Err(NO_ANSWER));
    }

    #[test]
    fn orgs_have_a_limit_of_their_own() {
        let limits = Limits::default();
        assert!((0..MAX_MESSAGES).all(|_| limits.take(1)));
        assert!(!limits.take(1) && limits.take(2));
    }
}
