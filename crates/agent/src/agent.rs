//! Connects to the server and applies what it sends.

use crate::conn::{Connection, Endpoint};
use crate::identity::Identity;
use crate::metrics::Collector;
use crate::store::Store;
use crate::{report, upgrade};
use openwrt_mgmt_proto::v1::{
    Apply, Status, UpgradeProgress, UpgradeStep, agent_message, server_message::Body,
};
use openwrt_mgmt_proto::{Message, PROTOCOL_VERSION};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// The VM test needs more than one version.
pub const VERSION: &str = match option_env!("AGENT_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

const REPORT_INTERVAL: Duration = Duration::from_secs(60);
const RELOAD_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Agent {
    pub store: Store,
    pub endpoint: Endpoint,
    pub identity: Identity,
    pub reload: PathBuf,
    /// Services reload in the background. Connecting before they are done would
    /// test the old config, so wait this long first.
    pub settle: Duration,
    pub upgrades: upgrade::Source,
    pub metrics: Collector,
}

impl Agent {
    pub fn run(mut self) -> ! {
        let mut backoff = Duration::from_secs(1);
        let mut connection = None;
        loop {
            let started = Instant::now();
            let live = match connection.take() {
                Some(live) => Ok(live),
                None => self
                    .endpoint
                    .connect(CONNECT_TIMEOUT, &self.identity, self.status(None)),
            };
            match live.and_then(|c| self.serve(c)) {
                Ok(next) => {
                    connection = next;
                    backoff = Duration::from_secs(1);
                }
                Err(e) => {
                    eprintln!("no connection: {e}");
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
        let mut shown = UpgradeStep::Unspecified;
        loop {
            let step = upgrade::step();
            if connection.approved && step != shown {
                shown = step;
                if step == UpgradeStep::Unspecified {
                    // It failed, or this would be the new agent. Say why.
                    reported = None;
                }
                let progress = UpgradeProgress { step: step.into() };
                connection.send_body(agent_message::Body::UpgradeProgress(progress))?;
            }
            if connection.approved && reported.is_none_or(|t| t.elapsed() > REPORT_INTERVAL) {
                reported = Some(Instant::now());
                let mut report = report::collect(&self.store);
                report.upgrade_failure = self.upgrades.failure();
                let metrics = self.metrics.collect(&report).encode_to_vec();
                connection.send_body(agent_message::Body::Report(report))?;
                connection.send_body(agent_message::Body::Metrics(metrics))?;
            }
            let apply = match connection.poll()? {
                Some(Body::Apply(apply)) => apply,
                Some(Body::Welcome(w)) => {
                    // An upgrade waits for this.
                    upgrade::connected();
                    if w.approved {
                        eprintln!("connected");
                    } else {
                        let key = self.identity.fingerprint();
                        eprintln!("connected, waiting for approval of key {key}");
                    }
                    continue;
                }
                Some(Body::Upgrade(upgrade)) => {
                    eprintln!("upgrading to {}", upgrade.version);
                    if let Err(e) = self.upgrades.start(&upgrade.version) {
                        eprintln!("cannot upgrade: {e}");
                        self.upgrades.cannot_start(&upgrade.version, &e.to_string());
                        reported = None;
                    }
                    continue;
                }
                _ => continue,
            };
            eprintln!("applying revision {}", apply.revision);
            match settled(self.store.begin(&apply)) {
                Ok(()) => {
                    drop(connection);
                    return Ok(self.confirm(&apply));
                }
                Err(failure) => {
                    eprintln!("revision {} failed: {}", failure.revision, failure.reason);
                    let mut status = self.status(None);
                    status.last_failure = Some(failure);
                    connection.send(status)?;
                    // The server wants to know what was changed here.
                    reported = None;
                }
            }
        }
    }

    /// Commits the live revision if the server confirms it over a new
    /// connection, otherwise rolls back.
    fn confirm(&mut self, apply: &Apply) -> Option<Connection> {
        let timeout = match apply.confirm_timeout_secs {
            0 => 120,
            secs => secs.clamp(10, 1800),
        };
        let timeout = Duration::from_secs(timeout.into());
        let deadline = Instant::now() + timeout;
        let _watchdog = watchdog(timeout + 2 * RELOAD_TIMEOUT);

        reload(&self.reload);
        sleep(self.settle.min(timeout / 2));
        while let Some(left) = left(deadline) {
            match self.await_confirm(apply.revision, left.min(CONNECT_TIMEOUT), deadline) {
                Ok(mut connection) => {
                    settled(self.store.commit());
                    eprintln!("revision {} confirmed", apply.revision);
                    // If this fails, the next connection reports it.
                    let _ = connection.send(self.status(None));
                    return Some(connection);
                }
                Err(e) => eprintln!("not confirmed yet: {e}"),
            }
            sleep(Duration::from_secs(2));
        }
        eprintln!("revision {} was not confirmed, reverting", apply.revision);
        settled(self.store.recover());
        reload(&self.reload);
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

/// Makes services pick up changed files.
pub fn reload(command: &Path) {
    let result = Command::new(command).spawn().and_then(|mut child| {
        let deadline = Instant::now() + RELOAD_TIMEOUT;
        while left(deadline).is_some() {
            if let Some(status) = child.try_wait()? {
                return Ok(status.to_string());
            }
            sleep(Duration::from_millis(100));
        }
        child.kill()?;
        child.wait()?;
        Ok("timed out".into())
    });
    match result {
        Ok(status) if status == "exit status: 0" => {}
        Ok(status) => eprintln!("reload: {status}"),
        Err(e) => eprintln!("reload: {e}"),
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
