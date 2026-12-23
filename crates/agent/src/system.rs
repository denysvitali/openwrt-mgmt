//! The state of the system and its network, mostly as ubus tells it.

use crate::report::{MAX_ENTRIES, first_number, read, run};
use crate::store::Store;
use openwrt_mgmt_proto::policy;
use openwrt_mgmt_proto::v1::{
    InstalledPackage, Interface, Neighbor, NetworkDevice, Package, Report, Service, System,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;

/// Wi-Fi is reported on its own.
const CONFIG: [&str; 4] = ["network", "firewall", "dhcp", "system"];

pub fn collect(store: &Store, report: &mut Report) {
    for name in CONFIG {
        let Ok(document) = store.read(name) else {
            continue;
        };
        let sections = document.sections().take(MAX_ENTRIES).map(|(id, section)| {
            let mut section = crate::report::to_pb(id, section);
            policy::redact(name, &mut section);
            section
        });
        report.config.push(Package {
            name: name.into(),
            sections: sections.collect(),
        });
    }
    report.system = Some(system(
        &ubus("system", "board"),
        &ubus("system", "info"),
        &read("/proc/meminfo"),
    ));
    report.interfaces = interfaces(&ubus("network.interface", "dump"));
    report.devices = devices(&ubus("network.device", "status"));
    report.neighbors = neighbors(&read("/proc/net/arp"));
    report.services = services(&ubus("service", "list"));
    report.packages = packages(&read("/lib/apk/db/installed"));
}

fn ubus(object: &str, method: &str) -> Value {
    serde_json::from_str(&run("ubus", &["call", object, method])).unwrap_or_default()
}

pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().into()
}

pub fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or_default()
}

fn system(board: &Value, info: &Value, meminfo: &str) -> System {
    let sysctl =
        |name: &str| first_number(&read(&format!("/proc/sys/net/netfilter/{name}"))) as u32;
    let memory = |key: &str| {
        let line = meminfo.lines().find_map(|l| l.strip_prefix(key));
        first_number(line.unwrap_or_default()) as u64 * 1024
    };
    System {
        kernel: text(&board["kernel"]),
        processor: text(&board["system"]),
        board: text(&board["board_name"]),
        time: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_secs() as i64),
        uptime_secs: first_number(&read("/proc/uptime")) as u64,
        load: (read("/proc/loadavg").split(' ').take(3))
            .filter_map(|n| n.parse().ok())
            .collect(),
        memory_total: memory("MemTotal:"),
        memory_available: memory("MemAvailable:"),
        storage_total: number(&info["root"]["total"]) * 1024,
        storage_available: number(&info["root"]["avail"]) * 1024,
        connections: sysctl("nf_conntrack_count"),
        max_connections: sysctl("nf_conntrack_max"),
    }
}

/// What can still be stored on flash, in bytes.
pub fn free_storage() -> u64 {
    number(&ubus("system", "info")["root"]["avail"]) * 1024
}

fn interfaces(dump: &Value) -> Vec<Interface> {
    let network = |a: &Value| format!("{}/{}", text(&a["address"]), number(&a["mask"]));
    let interface = |i: &Value| {
        let delegated = items(&i["ipv6-prefix-assignment"]).map(|p| &p["local-address"]);
        let addresses = (items(&i["ipv4-address"]).chain(items(&i["ipv6-address"])))
            .chain(delegated.filter(|a| a.is_object()));
        let defaults = items(&i["route"]).filter(|r| r["mask"].as_u64() == Some(0));
        let device = match text(&i["l3_device"]) {
            device if device.is_empty() => text(&i["device"]),
            device => device,
        };
        Interface {
            name: text(&i["interface"]),
            proto: text(&i["proto"]),
            device,
            up: i["up"] == true,
            uptime_secs: number(&i["uptime"]),
            addresses: addresses.map(network).collect(),
            gateways: defaults.map(|r| text(&r["nexthop"])).collect(),
            dns: items(&i["dns-server"]).map(text).collect(),
            errors: items(&i["errors"]).map(|e| text(&e["code"])).collect(),
        }
    };
    let all = items(&dump["interface"]).filter(|i| i["interface"] != "loopback");
    all.map(interface).take(64).collect()
}

fn devices(status: &Value) -> Vec<NetworkDevice> {
    let device = |(name, d): (&String, &Value)| {
        // For example 1000F, or -1F without a link.
        let speed = text(&d["speed"]);
        NetworkDevice {
            name: name.clone(),
            r#type: text(&d["type"]),
            up: d["up"] == true,
            carrier: d["carrier"] == true,
            speed: (speed.trim_end_matches(['F', 'H']).parse()).unwrap_or_default(),
            half_duplex: speed.ends_with('H'),
            mac: text(&d["macaddr"]),
            mtu: number(&d["mtu"]) as u32,
            members: items(&d["bridge-members"]).map(text).collect(),
            rx_bytes: number(&d["statistics"]["rx_bytes"]),
            tx_bytes: number(&d["statistics"]["tx_bytes"]),
        }
    };
    let all = status.as_object().into_iter().flatten();
    all.filter(|(name, _)| *name != "lo")
        .map(device)
        .take(64)
        .collect()
}

/// Lines of `<ip> <hardware type> <flags> <mac> <mask> <device>`, after a header.
fn neighbors(arp: &str) -> Vec<Neighbor> {
    let neighbor = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [ip, _, flags, mac, _, device] = fields[..] else {
            return None;
        };
        // Without an answer, there is no address.
        (flags != "0x0").then(|| Neighbor {
            ip: ip.into(),
            mac: mac.into(),
            device: device.into(),
        })
    };
    let lines = arp.lines().skip(1);
    lines.filter_map(neighbor).take(MAX_ENTRIES).collect()
}

fn services(list: &Value) -> Vec<Service> {
    let names = |dir: &str| -> BTreeSet<String> {
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        entries
            .filter_map(|e| e.file_name().into_string().ok())
            .collect()
    };
    // S20network and K90network.
    let enabled: BTreeSet<String> = (names("/etc/rc.d").iter())
        .filter_map(|n| {
            Some(
                n.strip_prefix('S')?
                    .trim_start_matches(char::is_numeric)
                    .into(),
            )
        })
        .collect();
    let service = |name: String| {
        let mut instances = (list[&name]["instances"].as_object().into_iter()).flatten();
        Service {
            enabled: enabled.contains(&name),
            running: instances.any(|(_, i)| i["running"] == true),
            name,
        }
    };
    let all = names("/etc/init.d").into_iter();
    all.take(200).map(service).collect()
}

/// Entries with lines such as `P:name` and `V:version`, separated by empty lines.
fn packages(database: &str) -> Vec<InstalledPackage> {
    let mut found: Vec<InstalledPackage> = Vec::new();
    let mut name = "";
    for line in database.lines() {
        if let Some(value) = line.strip_prefix("P:") {
            name = value;
        } else if let Some(value) = line.strip_prefix("V:") {
            found.push(InstalledPackage {
                name: name.into(),
                version: value.into(),
            });
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found.truncate(1000);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_network() {
        let found = interfaces(&json!({ "interface": [
            { "interface": "loopback" },
            {
                "interface": "wan", "up": true, "uptime": 42, "proto": "pppoe",
                "l3_device": "pppoe-wan", "device": "eth1",
                "ipv4-address": [{ "address": "203.0.113.5", "mask": 32 }],
                "ipv6-prefix-assignment": [
                    { "address": "fd00::", "mask": 60, "local-address": { "address": "fd00::1", "mask": 60 } }
                ],
                "route": [{ "target": "0.0.0.0", "mask": 0, "nexthop": "203.0.113.1" }],
                "dns-server": ["192.0.2.1"],
                "errors": [{ "subsystem": "ppp", "code": "AUTH_FAILED" }]
            }
        ] }));
        assert_eq!(found.len(), 1);
        let wan = &found[0];
        assert_eq!(wan.device, "pppoe-wan");
        assert_eq!(wan.addresses, ["203.0.113.5/32", "fd00::1/60"]);
        assert_eq!(wan.gateways, ["203.0.113.1"]);
        assert_eq!(wan.errors, ["AUTH_FAILED"]);

        let found = devices(&json!({
            "br-lan": { "type": "bridge", "up": true, "bridge-members": ["lan1"] },
            "lan1": { "up": true, "carrier": true, "speed": "100H", "statistics": { "rx_bytes": 7 } },
            "lan2": { "up": true, "carrier": false, "speed": "-1F" }
        }));
        assert_eq!(found[0].members, ["lan1"]);
        assert_eq!((found[1].speed, found[1].half_duplex), (100, true));
        assert_eq!((found[1].rx_bytes, found[2].speed), (7, 0));
        // Without ubus.
        assert!(interfaces(&Value::Null).is_empty() && devices(&Value::Null).is_empty());
    }

    #[test]
    fn reads_neighbors_and_packages() {
        let found = neighbors(
            "IP address HW type Flags HW address Mask Device\n192.168.1.5 0x1 0x2 02:00:00:00:00:01 * br-lan\n192.168.1.6 0x1 0x0 00:00:00:00:00:00 * br-lan\n",
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].device, "br-lan");
        let found = packages("C:x\nP:tailscale\nV:1.2-r1\nF:usr\n\nP:busybox\nV:3\n");
        assert_eq!(
            (found[0].name.as_str(), found[1].version.as_str()),
            ("busybox", "1.2-r1")
        );
    }
}
