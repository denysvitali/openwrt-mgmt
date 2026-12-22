//! Runs the agent on this machine against temporary directories.

use openwrt_mgmt_e2e::{FakeServer, section};
use openwrt_mgmt_proto::v1::{Apply, FailureKind, Package};
use std::fs;
use std::process::{Child, Command};
use std::time::Duration;
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(20);
const DHCP: &str = "config dhcp 'lan'\n\toption interface 'lan'\n";

struct Agent {
    dir: TempDir,
    server: FakeServer,
    process: Option<Child>,
}

impl Agent {
    fn new() -> Self {
        let server = FakeServer::start("localhost");
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("config")).unwrap();
        fs::write(dir.path().join("config/dhcp"), DHCP).unwrap();
        fs::write(dir.path().join("ca.pem"), &server.ca_pem).unwrap();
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
        let agent = env!("CARGO_BIN_EXE_openwrt-mgmt-agent");
        // Set when testing a foreign architecture.
        let mut command = match std::env::var_os("AGENT_EMULATOR") {
            Some(emulator) => {
                let mut command = Command::new(emulator);
                command.arg(agent);
                command
            }
            None => Command::new(agent),
        };
        self.process = Some(
            command
                .arg("run")
                .args(["--url", &format!("wss://localhost:{}/", self.server.port)])
                .args(["--reload-cmd", "/bin/true", "--settle-secs", "0"])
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
fn forbidden_config_is_rejected() {
    let agent = Agent::new();
    let mut apply = host(1, "10.0.0.1");
    apply.packages[0].sections[0].options[0].name = "dhcpscript".into();
    agent.server.desire(apply, true);
    let status = agent.server.wait_for(WAIT, |s| s.last_failure.is_some());
    assert_eq!(status.last_failure.unwrap().kind(), FailureKind::Rejected);
    assert_eq!(agent.dhcp(), DHCP);
}
