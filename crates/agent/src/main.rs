mod agent;
mod channels;
mod clock;
mod conn;
mod dns;
mod dnsmasq;
mod extroot;
mod fingerprint;
mod firmware;
mod fsops;
mod identity;
mod limits;
mod log;
mod luci;
mod metrics;
mod packages;
mod ping;
mod radio;
mod reload;
mod report;
mod scan;
mod store;
mod switches;
mod system;
mod tailscale;
mod tailscaled;
mod uci;
mod upgrade;
mod wireguard;

use agent::Agent;
use conn::Endpoint;
use identity::Identity;
use reload::Reload;
use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use store::{Recovered, Store};

const USAGE: &str = "\
usage: openwrt-mgmt-agent run --url wss://HOST/PATH [options]
       openwrt-mgmt-agent recover [options]

run        connect to the server and apply its config
recover    revert an unconfirmed config; for use at boot, before the network starts
upgrade    replace this agent with a newer one; started by the agent itself
tailscale  run the small Tailscale; started by the agent itself

options:
  --url URL          server address
  --ca FILE          trusted CA certificates [/etc/ssl/certs/ca-certificates.crt]
  --state-dir DIR    [/etc/openwrt-mgmt]
  --config-dir DIR   must be on the same filesystem as the state [/etc/config]
  --reload-cmd FILE  [/sbin/reload_config]
  --run-dir DIR      in memory, for what must not survive a reboot [/tmp/openwrt-mgmt]
  --settle-secs N    wait after a reload before testing the connection [15]
  --releases URL     where to get upgrades: releases are at URL/vVERSION/, what comes
                     between them at URL/rolling/
                     [https://github.com/denysvitali/openwrt-mgmt/releases/download]
  --builds URL       where to get upgrades of OpenWrt [https://sysupgrade.openwrt.org]
  --version VERSION  what to upgrade to

environment:
  ENROLLMENT_TOKEN   lets the server accept a router it does not know yet";

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn start() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or(USAGE)?;
    let mut url = String::new();
    let mut ca = PathBuf::from(conn::SYSTEM_CA);
    let mut state = PathBuf::from("/etc/openwrt-mgmt");
    let mut config = PathBuf::from("/etc/config");
    let mut reload = PathBuf::from("/sbin/reload_config");
    let mut run_dir = PathBuf::from(upgrade::DIR);
    let mut releases = upgrade::RELEASES.to_string();
    let mut builds = firmware::BUILDS.to_string();
    let mut version = String::new();
    let mut settle = Duration::from_secs(15);
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--url" => url = value,
            "--ca" => ca = value.into(),
            "--state-dir" => state = value.into(),
            "--config-dir" => config = value.into(),
            "--reload-cmd" => reload = value.into(),
            "--run-dir" => run_dir = value.into(),
            "--releases" => releases = value,
            "--builds" => builds = value,
            "--version" => version = value,
            "--settle-secs" => settle = Duration::from_secs(value.parse()?),
            _ => return Err(USAGE.into()),
        }
    }

    let upgrades = upgrade::Source {
        url: releases,
        state: state.clone(),
        run_dir: run_dir.clone(),
        root: "/".into(),
    };
    match command.as_str() {
        "recover" => {
            let (_, recovered) = Store::open(&state, &config)?;
            eprintln!("recovery: {recovered:?}");
            tailscale::recover(upgrades)?;
            Ok(())
        }
        "run" => {
            // Before anything that can fail, such as a missing CA file.
            let (store, recovered) = Store::open(&state, &config)?;
            let mut reload = Reload::open(&reload, &run_dir);
            if recovered == Recovered::RolledBack {
                let message = "reverted an unconfirmed revision left by an earlier run";
                eprintln!("{message}");
                if reload.run() {
                    reload.finish();
                }
                let revision = store.last_failure().map_or(0, |f| f.revision);
                log::keep(&run_dir, revision, message);
            }
            let endpoint = Endpoint::new(&url, &ca)?;
            let token = std::env::var("ENROLLMENT_TOKEN").unwrap_or_default();
            let identity = Identity::open(&state, token)?;
            let tailscale = tailscale::Manager::new(upgrades.clone());
            tailscale.resume();
            let firmware = firmware::Manager::new(builds, state, run_dir, endpoint.host().into());
            let metrics = metrics::Collector::new(endpoint.host());
            Agent {
                store,
                identity,
                endpoint,
                reload,
                settle,
                upgrades,
                metrics,
                scanner: Default::default(),
                clock: Default::default(),
                tailscale,
                packages: Default::default(),
                firmware,
                upgrading: None,
            }
            .run()
        }
        "upgrade" => upgrades.run(&version),
        "tailscale" => tailscaled::run(&upgrades),
        _ => Err(USAGE.into()),
    }
}
