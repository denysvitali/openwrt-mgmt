//! Runs the agent on this machine against temporary directories.

use openwrt_mgmt_e2e::{FakeServer, section};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::v1::{Apply, Failure, FailureKind, Package, SystemLog, UpgradeStep};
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
case "$4" in
*config.change*dhcp*) cp config/dhcp running ;;
*config.change*firewall*) touch firewall ;;
esac
[ "$2 $3" != "system info" ] || cat storage
[ "$2 $3" != "network get_proto_handlers" ] || cat protocols"#;
/// Knows one package, which takes until there is a file called `go`.
const APK: &str = r#"
echo "$*" >>asked
case "$*" in
"info -e "*) [ -f installed ] ;;
*update) ;;
*"add sqm-scripts" | *"add wireguard-tools")
	while [ ! -f go ]; do sleep 0.1; done
	[ ! -f broken ] || { echo "ERROR: no such package"; exit 1; }
	touch installed ;;
*) exit 1 ;;
esac"#;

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
            ("apk", APK),
            ("reboot", "\ntouch rebooted"),
            ("date", "\necho +0200"),
            ("hwclock", "\necho \"$*\" >zone"),
        ] {
            let path = dir.path().join("bin").join(name);
            let script = format!("#!/bin/sh\ncd {}{script}\n", dir.path().display());
            write_program(&path, &script);
        }
        fs::write(dir.path().join("running"), DHCP).unwrap();
        fs::write(dir.path().join("storage"), storage(5000)).unwrap();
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

    fn touch(&self, name: &str) {
        fs::write(self.dir.path().join(name), "").unwrap();
    }

    fn has(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }

    fn wait_until(&self, what: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !what(self) {
            assert!(Instant::now() < deadline);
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

/// With this much left, in KiB.
fn storage(free: u32) -> String {
    format!(r#"{{"uptime":9000,"root":{{"total":9000,"avail":{free}}}}}"#)
}

/// Needs a package that OpenWrt does not have by default.
fn shaping(revision: u64) -> Apply {
    let mut apply = host(revision, "10.0.0.1");
    let options = [
        ("interface", "wan"),
        ("download", "50000"),
        ("upload", "10000"),
        ("script", "piece_of_cake.qos"),
    ];
    apply.packages.push(Package {
        name: "sqm".into(),
        sections: vec![section("queue", "mgx1", &options)],
    });
    apply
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

#[test]
fn what_a_config_needs_is_installed_before_the_trial() {
    let mut agent = Agent::new();
    agent.server.desire(shaping(1), true);
    let asked = |agent: &Agent, what: &str| {
        let asked = fs::read_to_string(agent.dir.path().join("asked")).unwrap_or_default();
        asked.contains(what)
    };
    agent.wait_until(|a| asked(a, "add sqm-scripts"));
    // Nothing is on trial, however long it takes.
    sleep(Duration::from_secs(2));
    assert_eq!(agent.dhcp(), DHCP);
    assert!(!agent.has("config/sqm") && !agent.has("state/txn.new") && !agent.has("state/txn"));
    // If the agent stops, it starts over.
    agent.kill();
    fs::remove_file(agent.dir.path().join("asked")).unwrap();
    agent.start();
    agent.wait_until(|a| asked(a, "add sqm-scripts"));
    agent.touch("go");
    agent.server.wait_for(WAIT, |s| s.applied_revision == 1);
    assert!(agent.has("config/sqm"));

    // An upgrade of OpenWrt leaves the config and removes the package.
    agent.kill();
    fs::remove_file(agent.dir.path().join("installed")).unwrap();
    agent.start();
    agent.wait_until(|a| a.has("installed"));
}

#[test]
fn a_config_fails_without_a_trial_if_something_cannot_be_installed() {
    let agent = Agent::new();
    agent.touch("go");
    agent.touch("broken");
    let failure = |revision| {
        agent.server.desire(shaping(revision), true);
        let is_it = |f: &Failure| f.revision == revision;
        let status = agent
            .server
            .wait_for(WAIT, |s| s.last_failure.as_ref().is_some_and(is_it));
        assert_eq!(agent.dhcp(), DHCP);
        let failure = status.last_failure.unwrap();
        assert_eq!(failure.kind(), FailureKind::Rejected);
        failure.reason
    };
    let reason = failure(1);
    // Then comes what it said, but other tests write to the same log.
    assert!(reason.starts_with("apk add failed: "), "{reason}");
    fs::remove_file(agent.dir.path().join("broken")).unwrap();
    // The agent could not be updated anymore.
    fs::write(agent.dir.path().join("storage"), storage(3000)).unwrap();
    let reason = failure(2);
    assert!(reason.contains("not enough storage"), "{reason}");
    assert!(!agent.has("installed"));
}

/// JFFS2 refuses even to rename a file then, so the config could not go back.
#[test]
fn changes_nothing_with_a_full_flash() {
    let agent = Agent::new();
    fs::write(agent.dir.path().join("storage"), storage(200)).unwrap();
    agent.server.desire(host(1, "10.0.0.1"), true);
    let status = agent.server.wait_for(WAIT, |s| s.last_failure.is_some());
    let failure = status.last_failure.unwrap();
    assert_eq!(failure.kind(), FailureKind::Rejected);
    assert!(failure.reason.contains("MB of flash"), "{}", failure.reason);
    assert_eq!(agent.dhcp(), DHCP);
}

fn tunnel(revision: u64) -> Apply {
    Apply {
        revision,
        confirm_timeout_secs: 10,
        packages: vec![Package {
            name: "network".into(),
            sections: vec![section("interface", "mgv", &[("proto", "wireguard")])],
        }],
        ..Default::default()
    }
}

/// OpenWrt has to start again to know a new kind of network.
#[test]
fn a_router_restarts_once_before_it_tries_a_tunnel() {
    let mut agent = Agent::new();
    let file = |agent: &Agent, name: &str| agent.dir.path().join(name);
    fs::write(file(&agent, "protocols"), r#"{"dhcp":{}}"#).unwrap();
    agent.touch("go");
    agent.server.desire(tunnel(1), true);
    agent.wait_until(|a| a.has("rebooted"));
    assert!(agent.has("installed") && !agent.has("config/network"));

    // It does not help, so it does not go on like that.
    agent.kill();
    fs::remove_file(file(&agent, "rebooted")).unwrap();
    agent.start();
    let status = agent.server.wait_for(WAIT, |s| s.last_failure.is_some());
    assert!(
        status
            .last_failure
            .unwrap()
            .reason
            .contains("does not know WireGuard")
    );
    assert!(!agent.has("rebooted"));

    fs::write(file(&agent, "protocols"), r#"{"wireguard":{}}"#).unwrap();
    agent.server.desire(tunnel(2), true);
    agent.server.wait_for(WAIT, |s| s.applied_revision == 2);
    let network = fs::read_to_string(file(&agent, "config/network")).unwrap();
    let key = fs::read_to_string(file(&agent, "state/wireguard.key")).unwrap();
    assert!(
        network.contains(&format!("option private_key '{key}'")),
        "{network}"
    );
    // Going back and forth keeps the key, which others know.
    let mut without = tunnel(3);
    without.packages.clear();
    agent.server.desire(without, true);
    agent.server.wait_for(WAIT, |s| s.applied_revision == 3);
    agent.server.desire(tunnel(4), true);
    agent.server.wait_for(WAIT, |s| s.applied_revision == 4);
    let again = fs::read_to_string(file(&agent, "config/network")).unwrap();
    assert!(again.contains(&key), "{again}");
    assert!(!agent.has("rebooted"));
}

/// It would fail for good, and stop the change for the routers that wait for this one.
#[test]
fn a_tunnel_waits_until_the_router_may_restart() {
    let agent = Agent::new();
    let write = |name: &str, text: &str| fs::write(agent.dir.path().join(name), text).unwrap();
    write("protocols", r#"{"dhcp":{}}"#);
    write("storage", &storage(5000).replace("9000,", "295,"));
    agent.touch("installed");
    agent.server.desire(tunnel(1), true);
    agent.wait_until(|a| a.has("asked"));
    sleep(Duration::from_secs(2));
    write("storage", &storage(5000));
    agent.wait_until(|a| a.has("rebooted"));
    // The server would have heard of a failure by now.
    assert!(!agent.has("state/failed.pb") && !agent.has("config/network"));
}

#[test]
fn times_in_the_firewall_follow_the_clock() {
    let agent = Agent::new();
    fs::write(agent.dir.path().join("config/firewall"), "").unwrap();
    agent.server.desire(host(1, "10.0.0.1"), true);
    agent.server.wait_for(WAIT, |s| s.applied_revision == 1);
    let mut apply = host(2, "10.0.0.2");
    let times = [("stop_time", "06:59:59"), ("weekdays", "Saturday Sunday")];
    apply.packages.push(Package {
        name: "firewall".into(),
        sections: vec![section("rule", "mgpa7", &times)],
    });
    // Most routers have none.
    assert!(!agent.has("firewall"));
    agent.server.desire(apply, true);
    agent.wait_until(|a| a.has("firewall"));
    let zone = fs::read_to_string(agent.dir.path().join("zone")).unwrap();
    assert_eq!(zone, "-u --systz\n");
}

/// How often the agent looked whether a package is there, which it does for each config.
fn attempts(agent: &Agent) -> usize {
    let asked = fs::read_to_string(agent.dir.path().join("asked")).unwrap_or_default();
    asked.matches("info -e sqm-scripts").count()
}

/// After an upgrade of OpenWrt on a router with its programs on a disk. The server thinks
/// that it is over, as the router runs the new version.
#[test]
fn a_config_waits_calmly_until_openwrt_is_upgraded() {
    let mut agent = Agent::new();
    agent.server.wait_for(WAIT, |_| true);
    agent.kill();
    let plan = r#"{"moved":false,"from":"25.12.6","section":"fstab.disk","packages":[]}"#;
    fs::write(agent.dir.path().join("state/extroot"), plan).unwrap();
    agent.touch("go");
    agent.start();
    agent.server.desire(shaping(1), true);
    agent.wait_until(|a| attempts(a) > 0);
    sleep(Duration::from_secs(3));
    assert!(attempts(&agent) < 5, "{}", attempts(&agent));
    assert!(!agent.has("installed") && agent.dhcp() == DHCP);
    // It does not keep others waiting.
    agent.kill();
    agent.start();
    agent.server.desire(host(2, "10.0.0.2"), true);
    agent.server.wait_for(WAIT, |s| s.applied_revision == 2);
}

/// Both use the package manager, and the update restarts the agent in the middle.
#[test]
fn nothing_is_installed_while_the_agent_is_updated() {
    let agent = Agent::new();
    agent.server.wait_for(WAIT, |_| true);
    agent.touch("go");
    let step = agent.dir.path().join("run/step");
    fs::create_dir_all(step.parent().unwrap()).unwrap();
    fs::write(&step, (UpgradeStep::Downloading as i32).to_string()).unwrap();
    agent.server.desire(shaping(1), true);
    agent.wait_until(|a| attempts(a) > 0);
    sleep(Duration::from_secs(3));
    assert!(!agent.has("installed"));
    assert!(attempts(&agent) < 5, "{}", attempts(&agent));
    fs::remove_file(step).unwrap();
    agent.server.wait_for(WAIT, |s| s.applied_revision == 1);
}
