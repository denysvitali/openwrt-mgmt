//! What the router looks like right now: radios, clients, leases and the rest of
//! the system.

use crate::store::Store;
use crate::uci::{Section, Value};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::v1::{
    AccessPoint, Lease, Option as PbOption, Report, Section as PbSection, Station, StringList,
    WifiSecrets, option,
};
use std::fs;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const EXIT_TIMEOUT: Duration = Duration::from_secs(1);
/// A command that did not even react to being killed, as a broken driver can cause.
static STUCK: Mutex<Option<Child>> = Mutex::new(None);
pub const MAX_ENTRIES: usize = 500;
/// The server refuses messages of more than 256 KiB.
const MAX_REPORT: usize = 240 * 1024;
const MAX_OUTPUT: u64 = 512 * 1024;

pub fn collect(store: &Store) -> Report {
    let mut report = Report {
        local_changes: store.local_changes(),
        leases: leases(&read("/tmp/dhcp.leases")),
        access_points: access_points(),
        uplink_device: uplink(&read("/proc/net/route")),
        ..Default::default()
    };
    if let Ok(wireless) = store.read("wireless") {
        report.radios = (wireless.of_kind("wifi-device"))
            .filter(|(name, _)| !name.is_empty())
            .map(|(name, section)| to_pb(name, section))
            .collect();
        report.other_wifi = (wireless.of_kind("wifi-iface"))
            .filter(|(name, _)| !store.owns("wireless", name))
            .map(|(name, section)| {
                let mut section = to_pb(name, section);
                // Only what tells an admin which network this is. No secrets.
                section.options.retain(|o| {
                    [
                        "device",
                        "mode",
                        "network",
                        "ssid",
                        "encryption",
                        "hidden",
                        "isolate",
                        "disabled",
                    ]
                    .contains(&o.name.as_str())
                });
                section
            })
            .collect();
    }
    if let Ok(network) = store.read("network")
        && let Ok(Some(lan)) = network.get("lan")
    {
        report.lan_device = scalar(lan, "device").unwrap_or_default();
        report.lan_address = address(lan).unwrap_or_default();
    }
    crate::system::collect(store, &mut report);
    // The least important first.
    if report.encoded_len() > MAX_REPORT {
        report.packages.clear();
        report.neighbors.clear();
    }
    if report.encoded_len() > MAX_REPORT {
        report.config.clear();
    }
    report
}

/// The Wi-Fi networks the server did not create, with their passwords.
pub fn wifi_secrets(store: &Store) -> WifiSecrets {
    let Ok(wireless) = store.read("wireless") else {
        return WifiSecrets::default();
    };
    let networks = (wireless.of_kind("wifi-iface"))
        .filter(|(name, _)| !store.owns("wireless", name))
        .map(|(name, section)| {
            let mut section = to_pb(name, section);
            section.options.retain(|o| o.name == "key");
            section
        });
    WifiSecrets {
        networks: networks.take(32).collect(),
    }
}

pub fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

pub fn first_number(text: &str) -> f64 {
    let word = text.split_whitespace().next();
    word.and_then(|w| w.parse().ok()).unwrap_or_default()
}

/// The device with the default route. Fields: device, destination, gateway, ...
fn uplink(routes: &str) -> String {
    let route = routes.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let (device, destination) = (fields.next()?, fields.next()?);
        (destination == "00000000").then_some(device)
    });
    route.unwrap_or_default().into()
}

/// The first value, if it is a list.
fn scalar(section: &Section, option: &str) -> Option<String> {
    match section.options.get(option)? {
        Value::Scalar(value) => Some(value.clone()),
        Value::List(values) => values.first().cloned(),
    }
}

fn address(lan: &Section) -> Option<String> {
    let address = scalar(lan, "ipaddr")?;
    if address.contains('/') {
        return Some(address);
    }
    let mask: std::net::Ipv4Addr = scalar(lan, "netmask")?.parse().ok()?;
    Some(format!("{address}/{}", mask.to_bits().count_ones()))
}

pub fn to_pb(name: &str, section: &Section) -> PbSection {
    let value = |value: &Value| match value {
        Value::Scalar(v) => option::Value::Scalar(v.clone()),
        Value::List(values) => option::Value::List(StringList {
            values: values.clone(),
        }),
    };
    PbSection {
        r#type: section.kind.clone(),
        name: name.into(),
        adopt: false,
        fingerprint: section.fingerprint(),
        options: (section.options.iter())
            .map(|(name, v)| PbOption {
                name: name.clone(),
                value: Some(value(v)),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

/// Lines of `<expiry> <mac> <ip> <host name or *> <client id>`.
fn leases(text: &str) -> Vec<Lease> {
    let lease = |line: &str| {
        let mut words = line.split_whitespace().skip(1);
        let (mac, ip, hostname) = (words.next()?, words.next()?, words.next()?);
        // IPv6 leases have an id here instead.
        (mac.len() == 17).then(|| Lease {
            mac: mac.into(),
            ip: ip.into(),
            hostname: hostname.trim_matches('*').into(),
        })
    };
    text.lines().filter_map(lease).take(MAX_ENTRIES).collect()
}

fn access_points() -> Vec<AccessPoint> {
    let mut found = parse_interfaces(&run("iw", &["dev"]));
    let mut left = MAX_ENTRIES;
    for ap in &mut found {
        ap.stations = parse_stations(&run("iw", &["dev", &ap.interface, "station", "dump"]));
        ap.stations.truncate(left);
        left -= ap.stations.len();
    }
    found
}

fn parse_interfaces(text: &str) -> Vec<AccessPoint> {
    let mut found: Vec<(AccessPoint, bool)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("Interface ") {
            let interface = name.into();
            let ap = AccessPoint {
                interface,
                ..Default::default()
            };
            found.push((ap, false));
        }
        let Some((ap, is_ap)) = found.last_mut() else {
            continue;
        };
        if let Some(ssid) = line.strip_prefix("ssid ") {
            ap.ssid = ssid.into();
        } else if line == "type AP" {
            *is_ap = true;
        } else if let Some(channel) = line.strip_prefix("channel ") {
            // channel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz
            let mut words = channel.split([' ', '(']).filter(|w| !w.is_empty());
            let mut number = || words.next()?.parse().ok();
            ap.channel = number().unwrap_or_default();
            ap.frequency_mhz = number().unwrap_or_default();
        }
    }
    found
        .into_iter()
        .filter_map(|(ap, is_ap)| is_ap.then_some(ap))
        .collect()
}

fn parse_stations(text: &str) -> Vec<Station> {
    let mut stations: Vec<Station> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Station ") {
            let mac = rest.split(' ').next().unwrap_or_default().into();
            stations.push(Station {
                mac,
                ..Default::default()
            });
        }
        let (Some(station), Some((key, value))) = (stations.last_mut(), line.split_once(':'))
        else {
            continue;
        };
        let value = first_number(value);
        match key.trim() {
            "signal" => station.signal_dbm = value as i32,
            "connected time" => station.connected_secs = value as u64,
            "rx bytes" => station.rx_bytes = value as u64,
            "tx bytes" => station.tx_bytes = value as u64,
            _ => {}
        }
    }
    stations
}

/// The output of a command, or nothing if it fails or hangs.
pub fn run(command: &str, args: &[&str]) -> String {
    let mut stuck = STUCK.lock().unwrap();
    if let Some(child) = &mut *stuck {
        match child.try_wait() {
            Ok(None) => return String::new(),
            _ => *stuck = None,
        }
    }
    let child = Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    // Routers without Wi-Fi may not have the tool.
    let Ok(mut child) = child else {
        return String::new();
    };
    let (sender, receiver) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.take(MAX_OUTPUT).read_to_string(&mut text);
            let _ = sender.send(text);
        });
    }
    let text = receiver.recv_timeout(COMMAND_TIMEOUT).unwrap_or_default();
    // It has closed its output, or is stuck.
    let _ = child.kill();
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while let Ok(None) = child.try_wait() {
        if Instant::now() > deadline {
            *stuck = Some(child);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_iw_output() {
        let aps = parse_interfaces(
            "phy#1\n\tInterface phy1-ap0\n\t\tifindex 12\n\t\tssid My Wi-Fi\n\t\ttype AP\n\t\tchannel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz\nphy#0\n\tInterface phy0-sta0\n\t\ttype managed\n",
        );
        assert_eq!(aps.len(), 1);
        assert_eq!(
            (aps[0].ssid.as_str(), aps[0].channel, aps[0].frequency_mhz),
            ("My Wi-Fi", 36, 5180)
        );
        let stations = parse_stations(
            "Station 02:00:00:00:00:01 (on phy1-ap0)\n\tinactive time:\t10 ms\n\trx bytes:\t1234\n\ttx bytes:\t99\n\tsignal:  \t-51 [-53, -55] dBm\n\tconnected time:\t42 seconds\n",
        );
        assert_eq!(
            stations,
            [Station {
                mac: "02:00:00:00:00:01".into(),
                signal_dbm: -51,
                connected_secs: 42,
                rx_bytes: 1234,
                tx_bytes: 99,
            }]
        );
    }

    #[test]
    fn finds_the_uplink() {
        let routes =
            "Iface\tDestination\tGateway\nbr-lan\t0001A8C0\t00000000\nwan\t00000000\t0102A8C0\n";
        assert_eq!(uplink(routes), "wan");
        assert_eq!(uplink(""), "");
    }

    #[test]
    fn reads_leases() {
        let found = leases(
            "1766400000 02:00:00:00:00:01 192.168.1.20 tv 01:02\n1766400000 02:00:00:00:00:02 192.168.1.21 * *\nduid 00:01\n1766400000 1234 fd00::1 x 00\n",
        );
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].hostname.as_str(), found[1].hostname.as_str()),
            ("tv", "")
        );
    }
}
