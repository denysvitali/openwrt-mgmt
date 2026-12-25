//! The state of the system and its network, mostly as ubus tells it.

use crate::luci;
use crate::report::{MAX_ENTRIES, first_number, read, run};
use crate::store::Store;
use openwrt_mgmt_proto::policy;
use openwrt_mgmt_proto::v1::{
    InstalledPackage, Interface, Neighbor, NetworkDevice, Package, Report, Service, System,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirEntry, File};
use std::io::Read;
use std::path::Path;

/// Wi-Fi is reported on its own.
const CONFIG: [&str; 6] = ["network", "firewall", "dhcp", "system", "uhttpd", "sqm"];

pub fn collect(store: &Store, report: &mut Report) {
    for name in CONFIG {
        let Ok(document) = store.read(name) else {
            continue;
        };
        let sections = document.sections().take(MAX_ENTRIES).map(|(id, section)| {
            let mut section = crate::report::to_pb(store, id, section);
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
    locate(&mut report.neighbors, &bridges(Path::new("/sys/class/net")));
    let running = ubus("service", "list");
    report.services = services(&running);
    report.https = luci::https(store, &running).into();
    report.packages = match has_opkg() {
        true => packages(&read("/usr/lib/opkg/status"), "Package: ", "Version: "),
        false => packages(&read("/lib/apk/db/installed"), "P:", "V:"),
    };
}

/// OpenWrt before 25.12, and what vendors build on it. The agent only watches these.
pub fn has_opkg() -> bool {
    // Settings of the old system may survive an upgrade, programs do not.
    Path::new("/bin/opkg").exists() && !Path::new("/etc/apk/arch").exists()
}

pub fn ubus(object: &str, method: &str) -> Value {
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
        memory_total: memory(meminfo, TOTAL),
        memory_available: memory(meminfo, AVAILABLE),
        storage_total: number(&info["root"]["total"]) * 1024,
        storage_available: number(&info["root"]["avail"]) * 1024,
        connections: sysctl("nf_conntrack_count"),
        max_connections: sysctl("nf_conntrack_max"),
    }
}

const TOTAL: &str = "MemTotal:";
const AVAILABLE: &str = "MemAvailable:";

/// In bytes.
fn memory(meminfo: &str, key: &str) -> u64 {
    let line = meminfo.lines().find_map(|l| l.strip_prefix(key));
    first_number(line.unwrap_or_default()) as u64 * 1024
}

pub fn total_memory() -> u64 {
    memory(&read("/proc/meminfo"), TOTAL)
}

/// What programs can still get, with what the kernel would drop for them.
pub fn free_memory() -> u64 {
    memory(&read("/proc/meminfo"), AVAILABLE)
}

/// What can still be stored on flash, in bytes.
pub fn free_storage() -> u64 {
    number(&ubus("system", "info")["root"]["avail"]) * 1024
}

/// JFFS2 refuses even to rename a file while it says that up to 0.16 MB of 10 MB are free.
/// `None` if it does not say how much there is.
pub fn is_flash_full() -> Option<bool> {
    let root = &ubus("system", "info")["root"];
    (number(&root["total"]) > 0).then(|| number(&root["avail"]) < 256)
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
            ..Default::default()
        })
    };
    let lines = arp.lines().skip(1);
    lines.filter_map(neighbor).take(MAX_ENTRIES).collect()
}

struct Bridge {
    /// Itself, and the VLANs on top of it.
    devices: BTreeSet<String>,
    /// The port of each MAC address it heard in the last minutes.
    heard: BTreeMap<String, String>,
}

fn bridges(devices: &Path) -> Vec<Bridge> {
    let entries = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten();
    let name = |entry: &DirEntry| entry.file_name().into_string().ok();
    let bridge = |entry: DirEntry| {
        let dir = entry.path();
        let table = read_table(File::open(dir.join("brforward")).ok()?);
        let port = |port: DirEntry| {
            let number = fs::read_to_string(port.path().join("port_no")).ok()?;
            let number = u16::from_str_radix(number.trim().strip_prefix("0x")?, 16);
            Some((number.ok()?, name(&port)?))
        };
        let ports = entries(&dir.join("brif")).filter_map(port).collect();
        let above = entries(&dir).filter_map(|e| Some(name(&e)?.strip_prefix("upper_")?.into()));
        Some(Bridge {
            devices: above.chain(name(&entry)).collect(),
            heard: heard(&table, &ports),
        })
    };
    entries(devices).filter_map(bridge).collect()
}

/// The kernel only gives out whole entries, so the size of the buffer matters.
fn read_table(mut file: impl Read) -> Vec<u8> {
    let mut table = Vec::new();
    let mut buffer = [0; 4096];
    while let Ok(size @ 1..) = file.read(&mut buffer) {
        table.extend_from_slice(&buffer[..size]);
    }
    table
}

/// Has 16 bytes per address, `struct __fdb_entry` of Linux: the address, the
/// port, whether it is the bridge's own, its age, and the rest of the port.
fn heard(table: &[u8], ports: &BTreeMap<u16, String>) -> BTreeMap<String, String> {
    let entry = |entry: &[u8; 16]| {
        let port = ports.get(&u16::from_le_bytes([entry[6], entry[12]]))?;
        let mac: Vec<String> = entry[..6].iter().map(|b| format!("{b:02x}")).collect();
        (entry[7] == 0).then(|| (mac.join(":"), port.clone()))
    };
    table.as_chunks().0.iter().filter_map(entry).collect()
}

/// Adds where the bridges heard each neighbor, and those they heard besides.
fn locate(neighbors: &mut Vec<Neighbor>, bridges: &[Bridge]) {
    fn port<'a>(bridges: &'a [Bridge], device: &str, mac: &str) -> Option<&'a str> {
        let bridge = bridges.iter().find(|b| b.devices.contains(device))?;
        let own = bridge.heard.get(mac)?;
        // It can be a VLAN of another bridge.
        Some(port(bridges, own, mac).unwrap_or(own))
    }
    let mut known = BTreeSet::new();
    for neighbor in neighbors.iter_mut() {
        if let Some(port) = port(bridges, &neighbor.device, &neighbor.mac) {
            neighbor.port = port.into();
            known.insert(neighbor.mac.clone());
        } else {
            neighbor.silent = (bridges.iter()).any(|b| b.devices.contains(&neighbor.device));
        }
    }
    for bridge in bridges {
        for (mac, own) in &bridge.heard {
            if neighbors.len() < MAX_ENTRIES && known.insert(mac.clone()) {
                neighbors.push(Neighbor {
                    mac: mac.clone(),
                    port: port(bridges, own, mac).unwrap_or(own).into(),
                    ..Default::default()
                });
            }
        }
    }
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
fn packages(database: &str, name_key: &str, version_key: &str) -> Vec<InstalledPackage> {
    let mut found: Vec<InstalledPackage> = Vec::new();
    let mut name = "";
    for line in database.lines() {
        if let Some(value) = line.strip_prefix(name_key) {
            name = value;
        } else if let Some(value) = line.strip_prefix(version_key) {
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
    fn knows_where_neighbors_are() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, content: &[u8]| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        };
        let entry =
            |mac: u8, port: u8, own: u8| [2, 0, 0, 0, 0, mac, port, own, 9, 9, 9, 9, 0, 0, 0, 0];
        // A bridge on a VLAN of the other one, like for a network of the site.
        write(
            "br-lan/brforward",
            &[entry(1, 2, 0), entry(2, 1, 0), entry(9, 1, 1)].concat(),
        );
        write("br-lan/brif/lan1/port_no", b"0x1\n");
        write("br-lan/brif/lan2/port_no", b"0x2\n");
        write("br-lan/upper_br-lan.20/x", b"");
        write(
            "br-guest/brforward",
            &[entry(1, 1, 0), entry(3, 10, 0)].concat(),
        );
        write("br-guest/brif/br-lan.20/port_no", b"0x1\n");
        write("br-guest/brif/phy0-ap1/port_no", b"0xa\n");
        write("lan1/address", b"02:00:00:00:00:09\n");

        let neighbor = |mac: u8, device: &str| Neighbor {
            ip: format!("192.168.1.{mac}"),
            mac: format!("02:00:00:00:00:{mac:02x}"),
            device: device.into(),
            ..Default::default()
        };
        let mut found = vec![
            neighbor(1, "br-guest"),
            neighbor(4, "br-lan.20"),
            neighbor(5, "eth1"),
        ];
        locate(&mut found, &bridges(dir.path()));
        let found: Vec<_> = (found.iter())
            .map(|n| (&n.mac[15..], n.ip.is_empty(), n.port.as_str(), n.silent))
            .collect();
        assert_eq!(
            found[..3],
            [
                ("01", false, "lan2", false),
                ("04", false, "", true),
                ("05", false, "", false)
            ]
        );
        assert_eq!(found.len(), 5, "{found:?}");
        assert!(found.contains(&("02", true, "lan1", false)));
        assert!(found.contains(&("03", true, "phy0-ap1", false)));
    }

    #[test]
    fn reads_neighbors_and_packages() {
        let found = neighbors(
            "IP address HW type Flags HW address Mask Device\n192.168.1.5 0x1 0x2 02:00:00:00:00:01 * br-lan\n192.168.1.6 0x1 0x0 00:00:00:00:00:00 * br-lan\n",
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].device, "br-lan");
        let found = packages(
            "C:x\nP:tailscale\nV:1.2-r1\nF:usr\n\nP:busybox\nV:3\n",
            "P:",
            "V:",
        );
        let opkg = "Package: tailscale\nVersion: 1.2-r1\nStatus: install user installed\n\nPackage: busybox\nVersion: 3\n";
        assert_eq!(packages(opkg, "Package: ", "Version: "), found);
        assert_eq!(
            (found[0].name.as_str(), found[1].version.as_str()),
            ("busybox", "1.2-r1")
        );
    }
}
