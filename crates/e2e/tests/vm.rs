//! Runs the agent on OpenWrt in QEMU. Use `mise run e2e`, which provides the
//! image and the agent binary.

use openwrt_mgmt_e2e::{FakeServer, section};
use openwrt_mgmt_proto::settings::{
    Band, BlockedDevice, DeviceSettings, Hours, Network, Port, Reservation, Security, SiteSettings,
    Wifi, WifiPassword, WireGuard, WireGuardPeer,
};
use openwrt_mgmt_proto::v1::{
    Apply, DisconnectClient, FailureKind, FindFirmware, FirmwareStep, Https, InstallFirmware,
    Option as UciOption, Package, RadioChannels, Report, Section, StringList, Tailscale,
    TailscaleStatus, UpgradeStep, option::Value, server_message::Body,
};
use openwrt_mgmt_server::render;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};

const BOOT: Duration = Duration::from_secs(300);
const COMMAND: Duration = Duration::from_secs(60);
const APPLY: Duration = Duration::from_secs(300);
const INSTALL: Duration = Duration::from_secs(600);
const DISK_SIZE: u64 = 192 * 1024 * 1024;
/// QEMU's user network shows the host's localhost under this address.
const HOST: &str = "10.0.2.2";
/// What `mise run e2e` calls this build, as if it was a release.
const RELEASE: &str = "98.0.0";
/// The same agent once more, as if it came after that release.
const ROLLING: &str = "98.0.0.1";
/// Whether the small Tailscale runs.
const RUNS_SMALL: &str =
    "pidof tailscaled && grep ' /tmp/openwrt-mgmt/tailscale squashfs ro,' /proc/mounts";
/// Its image, if it is on flash.
const STORED: &str = "ls -i /usr/lib/openwrt-mgmt";
/// What it answers without HTTPS.
const ASK_LUCI: &str = "printf 'GET / HTTP/1.0\\r\\nHost: router\\r\\n\\r\\n' | nc 127.0.0.1 80";

#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn router_survives_bad_config_and_power_loss() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk.img");
    fs::copy(images.join("rootfs.img"), &disk).unwrap();
    // The writable overlay lives behind the squashfs, as on a router.
    let file = File::options().write(true).open(&disk).unwrap();
    file.set_len(DISK_SIZE).unwrap();
    let boot = || Vm::boot(Some(&images.join("kernel")), &disk);

    let server = FakeServer::start(HOST);
    let mut vm = boot();
    assert!(vm.run("mount").contains("overlayfs:/overlay on / "));
    // The last real release, as on the routers that this build has to reach.
    let old = std::env::var("RELEASED").expect("`mise run e2e` sets it");
    install(&mut vm, &root, &server, &old);
    // Until the first boot is finished, OpenWrt discards the overlay on the next one.
    vm.eventually("[ \"$(readlink /overlay/.fs_state)\" = 2 ]");
    vm.run("poweroff");
    vm.process.wait().unwrap();

    let mut vm = boot();
    let is_installed = |v: &str| format!("apk info -v | grep -x openwrt-mgmt-agent-{v}-r1");
    let settled = "[ ! -f /etc/openwrt-mgmt/fallback.apk ] && [ ! -e /usr/lib/openwrt-mgmt-old ]";
    let online = server.wait_for(APPLY, |s| s.pending_revision.is_none());
    assert_eq!((online.applied_revision, online.agent_version), (0, old));
    server.desire(apply(1, false), true);
    server.wait_for(APPLY, |s| s.applied_revision == 1);
    // As in images from OpenWrt's firmware selector, which cannot make a certificate.
    vm.ok("rm -f /etc/uhttpd.crt /etc/uhttpd.key /usr/sbin/px5g; /etc/init.d/uhttpd restart");
    server.upgrade(RELEASE);
    vm.eventually(&format!("{} && {settled}", is_installed(RELEASE)));
    vm.ok("[ ! -f /etc/openwrt-mgmt/upgrade-failed ]");
    let upgraded = server.wait_for(APPLY, |s| s.agent_version == RELEASE);
    assert_eq!(upgraded.applied_revision, 1);
    // What the agent measures packet loss with, and how it reads the answer.
    vm.ok(&format!(
        "ping -q -c 2 -w 5 -- {HOST} | grep -A 1 '^2 packets transmitted, 2 packets received' \
         | grep 'min/avg/max = '"
    ));

    let version = format!("{RELEASE}-r1");
    let report = server.wait_for_report(APPLY, |r| {
        let mut packages = r.packages.iter();
        packages.any(|p| p.name == "openwrt-mgmt-agent" && p.version == version)
    });
    assert_eq!(report.lan_device, "br-lan");
    assert_eq!(report.lan_address, "192.168.1.1/24");
    assert_eq!(report.uplink_device, "eth1");
    describes_the_router(&report);

    // The VM has only one port for the LAN, which has to stay there.
    vm.ok(
        "uci set network.spare=device && uci set network.spare.name=spare0 \
         && uci set network.spare.type=8021q && uci set network.spare.ifname=eth0 \
         && uci set network.spare.vid=99 && uci add_list network.@device[0].ports=spare0 \
         && uci commit network && /etc/init.d/network reload",
    );
    vm.eventually("ls /sys/class/net/br-lan/brif | grep spare0");
    let report = server.wait_for_report(APPLY, |r| format!("{:?}", r.config).contains("spare0"));

    // OpenWrt accepts what the real server makes of an admin's settings.
    let guests = Apply {
        revision: 2,
        packages: guest_network(&report),
        ..Default::default()
    };
    server.desire(guests, true);
    server.wait_for(APPLY, |s| s.applied_revision == 2);
    vm.eventually("ifstatus mg1 | grep '\"up\": true'");
    assert!(vm.run("ip addr show br-mg1").contains("10.0.20.1/24"));
    vm.ok("ls /sys/class/net/br-mg1/brif | grep br-lan.20");
    vm.eventually("ls /sys/class/net/br-mg1/brif | grep spare0");
    vm.ok("! ls /sys/class/net/br-lan/brif | grep spare0");
    vm.eventually("nft list chain inet fw4 input_mg1 | grep 'dport 53'");
    vm.eventually("nft list chain inet fw4 forward_mg1 | grep accept_to_wan");
    vm.ok("! nft list chain inet fw4 forward_mg1 | grep accept_to_lan");
    vm.eventually("grep -r 'dhcp-range=.*10.0.20.102,10.0.20.229' /var/etc/");
    vm.eventually("grep -r 'dhcp-host=02:00:00:aa:bb:cc,192.168.1.20,tv' /var/etc/");
    keeps_guests_out_over_ipv6(&mut vm);
    vm.ok("nft list chain inet fw4 forward | grep 'ether saddr 02:00:00:aa:bb:cc .*reject_to_wan'");
    follows_the_clock(&mut vm);
    // Whoever asks another DNS service gets the one of the network.
    vm.eventually("grep -r 'dhcp-option=.*mg2,6,9.9.9.9' /var/etc/");
    vm.eventually("nft list chain inet fw4 dstnat_mg2 | grep 'dport 53 .*dnat .*9.9.9.9:53'");
    vm.ok("nft list chain inet fw4 dstnat_mg2 | grep 'dport 53 .*dnat .*\\[2620:fe::fe\\]:53'");
    vm.ok("nft list chain inet fw4 forward_mg2 | grep 'dport 853 .*reject'");
    // The router's own network did not notice.
    vm.ok("ifstatus lan | grep '\"up\": true'");
    // Without asking for it, LuCI insists on HTTPS.
    vm.eventually("wget -qO - --no-check-certificate https://127.0.0.1/ | grep cgi-bin/luci");
    vm.eventually(&format!("{ASK_LUCI} | grep 'Location: https://router/'"));
    server.wait_for_report(APPLY, |r| r.https() == Https::On);

    changes_own_config(&mut vm, &server, &report);
    sets_up_tailscale(&mut vm, &server);
    let network = vm.run("cat /etc/config/network");

    // A harmless change stays, and what is no longer wanted goes.
    server.desire(apply(6, false), true);
    server.wait_for(APPLY, |s| s.applied_revision == 6);
    vm.ok("! uci show | grep -E '\\.mg[a-z]*[0-9][.=]'");
    assert!(vm.run("uci get network.guest.ipaddr").contains("10.99.0.1"));
    assert!(vm.run("ifstatus guest").contains("\"up\": true"));
    needs_little_memory(&mut vm);

    // An upgrade keeps the settings and restarts the agent.
    let settings = vm.run("cat /etc/config/openwrt-mgmt");
    let old = vm.run("pidof openwrt-mgmt-agent");
    vm.add_package(package(&root, RELEASE, 2));
    vm.ok("apk info -v | grep -x 'openwrt-mgmt-agent-.*-r2'");
    assert_eq!(vm.run("cat /etc/config/openwrt-mgmt"), settings);
    vm.eventually("pidof openwrt-mgmt-agent");
    assert_ne!(vm.run("pidof openwrt-mgmt-agent"), old);

    // The agent goes back if a new one is not what it should be.
    vm.eventually("logread -e openwrt-mgmt | tail -n 5 | grep connected");
    server.upgrade("99.0.0");
    vm.eventually(&is_installed(ROLLING));
    // Exactly what was there, not what was published with that version.
    let has_old = format!("apk info -v | grep -x openwrt-mgmt-agent-{RELEASE}-r2 && {settled}");
    vm.eventually(&has_old);
    vm.ok("grep -x 99.0.0 /etc/openwrt-mgmt/upgrade-failed");
    vm.eventually("logread -e openwrt-mgmt | tail -n 5 | grep connected");

    // The same if the power is cut before that is clear.
    let program = "sha256sum /usr/sbin/openwrt-mgmt-agent /etc/init.d/openwrt-mgmt /etc/apk/world";
    let before = vm.run(program);
    server.upgrade("99.0.0");
    vm.eventually(&is_installed(ROLLING));
    vm.ok("ls /usr/lib/openwrt-mgmt-old/go-back && sync");
    drop(vm);
    let mut vm = boot();
    // The shell may be there before the boot script is done.
    vm.eventually(&has_old);
    assert_eq!(vm.run(program), before);
    vm.ok("! find / -xdev -name '*.mgmt-old' | grep . && apk add --no-network");

    vm.eventually("logread -e openwrt-mgmt | grep connected");
    sets_up_small_tailscale(&mut vm, &server);
    let stored = vm.run(STORED);
    server.upgrade(ROLLING);
    vm.eventually(&format!("{} && {settled}", is_installed(ROLLING)));
    vm.ok("[ ! -f /etc/openwrt-mgmt/upgrade-failed ]");
    vm.eventually("[ ! -f /tmp/openwrt-mgmt/upgrade ]");
    // It looks once a second, so a quick one can be missed.
    let steps = server.upgrade_steps();
    assert!(steps.contains(&UpgradeStep::Installing), "{steps:?}");
    assert_eq!(vm.run("cat /etc/config/openwrt-mgmt"), settings);
    // It comes with another Tailscale, which takes the place of the one before.
    vm.eventually(&format!(
        "{RUNS_SMALL} && {STORED} | grep tailscale-{ROLLING}-"
    ));
    let new = vm.run(STORED);
    assert_ne!(stored, new);
    assert_eq!(new.lines().count(), 2, "{new}");

    // Losing WAN is reverted, although the server would confirm.
    server.desire(with_tailscale(apply(8, true)), true);
    let failure = server.wait_for(APPLY, |s| s.last_failure.is_some());
    assert_eq!(failure.applied_revision, 7);
    assert_eq!(
        failure.last_failure.unwrap().kind(),
        FailureKind::RolledBack
    );
    assert!(vm.run("uci get network.wan.proto").contains("dhcp"));
    assert!(
        vm.run("logread -e openwrt-mgmt")
            .contains("not confirmed yet")
    );
    // Why it did is still there for the portal.
    vm.eventually("grep 'revision 8 was not confirmed, reverting' /tmp/openwrt-mgmt/reverted.log");

    // Also if the reload hangs after it announced the bad config, but before it
    // wrote the checksums.
    vm.ok(
        "sed -i 's|^md5sum /var/run|[ ! -f /tmp/hangs ] \\|\\| sleep 600\\n&|' /sbin/reload_config",
    );
    vm.ok("grep -A 1 /tmp/hangs /sbin/reload_config | grep ^md5sum && touch /tmp/hangs");
    server.desire(with_tailscale(apply(9, true)), true);
    // It could not say so without WAN.
    server.wait_for(APPLY, |s| {
        s.last_failure.as_ref().is_some_and(|f| f.revision == 9)
    });
    vm.ok("ifstatus wan | grep '\"up\": true'");
    vm.ok("logread -e openwrt-mgmt | grep 'reload: timed out'");
    vm.ok("rm /tmp/hangs");

    // The same, with the power cut while the bad config is live.
    server.desire(with_tailscale(apply(10, true)), true);
    vm.wait_until_wan_is_cut();
    drop(vm);
    let mut vm = boot();
    let failure = server.wait_for(APPLY, |s| {
        s.last_failure.as_ref().is_some_and(|f| f.revision == 10)
    });
    assert_eq!(
        failure.last_failure.unwrap().kind(),
        FailureKind::RolledBack
    );
    // By the boot script, not later by the agent.
    assert!(
        vm.run("logread -e openwrt-mgmt")
            .contains("recovery: RolledBack")
    );

    // The original file is untouched, with our section after it.
    let original = network.strip_suffix("exit=0").unwrap();
    let now = vm.run("cat /etc/config/network");
    let added = now
        .strip_prefix(original)
        .unwrap_or_else(|| panic!("{now}"));
    assert!(added.trim_start().starts_with("config interface 'guest'"));

    // Tailscale is still the same one. It leaves nothing behind when it goes.
    vm.eventually(RUNS_SMALL);
    assert_eq!(vm.run(STORED), new);
    server.desire(apply(11, false), true);
    server.wait_for(APPLY, |s| s.applied_revision == 11);
    vm.eventually("grep -x off /etc/openwrt-mgmt/tailscale");
    vm.eventually(&format!("! {STORED} && ! ls /etc/openwrt-mgmt/tailscale-*"));
    vm.ok("! pidof tailscaled && ! mount | grep /tmp/openwrt-mgmt");

    // If the flash is too full for it, it stays in memory.
    fill_storage(&mut vm, 5);
    server.desire(with_tailscale(apply(12, false)), true);
    assert!(wait_for_login(&mut vm, &server).in_memory);
    vm.ok(&format!(
        "{RUNS_SMALL} && ls /tmp/openwrt-mgmt/*.img && ! {STORED}"
    ));

    // Removing the agent leaves neither that nor an unconfirmed config behind.
    server.desire(with_tailscale(apply(13, true)), true);
    vm.wait_until_wan_is_cut();
    vm.ok("apk del openwrt-mgmt-agent");
    assert!(vm.run("uci get network.wan.proto").contains("dhcp"));
    vm.eventually("ifstatus wan | grep '\"up\": true'");
    vm.ok("! pidof openwrt-mgmt-agent tailscaled && ! ls /etc/rc.d/*openwrt-mgmt*");
    vm.ok("! ls /tmp/openwrt-mgmt/*.img");
}

fn describes_the_router(report: &Report) {
    let system = report.system.as_ref().unwrap();
    assert!(
        !system.kernel.is_empty() && system.max_connections > 0,
        "{system:?}"
    );
    assert!(system.memory_available > 0 && system.storage_available > 0);
    let wan = report.interfaces.iter().find(|i| i.name == "wan").unwrap();
    assert!(wan.up && wan.device == "eth1", "{wan:?}");
    assert_eq!(
        (&*wan.addresses[0], &*wan.gateways[0]),
        ("10.0.2.15/24", HOST)
    );
    let lan = report.devices.iter().find(|d| d.name == "br-lan").unwrap();
    assert_eq!(lan.members, ["eth0"]);
    let port = report.devices.iter().find(|d| d.name == "eth1").unwrap();
    assert!(port.carrier && port.rx_bytes > 0, "{port:?}");
    let dnsmasq = report
        .services
        .iter()
        .find(|s| s.name == "dnsmasq")
        .unwrap();
    assert!(dnsmasq.enabled && dnsmasq.running);
    assert_eq!(report.config.len(), 5);
    assert_eq!(report.https(), Https::Off);
}

/// Edits sections of OpenWrt's own config, most of which have no name.
fn changes_own_config(vm: &mut Vm, server: &FakeServer, report: &Report) {
    let find = |package: &str, matches: &dyn Fn(&Section) -> bool| {
        let package = report.config.iter().find(|p| p.name == package).unwrap();
        package
            .sections
            .iter()
            .find(|s| matches(s))
            .unwrap()
            .clone()
    };
    let named = |name: &'static str| move |s: &Section| format!("{s:?}").contains(name);
    let patch = |name: &str, own: Section, options: &[(&str, &str)]| Section {
        patch: true,
        fingerprint: own.fingerprint,
        ..section(&own.r#type, name, options)
    };
    let package = |name: &str, sections| Package {
        name: name.into(),
        sections,
    };
    let rule = |name: &'static str| find("firewall", &named(name));
    let igmp = Section {
        remove: true,
        ..patch("mgxigmp", rule("Allow-IGMP"), &[])
    };
    let lan = find("network", &|s| s.name == "lan");
    let system = find("system", &|s| s.r#type == "system");
    let luci = find("uhttpd", &|s| s.name == "main");
    let own = Apply {
        revision: 3,
        packages: vec![
            package(
                "firewall",
                vec![
                    patch("mgxping", rule("Allow-Ping"), &[("target", "DROP")]),
                    igmp,
                ],
            ),
            package(
                "network",
                vec![patch("lan", lan, &[("ipaddr", "192.168.7.1/24")])],
            ),
            package(
                "system",
                vec![patch("mgxsys", system, &[("hostname", "attic")])],
            ),
            package(
                "uhttpd",
                vec![patch("main", luci, &[("redirect_https", "0")])],
            ),
        ],
        ..Default::default()
    };
    server.desire(own, true);
    server.wait_for(APPLY, |s| s.applied_revision == 3);
    vm.eventually(
        "nft list chain inet fw4 input_wan | grep -A1 icmp | grep Allow-Ping | grep drop",
    );
    vm.ok("! nft list ruleset | grep Allow-IGMP");
    vm.eventually("ip addr show br-lan | grep 192.168.7.1/24");
    vm.eventually("[ \"$(cat /proc/sys/kernel/hostname)\" = attic ]");
    vm.eventually(&format!("{ASK_LUCI} | grep '200 OK'"));
    vm.ok("[ \"$(uci get system.mgxsys.log_size)\" = 128 ]");
    vm.ok("[ \"$(uci get network.lan.proto)\" = static ]");
    let report = server.wait_for_report(APPLY, |r| r.lan_address == "192.168.7.1/24");
    assert_eq!(report.local_changes, [""; 0]);
}

fn with_tailscale(apply: Apply) -> Apply {
    Apply {
        tailscale: Some(Tailscale {
            hostname: "attic".into(),
            advertise_routes: vec!["192.168.7.0/24".into()],
            ..Default::default()
        }),
        ..apply
    }
}

/// With the real thing, up to where someone would have to log in.
fn wait_for_login(vm: &mut Vm, server: &FakeServer) -> TailscaleStatus {
    let report = server.wait_for_report(INSTALL, |r| {
        let tailscale = r.tailscale.clone().unwrap_or_default();
        !tailscale.auth_url.is_empty() || !tailscale.failure.is_empty()
    });
    let tailscale = report.tailscale.unwrap();
    assert_eq!(tailscale.failure, "");
    assert_eq!(tailscale.state, "NeedsLogin");
    assert!(tailscale.auth_url.starts_with("https://"), "{tailscale:?}");
    vm.eventually(
        "[ -f /etc/openwrt-mgmt/tailscale ] && [ ! -f /etc/openwrt-mgmt/tailscale-pending ]",
    );
    tailscale
}

/// Together with traffic shaping, which needs packages before it is tried.
fn sets_up_tailscale(vm: &mut Vm, server: &FakeServer) {
    let queue = [
        ("enabled", "1"),
        ("interface", "eth1"),
        ("download", "50000"),
        ("upload", "20000"),
        ("qdisc", "cake"),
        ("script", "piece_of_cake.qos"),
        ("linklayer", "ethernet"),
        ("overhead", "44"),
    ];
    let with = Apply {
        revision: 4,
        packages: vec![Package {
            name: "sqm".into(),
            sections: vec![section("queue", "mgxqueue", &queue)],
        }],
        ..Default::default()
    };
    vm.ok("! apk info -e sqm-scripts");
    server.desire(with_tailscale(with), true);
    server.wait_for(INSTALL, |s| s.applied_revision == 4);
    vm.ok("apk info -e sqm-scripts");
    vm.eventually("tc qdisc show dev eth1 | grep 'cake .*bandwidth 20Mbit'");
    vm.eventually("tc qdisc show dev ifb4eth1 | grep 'cake .*bandwidth 50Mbit'");
    assert!(!wait_for_login(vm, server).small);
    vm.ok("ls /etc/rc.d/S*tailscale");

    let without = Apply {
        revision: 5,
        ..Default::default()
    };
    server.desire(without, true);
    server.wait_for(APPLY, |s| s.applied_revision == 5);
    vm.eventually("! tc qdisc | grep cake");
    vm.eventually("! pidof tailscaled && ! ls /etc/rc.d/S*tailscale");
    vm.eventually("grep -x off /etc/openwrt-mgmt/tailscale");
}

/// Like on a router with too little storage for OpenWrt's package.
fn sets_up_small_tailscale(vm: &mut Vm, server: &FakeServer) {
    vm.ok("apk del tailscale");
    // Its space gets free once the agent does not ask it for its status anymore.
    vm.eventually("! pidof tailscale tailscaled");
    // Enough for one image and an update of the agent, but not for two images.
    fill_storage(vm, 9);
    server.desire(with_tailscale(apply(7, false)), true);
    let status = wait_for_login(vm, server);
    assert!(status.small && !status.in_memory);
    vm.ok(&format!(
        "{RUNS_SMALL} && {STORED} | grep tailscale-{RELEASE}-"
    ));
    vm.ok("! ls /tmp/openwrt-mgmt/*.img && ! apk info -e tailscale");
    println!(
        "{}",
        vm.run("free; grep VmRSS /proc/$(pidof tailscaled)/status")
    );
}

/// The budget for an idle agent, see `docs/plan.md`.
fn needs_little_memory(vm: &mut Vm) {
    let status = vm.run("grep VmRSS /proc/$(pidof openwrt-mgmt-agent)/status");
    println!("{status}");
    let used = status
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok());
    let used: u32 = used.unwrap_or_else(|| panic!("no size: {status}"));
    assert!(used <= 8 * 1024, "{used} kB");
}

/// Leaves that many MB.
fn fill_storage(vm: &mut Vm, left: u32) {
    let free = "$(df -m / | awk 'END { print $4 }')";
    vm.ok(&format!(
        "dd if=/dev/zero of=/filler-{left} bs=1M count=$(({free} - {left}))"
    ));
}

fn guest_network(router: &Report) -> Vec<Package> {
    let site = SiteSettings {
        networks: vec![
            Network {
                name: "Guests".into(),
                vlan: 20,
                address: "10.0.20.1/24".into(),
                ipv6: true,
                ..Default::default()
            },
            Network {
                name: "Children".into(),
                vlan: 30,
                address: "10.0.30.1/24".into(),
                ipv6: true,
                dns: vec!["9.9.9.9".into(), "2620:fe::fe".into()],
                dns_for_all: true,
                ..Default::default()
            },
        ],
        reservations: vec![Reservation {
            name: "tv".into(),
            mac: "02:00:00:aa:bb:cc".into(),
            ip: "192.168.1.20".into(),
            ..Default::default()
        }],
        paused: vec![
            BlockedDevice {
                mac: "02:00:00:aa:bb:cc".into(),
                ..Default::default()
            },
            BlockedDevice {
                mac: "02:00:00:aa:bb:dd".into(),
                hours: vec![Hours {
                    days: vec![5, 6],
                    start: 21 * 60,
                    end: 7 * 60,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let site = render::check_site(site, &Default::default()).unwrap();
    let device = DeviceSettings {
        ports: vec![Port {
            name: "spare0".into(),
            network: site.networks[0].id,
        }],
        ..Default::default()
    };
    render::render(&site, &device, router, &[], 1).unwrap()
}

/// The times of a pause are those on the wall, also when summer time begins. `nft` prints
/// them with the offset of now, so rules from before look wrong until they are loaded again.
fn follows_the_clock(vm: &mut Vm) {
    let rules = "nft list chain inet fw4 forward | grep 'ether saddr 02:00:00:aa:bb:dd'";
    let evening = format!("{rules} | grep 'hour \"21:00\"-\"23:59:59\"'");
    vm.eventually(&evening);
    vm.ok(&format!("{evening} | grep Friday | grep Saturday"));
    vm.ok(&format!(
        "{rules} | grep 'hour \"00:00\"-\"06:59:59\"' | grep Saturday | grep Sunday"
    ));
    // The first time, it loads them in any case. Then only the clock can be the reason.
    vm.eventually("logread -e openwrt-mgmt | grep 'loaded the firewall for a clock at +0000'");
    vm.ok("cp /tmp/TZ /tmp/TZ.old");
    vm.ok(&format!("echo EST5 >/tmp/TZ && ! {evening}"));
    vm.eventually(&evening);
    vm.ok("mv /tmp/TZ.old /tmp/TZ");
}

/// Only the firewall zone is between guests and the LAN, as there is no NAT.
/// Both are played by a network namespace on a port of the bridge.
fn keeps_guests_out_over_ipv6(vm: &mut Vm) {
    vm.eventually("apk update && apk add ip-full kmod-veth");
    let of = "scope global | grep -o 'inet6 f[^/ ]*' | head -n 1 | cut -d ' ' -f 2";
    for (name, bridge) in [("guest", "br-mg1"), ("home", "br-lan")] {
        vm.ok(&format!(
            "ip netns add {name} && ip link add {name}0 type veth peer name eth0 netns {name} \
             && ip link set {name}0 master {bridge} up && ip -n {name} link set eth0 up"
        ));
        // From the router, which only answers if its firewall lets them ask.
        vm.eventually(&format!("ip -n {name} -6 addr show dev eth0 {of} | grep :"));
        // Someone who wants to get in does not wait to be told the way.
        vm.ok(&format!(
            "gate=$(ip -6 addr show dev {bridge} {of}) \
             && ip -n {name} -6 route replace default via $gate dev eth0"
        ));
    }
    vm.ok(&format!("home=$(ip -n home -6 addr show dev eth0 {of})"));
    vm.ok(&format!("lan=$(ip -6 addr show dev br-lan {of})"));
    let guest = "ip netns exec guest";
    let ping = format!("{guest} ping6 -c 3 -w 10 $home");
    vm.eventually("ping6 -c 1 -w 5 $home");
    vm.eventually(&format!(
        "{guest} nslookup -type=a localhost $(ip -6 addr show dev br-mg1 {of}) | grep localhost"
    ));
    vm.ok(&format!("! {ping}"));
    vm.ok(&format!("! {guest} wget -T 5 -qO - http://[$lan]/"));
    // It is the firewall that stops them, and not a mistake in this test.
    vm.ok("nft insert rule inet fw4 forward iifname br-mg1 accept");
    vm.ok(&ping);
    vm.ok("fw4 -q reload && ip netns del guest && ip netns del home");
}

/// Adds a guest network and optionally cuts the uplink.
fn apply(revision: u64, cut_wan: bool) -> Apply {
    let mut sections = vec![section(
        "interface",
        "guest",
        &[
            ("device", "lo"),
            ("proto", "static"),
            ("ipaddr", "10.99.0.1"),
            ("netmask", "255.255.255.0"),
        ],
    )];
    if cut_wan {
        sections.push(Section {
            adopt: true,
            ..section("interface", "wan", &[("device", "eth1"), ("proto", "none")])
        });
    }
    Apply {
        revision,
        confirm_timeout_secs: 40,
        packages: vec![Package {
            name: "network".into(),
            sections,
        }],
        ..Default::default()
    }
}

/// What an upgrade of OpenWrt has to keep.
const REMEMBER: &str = "cat /etc/config/openwrt-mgmt; cd /etc/openwrt-mgmt \
     && sha256sum device.key fingerprint.key; cd /";

/// A new image of OpenWrt takes the place of everything but the settings. It is the
/// same version, but the router cannot tell.
#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn survives_an_upgrade_of_openwrt() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk.img");
    fs::copy(images.join("combined.img"), &disk).unwrap();
    let server = FakeServer::start(HOST);
    let mut vm = Vm::boot(None, &disk);
    install(&mut vm, &root, &server, RELEASE);
    vm.eventually("[ \"$(readlink /overlay/.fs_state)\" = 2 ]");
    vm.ok("/etc/init.d/openwrt-mgmt restart");
    server.desire(apply(1, false), true);
    server.wait_for(APPLY, |s| s.applied_revision == 1);
    vm.ok("[ -s /etc/openwrt-mgmt/fingerprint.key ]");
    let before = vm.run(REMEMBER);
    let image = fs::read(images.join("combined.img.gz")).unwrap();
    vm.download("/tmp/sysupgrade.img.gz", image);
    vm.ok("sysupgrade -b /tmp/backup.tgz && tar tzf /tmp/backup.tgz | grep etc/mgmt-ca.pem");
    vm.ok("! tar tzf /tmp/backup.tgz | grep openwrt-mgmt-kept");

    // In the worst moment, while a config is live that cuts the router off.
    let bad = Apply {
        confirm_timeout_secs: 1200,
        ..apply(2, true)
    };
    server.desire(bad, true);
    vm.wait_until_wan_is_cut();
    vm.ok("touch /etc/of-the-old-system");
    writeln!(vm.stdin, "sysupgrade /tmp/sysupgrade.img.gz").unwrap();
    vm.wait_for_exit();

    let mut vm = Vm::boot(None, &disk);
    let failure = server.wait_for(APPLY, |s| s.last_failure.is_some());
    assert_eq!(failure.applied_revision, 1);
    assert_eq!(failure.agent_version, RELEASE);
    assert_eq!(
        failure.last_failure.unwrap().kind(),
        FailureKind::RolledBack
    );
    // Before the network started, not later by the agent.
    vm.ok("logread -e openwrt-mgmt | grep 'recovery: RolledBack'");
    vm.ok("ifstatus wan | grep '\"up\": true'");
    assert!(vm.run("uci get network.guest.ipaddr").contains("10.99.0.1"));
    assert_eq!(vm.run(REMEMBER), before);
    vm.ok("[ ! -e /etc/of-the-old-system ] && ! apk info -e openwrt-mgmt-agent");
    vm.ok("ls /etc/rc.d/S11openwrt-mgmt-recover /etc/rc.d/S99openwrt-mgmt");
    vm.eventually("[ ! -e /etc/uci-defaults/00-openwrt-mgmt ] && [ ! -e /sysupgrade.tgz ]");
    vm.ok("[ ! -e /tmp/openwrt-mgmt-kept.tgz ]");

    // The next version brings the package back, with its own scripts.
    vm.ok("echo '# old' >>/etc/init.d/openwrt-mgmt");
    server.upgrade(ROLLING);
    vm.eventually(&format!(
        "apk info -v | grep -x openwrt-mgmt-agent-{ROLLING}-r1 && [ ! -e /usr/lib/openwrt-mgmt-old ]"
    ));
    vm.ok("[ ! -f /etc/openwrt-mgmt/upgrade-failed ]");
    vm.ok("! grep '# old' /etc/init.d/openwrt-mgmt && ! find /etc | grep apk-new");
    assert_eq!(vm.run(REMEMBER), before);
}

/// As an admin starts it. The build service is a fake, and has the same image once
/// more as if it was a newer version.
#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn upgrades_openwrt_when_told() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk.img");
    fs::copy(images.join("combined.img"), &disk).unwrap();
    let server = FakeServer::start(HOST);
    let mut vm = Vm::boot(None, &disk);
    install(&mut vm, &root, &server, RELEASE);
    vm.eventually("[ \"$(readlink /overlay/.fs_state)\" = 2 ]");
    vm.ok("/etc/init.d/openwrt-mgmt restart");
    server.desire(apply(1, false), true);
    server.wait_for(APPLY, |s| s.applied_revision == 1);
    let report = server.wait_for_report(APPLY, |r| !r.packages.is_empty());

    let (builds, version, hash) = serve_builds(&mut vm, &images, &report);
    vm.ok(&format!(
        "uci set openwrt-mgmt.agent.builds=http://{HOST}:{builds} && uci commit openwrt-mgmt"
    ));
    server.desire(apply(1, false), true);
    vm.ok("/etc/init.d/openwrt-mgmt restart");
    server.wait_for(APPLY, |_| true);
    vm.ok("[ -s /etc/openwrt-mgmt/fingerprint.key ]");
    let before = vm.run(REMEMBER);
    let step = |step| {
        let report = server.wait_for_report(APPLY, |r| {
            let firmware = r.firmware.clone().unwrap_or_default();
            firmware.step() == step || !firmware.failure.is_empty()
        });
        report.firmware.unwrap()
    };
    server.say(Body::FindFirmware(FindFirmware {}));
    let found = step(FirmwareStep::Ready);
    assert_eq!(
        (&found.version, &found.image),
        (&version, &hash),
        "{found:?}"
    );
    assert!(found.missing.is_empty(), "{:?}", found.missing);
    assert_eq!(found.without, ["another-tool"]);

    // Nothing happens if the agent would not survive it.
    let install = InstallFirmware {
        version,
        image: hash,
    };
    vm.ok("touch /etc/of-the-old-system");
    fill_storage(&mut vm, 1);
    server.say(Body::InstallFirmware(install.clone()));
    let refused = step(FirmwareStep::Unspecified);
    assert!(!refused.failure.is_empty());
    vm.ok("rm /filler-1 && [ ! -e /tmp/openwrt-mgmt/openwrt.bin ]");
    server.say(Body::FindFirmware(FindFirmware {}));
    server.wait_for_report(APPLY, |r| {
        r.firmware
            .as_ref()
            .is_some_and(|f| f.step() == FirmwareStep::Ready)
    });

    server.say(Body::InstallFirmware(install));
    vm.wait_for_exit();
    step(FirmwareStep::Installing);
    // Forgets what it said before.
    server.desire(apply(1, false), true);
    let mut vm = Vm::boot(None, &disk);
    let status = server.wait_for(APPLY, |_| true);
    assert_eq!((status.applied_revision, status.last_failure), (1, None));
    assert_eq!(status.agent_version, RELEASE);
    vm.ok("[ ! -e /etc/of-the-old-system ] && ! apk info -e openwrt-mgmt-agent");
    assert_eq!(vm.run(REMEMBER), before);
}

/// OpenWrt's build service, which only has one image: the one that the VM runs already, as if
/// it was newer.
fn serve_builds(vm: &mut Vm, images: &Path, report: &Report) -> (u16, String, String) {
    let release = vm.run(". /etc/openwrt_release; echo $DISTRIB_RELEASE");
    let (line, _) = release.lines().next().unwrap().rsplit_once('.').unwrap();
    let version = format!("{line}.99");
    let image = fs::read(images.join("combined.img.gz")).unwrap();
    let hash = ring::digest::digest(&ring::digest::SHA256, &image);
    let hash: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let build = "0f".repeat(32);
    // Libraries have the version of their interface at the end, but not there.
    let names = report.packages.iter().flat_map(|p| {
        let digits = |c: char| c.is_ascii_digit();
        [p.name.as_str(), p.name.trim_end_matches(digits)]
    });
    let index: Vec<String> = names.map(|n| format!("\"{n}\":\"1\"")).collect();
    let index = format!("{{{}}}", index.join(","));
    let answer = format!(
        r#"{{"status":200,"version_number":"{version}","target":"x86/64","bin_dir":"{build}",
        "default_packages":["busybox","another-tool"],"manifest":{index},"images":[
        {{"type":"combined-efi","filesystem":"squashfs","name":"efi.img.gz","sha256":"{build}"}},
        {{"type":"combined","filesystem":"squashfs","name":"bios.img.gz","sha256":"{hash}"}}]}}"#
    );
    let place = format!("/json/v1/releases/{version}");
    let builds = serve(HashMap::from([
        (
            "/json/v1/latest.json".into(),
            format!(r#"{{"latest":["99.1.0","{version}"]}}"#).into(),
        ),
        (format!("{place}/targets/x86/64/index.json"), "{}".into()),
        (format!("{place}/packages/x86_64-index.json"), index.into()),
        ("/api/v1/build".into(), answer.into()),
        (format!("/store/{build}/bios.img.gz"), image),
    ]));
    (builds, version, hash)
}

const ON_DISK: &str = "grep '^/dev/sdb /overlay ext4' /proc/mounts";

/// A router with its programs on a disk. Also returns what starts it again.
fn boot_from_disk(dir: &Path, server: &FakeServer) -> (Vm, impl Fn() -> Vm + use<>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let (flash, disk) = (dir.join("flash.img"), dir.join("disk.img"));
    fs::copy(images.join("combined.img"), &flash).unwrap();
    File::create(&disk).unwrap().set_len(DISK_SIZE).unwrap();
    let boot = move || Vm::boot_with(None, &[&flash, &disk]);
    let mut vm = boot();
    install(&mut vm, &root, server, RELEASE);
    vm.eventually("[ \"$(readlink /overlay/.fs_state)\" = 2 ]");
    vm.eventually("apk update && apk add block-mount e2fsprogs");
    // As OpenWrt's guide does it.
    vm.ok("mkfs.ext4 -F /dev/sdb && mkdir /tmp/disk && mount /dev/sdb /tmp/disk");
    vm.ok(
        "uci add fstab mount && uci set fstab.@mount[-1].target=/overlay \
         && uci set fstab.@mount[-1].uuid=$(block info /dev/sdb | sed 's/.* UUID=\"\\([^\"]*\\)\".*/\\1/') \
         && uci set fstab.@mount[-1].enabled=1 && uci commit fstab",
    );
    vm.ok("tar -C /overlay -cf - . | tar -C /tmp/disk -xf - && umount /tmp/disk && sync");
    vm.ok(&format!("! {ON_DISK}"));
    vm.ok("/etc/init.d/openwrt-mgmt enable; sync");
    drop(vm);

    let mut vm = boot();
    vm.ok(ON_DISK);
    vm.eventually("apk update && apk add terminfo");
    vm.ok("echo old >/usr/bin/of-the-old-system && echo old >/etc/of-the-old-system");
    (vm, boot)
}

/// The disk must not bring the old system back, and the router has to do without it until the
/// new one is there.
#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn upgrades_openwrt_with_programs_on_a_disk() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let server = FakeServer::start(HOST);
    let (mut vm, boot) = boot_from_disk(dir.path(), &server);
    server.desire(apply(1, false), true);
    server.wait_for(APPLY, |s| s.applied_revision == 1);
    let has = |r: &Report, name: &str| r.packages.iter().any(|p| p.name == name);
    let report = server.wait_for_report(APPLY, |r| has(r, "terminfo"));
    let (builds, version, image) = serve_builds(&mut vm, &images, &report);
    vm.ok(&format!(
        "uci set openwrt-mgmt.agent.builds=http://{HOST}:{builds} && uci commit openwrt-mgmt"
    ));
    vm.ok("/etc/init.d/openwrt-mgmt restart");
    let step = |step| {
        let report = server.wait_for_report(INSTALL, |r| {
            let firmware = r.firmware.clone().unwrap_or_default();
            firmware.step() == step || !firmware.failure.is_empty()
        });
        let firmware = report.firmware.unwrap();
        assert_eq!(firmware.failure, "");
        firmware
    };
    server.wait_for_report(APPLY, |r| r.firmware.clone().unwrap_or_default().step == 0);
    server.say(Body::FindFirmware(FindFirmware {}));
    let found = step(FirmwareStep::Ready);
    assert!(found.later.contains(&"terminfo".into()), "{found:?}");
    assert!(!found.later.contains(&"block-mount".into()), "{found:?}");
    vm.ok("[ -s /etc/openwrt-mgmt/fingerprint.key ]");
    let before = vm.run(REMEMBER);
    // An ad blocker on the disk answers all questions, and stays there.
    vm.ok("uci set dhcp.@dnsmasq[0].noresolv=1 && uci commit dhcp");
    vm.ok("uci add_list dhcp.@dnsmasq[0].server=127.0.0.1#5053 && uci commit dhcp");
    server.say(Body::InstallFirmware(InstallFirmware { version, image }));
    vm.wait_for_exit();

    // From flash, and the power is cut before the disk is ready.
    let mut vm = boot();
    vm.ok(&format!("! {ON_DISK}"));
    vm.ok("! ls /usr/bin/of-the-old-system /etc/of-the-old-system");
    drop(vm);
    let mut vm = boot();
    vm.ok("! ls /usr/bin/of-the-old-system");
    vm.wait_for_exit();

    let mut vm = boot();
    vm.ok(ON_DISK);
    vm.eventually("apk info -e terminfo && [ ! -e /etc/openwrt-mgmt/extroot ]");
    assert_eq!(vm.run(REMEMBER), before);
    vm.ok("! ls /usr/bin/of-the-old-system /etc/of-the-old-system");
    vm.ok("ls /overlay/openwrt-mgmt-before-*/upper/usr/bin/of-the-old-system");
    server.wait_for_report(APPLY, |r| {
        has(r, "terminfo") && r.firmware.clone().unwrap_or_default() == Default::default()
    });
    assert!(vm.run("uci get network.guest.ipaddr").contains("10.99.0.1"));
}

/// The new system has no way to the server without a program on the disk. The router must not
/// wait for someone to come.
#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn goes_back_to_its_disk_if_the_new_system_is_cut_off() {
    let images = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let server = FakeServer::start(HOST);
    let (mut vm, boot) = boot_from_disk(dir.path(), &server);
    // The agent has to run before there is a plan, or it takes the upgrade for a failed one.
    server.desire(apply(1, false), true);
    server.wait_for(APPLY, |s| s.applied_revision == 1);
    // Kept by hand, as the image of this test has no block-mount. A real one does.
    vm.ok("printf '/sbin/block\\n/lib/libblkid-tiny.so\\n' >>/etc/sysupgrade.conf");
    vm.ok("printf '#!/bin/sh\\nip addr add 10.0.2.15/24 dev eth1\\nip link set eth1 up\\nip route add default via 10.0.2.2\\n' >/usr/bin/dial && chmod +x /usr/bin/dial");
    vm.ok("printf '[ ! -x /usr/bin/dial ] || dial\\nexit 0\\n' >/etc/rc.local");
    let image = fs::read(images.join("combined.img.gz")).unwrap();
    vm.download("/tmp/new.img.gz", image);
    vm.ok("uci set network.wan.proto=none && uci -q delete network.wan6; uci commit network");
    // As the agent does it, from a version before this one.
    vm.ok("disk=$(uci show fstab | sed -n \"s/\\.enabled='1'$//p\" | tail -n 1) && uci set $disk.enabled=0 && uci commit fstab");
    vm.ok("echo '{\"from\":\"25.12.0\",\"section\":\"'$disk'\",\"packages\":[]}' >/etc/openwrt-mgmt/extroot");
    // Without room for the settings, it does not even begin.
    vm.ok("! OPENWRT_MGMT_FREE=2000 OPENWRT_MGMT_REQUIRED=1 sysupgrade /tmp/new.img.gz");
    vm.ok(ON_DISK);
    writeln!(
        vm.stdin,
        "OPENWRT_MGMT_FREE=60000 OPENWRT_MGMT_REQUIRED=1 sysupgrade /tmp/new.img.gz"
    )
    .unwrap();
    vm.wait_for_exit();

    let mut vm = boot();
    vm.ok(&format!("! {ON_DISK} && [ ! -e /usr/bin/dial ]"));
    vm.wait_for_exit_within(Duration::from_secs(900));

    let mut vm = boot();
    vm.ok(&format!("{ON_DISK} && [ -e /usr/bin/dial ]"));
    let report = server.wait_for_report(INSTALL, |r| {
        !r.firmware.clone().unwrap_or_default().failure.is_empty()
    });
    let failure = report.firmware.unwrap().failure;
    assert!(failure.contains("from its disk again"), "{failure}");
    vm.ok("[ ! -e /etc/openwrt-mgmt/extroot ]");
}

/// OpenWrt only knows WireGuard after a restart, which comes before the config is tried.
#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn restarts_for_wireguard() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk.img");
    fs::copy(images.join("combined.img"), &disk).unwrap();
    let server = FakeServer::start(HOST);
    let mut vm = Vm::boot(None, &disk);
    install(&mut vm, &root, &server, RELEASE);
    vm.eventually("[ \"$(readlink /overlay/.fs_state)\" = 2 ]");
    vm.ok("/etc/init.d/openwrt-mgmt restart");
    let report = server.wait_for_report(APPLY, |r| !r.packages.is_empty());

    let key = "8UoTVVI1ChP2XJ/RHhGF2DVYGMkcZeXlIeVxZ7bfr1o=";
    let settings = DeviceSettings {
        wireguard: Some(WireGuard {
            address: "10.9.0.1/24".into(),
            port: 51820,
            reaches_lan: true,
            reaches_internet: true,
            peers: vec![WireGuardPeer {
                name: "cabin".into(),
                public_key: key.into(),
                address: "10.9.0.2".into(),
                networks: vec!["192.168.7.0/24".into()],
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let tunnel = |revision| Apply {
        revision,
        packages: render::render(&Default::default(), &settings, &report, &[], 1).unwrap(),
        ..Default::default()
    };
    // Until then, a router does not restart for anyone.
    sleep(Duration::from_secs(310));
    server.desire(tunnel(1), true);
    vm.wait_for_exit();

    let mut vm = Vm::boot(None, &disk);
    server.wait_for(APPLY, |s| s.applied_revision == 1);
    vm.eventually("ifstatus mgv | grep '\"up\": true'");
    vm.ok(&format!("wg show mgv peers | grep -xF {key}"));
    vm.ok("[ \"$(wg show mgv listen-port)\" = 51820 ]");
    vm.ok("ip route | grep '^192.168.7.0/24 dev mgv'");
    vm.eventually("nft list chain inet fw4 input_wan | grep 'dport 51820'");
    vm.eventually("nft list chain inet fw4 forward_mgv | grep accept_to_lan");
    let own = |r: &Report| r.wireguard.clone().unwrap_or_default().public_key;
    let public = own(&server.wait_for_report(APPLY, |r| !own(r).is_empty()));
    vm.ok(&format!("wg show mgv public-key | grep -xF {public}"));
    // It made that key itself, and nothing on the router looks like an edit.
    vm.ok("wg pubkey </etc/openwrt-mgmt/wireguard.key | grep -xF \"$(wg show mgv public-key)\"");
    let now = server.wait_for_report(APPLY, |r| own(r) == public);
    assert!(now.local_changes.is_empty(), "{:?}", now.local_changes);
    server.desire(
        Apply {
            revision: 2,
            ..Default::default()
        },
        true,
    );
    server.wait_for(APPLY, |s| s.applied_revision == 2);
    vm.eventually("! ip link show mgv");
}

/// With simulated radios, but the real tools and drivers' interface: two access
/// points, and a third radio as a client of the first.
#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn measures_wifi() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk.img");
    fs::copy(images.join("rootfs.img"), &disk).unwrap();
    let file = File::options().write(true).open(&disk).unwrap();
    file.set_len(DISK_SIZE).unwrap();
    let server = FakeServer::start(HOST);
    let boot = || Vm::boot(Some(&images.join("kernel")), &disk);
    let mut vm = boot();
    vm.eventually("ifstatus wan | grep '\"up\": true'");
    vm.eventually("apk update && apk add kmod-mac80211-hwsim iw wpad-basic-mbedtls");
    vm.ok("echo mac80211_hwsim radios=3 > /etc/modules.d/mac80211-hwsim");
    vm.ok("rmmod mac80211_hwsim; insmod mac80211_hwsim radios=3");
    // OpenWrt does that for each new radio, in the background. It would put its defaults over
    // what comes next if it had looked before.
    vm.eventually("uci get wireless.default_radio2 && ! pgrep -f 'hotplug-call ieee80211'");
    for (radio, channel) in [(0, 1), (1, 6), (2, 1)] {
        for option in [
            // Without a country, they stay silent.
            format!("radio{radio}.country=CH"),
            format!("radio{radio}.band=2g"),
            format!("radio{radio}.htmode=HT20"),
            format!("radio{radio}.channel={channel}"),
            format!("default_radio{radio}.disabled=0"),
            format!("default_radio{radio}.encryption=none"),
            format!("default_radio{radio}.ssid='Café {}'", channel),
        ] {
            vm.ok(&format!("uci set wireless.{option}"));
        }
    }
    vm.ok("uci set wireless.default_radio2.mode=sta");
    vm.ok("uci delete wireless.default_radio2.network");
    vm.ok("uci commit wireless");
    install(&mut vm, &root, &server, RELEASE);
    // OpenWrt only notices new Wi-Fi packages when it starts.
    vm.eventually("[ \"$(readlink /overlay/.fs_state)\" = 2 ]");
    vm.run("poweroff");
    vm.process.wait().unwrap();
    let mut vm = boot();

    let has_client = |r: &Report| {
        let mut stations = r.access_points.iter().flat_map(|a| &a.stations);
        r.access_points.len() == 2 && stations.any(|s| s.signal_dbm < 0 && s.rx_bitrate > 0)
    };
    let report = server.wait_for_report(APPLY, has_client);
    let mut names: Vec<_> = report.access_points.iter().collect();
    names.sort_by_key(|a| a.channel);
    let names: Vec<_> = names.iter().map(|a| (a.ssid.as_str(), a.channel)).collect();
    assert_eq!(names, [("Café 1", 1), ("Café 6", 6)]);
    assert!(report.access_points.iter().all(|a| a.width_mhz == 20));
    assert!(
        report
            .access_points
            .iter()
            .all(|a| a.transmit_power_dbm > 0.0)
    );

    let channels = |radio: &str| {
        let mut all = report.radio_channels.iter();
        all.find(|c| c.radio == radio).expect("its channels")
    };
    for radio in ["radio0", "radio1"] {
        let found = channels(radio);
        assert_eq!((found.country.as_str(), &found.radar), ("CH", &vec![]));
        assert_eq!(found.channels, (1..=13).collect::<Vec<_>>());
    }

    // Each hears the other one.
    let found = server.scan(COMMAND);
    assert!(found.failed.is_empty(), "{found:?}");
    let mut heard: Vec<_> = found.networks.iter().collect();
    heard.sort_by_key(|n| n.frequency_mhz);
    let heard: Vec<_> = (heard.iter())
        .map(|n| (n.ssid.as_str(), n.frequency_mhz, n.encrypted))
        .collect();
    assert_eq!(heard, [("Café 1", 2412, false), ("Café 6", 2437, false)]);
    // And the client is still there, or back.
    // This driver only measures channels while it scans.
    let is_measured = |r: &Report| {
        let mut surveys = r.access_points.iter().filter_map(|a| a.survey);
        surveys.any(|s| s.noise_dbm == Some(-92) && s.active_ms > Some(0))
    };
    let report = server.wait_for_report(APPLY, |r| has_client(r) && is_measured(r));
    needs_little_memory(&mut vm);
    keeps_a_device_off_the_wifi(&mut vm, &server, &report);
    takes_a_password_from_one_person(&mut vm, &server, &report);
    puts_a_password_in_another_network(&mut vm, &server, &report);
}

/// What the real server makes of a Wi-Fi with several passwords, on the first radio. The
/// third one is a client that tries them.
fn takes_a_password_from_one_person(vm: &mut Vm, server: &FakeServer, report: &Report) {
    let mut router = report.clone();
    router.radios.retain(|r| r.name == "radio0");
    let other = |name: &str, password: &str, mac: &str| WifiPassword {
        name: name.into(),
        password: password.into(),
        mac: mac.into(),
        ..Default::default()
    };
    let site = SiteSettings {
        wifi: vec![Wifi {
            ssid: "Shared".into(),
            security: Security::Wpa2.into(),
            password: "the one of all".into(),
            bands: vec![Band::Band2g.into()],
            passwords: vec![
                other("Anna", "the one of Anna", ""),
                other("Printer", "the one of a printer", "02:00:00:00:00:99"),
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut site = render::check_site(site, &Default::default()).unwrap();
    let apply = |revision, site: &SiteSettings| Apply {
        revision,
        packages: render::render(site, &Default::default(), &router, &[], 1).unwrap(),
        ..Default::default()
    };
    server.desire(apply(3, &site), true);
    server.wait_for(APPLY, |s| s.applied_revision == 3);
    let find = |r: &Report| {
        let mut all = r.access_points.iter();
        all.find(|a| a.ssid == "Shared")
            .map(|a| a.interface.clone())
    };
    let interface = find(&server.wait_for_report(APPLY, |r| find(r).is_some())).unwrap();
    let joined = format!("iw dev {interface} station dump | grep 'authorized:.*yes'");
    vm.ok("uci set wireless.default_radio2.ssid=Shared");
    vm.ok("uci set wireless.default_radio2.encryption=psk2");
    let join = |vm: &mut Vm, password: &str| {
        vm.ok(&format!("uci set wireless.default_radio2.key='{password}'"));
        vm.ok("uci commit wireless && wifi up radio2");
    };
    join(vm, "the one of Anna");
    vm.eventually(&joined);

    site.wifi[0].passwords.remove(0);
    server.desire(apply(4, &site), true);
    server.wait_for(APPLY, |s| s.applied_revision == 4);
    vm.eventually(&format!("! {joined}"));
    // It keeps trying.
    sleep(Duration::from_secs(20));
    vm.ok(&format!("! {joined}"));
    // That is for another device.
    join(vm, "the one of a printer");
    sleep(Duration::from_secs(20));
    vm.ok(&format!("! {joined}"));
    join(vm, "the one of all");
    vm.eventually(&joined);
}

/// Changes the config of dnsmasq twice within a moment, which also happens when a router
/// starts, until OpenWrt ignores all further changes. Tries another moment each time.
const MISS_CHANGES: &str = r##"#!/bin/sh
cd /tmp && mkdir -p bin
if [ ! -f set.json ]; then
	printf '#!/bin/sh\n[ "$3" = set ] && echo "$4" >/tmp/set.json || exec /bin/ubus "$@"\n' >bin/ubus
	chmod +x bin/ubus
	PATH=/tmp/bin:$PATH /etc/init.d/dnsmasq reload
fi
cat >miss.uc <<'EOF'
import { connect } from "ubus";
import { glob, readfile, rename, writefile } from "fs";
const ubus = connect(), set = json(readfile("/tmp/set.json"));
const file = glob("/var/etc/dnsmasq.conf.*")[0], config = readfile(file);
const wait = (+readfile("/tmp/wait") || 10) % 150 + 5;
writefile("/tmp/wait", "" + wait);
function pid() {
	const all = ubus.call("service", "list", { name: "dnsmasq" });
	return values(all.dnsmasq.instances)[0].pid;
}
function change(text) {
	writefile("/tmp/config", config + text);
	system(`cp /tmp/config ${file}.1 && mv ${file}.1 ${file}`);
	ubus.call("service", "set", set);
}
change("# 1\n");
sleep(wait);
change("# 2\n");
sleep(1500);
const before = pid();
change("");
// At another moment, it is only late: `ujail` kills it after 5 seconds.
for (let i = 0; i < 7; i++) {
	sleep(1000);
	if (!before || before != pid())
		exit(1);
}
EOF
ucode miss.uc
"##;

/// A client and a device on the LAN, each with a network stack of its own, or the router would
/// answer itself.
fn puts_a_password_in_another_network(vm: &mut Vm, server: &FakeServer, report: &Report) {
    let inside = |command: &str| format!("ip netns exec phone {command}");
    let can = |c: &RadioChannels| c.radio == "radio0" && c.several_networks;
    assert!(report.radio_channels.iter().any(can));
    let mut router = report.clone();
    router.radios.retain(|r| r.name == "radio0");
    let cameras = Network {
        name: "Cameras".into(),
        vlan: 30,
        address: "10.0.30.1/24".into(),
        ..Default::default()
    };
    let site = SiteSettings {
        networks: vec![cameras],
        ..Default::default()
    };
    let site = render::check_site(site, &Default::default()).unwrap();
    let cameras = site.networks[0].id;
    let password = |name: &str, network| WifiPassword {
        name: name.into(),
        password: format!("the one of {name}"),
        network,
        ..Default::default()
    };
    let mut new = site.clone();
    new.wifi = vec![Wifi {
        ssid: "Split".into(),
        security: Security::Wpa2.into(),
        password: "the one of all".into(),
        bands: vec![Band::Band2g.into()],
        passwords: vec![password("Anna", None), password("Camera", Some(cameras))],
        ..Default::default()
    }];
    let mut site = render::check_site(new, &site).unwrap();
    let apply = |revision, site: &SiteSettings| Apply {
        revision,
        packages: render::render(site, &Default::default(), &router, &[], 1).unwrap(),
        ..Default::default()
    };
    vm.download("/tmp/miss", MISS_CHANGES.into());
    vm.eventually("sh /tmp/miss");
    server.desire(apply(5, &site), true);
    server.wait_for(APPLY, |s| s.applied_revision == 5);
    let split = |r: &Report| r.access_points.iter().find(|a| a.ssid == "Split").cloned();
    let ap = split(&server.wait_for_report(APPLY, |r| split(r).is_some())).unwrap();
    let main = ap.interface;
    let other = format!("{main}-mg1");
    let members = "ls /sys/class/net/*/brif/";
    vm.eventually(&format!(
        "ls /sys/class/net/br-mg{cameras}/brif | grep -x {other}"
    ));
    vm.ok(&format!("ls /sys/class/net/br-lan/brif | grep -x {main}"));

    vm.eventually("apk add ip-full kmod-veth");
    vm.ok("ip netns add tv && ip link add tv0 type veth peer name tv1");
    vm.ok("ip link set tv1 netns tv && ip link set tv0 master br-lan up");
    vm.ok("ip -n tv addr add 192.168.1.50/24 dev tv1 && ip -n tv link set tv1 up");
    vm.ok("ip -n tv route add default via 192.168.1.1");
    vm.ok("uci set wireless.radio2.disabled=1 && uci commit wireless && wifi down radio2");
    vm.ok("ip netns add phone");
    vm.eventually("iw phy phy2 set netns name phone");
    vm.ok("ip netns exec phone iw phy phy2 interface add phone type managed");
    let script = "[ \"$1\" = bound ] && ip addr add $ip/24 dev phone \
                  && ip route add default via $router\n";
    vm.download("/tmp/lease", format!("#!/bin/sh\n{script}").into_bytes());
    vm.ok("chmod +x /tmp/lease");
    // Only to find out that it does not answer.
    let reach = |address: &str| inside(&format!("ping -c 3 -w 10 {address}"));
    let address = inside("ip addr show phone");
    let lease = inside("udhcpc -i phone -n -q -s /tmp/lease");

    join_split(vm, "the one of Camera");
    vm.eventually(&is_on(&other));
    vm.eventually("logread | grep 'dnsmasq missed a change'");
    vm.eventually(&format!("{lease}; {address} | grep 10.0.30."));
    vm.ok(&reach("10.0.2.2"));
    for lan in ["192.168.1.1", "192.168.1.50"] {
        vm.ok(&format!("! {}", reach(lan)));
    }
    // Also not without the router in between.
    vm.ok(&inside("ip addr add 192.168.1.77/24 dev phone"));
    vm.ok(&format!("! {}", reach("192.168.1.50")));
    // The portal knows that it is on this Wi-Fi, and where.
    let report = server.wait_for_report(APPLY, |r| {
        split(r).is_some_and(|a| a.stations.iter().any(|s| s.interface == other))
    });
    assert_eq!(split(&report).unwrap().stations.len(), 1);

    // The others are where they were.
    leads_nowhere_else(vm, &main, &other);
    let both = site.clone();
    join_split(vm, "the one of Anna");
    vm.eventually(&is_on(&main));
    vm.ok(&inside("ip addr add 192.168.1.77/24 dev phone"));
    vm.eventually(&reach("192.168.1.50"));
    // Until that changes, without anyone joining again.
    site.wifi[0].passwords[0].network = Some(cameras);
    server.desire(apply(6, &site), true);
    server.wait_for(APPLY, |s| s.applied_revision == 6);
    vm.eventually(&is_on(&other));
    vm.ok(&format!("! {}", is_on(&main)));
    vm.ok(&format!("! {}", reach("192.168.1.50")));

    // And back.
    site.wifi[0].passwords[0].network = None;
    site.wifi[0].passwords.pop();
    server.desire(apply(7, &site), true);
    server.wait_for(APPLY, |s| s.applied_revision == 7);
    vm.eventually(&is_on(&main));
    vm.eventually(&reach("192.168.1.50"));
    vm.ok(&format!("! {members} | grep {other}"));

    // Interfaces are called by position, so the second one gets the name of the first.
    let mut two = both.clone();
    two.networks.push(Network {
        name: "Toys".into(),
        vlan: 31,
        address: "10.0.31.1/24".into(),
        ..Default::default()
    });
    let mut two = render::check_site(two, &both).unwrap();
    let toys = two.networks[1].id;
    two.wifi[0].passwords.push(password("Toy", Some(toys)));
    let two = render::check_site(two.clone(), &two).unwrap();
    let mut one = two.clone();
    one.wifi[0].passwords.retain(|p| p.name != "Camera");
    let second = format!("{main}-mg2");
    let is_in = |interface: &str, network| {
        format!("ls /sys/class/net/br-mg{network}/brif | grep -x {interface}")
    };
    let leaves_the_second = |vm: &mut Vm, revision| {
        server.desire(apply(revision, &two), true);
        server.wait_for(APPLY, |s| s.applied_revision == revision);
        vm.eventually(&is_in(&other, cameras));
        vm.eventually(&is_in(&second, toys));
        join_split(vm, "the one of Toy");
        vm.eventually(&is_on(&second));
        vm.ok(&format!("! {} && ! {}", is_on(&main), is_on(&other)));

        // It joins again by itself.
        server.desire(apply(revision + 1, &one), true);
        server.wait_for(APPLY, |s| s.applied_revision == revision + 1);
        vm.eventually(&is_in(&other, toys));
        vm.ok(&format!("! {}", is_in(&other, cameras)));
        vm.ok(&format!("! ls /sys/class/net/{second}"));
        vm.eventually(&is_on(&other));
        vm.ok(&format!("! {}", is_on(&main)));
        vm.eventually(&format!("{lease}; {address} | grep 10.0.31."));
        vm.ok(&format!("! {address} | grep 10.0.30."));
        vm.ok("ip -n phone addr add 192.168.1.77/24 dev phone");
        vm.ok(&format!("! {}", reach("192.168.1.50")));
        join_split(vm, "the one of Camera");
        for _ in 0..10 {
            sleep(Duration::from_secs(1));
            vm.ok(&format!("! {} && ! {}", is_on(&main), is_on(&other)));
        }
    };
    leaves_the_second(vm, 8);

    // The full hostapd can also make bridges for these interfaces.
    vm.eventually("apk update && apk add wpad-mbedtls '!wpad-basic-mbedtls'");
    vm.ok("/etc/init.d/wpad restart; wifi up");
    // From what servers sent before, where that happens.
    let mut old = apply(10, &both);
    for section in old.packages.iter_mut().flat_map(|p| &mut p.sections) {
        section.options.retain(|o| o.name != "dynamic_vlan");
    }
    server.desire(old, true);
    server.wait_for(APPLY, |s| s.applied_revision == 10);
    server.desire(apply(11, &both), true);
    server.wait_for(APPLY, |s| s.applied_revision == 11);
    vm.eventually(&is_in(&other, cameras));
    leads_nowhere_else(vm, &main, &other);
    leaves_the_second(vm, 12);
    vm.ok("! ls /sys/class/net/brvlan*/brif/*");
}

fn is_on(interface: &str) -> String {
    format!("iw dev {interface} station dump | grep 'authorized:.*yes'")
}

fn join_split(vm: &mut Vm, password: &str) {
    let network = format!("network={{\nssid=\"Split\"\npsk=\"{password}\"\n}}\n");
    vm.download("/tmp/phone.conf", network.into_bytes());
    vm.run("kill $(cat /tmp/phone.pid)");
    vm.eventually("! ls /tmp/phone.pid");
    vm.ok("ip -n phone addr flush dev phone");
    vm.ok("ip netns exec phone wpa_supplicant -B -P /tmp/phone.pid -i phone -c /tmp/phone.conf");
}

/// Each password leads to its network and no other, also after one for another network, and
/// one that nobody has leads nowhere.
fn leads_nowhere_else(vm: &mut Vm, main: &str, other: &str) {
    let reach = |address: &str| format!("ip netns exec phone ping -c 3 -w 10 {address}");
    for (password, is_other) in [
        ("the one of all", false),
        ("the one of Camera", true),
        ("the one of Anna", false),
        ("the one of Camera", true),
        ("the one of all", false),
    ] {
        let (on, off) = match is_other {
            true => (other, main),
            false => (main, other),
        };
        join_split(vm, password);
        vm.eventually(&is_on(on));
        vm.ok(&format!("! {}", is_on(off)));
        if is_other {
            vm.eventually(
                "ip netns exec phone udhcpc -i phone -n -q -s /tmp/lease; \
                 ip -n phone addr show phone | grep 10.0.30.",
            );
        }
        // As if it was in the LAN.
        vm.ok("ip -n phone addr add 192.168.1.77/24 dev phone");
        match is_other {
            true => vm.ok(&format!("! {}", reach("192.168.1.50"))),
            false => vm.eventually(&reach("192.168.1.50")),
        }
    }
    join_split(vm, "the one of nobody");
    for _ in 0..10 {
        sleep(Duration::from_secs(1));
        vm.ok(&format!("! {} && ! {}", is_on(main), is_on(other)));
    }
}

fn keeps_a_device_off_the_wifi(vm: &mut Vm, server: &FakeServer, report: &Report) {
    let mut on_air = report.access_points.iter();
    let ap = on_air.find(|a| !a.stations.is_empty()).unwrap();
    let mac = ap.stations[0].mac.clone();
    vm.ok("logger -t test asked");
    server.say(Body::DisconnectClient(DisconnectClient {
        mac: mac.clone(),
    }));
    vm.eventually(&format!(
        "logread | awk '/test: asked/ {{ asked = 1 }} asked && /AP-STA-DISCONNECTED {mac}/ {{ gone = 1 }} END {{ exit !gone }}'"
    ));

    let block = |revision, macs: &[&str]| {
        let sections = ["default_radio0", "default_radio1"].map(|name| {
            let mut wifi = section("wifi-iface", name, &[("macfilter", "deny")]);
            wifi.patch = true;
            let values = macs.iter().map(|m| m.to_string()).collect();
            wifi.options.push(UciOption {
                name: "maclist".into(),
                value: Some(Value::List(StringList { values })),
                ..Default::default()
            });
            wifi
        });
        Apply {
            revision,
            packages: vec![Package {
                name: "wireless".into(),
                sections: sections.into(),
            }],
            ..Default::default()
        }
    };
    let someone = "02:00:00:00:00:99";
    server.desire(block(1, &[someone]), true);
    server.wait_for(APPLY, |s| s.applied_revision == 1);
    vm.eventually(&format!("cat /var/run/hostapd-*.maclist | grep {someone}"));
    server.wait_for_report(APPLY, |r| {
        r.access_points.iter().any(|a| !a.stations.is_empty())
    });
    // Now only the file with the list changes, which hostapd has to notice.
    server.desire(block(2, &[someone, &mac]), true);
    server.wait_for(APPLY, |s| s.applied_revision == 2);
    server.wait_for_report(APPLY, |r| {
        r.access_points.len() == 2 && r.access_points.iter().all(|a| a.stations.is_empty())
    });
    // It keeps trying.
    sleep(Duration::from_secs(20));
    vm.ok(&format!(
        "! iw dev {} station dump | grep {mac}",
        ap.interface
    ));
}

/// OpenWrt before 25.12 has another package manager, and the agent only watches it.
#[test]
#[ignore = "needs QEMU and an image, use `mise run e2e`"]
fn watches_older_versions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let images = root.join(".cache/openwrt");
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk.img");
    fs::copy(images.join("rootfs-opkg.img"), &disk).unwrap();
    let file = File::options().write(true).open(&disk).unwrap();
    file.set_len(DISK_SIZE).unwrap();
    let boot = || Vm::boot(Some(&images.join("kernel-opkg")), &disk);
    let has = |v: &str| format!("opkg list-installed | grep -x 'openwrt-mgmt-agent - {v}-r1'");
    let settled = "! ls /etc/openwrt-mgmt/fallback.*";

    let server = FakeServer::start(HOST);
    let mut vm = boot();
    vm.download("/etc/mgmt-ca.pem", server.ca_pem.clone().into_bytes());
    vm.ok("grep \"DISTRIB_ARCH='x86_64'\" /etc/openwrt_release");
    let first = fs::read(root.join("target/dist").join(ipk(RELEASE))).unwrap();
    vm.download("/tmp/agent.ipk", first);
    vm.ok("opkg install /tmp/agent.ipk");
    configure(&mut vm, &root, &server, RELEASE);
    vm.eventually("[ \"$(readlink /overlay/.fs_state)\" = 2 ]");
    vm.run("sync; poweroff");
    vm.process.wait().unwrap();

    // It starts on its own.
    let mut vm = boot();
    server.wait_for(APPLY, |s| s.agent_version == RELEASE);
    let report = server.wait_for_report(APPLY, |r| {
        let mut packages = r.packages.iter();
        packages.any(|p| p.name == "openwrt-mgmt-agent" && p.version == format!("{RELEASE}-r1"))
    });
    assert!(report.limits.unwrap().only_monitor);
    assert_eq!(report.lan_device, "br-lan");
    let network = vm.run("cat /etc/config/network");
    server.desire(apply(1, false), true);
    server.wait_for(APPLY, |s| {
        (s.last_failure.as_ref()).is_some_and(|f| f.reason.contains("only allows monitoring"))
    });
    assert_eq!(vm.run("cat /etc/config/network"), network);

    // It goes back if the power is cut before a new one has shown that it works.
    let settings = vm.run("cat /etc/config/openwrt-mgmt");
    server.upgrade("99.0.0");
    vm.eventually(&has(ROLLING));
    vm.ok("ls /etc/openwrt-mgmt/fallback.ipk && sync");
    drop(vm);
    let mut vm = boot();
    vm.eventually(&format!("{} && {settled}", has(RELEASE)));
    server.wait_for(APPLY, |s| s.agent_version == RELEASE);
    server.wait_for_report(APPLY, |r| r.upgrade_failure.is_some());

    // It updates itself, and keeps its settings.
    server.upgrade(ROLLING);
    vm.eventually(&format!("{} && {settled}", has(ROLLING)));
    server.wait_for(APPLY, |s| s.agent_version == ROLLING);
    assert_eq!(vm.run("cat /etc/config/openwrt-mgmt"), settings);
    vm.ok("! ls /etc/config/*-opkg && [ ! -f /etc/openwrt-mgmt/upgrade-failed ]");
    vm.ok("ls /etc/rc.d/S99openwrt-mgmt /etc/rc.d/S11openwrt-mgmt-recover");
}

fn ipk(version: &str) -> String {
    format!("openwrt-mgmt-agent-{version}-r1-x86_64.ipk")
}

fn install(vm: &mut Vm, root: &Path, server: &FakeServer, version: &str) {
    // The first boot formats the overlay, and the network is up long after the prompt.
    vm.download("/etc/mgmt-ca.pem", server.ca_pem.clone().into_bytes());
    // Where the README sends people to pick a package.
    vm.ok("grep -x x86_64 /etc/apk/arch");
    vm.add_package(package(root, version, 1));
    configure(vm, root, server, version);
}

fn configure(vm: &mut Vm, root: &Path, server: &FakeServer, version: &str) {
    vm.ok("uci set openwrt-mgmt.agent.enabled=1");
    vm.ok("uci set openwrt-mgmt.agent.ca=/etc/mgmt-ca.pem");
    vm.ok(&format!(
        "uci set openwrt-mgmt.agent.url=wss://{HOST}:{}/",
        server.port
    ));
    vm.ok(&format!(
        "uci set openwrt-mgmt.agent.releases=http://{HOST}:{}",
        serve_releases(root, version)
    ));
    vm.ok("uci commit openwrt-mgmt");
}

/// What `mise run e2e` built, or downloaded.
fn package(root: &Path, version: &str, release: u32) -> Vec<u8> {
    let dir = match version {
        RELEASE | ROLLING => "target/dist",
        _ => ".cache/openwrt",
    };
    let name = format!("openwrt-mgmt-agent-{version}-r{release}-x86_64.apk");
    fs::read(root.join(dir).join(name)).unwrap()
}

/// The version a router has, this build, the next one, and one that contains the
/// wrong agent. This build and the next one come with a Tailscale.
fn serve_releases(root: &Path, old: &str) -> u16 {
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    let mut publish = |dir: &str, sums: &str, name: String, content: Vec<u8>| {
        let hash = ring::digest::digest(&ring::digest::SHA256, &content);
        let hash: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let list = files.entry(format!("/{dir}/{sums}")).or_default();
        list.extend(format!("{hash}  {name}\n").into_bytes());
        files.insert(format!("/{dir}/{name}"), content);
    };
    for (dir, sums, version, content) in [
        (&*format!("v{old}"), "SHA256SUMS", old, old),
        (&*format!("v{RELEASE}"), "SHA256SUMS", RELEASE, RELEASE),
        ("rolling", "SHA256SUMS-98.0.0.1", ROLLING, ROLLING),
        ("v99.0.0", "SHA256SUMS", "99.0.0", ROLLING),
    ] {
        let name = format!("openwrt-mgmt-agent-{version}-r1-x86_64.apk");
        publish(dir, sums, name, package(root, content, 1));
        // Only this build has these.
        if let Ok(content) = fs::read(root.join("target/dist").join(ipk(content))) {
            publish(dir, sums, ipk(version), content);
        }
    }
    let image = |version: &str| format!("openwrt-mgmt-tailscale-{version}-r1-x86_64.img");
    let mut content = fs::read(root.join("target/dist").join(image(RELEASE))).unwrap();
    let dir = format!("v{RELEASE}");
    publish(&dir, "SHA256SUMS", image(RELEASE), content.clone());
    // Another file, although nothing reads what comes after the end of the image.
    content.extend([0; 4096]);
    publish("rolling", "SHA256SUMS-98.0.0.1", image(ROLLING), content);
    serve(files)
}

fn serve_file(body: Vec<u8>) -> u16 {
    serve(HashMap::from([("/".into(), body)]))
}

/// Answers HTTP requests with the file at that path.
fn serve(files: HashMap<String, Vec<u8>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    spawn(move || {
        for tcp in listener.incoming().flatten() {
            // The guest retries if this fails.
            let _ = answer(tcp, &files);
        }
    });
    port
}

fn answer(mut tcp: TcpStream, files: &HashMap<String, Vec<u8>>) -> std::io::Result<()> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        tcp.read_exact(&mut byte)?;
        request.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&request).into_owned();
    let path = text.split(' ').nth(1).unwrap_or_default();
    let Some(body) = files.get(path) else {
        return write!(tcp, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    };
    write!(tcp, "HTTP/1.1 200 OK\r\n")?;
    write!(tcp, "Content-Length: {}\r\n", body.len())?;
    write!(tcp, "Connection: close\r\n\r\n")?;
    tcp.write_all(body)?;
    // Closing before the guest has read everything would reset the connection.
    tcp.shutdown(Shutdown::Write)?;
    tcp.read_to_end(&mut request).map(drop)
}

/// A router with a root shell on its serial console. Dropping it cuts the power.
struct Vm {
    process: Child,
    stdin: ChildStdin,
    console: Arc<Mutex<String>>,
}

impl Vm {
    /// Without a kernel, the disk has to have a boot loader.
    fn boot(kernel: Option<&Path>, disk: &Path) -> Self {
        Self::boot_with(kernel, &[disk])
    }

    fn boot_with(kernel: Option<&Path>, disks: &[&Path]) -> Self {
        let mut command = Command::new("qemu-system-x86_64");
        if let Some(kernel) = kernel {
            let arguments = "root=/dev/sda console=ttyS0 loglevel=1";
            command.arg("-kernel").arg(kernel);
            command.args(["-append", arguments]);
        }
        let mut process = command
            // KVM if the host has it.
            .args(["-accel", "kvm", "-accel", "tcg"])
            .args(["-m", "256", "-nographic", "-vga", "none"])
            .arg("-no-reboot")
            .args(disks.iter().flat_map(|disk| {
                let drive = format!("file={},format=raw", disk.display());
                ["-drive".to_string(), drive]
            }))
            // eth0 is LAN and isolated, eth1 is WAN.
            .args(["-nic", "user,model=e1000,restrict=on"])
            .args(["-nic", "user,model=e1000"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("QEMU is not installed");
        let mut stdout = process.stdout.take().unwrap();
        let console = Arc::new(Mutex::new(String::new()));
        let log = console.clone();
        // For debugging: target/e2e.log.
        let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("../e2e.log");
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(file)
            .unwrap();
        spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = stdout.read(&mut buffer) {
                let text = String::from_utf8_lossy(&buffer[..n]).replace('\r', "");
                let _ = file.write_all(text.as_bytes());
                log.lock().unwrap().push_str(&text);
            }
        });
        let mut vm = Self {
            stdin: process.stdin.take().unwrap(),
            process,
            console,
        };
        vm.expect("Please press Enter to activate this console", BOOT);
        // It may not listen yet when it says that.
        let deadline = Instant::now() + COMMAND;
        while !vm.console.lock().unwrap().contains("root@") {
            assert!(Instant::now() < deadline, "there is no shell");
            vm.stdin.write_all(b"\n").unwrap();
            sleep(Duration::from_secs(1));
        }
        // Input typed while the shell starts can get lost, so repeat until it answers.
        // Without quotes: if only one of two arrives, the shell never gets out of it.
        let deadline = Instant::now() + COMMAND;
        while !vm.console.lock().unwrap().contains("@@READY") {
            assert!(Instant::now() < deadline, "the shell does not answer");
            writeln!(vm.stdin, "\ndmesg -n 1; echo @@\\READY").unwrap();
            sleep(Duration::from_secs(1));
        }
        vm
    }

    /// Returns everything up to `pattern` and forgets it.
    fn expect(&mut self, pattern: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let mut console = self.console.lock().unwrap();
            if let Some(at) = console.find(pattern) {
                let before = console[..at].to_string();
                console.drain(..at + pattern.len());
                return before;
            }
            let seen = console.clone();
            drop(console);
            assert!(Instant::now() < deadline, "no '{pattern}' in:\n{seen}");
            sleep(Duration::from_millis(50));
        }
    }

    /// Runs a shell command and returns its output, followed by `exit=N`.
    fn run(&mut self, command: &str) -> String {
        // Quotes keep the echoed command line from matching.
        writeln!(
            self.stdin,
            "echo '@@'START; {command}; echo exit=$? '@@'END"
        )
        .unwrap();
        self.expect("@@START\n", COMMAND);
        self.expect(" @@END", COMMAND)
    }

    fn download(&mut self, path: &str, content: Vec<u8>) {
        let port = serve_file(content);
        self.eventually(&format!("wget -qO {path} http://{HOST}:{port}/"));
    }

    /// Installs the agent, or upgrades it.
    fn add_package(&mut self, package: Vec<u8>) {
        self.download("/tmp/agent.apk", package);
        self.ok("apk add --allow-untrusted /tmp/agent.apk");
    }

    /// The router restarts, or was turned off.
    fn wait_for_exit(&mut self) {
        self.wait_for_exit_within(BOOT);
    }

    fn wait_for_exit_within(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.process.try_wait().unwrap().is_none() {
            let seen = self.console.lock().unwrap().clone();
            assert!(Instant::now() < deadline, "it still runs:\n{seen}");
            sleep(Duration::from_millis(100));
        }
    }

    fn wait_until_wan_is_cut(&mut self) {
        let deadline = Instant::now() + COMMAND;
        while !self.run("uci get network.wan.proto").contains("none") {
            assert!(Instant::now() < deadline, "the config never went live");
        }
    }

    fn ok(&mut self, command: &str) {
        let output = self.run(command);
        assert!(output.ends_with("exit=0"), "{command}: {output}");
    }

    /// Retries until the command succeeds.
    fn eventually(&mut self, command: &str) {
        let deadline = Instant::now() + BOOT;
        loop {
            let output = self.run(command);
            if output.ends_with("exit=0") {
                return;
            }
            assert!(Instant::now() < deadline, "{command}: {output}");
            sleep(Duration::from_secs(1));
        }
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // Ends up in the console log. In lines of their own, as the console cuts long ones.
            for command in [
                "logread -e openwrt-mgmt; ifstatus wan",
                "logread | tail -n 150; ip addr; iw dev; ls /sys/class/net/*/brif",
                "cat /var/etc/dnsmasq.conf*; head /var/run/*.dhcp; nft list ruleset",
            ] {
                let _ = writeln!(self.stdin, "{command}");
            }
            sleep(Duration::from_secs(10));
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
