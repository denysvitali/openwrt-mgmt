//! Installs Tailscale and keeps it as the server wants it.
//!
//! It is OpenWrt's package if there is room for it, and otherwise a smaller one,
//! see `tailscaled.rs`.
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
//! - `tailscale-in-memory`: there if the small one starts again after a reboot.
//!   At first, it always ran from memory.

use crate::report::run;
use crate::system::{free_storage, items, text};
use crate::upgrade::{Source, temporary};
use crate::{fsops, tailscaled};
use openwrt_mgmt_proto::v1::{Tailscale, TailscalePeer, TailscaleStatus};
use openwrt_mgmt_proto::{Message, TAILSCALE_STORAGE};
use ring::digest::{SHA256, digest};
use serde_json::Value;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

/// Of OpenWrt's package.
const PROGRAM: &str = "/usr/sbin/tailscale";
const SERVICE: &str = "/etc/init.d/tailscale";
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// When to try something again that no setting can change. Links to log in do not
/// work for much longer either.
const AGAIN_AFTER: Duration = Duration::from_secs(600);
const MAX_PEERS: usize = 100;
/// Of each machine.
const MAX_ROUTES: usize = 32;

const CUT_OFF: &str = "It cut the router off from the server, so it was turned off";
const NEEDED: &str = "The router needs it to reach the server, so it was turned on again";
const INTERRUPTED: &str = "It was interrupted, try again";

pub struct Manager {
    source: Source,
    job: Option<Job>,
    /// Of the running job, for the portal.
    progress: Arc<Mutex<String>>,
    shown: String,
    /// Why Tailscale is not there, although its settings are fine.
    problem: String,
    last_job: Option<Instant>,
    /// It is off, or waits for a login without a link for it. Setting it up again
    /// helps.
    is_stuck: bool,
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

fn is_packaged() -> bool {
    Path::new(PROGRAM).exists()
}

fn is_installed() -> bool {
    is_packaged() || tailscaled::is_in_use()
}

fn program() -> &'static str {
    match is_packaged() {
        true => PROGRAM,
        false => tailscaled::PROGRAM,
    }
}

fn has_room_for_package() -> bool {
    free_storage() >= TAILSCALE_STORAGE
}

impl Manager {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            job: None,
            progress: Arc::default(),
            shown: String::new(),
            problem: String::new(),
            last_job: None,
            is_stuck: false,
            impatient: false,
        }
    }

    /// The hash and the failure of the last change.
    fn settled(&self) -> Option<(String, String)> {
        let text = fs::read_to_string(self.source.state.join("tailscale")).ok()?;
        let (hash, failure) = text.split_once('\n')?;
        Some((hash.into(), failure.into()))
    }

    fn write_settled(&self, hash: &str, failure: &str) -> io::Result<()> {
        let tmp = self.source.state.join("tailscale.tmp");
        fsops::write(&tmp, format!("{hash}\n{failure}").as_bytes())?;
        fsops::rename(&tmp, &self.source.state.join("tailscale"))?;
        fsops::remove_file(&self.source.state.join("tailscale-pending"))
    }

    /// Whether the settings of a change are those that were in use before it.
    pub fn is_known(&self, change: &Change) -> bool {
        self.works_with(&change.hash)
    }

    fn works_with(&self, hash: &str) -> bool {
        (self.settled()).is_some_and(|(settled, failure)| settled == hash && failure.is_empty())
    }

    /// The server can still be reached.
    pub fn settle(&mut self, change: &Change) {
        if self.is_known(change) {
            // The settings are not to blame, so this is tried again.
            if !change.failure.is_empty() {
                eprintln!("tailscale: {}", change.failure);
            }
            self.problem.clone_from(&change.failure);
            return;
        }
        self.record(&change.hash, &change.failure);
        if change.hash == hash(None) && change.failure.is_empty() {
            // Not earlier, as it might have been needed again.
            tailscaled::remove();
        }
    }

    fn record(&self, hash: &str, failure: &str) {
        if !failure.is_empty() {
            eprintln!("tailscale: {failure}");
        }
        if let Err(e) = self.write_settled(hash, failure) {
            eprintln!("cannot record the state of tailscale: {e}");
        }
    }

    /// The server cannot be reached since the change.
    pub fn revert(&self, change: &Change) {
        if change.hash == hash(None) {
            self.up();
            self.record(&change.hash, NEEDED);
        } else {
            self.give_up(&change.hash, CUT_OFF);
        }
    }

    /// Stays off until the settings change.
    fn give_up(&self, hash: &str, reason: &str) {
        self.down();
        if let Err(e) = tailscaled::disable(&self.source) {
            eprintln!("cannot disable tailscale: {e}");
        }
        // Even while it is off, it takes memory.
        tailscaled::remove();
        self.record(hash, reason);
    }

    pub fn down(&self) {
        if let Err(e) = tailscale(&["down", "--accept-risk=all"]) {
            eprintln!("cannot turn off tailscale, stopping it: {e}");
            let _ = stop(&self.source);
        }
    }

    /// With the settings it has.
    pub fn up(&self) {
        // With any flag, it would insist on all the others that it was set up with.
        // It is on even if this gives up waiting for a connection.
        let result =
            start(&self.source).and_then(|()| execute(program(), &["up"], Duration::from_secs(30)));
        if let Err(e) = result {
            eprintln!("tailscale is not up yet: {e}");
        }
    }

    /// Whether it runs because of the server, and could be in the way.
    pub fn is_suspect(&self) -> bool {
        self.job.is_none()
            && (self.settled())
                .is_some_and(|(settled, failure)| settled != hash(None) && failure.is_empty())
    }

    /// The server can only be reached without it.
    pub fn blame(&self) {
        if let Some((settled, _)) = self.settled() {
            self.give_up(&settled, CUT_OFF);
        }
    }

    /// The hash of a change that was live when the agent stopped.
    fn interrupted(&self) -> Option<String> {
        let pending = self.source.state.join("tailscale-pending");
        let change = fs::read_to_string(&pending).ok()?;
        if change != hash(None) {
            return Some(change);
        }
        // Turning it off just starts over.
        if let Err(e) = fsops::remove_file(&pending) {
            eprintln!("cannot record the state of tailscale: {e}");
        }
        None
    }

    /// After a restart of the agent: a change that was not confirmed goes. The small
    /// one comes back, without waiting for the server.
    pub fn resume(&self) {
        if let Some(change) = self.interrupted() {
            self.give_up(&change, INTERRUPTED);
        }
        if tailscaled::is_enabled(&self.source)
            && !is_packaged()
            && let Err(e) = tailscaled::start(&self.source)
        {
            eprintln!("cannot start tailscale: {e}");
        }
    }

    pub fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    /// Whether something may change soon.
    pub fn is_impatient(&self) -> bool {
        self.impatient
    }

    /// Starts what there is to do and looks after it. Call this all the time while
    /// the server can be reached.
    pub fn tick(&mut self, wanted: Option<&Tailscale>) -> Step {
        if let Some(step) = self.finish() {
            return step;
        }
        if self.job.is_none() && self.has_work(wanted) {
            self.start(wanted.cloned());
        }
        let progress = self.progress();
        if progress != self.shown {
            self.shown = progress;
            return Step::Changed;
        }
        Step::Nothing
    }

    /// What comes after a job, if one has just finished. Also call this without a
    /// connection to the server, as that may be what the job has changed.
    pub fn finish(&mut self) -> Option<Step> {
        let job = self.job.take_if(|job| job.thread.is_finished())?;
        self.progress.lock().unwrap().clear();
        let outcome = job.thread.join().unwrap_or_else(|_| Outcome {
            failure: "The agent failed".into(),
            untouched: false,
        });
        self.problem.clear();
        let change = Change {
            hash: job.hash,
            failure: outcome.failure,
        };
        if !outcome.untouched {
            return Some(Step::Verify(change));
        }
        self.settle(&change);
        Some(Step::Changed)
    }

    /// What is going on, for the portal.
    fn progress(&self) -> String {
        match tailscaled::step() {
            step if step.is_empty() => self.progress.lock().unwrap().clone(),
            step => step,
        }
    }

    fn has_work(&self, wanted: Option<&Tailscale>) -> bool {
        match (wanted, self.settled()) {
            (None, None) => false,
            (wanted, Some((settled, _))) if settled == hash(wanted) => {
                // A firmware upgrade removes the package.
                wanted.is_some()
                    && self.works_with(&settled)
                    && self.last_job.is_none_or(|t| t.elapsed() > AGAIN_AFTER)
                    && (self.is_stuck
                        || !is_installed()
                        || !is_packaged() && tailscaled::is_outdated())
            }
            _ => true,
        }
    }

    fn start(&mut self, wanted: Option<Tailscale>) {
        let hash = hash(wanted.as_ref());
        // If this is interrupted, what has worked before may start again.
        let pending = (!self.works_with(&hash)).then(|| hash.clone());
        let is_fine = pending.is_none() && !self.is_stuck && is_installed();
        let progress = self.progress.clone();
        let source = self.source.clone();
        let thread = std::thread::spawn(move || {
            let show = |step: &str| *progress.lock().unwrap() = step.into();
            let mut untouched = true;
            let mut touch = || {
                untouched = false;
                let Some(hash) = &pending else {
                    return Ok(());
                };
                let file = source.state.join("tailscale-pending");
                fsops::write(&file, hash.as_bytes()).map_err(|e| e.to_string())
            };
            let result = match &wanted {
                Some(settings) => set_up(settings, &source, is_fine, show, &mut touch),
                None => take_down(&source, show, &mut touch),
            };
            if result.is_err() && pending.is_some() && !is_packaged() && !answers() {
                // Or it would come up later, when nobody checks what that breaks.
                let _ = tailscaled::disable(&source);
                tailscaled::remove();
            }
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
        if is_installed() {
            let json = run(program(), &["status", "--json"]);
            status = parse(&serde_json::from_str(&json).unwrap_or_default());
            if status.version.is_empty() {
                status.version = "unknown".into();
            }
        }
        if !self.problem.is_empty() {
            status.problems.push(self.problem.clone());
        }
        if let Some(problem) = tailscaled::problem() {
            status
                .problems
                .push(format!("It cannot start yet: {problem}"));
        }
        status.small = !is_packaged() && (tailscaled::is_in_use() || !has_room_for_package());
        status.in_memory = status.small && tailscaled::is_in_memory(&self.source);
        status.progress = self.progress();
        status.failure = self.settled().map(|(_, f)| f).unwrap_or_default();
        self.is_stuck =
            status.state == "Stopped" || status.state == "NeedsLogin" && status.auth_url.is_empty();
        let is_in_between = match status.state.as_str() {
            // It does not answer yet, for example after a reboot.
            "" => tailscaled::is_in_use() && tailscaled::problem().is_none(),
            state => ["NoState", "Starting", "NeedsLogin", "NeedsMachineAuth"].contains(&state),
        };
        self.impatient = self.job.is_some()
            || is_in_between && self.settled().is_some_and(|(_, f)| f.is_empty());
        status
    }
}

/// At boot, before Tailscale starts: keeps it off if it was never confirmed. Also
/// before the agent is removed, without which nothing looks after this.
pub fn recover(source: Source) -> io::Result<()> {
    let manager = Manager::new(source);
    if let Some(change) = manager.interrupted() {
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
        let _ = tailscaled::disable(&manager.source);
        manager.record(&change, INTERRUPTED);
    }
    // At boot, it is not in use yet, and its image stays if it is about to start.
    if tailscaled::is_in_use() || !tailscaled::is_enabled(&manager.source) {
        tailscaled::remove();
    }
    Ok(())
}

type Result = std::result::Result<(), String>;

fn set_up(
    settings: &Tailscale,
    source: &Source,
    is_fine: bool,
    show: impl Fn(&str),
    touch: &mut impl FnMut() -> Result,
) -> Result {
    if !is_installed() && has_room_for_package() {
        show("Installing");
        execute("apk", &["--wait", "60", "update"], INSTALL_TIMEOUT)?;
        // From OpenWrt's own repositories, whose signatures apk checks.
        execute(
            "apk",
            &["--wait", "60", "add", "tailscale"],
            INSTALL_TIMEOUT,
        )?;
    }
    if !is_packaged() {
        let is_new = tailscaled::prepare(source, &show)?;
        if is_fine && !is_new {
            return Ok(());
        }
    }
    show("Connecting");
    touch()?;
    start(source)?;

    let mut arguments = arguments(settings);
    // Not on the command line, where every process can see it.
    let key = temporary("tailscale-key");
    if !settings.auth_key.is_empty() {
        fsops::write(&key, settings.auth_key.as_bytes()).map_err(|e| e.to_string())?;
        arguments.push(format!("--auth-key=file:{}", key.display()));
    }
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = tailscale(&arguments);
    let _ = fs::remove_file(&key);
    let json = run(program(), &["status", "--json"]);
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

fn take_down(source: &Source, show: impl Fn(&str), touch: &mut impl FnMut() -> Result) -> Result {
    if !is_installed() {
        return Ok(());
    }
    show("Turning off");
    touch()?;
    if let Err(e) = tailscale(&["down", "--accept-risk=all"]) {
        // It may not run. Stopping it is what counts.
        eprintln!("{e}");
    }
    stop(source)
}

fn answers() -> bool {
    !run(program(), &["status", "--json"]).is_empty()
}

/// Makes sure that it runs, and does so again after a reboot.
fn start(source: &Source) -> Result {
    if is_packaged() {
        execute(SERVICE, &["enable"], COMMAND_TIMEOUT)?;
        // Even if it runs, starting it would remove its firewall rules.
        if answers() {
            return Ok(());
        }
        execute(SERVICE, &["start"], COMMAND_TIMEOUT)?;
    } else {
        tailscaled::start(source)?;
    }
    let started = Instant::now();
    let mut ready = started;
    while !answers() {
        if !tailscaled::step().is_empty() && started.elapsed() < INSTALL_TIMEOUT {
            // Writing it to flash may take minutes.
            ready = Instant::now();
        }
        if ready.elapsed() > COMMAND_TIMEOUT {
            return Err(tailscaled::problem().unwrap_or("Tailscale does not start".into()));
        }
        sleep(Duration::from_secs(1));
    }
    Ok(())
}

/// Also keeps it from starting after a reboot.
fn stop(source: &Source) -> Result {
    tailscaled::disable(source)?;
    if tailscaled::is_in_use() {
        tailscaled::stop();
    }
    if is_packaged() {
        execute(SERVICE, &["stop"], COMMAND_TIMEOUT)?;
        execute(SERVICE, &["disable"], COMMAND_TIMEOUT)?;
    }
    Ok(())
}

fn tailscale(arguments: &[&str]) -> Result {
    execute(program(), arguments, COMMAND_TIMEOUT)
}

/// Fails with the last thing the command said.
pub fn execute(command: &str, arguments: &[&str], timeout: Duration) -> Result {
    let name = command.rsplit('/').next().unwrap_or_default();
    let action = arguments
        .iter()
        .find(|a| a.starts_with(char::is_alphabetic));
    let what = format!("{name} {}", action.unwrap_or(&""));
    let log = temporary(&format!("{name}.log"));
    let failed = |reason: &str| {
        let said = fs::read(&log).unwrap_or_default();
        let said = String::from_utf8_lossy(&said);
        let last = said.lines().rev().map(str::trim).find(|l| !l.is_empty());
        let last: String = last.unwrap_or(reason).chars().take(200).collect();
        Err(format!("{what} failed: {last}"))
    };
    let output = || -> io::Result<(File, File)> {
        fs::create_dir_all(temporary(""))?;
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

/// The networks behind a machine, without its own addresses and the way to the internet.
fn routes(machine: &Value) -> Vec<String> {
    let own: Vec<String> = items(&machine["TailscaleIPs"]).map(text).collect();
    items(&machine["AllowedIPs"])
        .map(text)
        .filter(|route| {
            let (address, prefix) = route.split_once('/').unwrap_or_default();
            prefix != "0" && !own.iter().any(|a| a == address)
        })
        .take(MAX_ROUTES)
        .collect()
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
        routes: routes(p),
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
        routes: routes(&json["Self"]),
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
            "Self": {
                "DNSName": "router.tail1234.ts.net.",
                "TailscaleIPs": ["100.64.0.1", "fd7a::1"],
                "AllowedIPs": ["100.64.0.1/32", "fd7a::1/128", "10.1.0.0/24"]
            },
            "Health": null,
            "CurrentTailnet": { "Name": "example.com" },
            "Peer": {
                "nodekey:1": { "DNSName": "a.tail1234.ts.net.", "Online": false },
                "nodekey:2": {
                    "DNSName": "b.tail1234.ts.net.",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.2"],
                    "AllowedIPs": ["100.64.0.2/32", "0.0.0.0/0", "::/0", "10.2.0.0/24"]
                }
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
        assert_eq!(status.routes, ["10.1.0.0/24"]);
        assert_eq!(status.peers[0].routes, ["10.2.0.0/24"]);
        assert!(status.peers[1].routes.is_empty());
        assert_eq!(parse(&Value::Null), TailscaleStatus::default());
    }

    fn manager(dir: &Path) -> Manager {
        Manager::new(Source {
            url: String::new(),
            state: dir.into(),
            run_dir: dir.into(),
            root: dir.into(),
        })
    }

    fn change(settings: Option<&Tailscale>, failure: &str) -> Change {
        Change {
            hash: hash(settings),
            failure: failure.into(),
        }
    }

    #[test]
    fn deals_with_each_change_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut manager = manager(dir.path());
        let mut wanted = Tailscale::default();
        // Never ours, so not ours to turn off.
        assert!(!manager.has_work(None) && !manager.is_suspect());
        assert!(manager.has_work(Some(&wanted)));

        manager.settle(&change(Some(&wanted), ""));
        assert!(manager.has_work(None) && manager.is_suspect());
        // What did not work stays off until the settings change.
        manager.blame();
        assert!(!manager.has_work(Some(&wanted)) && !manager.is_suspect());
        wanted.attempt += 1;
        assert!(manager.has_work(Some(&wanted)));
        manager.settle(&change(None, ""));
        assert!(!manager.has_work(None) && !manager.is_suspect());
    }

    #[test]
    fn tries_again_with_settings_that_have_worked() {
        let dir = tempfile::tempdir().unwrap();
        let mut manager = manager(dir.path());
        let wanted = Tailscale::default();
        manager.settle(&change(Some(&wanted), ""));
        // For example without a connection after a firmware upgrade.
        manager.settle(&change(Some(&wanted), "no download"));
        assert_eq!(manager.problem, "no download");
        assert!(manager.has_work(Some(&wanted)));
        assert_eq!(manager.settled().unwrap().1, "");

        let other = Tailscale {
            accept_routes: true,
            ..Default::default()
        };
        manager.settle(&change(Some(&other), "no download"));
        assert!(!manager.has_work(Some(&other)));
    }

    #[test]
    fn an_interrupted_change_does_not_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = Tailscale::default();
        let pending = dir.path().join("tailscale-pending");
        let manager = manager(dir.path());
        fs::write(&pending, hash(Some(&wanted))).unwrap();
        fs::write(dir.path().join("tailscale-in-memory"), "").unwrap();
        recover(manager.source.clone()).unwrap();
        assert!(!pending.exists() && !tailscaled::is_enabled(&manager.source));
        assert!(!manager.has_work(Some(&wanted)));

        // Turning it off is done again instead.
        manager.record(&hash(Some(&wanted)), "");
        fs::write(&pending, hash(None)).unwrap();
        recover(manager.source.clone()).unwrap();
        assert!(!pending.exists() && manager.has_work(None));
    }
}
