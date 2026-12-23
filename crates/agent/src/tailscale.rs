//! Installs Tailscale and keeps it as the server wants it.
//!
//! Its routes go before the router's own, so it can cut off the server as well
//! as any config can. It is not part of the transaction, because it keeps its
//! settings itself, but follows the same rule: a change stays only if a new
//! connection to the server works. As other machines can add routes at any
//! time, it is also the first suspect when the server is gone for long.
//!
//! In the state directory:
//!
//! - `tailscale`: a hash of the settings that were dealt with, and why they do
//!   not work, if so. Missing if the server never set it up.
//! - `tailscale-pending`: the hash while they are live but unconfirmed.

use crate::fsops;
use crate::report::run;
use crate::system::{free_storage, items, text};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::v1::{Tailscale, TailscalePeer, TailscaleStatus};
use ring::digest::{SHA256, digest};
use serde_json::Value;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

const PROGRAM: &str = "/usr/sbin/tailscale";
const SERVICE: &str = "/etc/init.d/tailscale";
const DIR: &str = "/tmp/openwrt-mgmt";
/// It takes about half of this. A full flash breaks more than Tailscale.
const MIN_STORAGE: u64 = 24 * 1024 * 1024;
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// Links to log in do not work forever.
const NEW_LINK_AFTER: Duration = Duration::from_secs(600);
const MAX_PEERS: usize = 100;

pub const CUT_OFF: &str = "It cut the router off from the server, so it was turned off";

pub struct Manager {
    state: PathBuf,
    job: Option<Job>,
    /// Of the running job, for the portal.
    progress: Arc<Mutex<String>>,
    shown: String,
    last_job: Option<Instant>,
    /// Someone has to log in, but there is no link to do so.
    needs_link: bool,
    impatient: bool,
}

struct Job {
    thread: JoinHandle<Outcome>,
    hash: String,
}

/// How a change went, before trying whether the server can still be reached.
struct Outcome {
    failure: String,
    /// Nothing was changed yet.
    untouched: bool,
}

pub enum Step {
    Nothing,
    /// There is something new to report.
    Changed,
    /// Call `settle` or `revert`, depending on whether the server can be reached.
    Verify(Change),
}

pub struct Change {
    hash: String,
    failure: String,
}

fn hash(settings: Option<&Tailscale>) -> String {
    // Settings that are all default have no bytes, unlike none at all.
    settings.map_or_else(
        || "off".into(),
        |s| {
            let hash = digest(&SHA256, &s.encode_to_vec());
            hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
        },
    )
}

fn installed() -> bool {
    Path::new(PROGRAM).exists()
}

impl Manager {
    pub fn new(state: &Path) -> Self {
        Self {
            state: state.into(),
            job: None,
            progress: Arc::default(),
            shown: String::new(),
            last_job: None,
            needs_link: false,
            impatient: false,
        }
    }

    /// The hash and the failure of the last change.
    fn settled(&self) -> Option<(String, String)> {
        let text = fs::read_to_string(self.state.join("tailscale")).ok()?;
        let (hash, failure) = text.split_once('\n')?;
        Some((hash.into(), failure.into()))
    }

    fn write_settled(&self, hash: &str, failure: &str) -> io::Result<()> {
        let tmp = self.state.join("tailscale.tmp");
        fsops::write(&tmp, format!("{hash}\n{failure}").as_bytes())?;
        fsops::rename(&tmp, &self.state.join("tailscale"))?;
        fsops::remove_file(&self.state.join("tailscale-pending"))
    }

    pub fn settle(&mut self, change: &Change) {
        self.record(&change.hash, &change.failure);
    }

    fn record(&mut self, hash: &str, failure: &str) {
        if !failure.is_empty() {
            eprintln!("tailscale: {failure}");
        }
        if let Err(e) = self.write_settled(hash, failure) {
            eprintln!("cannot record the state of tailscale: {e}");
        }
    }

    /// The server cannot be reached since the change.
    pub fn revert(&mut self, change: &Change) {
        if change.hash == hash(None) {
            // Perhaps the server is only there with it.
            if let Err(e) = service("enable").and_then(|()| service("start")) {
                eprintln!("{e}");
            }
            sleep(Duration::from_secs(5));
            self.up();
        } else {
            self.down();
        }
        self.record(&change.hash, CUT_OFF);
    }

    pub fn down(&self) {
        if let Err(e) = tailscale(&["down", "--accept-risk=all"]) {
            eprintln!("cannot turn off tailscale, stopping it: {e}");
            let _ = service("stop");
        }
    }

    /// With the settings it has.
    pub fn up(&self) {
        if let Err(e) = tailscale(&["up", "--timeout=30s"]) {
            eprintln!("cannot turn on tailscale: {e}");
        }
    }

    /// Whether it runs because of the server, and could be in the way.
    pub fn is_suspect(&self, wanted: Option<&Tailscale>) -> bool {
        let settled = self.settled();
        wanted.is_some()
            && self.job.is_none()
            && settled.is_some_and(|(h, failure)| h == hash(wanted) && failure.is_empty())
    }

    pub fn blame(&mut self, wanted: Option<&Tailscale>) {
        self.record(&hash(wanted), CUT_OFF);
    }

    /// After a restart of the agent: a change that was not confirmed goes.
    pub fn resume(&mut self) {
        if let Ok(pending) = fs::read_to_string(self.state.join("tailscale-pending")) {
            if pending != hash(None) {
                self.down();
            }
            self.record(&pending, "It was interrupted, try again");
        }
    }

    pub fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    /// Whether something may change soon.
    pub fn is_impatient(&self) -> bool {
        self.impatient
    }

    /// Starts what there is to do and looks after it. Call this all the time.
    pub fn tick(&mut self, wanted: Option<&Tailscale>) -> Step {
        if let Some(job) = self.job.take_if(|job| job.thread.is_finished()) {
            self.progress.lock().unwrap().clear();
            let outcome = job.thread.join().unwrap_or_else(|_| Outcome {
                failure: "The agent failed".into(),
                untouched: false,
            });
            if outcome.untouched {
                self.record(&job.hash, &outcome.failure);
                return Step::Changed;
            }
            return Step::Verify(Change {
                hash: job.hash,
                failure: outcome.failure,
            });
        }
        if self.job.is_none() && self.has_work(wanted) {
            self.start(wanted.cloned());
        }
        let progress = self.progress.lock().unwrap().clone();
        if progress != self.shown {
            self.shown = progress;
            return Step::Changed;
        }
        Step::Nothing
    }

    fn has_work(&self, wanted: Option<&Tailscale>) -> bool {
        match (wanted, self.settled()) {
            (None, None) => false,
            (wanted, Some((settled, failure))) if settled == hash(wanted) => {
                let link =
                    self.needs_link && self.last_job.is_none_or(|t| t.elapsed() > NEW_LINK_AFTER);
                // A firmware upgrade removes the package.
                wanted.is_some() && failure.is_empty() && (link || !installed())
            }
            _ => true,
        }
    }

    fn start(&mut self, wanted: Option<Tailscale>) {
        let hash = hash(wanted.as_ref());
        let pending = (self.state.join("tailscale-pending"), hash.clone());
        let progress = self.progress.clone();
        let thread = std::thread::spawn(move || {
            let show = |step: &str| *progress.lock().unwrap() = step.into();
            let mut untouched = true;
            let mut touch = || {
                untouched = false;
                fsops::write(&pending.0, pending.1.as_bytes()).map_err(|e| e.to_string())
            };
            let result = match &wanted {
                Some(settings) => set_up(settings, show, &mut touch),
                None => take_down(show, &mut touch),
            };
            Outcome {
                failure: result.err().unwrap_or_default(),
                untouched,
            }
        });
        self.last_job = Some(Instant::now());
        self.job = Some(Job { thread, hash });
    }

    pub fn status(&mut self) -> TailscaleStatus {
        let mut status = TailscaleStatus::default();
        if installed() {
            let json = run(PROGRAM, &["status", "--json"]);
            status = parse(&serde_json::from_str(&json).unwrap_or_default());
            if status.version.is_empty() {
                status.version = "unknown".into();
            }
        }
        status.progress = self.progress.lock().unwrap().clone();
        status.failure = self.settled().map(|(_, f)| f).unwrap_or_default();
        self.needs_link = status.state == "NeedsLogin" && status.auth_url.is_empty();
        self.impatient = self.job.is_some()
            || self.settled().is_some_and(|(_, f)| f.is_empty())
                && ["NeedsLogin", "NeedsMachineAuth", "Starting"].contains(&&*status.state);
        status
    }
}

/// At boot, before Tailscale starts: keeps it off if it was never confirmed.
pub fn recover(state: &Path) -> io::Result<()> {
    let mut manager = Manager::new(state);
    let Ok(pending) = fs::read_to_string(state.join("tailscale-pending")) else {
        return Ok(());
    };
    for entry in fs::read_dir("/etc/rc.d").into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name
            .to_string_lossy()
            .trim_start_matches(|c: char| c == 'S' || c.is_numeric())
            == "tailscale"
        {
            fsops::remove_file(&entry.path())?;
        }
    }
    manager.record(&pending, "It was interrupted, try again");
    Ok(())
}

type Result = std::result::Result<(), String>;

fn set_up(settings: &Tailscale, show: impl Fn(&str), touch: &mut impl FnMut() -> Result) -> Result {
    if !installed() {
        let free = free_storage();
        if free < MIN_STORAGE {
            return Err(format!(
                "Not enough storage: it needs {} MB, and {} MB are free",
                MIN_STORAGE / 1_000_000,
                free / 1_000_000
            ));
        }
        show("Installing");
        execute("apk", &["--wait", "60", "update"], INSTALL_TIMEOUT)?;
        // From OpenWrt's own repositories, whose signatures apk checks.
        execute(
            "apk",
            &["--wait", "60", "add", "tailscale"],
            INSTALL_TIMEOUT,
        )?;
    }
    show("Connecting");
    touch()?;
    service("enable")?;
    service("start")?;
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    while run(PROGRAM, &["status", "--json"]).is_empty() {
        if Instant::now() > deadline {
            return Err("Tailscale does not start".into());
        }
        sleep(Duration::from_secs(1));
    }

    let mut arguments = arguments(settings);
    // Not on the command line, where every process can see it.
    let key = Path::new(DIR).join("tailscale-key");
    if !settings.auth_key.is_empty() {
        fs::create_dir_all(DIR).map_err(|e| e.to_string())?;
        fsops::write(&key, settings.auth_key.as_bytes()).map_err(|e| e.to_string())?;
        arguments.push(format!("--auth-key=file:{}", key.display()));
    }
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = tailscale(&arguments);
    let _ = fs::remove_file(&key);
    let json = run(PROGRAM, &["status", "--json"]);
    let state = parse(&serde_json::from_str(&json).unwrap_or_default()).state;
    match state.as_str() {
        "Running" | "Starting" | "NeedsMachineAuth" => result.or_else(|e| {
            // Waiting is fine, but settings it refuses are not.
            if e.contains("timeout") {
                Ok(())
            } else {
                Err(e)
            }
        }),
        // It waits for someone to do so.
        "NeedsLogin" if settings.auth_key.is_empty() => Ok(()),
        _ => result.and(Err(format!("Tailscale does not connect ({state})"))),
    }
}

fn arguments(settings: &Tailscale) -> Vec<String> {
    let mut arguments = vec![
        "up".into(),
        // Everything that is not named goes back to its default.
        "--reset".into(),
        "--accept-risk=all".into(),
        "--timeout=30s".into(),
        // The router's DNS is dnsmasq, and the server's address comes from it.
        "--accept-dns=false".into(),
        "--ssh=false".into(),
        format!("--accept-routes={}", settings.accept_routes),
        format!("--advertise-exit-node={}", settings.advertise_exit_node),
        format!("--advertise-routes={}", settings.advertise_routes.join(",")),
        format!("--hostname={}", settings.hostname),
    ];
    if !settings.login_server.is_empty() {
        arguments.push(format!("--login-server={}", settings.login_server));
    }
    arguments
}

fn take_down(show: impl Fn(&str), touch: &mut impl FnMut() -> Result) -> Result {
    if !installed() {
        return Ok(());
    }
    show("Turning off");
    touch()?;
    if let Err(e) = tailscale(&["down", "--accept-risk=all"]) {
        // It may not run. Stopping it is what counts.
        eprintln!("{e}");
    }
    service("stop")?;
    service("disable")
}

fn service(action: &str) -> Result {
    execute(SERVICE, &[action], COMMAND_TIMEOUT)
}

fn tailscale(arguments: &[&str]) -> Result {
    execute(PROGRAM, arguments, COMMAND_TIMEOUT)
}

/// Fails with the last thing the command said.
fn execute(command: &str, arguments: &[&str], timeout: Duration) -> Result {
    let name = command.rsplit('/').next().unwrap_or_default();
    let action = arguments
        .iter()
        .find(|a| a.starts_with(char::is_alphabetic));
    let what = format!("{name} {}", action.unwrap_or(&""));
    let log = Path::new(DIR).join("tailscale.log");
    let failed = |reason: &str| {
        let said = fs::read(&log).unwrap_or_default();
        let said = String::from_utf8_lossy(&said);
        let last = said.lines().rev().map(str::trim).find(|l| !l.is_empty());
        let last: String = last.unwrap_or(reason).chars().take(200).collect();
        Err(format!("{what} failed: {last}"))
    };
    let output = || -> io::Result<(File, File)> {
        fs::create_dir_all(DIR)?;
        let file = File::create(&log)?;
        Ok((file.try_clone()?, file))
    };
    let (stdout, stderr) = output().map_err(|e| e.to_string())?;
    let child = Command::new(command)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn();
    let mut child = child.map_err(|e| format!("{what} failed: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return failed(&status.to_string()),
            Ok(None) if Instant::now() < deadline => sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return failed("it took too long");
            }
        }
    }
}

fn parse(json: &Value) -> TailscaleStatus {
    let peer = |p: &Value| TailscalePeer {
        name: text(&p["DNSName"])
            .split('.')
            .next()
            .unwrap_or_default()
            .into(),
        address: text(&p["TailscaleIPs"][0]),
        os: text(&p["OS"]),
        online: p["Online"] == true,
    };
    let mut peers: Vec<_> = (json["Peer"].as_object().into_iter().flatten())
        .map(|(_, p)| peer(p))
        .collect();
    peers.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.name.cmp(&b.name)));
    peers.truncate(MAX_PEERS);
    TailscaleStatus {
        version: text(&json["Version"])
            .split('-')
            .next()
            .unwrap_or_default()
            .into(),
        state: text(&json["BackendState"]),
        auth_url: text(&json["AuthURL"]),
        name: text(&json["Self"]["DNSName"]).trim_end_matches('.').into(),
        addresses: items(&json["TailscaleIPs"]).map(text).collect(),
        tailnet: text(&json["CurrentTailnet"]["Name"]),
        peers,
        problems: items(&json["Health"]).map(text).take(10).collect(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_status() {
        let status = parse(&json!({
            "Version": "1.106.4-t0123-g4567",
            "BackendState": "Running",
            "AuthURL": "",
            "TailscaleIPs": ["100.64.0.1", "fd7a::1"],
            "Self": { "DNSName": "router.tail1234.ts.net." },
            "Health": null,
            "CurrentTailnet": { "Name": "example.com" },
            "Peer": {
                "nodekey:1": { "DNSName": "a.tail1234.ts.net.", "Online": false },
                "nodekey:2": { "DNSName": "b.tail1234.ts.net.", "Online": true, "TailscaleIPs": ["100.64.0.2"] }
            }
        }));
        assert_eq!(
            (status.version.as_str(), status.state.as_str()),
            ("1.106.4", "Running")
        );
        assert_eq!(status.name, "router.tail1234.ts.net");
        assert_eq!(
            (status.peers[0].name.as_str(), status.peers[0].online),
            ("b", true)
        );
        assert_eq!(parse(&Value::Null), TailscaleStatus::default());
    }

    #[test]
    fn deals_with_each_change_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut manager = Manager::new(dir.path());
        let mut wanted = Tailscale::default();
        // Never ours, so not ours to turn off.
        assert!(!manager.has_work(None));
        assert!(manager.has_work(Some(&wanted)));
        assert!(!manager.is_suspect(Some(&wanted)));

        manager.record(&hash(Some(&wanted)), "");
        assert!(manager.is_suspect(Some(&wanted)));
        assert!(manager.has_work(None));
        // What did not work stays off until the settings change.
        manager.blame(Some(&wanted));
        assert!(!manager.has_work(Some(&wanted)) && !manager.is_suspect(Some(&wanted)));
        wanted.attempt += 1;
        assert!(manager.has_work(Some(&wanted)));
        manager.record(&hash(None), "");
        assert!(!manager.has_work(None));
    }

    #[test]
    fn an_interrupted_change_does_not_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = Tailscale::default();
        let pending = dir.path().join("tailscale-pending");
        fs::write(&pending, hash(Some(&wanted))).unwrap();
        recover(dir.path()).unwrap();
        assert!(!pending.exists());
        assert!(!Manager::new(dir.path()).has_work(Some(&wanted)));
    }
}
