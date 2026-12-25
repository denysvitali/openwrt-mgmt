//! Connects to the server and applies what it sends.

use crate::clock::Clock;
use crate::conn::{Connection, Endpoint};
use crate::identity::Identity;
use crate::metrics::Collector;
use crate::packages;
use crate::reload::{self, Reload};
use crate::scan::Scanner;
use crate::store::Store;
use crate::switches::Watch;
use crate::system::ubus;
use crate::tailscale::{self, Change, Step};
use crate::{firmware, limits, log, luci, report, upgrade};
use openwrt_mgmt_proto::v1::{
    Apply, DisconnectAnswer, RestartAnswer, Status, UpgradeProgress, UpgradeStep, agent_message,
    server_message::Body,
};
use openwrt_mgmt_proto::{Message, PROTOCOL_VERSION};
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// For all addresses of the server. If there is more than one, the first gets half.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the server may take to answer after that.
const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);
/// What the last attempt to confirm may take after its deadline.
const CONFIRM_SLACK: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How long services may take to start again if they missed the new config.
const SERVICES_TIMEOUT: Duration = Duration::from_secs(20);
/// Between releases, `mise run agent` gives it a version that Cargo has no room for.
pub const VERSION: &str = match option_env!("AGENT_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

const INSTALLING: &str = "It is installing what its config needs";
const REPORT_INTERVAL: Duration = Duration::from_secs(60);
/// While someone is waiting in the portal. The server takes ten a minute.
const QUICK_REPORT_INTERVAL: Duration = Duration::from_secs(15);
/// How long to try with new settings of Tailscale, or without it.
const TAILSCALE_TIMEOUT: Duration = Duration::from_secs(120);
/// It sets its routes in the background.
const TAILSCALE_SETTLE: Duration = Duration::from_secs(5);
/// A server that has gone mad cannot keep the router from working, and there is time to
/// change something in between.
const MIN_UPTIME: u64 = 5 * 60;
/// Until then, the router has restarted.
const RESTART_TIMEOUT: Duration = Duration::from_secs(120);
/// When the server is asked again for a config that had to wait, if what it waits for goes on.
/// The answer may be another one, which does not have to.
const ASK_AGAIN: Duration = Duration::from_secs(60);
/// How long the server is gone before Tailscale becomes a suspect.
const SUSPECT_AFTER: Duration = Duration::from_secs(600);

pub struct Agent {
    pub store: Store,
    pub endpoint: Endpoint,
    pub identity: Identity,
    pub reload: Reload,
    /// Services reload in the background. Connecting before they are done would
    /// test the old config, so wait this long first.
    pub settle: Duration,
    pub upgrades: upgrade::Source,
    pub metrics: Collector,
    pub scanner: Scanner,
    pub clock: Clock,
    pub tailscale: tailscale::Manager,
    pub packages: packages::Manager,
    pub firmware: firmware::Manager,
    /// How far the update of this agent is, and since when.
    pub upgrading: Option<(UpgradeStep, Instant)>,
}

impl Agent {
    pub fn run(mut self) -> ! {
        let mut backoff = Duration::from_secs(1);
        let mut connection = None;
        let mut offline: Option<Instant> = None;
        let mut suspected = false;
        loop {
            self.reload.retry(!limits::read(&self.store).only_monitor);
            self.clock.follow(&self.store, &self.reload);
            // Otherwise, a change that cuts the connection would never be reverted.
            if connection.is_none()
                && let Some(Step::Verify(change)) = self.tailscale.finish()
            {
                connection = self.verify_tailscale(change);
            }
            let started = Instant::now();
            let live = match connection.take() {
                Some(live) => Ok(live),
                None => self
                    .endpoint
                    .connect(CONNECT_TIMEOUT, &self.identity, self.status(None)),
            };
            let since = *offline.get_or_insert_with(Instant::now);
            if live.is_ok() {
                (offline, suspected) = (None, false);
            } else if since.elapsed() > SUSPECT_AFTER
                // Once per outage: usually it is the server that is gone.
                && !suspected
                && self.tailscale.is_suspect()
            {
                suspected = true;
                connection = self.try_without_tailscale();
                continue;
            }
            match live.and_then(|c| self.serve(c)) {
                Ok(next) => {
                    connection = next;
                    backoff = Duration::from_secs(1);
                }
                Err(e) => {
                    eprintln!("no connection: {e}");
                    self.firmware
                        .is_offline(offline.map_or(Duration::ZERO, |t| t.elapsed()));
                    if started.elapsed() > MAX_BACKOFF {
                        backoff = Duration::from_secs(1);
                    }
                    sleep(jitter(backoff));
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
    }

    /// Handles messages until the connection has to be replaced. Returns the
    /// new one if there already is one.
    fn serve(
        &mut self,
        mut connection: Connection,
    ) -> Result<Option<Connection>, Box<dyn std::error::Error>> {
        let mut reported: Option<Instant> = None;
        let mut works = false;
        let mut shown = UpgradeStep::Unspecified;
        let mut held_back: Option<Hold> = None;
        let mut switches = Watch::default();
        loop {
            if connection.approved
                && let Some(done) = self.packages.finish()
            {
                if let Some((revision, reason)) = done {
                    self.store.reject(revision, reason);
                }
                held_back = Some(Hold::new());
                reported = None;
            }
            if let Some(hold) = &held_back
                && !self.is_installing()
                && !self.packages.is_busy()
                && hold.is_over(self.is_free())
            {
                held_back = None;
                // The server answers with what the router should have.
                connection.send(self.status(None))?;
            }
            self.reload.retry(!limits::read(&self.store).only_monitor);
            self.clock.follow(&self.store, &self.reload);
            let step = self.upgrades.step();
            if connection.approved && step != shown {
                shown = step;
                if step == UpgradeStep::Unspecified {
                    // It failed, or this would be the new agent. Say why.
                    reported = None;
                }
                let progress = UpgradeProgress { step: step.into() };
                connection.send_body(agent_message::Body::UpgradeProgress(progress))?;
            }
            if connection.approved {
                let step = match limits::known(&self.store) {
                    // One after the other, as they share the package manager.
                    Some(limits) if !self.packages.is_busy() && !self.is_upgrading() => {
                        let wanted = self.store.tailscale().filter(|_| !limits.no_tailscale);
                        self.tailscale.tick(wanted)
                    }
                    // A typo must not turn it off: whoever made it may need it to get in.
                    _ => self.tailscale.finish().unwrap_or(Step::Nothing),
                };
                match step {
                    Step::Nothing => {}
                    Step::Changed => reported = None,
                    Step::Verify(change) => {
                        drop(connection);
                        return Ok(self.verify_tailscale(change));
                    }
                }
            }
            if connection.approved {
                let is_free = !self.tailscale.is_busy() && !self.is_upgrading();
                if self.firmware.tick(is_free && !self.packages.is_busy()) {
                    reported = None;
                }
                if is_free
                    && !self.firmware.is_busy()
                    && !limits::read(&self.store).only_monitor
                    && self.packages.keep(self.store.applied())
                {
                    reported = None;
                }
            }
            let interval = match self.tailscale.is_impatient() {
                true => QUICK_REPORT_INTERVAL,
                false => REPORT_INTERVAL,
            };
            if connection.approved && reported.is_none_or(|t| t.elapsed() > interval) {
                reported = Some(Instant::now());
                let mut report = report::collect(&self.store);
                report.upgrade_failure = self.upgrades.failure();
                report.tailscale = Some(self.tailscale.status());
                report.software = Some(self.packages.status());
                report.firmware = Some(self.firmware.status());
                let metrics = self.metrics.collect(&report).encode_to_vec();
                connection.send_body(agent_message::Body::Report(Box::new(report)))?;
                connection.send_body(agent_message::Body::Metrics(metrics))?;
            }
            if connection.approved && self.firmware.is_installing() {
                // It took minutes to get here.
                match limits::read(&self.store).only_monitor {
                    true => self.firmware.refuse(limits::ONLY_MONITOR),
                    false => self.firmware.install(),
                }
                reported = None;
                continue;
            }
            if let Some(found) = self.scanner.finish() {
                connection.send_body(agent_message::Body::WifiScan(found))?;
            }
            for report in switches.tick() {
                connection.send_body(agent_message::Body::SwitchReport(report))?;
            }
            let message = connection.poll()?;
            if reported.is_some() && !works {
                // An upgrade waits for this. Reports are where a new version may
                // trip over what it finds on this router.
                works = true;
                self.upgrades.works();
            }
            let apply = match message {
                Some(Body::Apply(apply)) => apply,
                Some(Body::Welcome(w)) => {
                    if w.approved {
                        eprintln!("connected");
                    } else {
                        let key = self.identity.fingerprint();
                        eprintln!("connected, waiting for approval of key {key}");
                    }
                    continue;
                }
                Some(Body::ReadWifi(_)) => {
                    let secrets = report::wifi_secrets(&self.store);
                    connection.send_body(agent_message::Body::WifiSecrets(secrets))?;
                    continue;
                }
                Some(Body::ScanWifi(_)) => {
                    self.scanner.start();
                    continue;
                }
                Some(Body::WatchSwitches(watch)) => {
                    switches.set(watch.switches);
                    continue;
                }
                Some(Body::FindFirmware(_)) => {
                    self.firmware.find();
                    reported = None;
                    continue;
                }
                Some(Body::InstallFirmware(wanted)) => {
                    match limits::read(&self.store).only_monitor {
                        true => self.firmware.refuse(limits::ONLY_MONITOR),
                        false => self.firmware.begin(&wanted.version, &wanted.image),
                    }
                    reported = None;
                    continue;
                }
                Some(Body::ReadLog(_)) => {
                    let log = log::collect(&self.upgrades.run_dir);
                    connection.send_body(agent_message::Body::SystemLog(log))?;
                    continue;
                }
                Some(Body::DisconnectClient(client)) => {
                    let problem = match limits::read(&self.store).only_monitor {
                        true => Err(limits::ONLY_MONITOR),
                        false => report::disconnect(&client.mac),
                    };
                    let problem = problem.err().unwrap_or_default().into();
                    let answer = DisconnectAnswer { problem };
                    connection.send_body(agent_message::Body::DisconnectAnswer(answer))?;
                    reported = None;
                    continue;
                }
                Some(Body::Restart(_)) => {
                    let problem = self.restart().err().unwrap_or_default();
                    let is_restarting = problem.is_empty();
                    let answer = RestartAnswer { problem };
                    connection.send_body(agent_message::Body::RestartAnswer(answer))?;
                    if is_restarting {
                        // Takes no config anymore, which would only be reverted.
                        sleep(RESTART_TIMEOUT);
                        return Err("the router did not restart".into());
                    }
                    continue;
                }
                Some(Body::Upgrade(upgrade)) => {
                    eprintln!("upgrading to {}", upgrade.version);
                    let started = if self.tailscale.is_busy() {
                        Err("Tailscale is being set up".into())
                    } else if self.packages.is_busy() {
                        Err(INSTALLING.into())
                    } else if self.firmware.is_busy() {
                        Err("OpenWrt is being upgraded".into())
                    } else {
                        self.upgrades.start(&upgrade.version)
                    };
                    if let Err(e) = started {
                        eprintln!("cannot upgrade: {e}");
                        self.upgrades.cannot_start(&upgrade.version, &e.to_string());
                        reported = None;
                    }
                    continue;
                }
                _ => continue,
            };
            // First, or the upgrade could miss it and restart us in the middle.
            // If this fails, so does the revision.
            let _ = self.store.reserve();
            if self.is_installing() {
                eprintln!("revision {} waits for the upgrade", apply.revision);
                settled(self.store.recover());
                held_back = Some(Hold::new());
                continue;
            }
            // What it needs comes first, as that may take minutes. Then the server
            // sends it again, unless an admin has something else in mind by then.
            let is_free = self.is_free();
            let is_good = self.store.accepts(&apply);
            let needs_restart = is_good && packages::needs_restart(&apply);
            if self.packages.is_busy()
                || is_good && !self.packages.prepare(&apply, is_free)
                || needs_restart && !is_free
            {
                eprintln!("revision {} waits for software", apply.revision);
                settled(self.store.recover());
                held_back = Some(Hold::new());
                reported = None;
                continue;
            }
            // Not if it did not help. Then there is nothing to wait for.
            if needs_restart
                && !self.store.has_restarted_for(apply.revision)
                && let Some(wait) = until_restart()
            {
                eprintln!(
                    "revision {} waits until the router may restart",
                    apply.revision
                );
                settled(self.store.recover());
                held_back = Some(Hold::at_least(wait));
                continue;
            }
            if needs_restart {
                let result = match self.store.restart_for(apply.revision) {
                    true => self.restart(),
                    false => Err("OpenWrt does not know WireGuard, although it is there".into()),
                };
                let Err(reason) = result else {
                    // The server sends it again after that.
                    settled(self.store.recover());
                    sleep(RESTART_TIMEOUT);
                    return Err("the router did not restart".into());
                };
                eprintln!("{reason}");
                settled(self.store.recover());
                self.store.reject(apply.revision, reason);
                held_back = Some(Hold::new());
                continue;
            }
            eprintln!("applying revision {}", apply.revision);
            let begun = self.store.begin(&apply, |files| self.reload.owe(files));
            match settled(begun) {
                Ok(()) => {
                    drop(connection);
                    return Ok(self.confirm(&apply));
                }
                Err(failure) => {
                    eprintln!("revision {} failed: {}", failure.revision, failure.reason);
                    self.reload.finish();
                    let mut status = self.status(None);
                    status.last_failure = Some(failure);
                    connection.send(status)?;
                    // The server wants to know what was changed here.
                    reported = None;
                }
            }
        }
    }

    /// Starts to restart the router, or says why not. No config is being tested, as this
    /// comes over a connection that is not used for that.
    fn restart(&self) -> Result<(), String> {
        if limits::read(&self.store).only_monitor {
            return Err(limits::ONLY_MONITOR.into());
        }
        if self.upgrades.step() != UpgradeStep::Unspecified {
            return Err("Its agent is being updated".into());
        }
        if self.firmware.is_busy() {
            return Err("OpenWrt is being upgraded".into());
        }
        // The change would count as failed.
        if self.tailscale.is_busy() {
            return Err("Tailscale is being set up".into());
        }
        if self.packages.is_busy() {
            return Err(INSTALLING.into());
        }
        if uptime() < Some(MIN_UPTIME) {
            return Err("It has only just started, try again in a few minutes".into());
        }
        eprintln!("restarting the router");
        // With time to answer.
        let reboot = Command::new("reboot").args(["-d", "2"]).spawn();
        reboot.map(drop).map_err(|e| format!("It cannot: {e}"))
    }

    /// Whether nothing else changes the router, so that something can be installed.
    fn is_free(&mut self) -> bool {
        !self.tailscale.is_busy() && !self.firmware.is_busy() && !self.is_upgrading()
    }

    /// Whether the package manager may restart this agent at any moment.
    fn is_installing(&mut self) -> bool {
        self.is_upgrading() && self.upgrades.step() == UpgradeStep::Installing
    }

    /// Whether another process is about to replace this agent.
    fn is_upgrading(&mut self) -> bool {
        let step = self.upgrades.step();
        if step == UpgradeStep::Unspecified {
            self.upgrading = None;
            return false;
        }
        let known = self.upgrading.filter(|(known, _)| *known == step);
        let since = known.map_or_else(Instant::now, |(_, since)| since);
        self.upgrading = Some((step, since));
        if since.elapsed() > upgrade::HOLD_TIMEOUT {
            eprintln!("the upgrade is gone");
            self.upgrades.set_step(UpgradeStep::Unspecified);
            // Or the next boot would go back from what has worked since.
            if let Err(e) = self.upgrades.settle_if_works() {
                eprintln!("cannot remove the old version: {e}");
            }
            return false;
        }
        true
    }

    /// Commits the live revision if the server confirms it over a new
    /// connection, otherwise rolls back.
    fn confirm(&mut self, apply: &Apply) -> Option<Connection> {
        let timeout = match apply.confirm_timeout_secs {
            0 => 120,
            secs => secs.clamp(10, 1800),
        };
        let timeout = Duration::from_secs(timeout.into());
        let guard = watchdog(timeout + 2 * reload::TIMEOUT + CONFIRM_SLACK);

        if luci::prepare_https(&self.store) {
            // Nothing else tells it if its config stays the same.
            self.reload.announce(&["uhttpd"]);
        }
        // Otherwise, the test would pass on the old config.
        let reloaded = self.reload.run();
        let deadline = Instant::now() + timeout;
        if reloaded {
            // While this can still go back.
            let limit = SERVICES_TIMEOUT.min(timeout / 4);
            self.reload.settle(self.settle.min(timeout / 2), limit);
        }
        while let Some(left) = left(deadline).filter(|_| reloaded) {
            match self.await_confirm(apply.revision, left.min(CONNECT_TIMEOUT), deadline) {
                Ok(mut connection) => {
                    settled(self.store.commit());
                    self.reload.finish();
                    eprintln!("revision {} confirmed", apply.revision);
                    // If this fails, the next connection reports it.
                    let _ = connection.send(self.status(None));
                    return Some(connection);
                }
                Err(e) => eprintln!("not confirmed yet: {e}"),
            }
            sleep(Duration::from_secs(2));
        }
        let message = format!("revision {} was not confirmed, reverting", apply.revision);
        eprintln!("{message}");
        settled(self.store.recover());
        if self.reload.run() {
            self.reload.finish();
        }
        drop(guard);
        log::keep(&self.upgrades.run_dir, apply.revision, &message);
        // They can miss the old config just as well.
        self.reload.settle(self.settle, SERVICES_TIMEOUT);
        None
    }

    /// Tailscale has changed. It stays if the server can still be reached.
    fn verify_tailscale(&mut self, change: Change) -> Option<Connection> {
        let connection = self.reach_server();
        match &connection {
            Some(_) => self.tailscale.settle(&change),
            // It has worked like this before, so something else may be wrong.
            None if self.tailscale.is_known(&change) => return self.try_without_tailscale(),
            None => self.tailscale.revert(&change),
        }
        connection
    }

    /// Finds out whether Tailscale is why the server cannot be reached.
    fn try_without_tailscale(&mut self) -> Option<Connection> {
        eprintln!("trying to reach the server without tailscale");
        self.tailscale.down();
        let works_without = self.reach_server().is_some();
        self.tailscale.up();
        if !works_without {
            return None;
        }
        // Or the server has just come back.
        let connection = self.reach_server();
        if connection.is_none() {
            self.tailscale.blame();
        }
        connection
    }

    /// After a change of Tailscale: opens a new connection and waits until the
    /// server answers on it.
    fn reach_server(&self) -> Option<Connection> {
        sleep(TAILSCALE_SETTLE);
        let deadline = Instant::now() + TAILSCALE_TIMEOUT;
        while let Some(left) = left(deadline) {
            let status = self.status(None);
            let greeted = (self.endpoint)
                .connect(left.min(CONNECT_TIMEOUT), &self.identity, status)
                .and_then(|mut connection| {
                    let deadline = Instant::now() + WELCOME_TIMEOUT;
                    while Instant::now() < deadline {
                        if let Some(Body::Welcome(_)) = connection.poll()? {
                            return Ok(connection);
                        }
                    }
                    Err("the server did not answer".into())
                });
            match greeted {
                Ok(connection) => return Some(connection),
                Err(e) => eprintln!("no connection: {e}"),
            }
            sleep(Duration::from_secs(2));
        }
        None
    }

    fn await_confirm(
        &self,
        revision: u64,
        timeout: Duration,
        deadline: Instant,
    ) -> Result<Connection, Box<dyn std::error::Error>> {
        let status = self.status(Some(revision));
        let mut connection = self.endpoint.connect(timeout, &self.identity, status)?;
        while left(deadline).is_some() {
            match connection.poll()? {
                Some(Body::Confirm(c)) if c.revision == revision => return Ok(connection),
                _ => {}
            }
        }
        Err("the server did not confirm".into())
    }

    fn status(&self, pending_revision: Option<u64>) -> Status {
        Status {
            protocol_version: PROTOCOL_VERSION,
            agent_version: VERSION.into(),
            applied_revision: self.store.applied_revision(),
            pending_revision,
            last_failure: self.store.last_failure().cloned(),
        }
    }
}

fn uptime() -> Option<u64> {
    ubus("system", "info")["uptime"].as_u64()
}

/// `None` if it may restart now, or if nobody knows.
fn until_restart() -> Option<Duration> {
    let left = MIN_UPTIME.checked_sub(uptime()?)?;
    (left > 0).then(|| Duration::from_secs(left))
}

/// A config has to wait, and the server is asked for it again after that.
struct Hold {
    begun: Instant,
    at_least: Duration,
}

impl Hold {
    fn new() -> Self {
        Self::at_least(Duration::ZERO)
    }

    fn at_least(wait: Duration) -> Self {
        Self {
            begun: Instant::now(),
            at_least: wait.min(ASK_AGAIN),
        }
    }

    fn is_over(&self, is_free: bool) -> bool {
        let waited = self.begun.elapsed();
        waited >= self.at_least && is_free || waited > ASK_AGAIN
    }
}

fn left(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
}

/// If the config on flash is in an unknown state, restart: procd brings us back
/// and recovery runs first.
fn settled<T>(result: std::io::Result<T>) -> T {
    result.unwrap_or_else(|e| {
        eprintln!("cannot settle the transaction, restarting: {e}");
        std::process::abort()
    })
}

/// Aborts the process unless the returned guard is dropped in time, so that a
/// hang cannot keep an unconfirmed config alive.
fn watchdog(timeout: Duration) -> mpsc::Sender<()> {
    let (guard, dropped) = mpsc::channel();
    std::thread::spawn(move || {
        if dropped.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
            eprintln!("apply is stuck, restarting");
            std::process::abort();
        }
    });
    guard
}

/// Spreads reconnects after a server restart: 50% to 100% of `d`.
fn jitter(d: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.subsec_nanos());
    d / 2 + d.mul_f64(f64::from(nanos % 1000) / 2000.0)
}
