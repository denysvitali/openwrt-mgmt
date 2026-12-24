//! Installs what the config needs and OpenWrt does not bring along, such as the
//! scripts for traffic shaping.
//!
//! Which packages these are is up to `policy::Feature`, and `apk` checks that they come
//! from OpenWrt. A config that needs one is held back until it is there: installing
//! takes longer than a config may be on trial, and then the trial shows whether
//! the router still reaches the server with everything in use.
//!
//! What is missing is not remembered here. If the agent or the connection stops meanwhile, the
//! server sends the config again. Packages stay when no config needs them anymore:
//! without config they do nothing, removing them could take along what someone
//! else uses, and an admin may want to go back.

use crate::system::{free_storage, ubus};
use crate::tailscale::{INSTALL_TIMEOUT, execute};
use crate::tailscaled::enough;
use openwrt_mgmt_proto::STORAGE_FOR_UPDATES;
use openwrt_mgmt_proto::policy::{Feature, features};
use openwrt_mgmt_proto::v1::{Apply, Software};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// When to look again whether the config in use has what it needs.
const AGAIN_AFTER: Duration = Duration::from_secs(600);

#[derive(Default)]
pub struct Manager {
    job: Option<Job>,
    problem: String,
    looked: Option<Instant>,
}

struct Job {
    thread: JoinHandle<Result<(), String>>,
    /// Which one waits for it. `None` if it is for the config in use.
    revision: Option<u64>,
}

impl Manager {
    pub fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    /// Whether everything is there for a new config. Otherwise, starts to install it,
    /// unless something else keeps the package manager busy.
    pub fn prepare(&mut self, apply: &Apply, is_free: bool) -> bool {
        let missing = missing(apply);
        let is_ready = missing.is_empty();
        if !is_ready && is_free {
            self.start(missing, Some(apply.revision));
        }
        is_ready
    }

    /// An upgrade of OpenWrt removes packages and leaves the config that needs them.
    /// Returns whether there is something new to report.
    pub fn keep(&mut self, applied: &Apply) -> bool {
        if self.is_busy() || self.looked.is_some_and(|t| t.elapsed() < AGAIN_AFTER) {
            return false;
        }
        self.looked = Some(Instant::now());
        let missing = missing(applied);
        if missing.is_empty() {
            let problem = match needs_restart(applied) {
                true => "WireGuard works again once the router has restarted",
                false => "",
            };
            let is_new = self.problem != problem;
            self.problem = problem.into();
            return is_new;
        }
        self.start(missing, None);
        true
    }

    fn start(&mut self, missing: Vec<Feature>, revision: Option<u64>) {
        eprintln!("installing {missing:?}");
        let thread = std::thread::spawn(move || install(&missing));
        self.job = Some(Job { thread, revision });
    }

    /// Once a job is over: the revision that cannot be tried, and why.
    pub fn finish(&mut self) -> Option<Option<(u64, String)>> {
        let job = self.job.take_if(|job| job.thread.is_finished())?;
        self.problem.clear();
        let result = job.thread.join();
        let Err(reason) = result.unwrap_or_else(|_| Err("The agent failed".into())) else {
            self.looked = None;
            return Some(None);
        };
        eprintln!("{reason}");
        if job.revision.is_none() {
            self.problem.clone_from(&reason);
        }
        Some(job.revision.map(|revision| (revision, reason)))
    }

    pub fn status(&self) -> Software {
        let progress = if self.is_busy() { "Installing" } else { "" };
        Software {
            progress: progress.into(),
            problem: self.problem.clone(),
        }
    }
}

/// OpenWrt only looks at its start what kinds of networks there are. The network could
/// be started again on its own, but if that goes wrong, someone has to be there. A
/// restart of the router with the config it has is what it does after every power cut.
pub fn needs_restart(apply: &Apply) -> bool {
    let known = ubus("network", "get_proto_handlers");
    // Without an answer, nobody knows.
    features(&apply.packages).contains(&Feature::WireGuard)
        && (known.as_object()).is_some_and(|known| !known.contains_key("wireguard"))
}

fn missing(apply: &Apply) -> Vec<Feature> {
    let mut features = features(&apply.packages);
    features.retain(|f| !is_installed(*f));
    features
}

fn is_installed(feature: Feature) -> bool {
    let mut apk = Command::new("apk");
    apk.args(["info", "-e", feature.package()])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    apk.status().is_ok_and(|status| status.success())
}

fn install(missing: &[Feature]) -> Result<(), String> {
    let needed: u64 = missing.iter().map(|f| f.storage()).sum();
    enough("storage", needed + STORAGE_FOR_UPDATES, free_storage())
        .map_err(|e| format!("Cannot install what this needs: {e}"))?;
    let packages: Vec<&str> = missing.iter().map(|f| f.package()).collect();
    execute("apk", &["--wait", "60", "update"], INSTALL_TIMEOUT)?;
    let add = [&["--wait", "60", "add"], &packages[..]].concat();
    execute("apk", &add, INSTALL_TIMEOUT)?;
    // Or it would start over and over.
    match missing.iter().find(|f| !is_installed(**f)) {
        Some(feature) => Err(format!(
            "{} is not there after installing it",
            feature.package()
        )),
        None => Ok(()),
    }
}
