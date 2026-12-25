//! Reads switches next to the router. SwOS from MikroTik cannot connect to the server
//! itself, and all it has is a web page that gets its data from a few small files.
//!
//! This only ever reads, and only these files, from private addresses in networks that the
//! router is part of. The server knows better what they mean, see its `swos.rs`.

use crate::report::read;
use md5::{Digest, Md5};
use openwrt_mgmt_proto::v1::{SwitchLogin, SwitchProblem, SwitchReport};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

const MAX_SWITCHES: usize = 8;
const INTERVAL: Duration = Duration::from_secs(60);
/// It might lock its only user out.
const AFTER_WRONG_PASSWORD: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// For all files of one switch.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The first one is on every switch, and tells whether it is one. The last one can be long.
const FILES: [&str; 9] = [
    "sys.b", "link.b", "sfp.b", "fwd.b", "vlan.b", "lacp.b", "rstp.b", "stats.b", "!dhost.b",
];
/// Bytes and broken packets. The rest of the counters would be most of what is sent.
const COUNTERS: [&str; 5] = ["rb", "rbh", "tb", "tbh", "rfcs"];
/// The server refuses messages of more than 256 KiB.
const MAX_FILES: usize = 200 * 1024;

/// Those that the server wants to know about. Goes away with its connection.
#[derive(Default)]
pub struct Watch(Vec<Watched>);

struct Watched {
    login: SwitchLogin,
    due: Instant,
    /// Each is read on its own, so that a slow one does not hold up the others.
    running: Option<Receiver<SwitchReport>>,
}

impl Watch {
    pub fn set(&mut self, logins: Vec<SwitchLogin>) {
        let mut old = std::mem::take(&mut self.0);
        self.0 = (logins.into_iter().take(MAX_SWITCHES))
            .map(|login| match old.iter().position(|w| w.login == login) {
                Some(known) => old.swap_remove(known),
                None => Watched {
                    login,
                    due: Instant::now(),
                    running: None,
                },
            })
            .collect();
    }

    /// Reads those that are due in the background, and returns what others have said.
    pub fn tick(&mut self) -> Vec<SwitchReport> {
        self.0.iter_mut().filter_map(Watched::tick).collect()
    }
}

impl Watched {
    fn tick(&mut self) -> Option<SwitchReport> {
        if let Some(running) = &self.running {
            let report = match running.try_recv() {
                Ok(report) => Some(report),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => None,
            };
            self.running = None;
            let is_wrong =
                (report.as_ref()).is_some_and(|r| r.problem() == SwitchProblem::WrongPassword);
            self.due = Instant::now()
                + match is_wrong {
                    true => AFTER_WRONG_PASSWORD,
                    false => INTERVAL,
                };
            return report;
        }
        if self.due <= Instant::now() {
            let (sender, receiver) = channel();
            let login = self.login.clone();
            let started = thread::Builder::new().spawn(move || {
                // Nobody may want to know anymore.
                let _ = sender.send(report(&login));
            });
            match started {
                Ok(_) => self.running = Some(receiver),
                Err(e) => {
                    eprintln!("cannot read a switch: {e}");
                    self.due = Instant::now() + INTERVAL;
                }
            }
        }
        None
    }
}

fn report(login: &SwitchLogin) -> SwitchReport {
    let address = login.address.parse().ok();
    let found = match address.filter(|a| is_near(*a, &read("/proc/net/route"))) {
        Some(address) => read_files((address, 80).into(), &login.password),
        None => Err(SwitchProblem::Elsewhere),
    };
    let (problem, files) = match found {
        Ok(files) => (SwitchProblem::Unspecified, files),
        Err(problem) => (problem, HashMap::new()),
    };
    SwitchReport {
        id: login.id,
        problem: problem.into(),
        files,
    }
}

/// Whether it is private, and the router reaches it without another one in between. Fields:
/// device, destination, gateway, flags, two counters, metric, mask.
fn is_near(address: Ipv4Addr, routes: &str) -> bool {
    // The kernel writes them as numbers of the processor.
    let number = |text: &str| u32::from_str_radix(text, 16).ok();
    let address = u32::from_ne_bytes(address.octets());
    Ipv4Addr::from(address.to_ne_bytes()).is_private()
        && routes.lines().skip(1).any(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [_, destination, gateway, _, _, _, _, mask, ..] = fields[..] else {
                return false;
            };
            let (Some(destination), Some(gateway), Some(mask)) =
                (number(destination), number(gateway), number(mask))
            else {
                return false;
            };
            gateway == 0 && mask != 0 && address & mask == destination
        })
}

fn read_files(
    address: SocketAddr,
    password: &str,
) -> Result<HashMap<String, String>, SwitchProblem> {
    let mut session = Session {
        address,
        password,
        deadline: Instant::now() + TIMEOUT,
        challenge: None,
        count: 0,
    };
    let mut files = HashMap::new();
    let mut size = 0;
    for name in FILES {
        // Some models do not have all of them.
        let Some(mut text) = session.get(name)? else {
            if name == FILES[0] {
                return Err(SwitchProblem::NotSwos);
            }
            continue;
        };
        if name == "stats.b" {
            text = only(&text, &COUNTERS);
        }
        size += text.len();
        if size > MAX_FILES {
            break;
        }
        files.insert(name.into(), text);
    }
    Ok(files)
}

/// These lists of an object, in the same notation.
fn only(text: &str, names: &[&str]) -> String {
    let lists = names.iter().filter_map(|name| {
        let start = ["{", ","].iter().find_map(|before| {
            let found = text.find(&format!("{before}{name}:["))?;
            Some(found + before.len())
        })?;
        let rest = text.get(start..)?;
        rest.get(..=rest.find(']')?)
    });
    format!("{{{}}}", lists.collect::<Vec<_>>().join(","))
}

struct Session<'a> {
    address: SocketAddr,
    password: &'a str,
    deadline: Instant,
    challenge: Option<Challenge>,
    /// How often the challenge was answered.
    count: u32,
}

#[derive(Clone)]
struct Challenge {
    realm: String,
    nonce: String,
}

struct Answer {
    status: u16,
    challenge: Option<Challenge>,
    body: String,
}

impl Session<'_> {
    /// `None` if there is no such file.
    fn get(&mut self, name: &str) -> Result<Option<String>, SwitchProblem> {
        // The first answer has the challenge, and a later one a new one if it is too old.
        for _ in 0..3 {
            let answered = self.challenge.is_some();
            let answer = self.request(name).ok_or(SwitchProblem::Silent)?;
            match answer.status {
                200 if answered => return Ok(Some(answer.body)),
                // SwOS asks for a password, even for none.
                401 => {
                    let new = answer.challenge.ok_or(SwitchProblem::NotSwos)?;
                    let same = |old: &Challenge| old.nonce == new.nonce;
                    if self.challenge.as_ref().is_some_and(same) {
                        return Err(SwitchProblem::WrongPassword);
                    }
                    self.challenge = Some(new);
                    self.count = 0;
                }
                404 if answered => return Ok(None),
                _ => return Err(SwitchProblem::NotSwos),
            }
        }
        Err(SwitchProblem::WrongPassword)
    }

    /// `None` if nothing sensible comes back in time.
    fn request(&mut self, name: &str) -> Option<Answer> {
        let left = || {
            let left = self.deadline.checked_duration_since(Instant::now());
            left.filter(|left| !left.is_zero())
        };
        let mut stream = TcpStream::connect_timeout(&self.address, CONNECT_TIMEOUT.min(left()?));
        let stream = stream.as_mut().ok()?;
        let login = match &self.challenge {
            Some(challenge) => {
                self.count += 1;
                let answer = challenge.answer(self.password, name, self.count);
                format!("Authorization: {answer}\r\n")
            }
            None => String::new(),
        };
        let host = self.address.ip();
        let request = format!("GET /{name} HTTP/1.0\r\nHost: {host}\r\n{login}\r\n");
        stream.set_write_timeout(Some(left()?)).ok()?;
        stream.write_all(request.as_bytes()).ok()?;

        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            // Byte by byte, a slow one could go on forever otherwise.
            stream.set_read_timeout(Some(left()?)).ok()?;
            match stream.read(&mut buffer).ok()? {
                0 => break,
                length => bytes.extend(buffer.iter().take(length)),
            }
            if bytes.len() > MAX_FILES {
                return None;
            }
            // It may leave the connection open.
            if let Some((head, body)) = split(&bytes)
                && let Some(length) = field(&head, "content-length")
                && length
                    .parse()
                    .is_ok_and(|length: usize| body.len() >= length)
            {
                break;
            }
        }
        let (head, body) = split(&bytes)?;
        let status = head.lines().next()?.split_whitespace().nth(1)?;
        Some(Answer {
            status: status.parse().ok()?,
            challenge: field(&head, "www-authenticate").and_then(Challenge::parse),
            body: String::from_utf8_lossy(body).into_owned(),
        })
    }
}

fn split(answer: &[u8]) -> Option<(String, &[u8])> {
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(answer.get(..end)?).into_owned();
    Some((head, answer.get(end + 4..)?))
}

fn field<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (found, value) = line.split_once(':')?;
        found.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

impl Challenge {
    /// Such as `Digest realm="CSS326-24G-2S+", qop="auth", nonce="89bfacdf", stale=FALSE`.
    fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix("Digest ")?;
        let value = |name: &str| {
            let (_, rest) = text.split_once(&format!("{name}=\""))?;
            let (value, _) = rest.split_once('"')?;
            Some(value.to_string())
        };
        // Without this, the answer would have to be another one.
        value("qop").filter(|q| q == "auth")?;
        Some(Self {
            realm: value("realm")?,
            nonce: value("nonce")?,
        })
    }

    /// As in RFC 2617. The password does not leave the router in clear text, but anyone
    /// in between can try passwords on this. SwOS knows nothing better.
    fn answer(&self, password: &str, name: &str, count: u32) -> String {
        let Self { realm, nonce } = self;
        let mut random = [0; 8];
        // Only protects against a switch that is not one.
        let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut random);
        let own = hex(&random);
        let user = md5(&format!("admin:{realm}:{password}"));
        let what = md5(&format!("GET:/{name}"));
        let response = md5(&format!("{user}:{nonce}:{count:08x}:{own}:auth:{what}"));
        format!(
            "Digest username=\"admin\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"/{name}\", \
             qop=auth, nc={count:08x}, cnonce=\"{own}\", response=\"{response}\""
        )
    }
}

fn md5(text: &str) -> String {
    hex(&Md5::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// Answers like a CSS326, and remembers what it was asked. A nonce is good for `uses`.
    fn switch(password: &'static str, uses: u32) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        thread::spawn(move || {
            let (mut nonce, mut used) = (1, 0);
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.extend(byte);
                }
                let request = String::from_utf8(request).unwrap();
                let name = request.split(' ').nth(1).unwrap()[1..].to_string();
                assert!(request.starts_with("GET /"));
                let value = |key: &str| {
                    let rest = request.split_once(&format!("{key}="))?.1;
                    let end = rest.find([',', '\r'])?;
                    Some(rest[..end].trim_matches('"').to_string())
                };
                let good = value("response").is_some_and(|response| {
                    let user = md5(&format!("admin:CSS326-24G-2S+:{password}"));
                    let what = md5(&format!("GET:/{name}"));
                    let (count, own) = (value("nc").unwrap(), value("cnonce").unwrap());
                    let expected = md5(&format!("{user}:n{nonce}:{count}:{own}:auth:{what}"));
                    response == expected && used < uses
                });
                let answer = if good {
                    used += 1;
                    log.lock().unwrap().push(name.clone());
                    match name.as_str() {
                        "lacp.b" => "HTTP/1.0 404 Not Found\r\n\r\n".into(),
                        "stats.b" => {
                            "HTTP/1.0 200 OK\r\n\r\n{rb:[0x01,0x02],trb:[0x07],tb:[0x03,0x04]}"
                                .into()
                        }
                        // The connection stays open for a while.
                        _ => format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{{x:'{name}'}}",
                            name.len() + 6
                        ),
                    }
                } else {
                    if used >= uses {
                        (nonce, used) = (nonce + 1, 0);
                    }
                    format!(
                        "HTTP/1.0 401 Unauthorized\r\nWWW-Authenticate: Digest \
                         realm=\"CSS326-24G-2S+\", qop=\"auth\", nonce=\"n{nonce}\", stale=FALSE\r\n\r\nno"
                    )
                };
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        (address, asked)
    }

    #[test]
    fn reads_the_files() {
        for uses in [1, 3, 100] {
            let (address, asked) = switch("geheim", uses);
            let files = read_files(address, "geheim").unwrap();
            assert_eq!(*asked.lock().unwrap(), FILES, "{uses}");
            assert_eq!(files.len(), FILES.len() - 1);
            assert_eq!(files["sys.b"], "{x:'sys.b'}");
            assert_eq!(files["stats.b"], "{rb:[0x01,0x02],tb:[0x03,0x04]}");
        }
    }

    #[test]
    fn tells_what_is_wrong() {
        let (address, asked) = switch("geheim", 100);
        let wrong = read_files(address, "");
        assert_eq!(wrong, Err(SwitchProblem::WrongPassword));
        assert!(asked.lock().unwrap().is_empty());

        for (answer, problem) in [
            ("HTTP/1.1 200 OK\r\n\r\n<html>", SwitchProblem::NotSwos),
            (
                "HTTP/1.1 401 No\r\nWWW-Authenticate: Basic realm=\"x\"\r\n\r\n",
                SwitchProblem::NotSwos,
            ),
            ("SSH-2.0-x\r\n", SwitchProblem::Silent),
            ("", SwitchProblem::Silent),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0; 1024]);
                let _ = stream.write_all(answer.as_bytes());
            });
            assert_eq!(read_files(address, "geheim"), Err(problem), "{answer}");
        }
    }

    #[test]
    fn stays_in_networks_of_the_router() {
        let hex = |text: &str| {
            let address: Ipv4Addr = text.parse().unwrap();
            format!("{:08X}", u32::from_ne_bytes(address.octets()))
        };
        let route = |to: &str, via: &str, mask: &str| {
            let (to, via, mask) = (hex(to), hex(via), hex(mask));
            format!("br-lan.30 {to} {via} 0001 0 0 0 {mask} 0 0 0\n")
        };
        let routes = [
            "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n".into(),
            route("0.0.0.0", "192.168.1.1", "0.0.0.0"),
            route("10.1.0.0", "0.0.0.0", "255.255.255.0"),
            route("10.1.1.0", "0.0.0.0", "255.255.255.0"),
            route("10.7.0.0", "10.1.1.9", "255.255.0.0"),
            route("203.0.113.0", "0.0.0.0", "255.255.255.0"),
            "what is this\n".into(),
        ]
        .concat();
        for (address, near) in [
            ("10.1.0.2", true),
            ("10.1.1.2", true),
            ("10.1.2.2", false),
            // Behind another router.
            ("10.7.0.2", false),
            // The network of the provider.
            ("203.0.113.2", false),
            ("8.8.8.8", false),
            ("127.0.0.1", false),
        ] {
            assert_eq!(
                is_near(address.parse().unwrap(), &routes),
                near,
                "{address}"
            );
        }
        assert!(!is_near("10.1.0.2".parse().unwrap(), ""));
    }

    #[test]
    fn keeps_what_did_not_change() {
        let login = |id, password: &str| SwitchLogin {
            id,
            address: "203.0.113.2".into(),
            password: password.into(),
        };
        let mut watch = Watch::default();
        watch.set(vec![login(1, "a"), login(2, "b")]);
        let mut told = Vec::new();
        while told.len() < 2 {
            told.extend(watch.tick());
        }
        assert!(told.iter().all(|r| r.problem() == SwitchProblem::Elsewhere));
        let due: Vec<_> = watch.0.iter().map(|w| w.due).collect();
        assert!(due.iter().all(|due| *due > Instant::now()));

        // Only the one with a new password is read again at once.
        watch.set(vec![login(2, "c"), login(1, "a")]);
        assert_eq!(watch.0[1].due, due[0]);
        assert!(watch.0[0].due <= Instant::now());
        watch.set((0..20).map(|id| login(id, "")).collect());
        assert_eq!(watch.0.len(), MAX_SWITCHES);
    }
}
