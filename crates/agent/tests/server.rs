//! Runs the agent on this machine against temporary directories.

use openwrt_mgmt_e2e::{FakeServer, section};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::v1::{Apply, FailureKind, Package, SystemLog, UpgradeStep};
use std::fs;
use std::path::Path;
use std::process::{Child, Command};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(20);
const DHCP: &str = "config dhcp 'lan'\n\toption interface 'lan'\n";
/// Like OpenWrt's, with one file. Hangs once after it announced a change.
const RELOAD: &str = r#"
sum=$(md5sum config/dhcp)
if [ "$sum" != "$(cat sum)" ]; then
	ubus call service event '{"type":"config.change","data":{"package":"dhcp"}}'
	[ ! -f hangs ] || { rm hangs; exec sleep 5 2>/dev/null; }
fi
echo "$sum" >sum"#;
/// Remembers which config there was when someone looked.
const LOGREAD: &str = r#"
cp config/dhcp seen
echo "netifd: no address"
echo "openwrt-mgmt: revision 1 was not confirmed, reverting"
echo "netifd: an address""#;
/// The service runs with what it finds when it is told.
const UBUS: &str = r#"
case "$4" in *config.change*dhcp*) cp config/dhcp running ;; esac"#;

struct Agent {
    dir: TempDir,
    server: FakeServer,
    process: Option<Child>,
}

impl Agent {
    fn new() -> Self {
        let server = FakeServer::start("localhost");
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("bin")).unwrap();
        for (name, script) in [
            ("reload_config", RELOAD),
            ("ubus", UBUS),
            ("logread", LOGREAD),
        ] {
            let path = dir.path().join("bin").join(name);
            let script = format!("#!/bin/sh\ncd {}{script}\n", dir.path().display());
            write_program(&path, &script);
        }
        fs::write(dir.path().join("running"), DHCP).unwrap();
        fs::create_dir(dir.path().join("config")).unwrap();
        fs::write(dir.path().join("config/dhcp"), DHCP).unwrap();
        fs::write(dir.path().join("ca.pem"), &server.ca_pem).unwrap();
        let sum = Command::new("md5sum")
            .arg("config/dhcp")
            .current_dir(dir.path())
            .output();
        fs::write(dir.path().join("sum"), sum.unwrap().stdout).unwrap();
        let mut agent = Self {
            dir,
            server,
            process: None,
        };
        agent.start();
        agent
    }

    fn start(&mut self) {
        let path = |p: &str| self.dir.path().join(p);
        let system = std::env::var("PATH").unwrap();
        self.process = Some(
            Command::new(env!("CARGO_BIN_EXE_openwrt-mgmt-agent"))
                .env("PATH", format!("{}:{system}", path("bin").display()))
                .arg("run")
                .args(["--url", &format!("wss://localhost:{}/", self.server.port)])
                .args(["--settle-secs", "0"])
                .arg("--reload-cmd")
                .arg(path("bin/reload_config"))
                .arg("--run-dir")
                .arg(path("run"))
                .arg("--ca")
                .arg(path("ca.pem"))
                .arg("--state-dir")
                .arg(path("state"))
                .arg("--config-dir")
                .arg(path("config"))
                .spawn()
                .unwrap(),
        );
    }

    fn kill(&mut self) {
        let mut process = self.process.take().unwrap();
        process.kill().unwrap();
        process.wait().unwrap();
    }

    /// Waits until the service runs with this config.
    fn runs(&self, what: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            let running = fs::read_to_string(self.dir.path().join("running")).unwrap();
            if what(&running) {
                return;
            }
            assert!(Instant::now() < deadline, "{running}");
            sleep(Duration::from_millis(50));
        }
    }

    fn dhcp(&self) -> String {
        fs::read_to_string(self.dir.path().join("config/dhcp")).unwrap()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if self.process.is_some() {
            self.kill();
        }
    }
}

/// Through another program: what this one writes itself cannot run while a
/// program that another test starts has a copy of the open file.
fn write_program(path: &Path, script: &str) {
    let source = path.with_extension("sh");
    fs::write(&source, script).unwrap();
    let mut install = Command::new("install");
    install.args(["-m", "700"]).arg(&source).arg(path);
    assert!(install.status().unwrap().success());
}

fn host(revision: u64, ip: &str) -> Apply {
    Apply {
        revision,
        confirm_timeout_secs: 10,
        packages: vec![Package {
            name: "dhcp".into(),
            sections: vec![section("host", "tv", &[("ip", ip)])],
        }],
        ..Default::default()
    }
}

#[test]
fn confirmed_config_stays() {
    let mut agent = Agent::new();
    agent.server.desire(host(1, "10.0.0.1"), true);
    agent.server.wait_for(WAIT, |s| s.applied_revision == 1);
    agent.kill();
    agent.start();
    agent.server.desire(host(2, "10.0.0.2"), true);
    agent.server.wait_for(WAIT, |s| s.applied_revision == 2);
    assert!(agent.dhcp().starts_with(DHCP));
    assert!(agent.dhcp().contains("10.0.0.2"));
}

#[test]
fn unconfirmed_config_is_reverted() {
    let agent = Agent::new();
    agent.server.desire(host(1, "10.0.0.1"), false);
    agent
        .server
        .wait_for(WAIT, |s| s.pending_revision == Some(1));
    assert!(agent.dhcp().contains("10.0.0.1"));
    let status = agent
        .server
        .wait_for(WAIT * 2, |s| s.last_failure.is_some());
    assert_eq!(status.last_failure.unwrap().kind(), FailureKind::RolledBack);
    assert_eq!(agent.dhcp(), DHCP);
    agent.runs(|config| config == DHCP);
    // Keeping the log came after that, and it is only about what led there.
    let file = |name: &str| fs::read(agent.dir.path().join(name)).unwrap();
    assert_eq!(file("seen"), DHCP.as_bytes());
    let log = SystemLog::decode(&*file("run/reverted.log")).unwrap();
    assert_eq!((log.reverted_revision, log.before_revert.len()), (1, 2));
}

#[test]
fn interrupted_reload_is_made_up_for() {
    let mut agent = Agent::new();
    agent.server.wait_for(WAIT, |_| true);
    fs::write(agent.dir.path().join("hangs"), "").unwrap();
    agent.server.desire(host(1, "10.0.0.1"), true);
    agent.runs(|config| config.contains("10.0.0.1"));
    agent.kill();
    agent.start();
    agent.server.wait_for(WAIT, |s| s.last_failure.is_some());
    assert_eq!(agent.dhcp(), DHCP);
    agent.runs(|config| config == DHCP);
    assert!(!agent.dir.path().join("run/reload").exists());
}

#[test]
fn crash_before_confirmation_is_reverted() {
    let mut agent = Agent::new();
    agent.server.desire(host(1, "10.0.0.1"), false);
    agent
        .server
        .wait_for(WAIT, |s| s.pending_revision == Some(1));
    agent.kill();
    agent.start();
    agent.server.wait_for(WAIT, |s| s.last_failure.is_some());
    assert_eq!(agent.dhcp(), DHCP);
}

#[test]
fn config_waits_for_an_upgrade() {
    let agent = Agent::new();
    agent.server.wait_for(WAIT, |_| true);
    let step = agent.dir.path().join("run/step");
    fs::create_dir_all(step.parent().unwrap()).unwrap();
    fs::write(&step, (UpgradeStep::Installing as i32).to_string()).unwrap();
    agent.server.desire(host(1, "10.0.0.1"), true);
    sleep(Duration::from_secs(3));
    assert_eq!(agent.dhcp(), DHCP);
    assert!(!agent.dir.path().join("state/txn.new").exists());
    fs::remove_file(step).unwrap();
    agent.server.wait_for(WAIT, |s| s.applied_revision == 1);
}

#[test]
fn forbidden_config_is_rejected() {
    let agent = Agent::new();
    let mut apply = host(1, "10.0.0.1");
    apply.packages[0].sections[0].options[0].name = "dhcpscript".into();
    agent.server.desire(apply, true);
    let status = agent.server.wait_for(WAIT, |s| s.last_failure.is_some());
    assert_eq!(status.last_failure.unwrap().kind(), FailureKind::Rejected);
    assert_eq!(agent.dhcp(), DHCP);
}
