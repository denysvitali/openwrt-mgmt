//! What the router looks like right now: radios, clients, leases and the rest of
//! the system.

use crate::store::Store;
use crate::uci::{Document, Section, Value};
use crate::{channels, limits, wireguard};
use openwrt_mgmt_proto::v1::{
    AccessPoint, Lease, Option as PbOption, Report, Section as PbSection, Station, StringList,
    Survey, WifiSecrets, option,
};
use openwrt_mgmt_proto::{Message, policy};
use std::collections::BTreeMap;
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
        limits: Some(limits::read(store)),
        leases: leases(&read("/tmp/dhcp.leases")),
        access_points: access_points(),
        uplink_device: uplink(&read("/proc/net/route")),
        ..Default::default()
    };
    if let Ok(wireless) = store.read("wireless") {
        report.radios = (wireless.of_kind("wifi-device"))
            .filter(|(name, _)| !name.is_empty())
            .map(|(name, section)| to_pb(store, name, section))
            .collect();
        let radios = wireless.of_kind("wifi-device");
        report.radio_channels = channels::collect(radios.filter(|(name, _)| !name.is_empty()));
        report.other_wifi = other_wifi(store, &wireless);
    }
    if let Ok(network) = store.read("network")
        && let Ok(Some(lan)) = network.get("lan")
    {
        report.lan_device = scalar(lan, "device").unwrap_or_default();
        report.lan_address = address(lan).unwrap_or_default();
    }
    crate::system::collect(store, &mut report);
    report.wireguard = wireguard::status(store);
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

/// The Wi-Fi networks the server did not create, without what is secret.
fn other_wifi(store: &Store, wireless: &Document) -> Vec<PbSection> {
    // Passwords per device are sections of their own, for some networks or all.
    let stations: Vec<_> = (wireless.of_kind("wifi-station"))
        .map(|(_, station)| match station.options.get("iface") {
            Some(Value::Scalar(names)) => names.split_whitespace().map(String::from).collect(),
            Some(Value::List(names)) => names.clone(),
            None => Vec::new(),
        })
        .collect();
    // They call a section without a name something else, so that may be any.
    let is_for = |ifaces: &Vec<String>, name: &str| {
        ifaces.is_empty() || name.is_empty() || ifaces.iter().any(|i| i == name)
    };
    (wireless.of_kind("wifi-iface"))
        .filter(|(name, _)| !store.owns("wireless", name))
        .map(|(name, section)| {
            let mut section = to_pb(store, name, section);
            policy::redact("wireless", &mut section);
            if stations.iter().any(|ifaces| is_for(ifaces, name)) {
                section.options.push(PbOption {
                    name: "wifi_station".into(),
                    hidden: true,
                    ..Default::default()
                });
            }
            section
        })
        .collect()
}

/// The Wi-Fi networks the server did not create, with their passwords.
pub fn wifi_secrets(store: &Store) -> WifiSecrets {
    if limits::read(store).no_wifi_passwords {
        return WifiSecrets::default();
    }
    let Ok(wireless) = store.read("wireless") else {
        return WifiSecrets::default();
    };
    let networks = (wireless.of_kind("wifi-iface"))
        .filter(|(name, _)| !store.owns("wireless", name))
        .map(|(name, section)| {
            let mut section = to_pb(store, name, section);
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
pub fn scalar(section: &Section, option: &str) -> Option<String> {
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

pub fn to_pb(store: &Store, name: &str, section: &Section) -> PbSection {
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
        fingerprint: store.fingerprints().of(name, section),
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
    let text = run("iw", &["dev"]);
    let mut found = parse_interfaces(&text);
    let mut left = MAX_ENTRIES;
    // Networks on the same radio share its channel.
    let mut surveys: BTreeMap<(u32, u32), Option<Survey>> = BTreeMap::new();
    for ap in &mut found {
        let survey = surveys
            .entry((ap.phy, ap.frequency_mhz))
            .or_insert_with(|| {
                let text = run("iw", &["dev", &ap.interface, "survey", "dump"]);
                parse_survey(&text, ap.frequency_mhz)
            });
        ap.survey = *survey;
        ap.stations = stations(&ap.interface);
        // Those with a password for another network have an interface of their own.
        for interface in vlans_of(&text, &ap.interface) {
            ap.stations
                .extend(stations(interface).into_iter().map(|s| Station {
                    interface: interface.into(),
                    ..s
                }));
        }
        ap.stations.truncate(left);
        left -= ap.stations.len();
    }
    found
}

fn stations(interface: &str) -> Vec<Station> {
    parse_stations(&run("iw", &["dev", interface, "station", "dump"]))
}

/// Such as phy0-ap0-mg1 for phy0-ap0. Those of repeaters have a dot instead.
fn vlans_of<'a>(text: &'a str, ap: &str) -> impl Iterator<Item = &'a str> {
    let names = (text.lines()).filter_map(|l| l.trim().strip_prefix("Interface "));
    names.filter(move |name| name.strip_prefix(ap).is_some_and(|n| n.starts_with('-')))
}

/// Takes a device off the Wi-Fi. Without a ban, so it may come back at once.
pub fn disconnect(mac: &str) -> Result<(), &'static str> {
    // It ends up in JSON.
    if mac.len() != 17 || !mac.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
        return Err("That is no MAC address");
    }
    let mut found = false;
    let request = format!(r#"{{"addr":"{mac}","reason":5,"deauth":true}}"#);
    for ap in access_points() {
        if (ap.stations.iter()).any(|s| s.mac.eq_ignore_ascii_case(mac)) {
            found = true;
            let object = format!("hostapd.{}", ap.interface);
            let args = ["call", &object, "del_client", &request];
            if !execute("ubus", &args, COMMAND_TIMEOUT).ok {
                return Err("Its Wi-Fi did not take the request");
            }
        }
    }
    match found {
        true => Ok(()),
        false => Err("The device is not on its Wi-Fi anymore"),
    }
}

pub fn parse_interfaces(text: &str) -> Vec<AccessPoint> {
    let mut found: Vec<(AccessPoint, bool)> = Vec::new();
    let mut phy = 0;
    for line in text.lines().map(str::trim) {
        if let Some(number) = line.strip_prefix("phy#") {
            phy = number.parse().unwrap_or_default();
        }
        if let Some(name) = line.strip_prefix("Interface ") {
            let interface = name.into();
            let ap = AccessPoint {
                interface,
                phy,
                ..Default::default()
            };
            found.push((ap, false));
        }
        let Some((ap, is_ap)) = found.last_mut() else {
            continue;
        };
        if let Some(ssid) = line.strip_prefix("ssid ") {
            ap.ssid = unescape(ssid);
        } else if line == "type AP" {
            *is_ap = true;
        } else if let Some(channel) = line.strip_prefix("channel ") {
            // channel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz
            let mut words = channel.split([' ', '(']).filter(|w| !w.is_empty());
            let mut number = || words.next()?.parse().ok();
            ap.channel = number().unwrap_or_default();
            ap.frequency_mhz = number().unwrap_or_default();
            let width = channel.split_once("width: ").map(|(_, w)| first_number(w));
            ap.width_mhz = width.unwrap_or_default() as u32;
        } else if let Some(power) = line.strip_prefix("txpower ") {
            ap.transmit_power_dbm = first_number(power);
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
            "tx packets" => station.tx_packets = value as u64,
            "tx retries" => station.tx_retries = value as u64,
            "tx failed" => station.tx_failed = value as u64,
            // 866.7 MBit/s VHT-MCS 9 80MHz
            "rx bitrate" => station.rx_bitrate = (value * 1e6) as u64,
            "tx bitrate" => station.tx_bitrate = (value * 1e6) as u64,
            "signal" => station.signal_dbm = value as i32,
            "connected time" => station.connected_secs = value as u64,
            "rx bytes" => station.rx_bytes = value as u64,
            "tx bytes" => station.tx_bytes = value as u64,
            _ => {}
        }
    }
    stations
}

/// There is a part for each channel. Not every driver marks the one in use.
fn parse_survey(text: &str, frequency_mhz: u32) -> Option<Survey> {
    let mut found = None;
    let mut wanted = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key == "frequency" {
            wanted = first_number(value) as u32 == frequency_mhz;
            continue;
        }
        if !wanted {
            continue;
        }
        let survey: &mut Survey = found.get_or_insert_default();
        let value = first_number(value);
        let time = Some(value as u64);
        match key {
            // Some drivers say 0 if they do not know.
            "noise" if value < 0.0 => survey.noise_dbm = Some(value as i32),
            "channel active time" => survey.active_ms = time,
            "channel busy time" => survey.busy_ms = time,
            "channel transmit time" => survey.transmit_ms = time,
            "channel receive time" => survey.receive_ms = time,
            "channel BSS receive time" => survey.own_receive_ms = time,
            _ => {}
        }
    }
    found
}

/// `iw` writes everything beyond ASCII as \\x and two digits. Hidden networks
/// send no name, or only zeros.
pub fn unescape(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let code = rest.strip_prefix("\\x").and_then(|r| r.get(..2));
        if let Some(byte) = code.and_then(|c| u8::from_str_radix(c, 16).ok()) {
            bytes.push(byte);
            rest = &rest[4..];
        } else {
            rest = &rest[c.len_utf8()..];
            bytes.extend(c.encode_utf8(&mut [0; 4]).bytes());
        }
    }
    bytes.retain(|b| *b != 0);
    String::from_utf8_lossy(&bytes).into_owned()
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
    let finished = execute(command, args, COMMAND_TIMEOUT);
    *stuck = finished.child;
    finished.text
}

#[derive(Default)]
pub struct Finished {
    /// Whatever it wrote, even if it failed.
    pub text: String,
    pub ok: bool,
    /// Still there, although it was killed.
    pub child: Option<Child>,
}

pub fn execute(command: &str, args: &[&str], timeout: Duration) -> Finished {
    let child = Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    // Routers without Wi-Fi may not have the tool.
    let Ok(mut child) = child else {
        return Finished::default();
    };
    let (sender, receiver) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = stdout.take(MAX_OUTPUT).read_to_end(&mut text);
            let _ = sender.send(String::from_utf8_lossy(&text).into_owned());
        });
    }
    let text = receiver.recv_timeout(timeout);
    let in_time = text.is_ok();
    let mut finished = Finished {
        text: text.unwrap_or_default(),
        ..Default::default()
    };
    // It has closed its output, so it is about to end, or it is stuck.
    let deadline = Instant::now() + EXIT_TIMEOUT;
    if !in_time {
        let _ = child.kill();
    }
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                finished.child = Some(child);
                return finished;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Ok(Some(status)) => {
                finished.ok = in_time && status.success();
                return finished;
            }
            Err(_) => return finished,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_iw_output() {
        let aps = parse_interfaces(
            "phy#1\n\tInterface phy1-ap0\n\t\tifindex 12\n\t\tssid My Wi-Fi \\xe2\\x98\\x95\n\t\ttype AP\n\t\tchannel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz\n\t\ttxpower 23.50 dBm\nphy#0\n\tInterface phy0-sta0\n\t\ttype managed\n",
        );
        assert_eq!(aps.len(), 1);
        assert_eq!(
            (aps[0].ssid.as_str(), aps[0].channel, aps[0].frequency_mhz),
            ("My Wi-Fi ☕", 36, 5180)
        );
        assert_eq!(
            (aps[0].phy, aps[0].width_mhz, aps[0].transmit_power_dbm),
            (1, 80, 23.5)
        );
        let stations = parse_stations(
            "Station 02:00:00:00:00:01 (on phy1-ap0)\n\tinactive time:\t10 ms\n\trx bytes:\t1234\n\ttx bytes:\t99\n\ttx packets:\t40\n\ttx retries:\t7\n\ttx failed:\t2\n\tsignal:  \t-51 [-53, -55] dBm\n\ttx bitrate:\t866.7 MBit/s VHT-MCS 9 80MHz short GI VHT-NSS 2\n\trx bitrate:\t6.0 MBit/s\n\tconnected time:\t42 seconds\n",
        );
        assert_eq!(
            stations,
            [Station {
                mac: "02:00:00:00:00:01".into(),
                signal_dbm: -51,
                connected_secs: 42,
                rx_bytes: 1234,
                tx_bytes: 99,
                tx_packets: 40,
                tx_retries: 7,
                tx_failed: 2,
                rx_bitrate: 6_000_000,
                tx_bitrate: 866_700_000,
                interface: String::new(),
            }]
        );
    }

    #[test]
    fn finds_the_interfaces_of_other_passwords() {
        let text = "phy#0\n\tInterface phy0-ap1-mg2\n\t\ttype AP/VLAN\n\tInterface phy0-ap1-mg1\n\t\ttype AP/VLAN\n\tInterface phy0-ap1.sta1\n\t\ttype AP/VLAN\n\tInterface phy0-ap1\n\t\tssid A\n\t\ttype AP\n\tInterface phy0-ap10-mg1\n\t\ttype AP/VLAN\n";
        assert_eq!(parse_interfaces(text).len(), 1);
        let found: Vec<_> = vlans_of(text, "phy0-ap1").collect();
        assert_eq!(found, ["phy0-ap1-mg2", "phy0-ap1-mg1"]);
    }

    #[test]
    fn reads_the_channel_in_use() {
        let text = "Survey data from phy1-ap0\n\tfrequency:\t\t\t5180 MHz [in use]\n\tnoise:\t\t\t\t-92 dBm\n\tchannel active time:\t\t9000 ms\n\tchannel busy time:\t\t2000 ms\n\textension channel busy time:\t7 ms\n\tchannel receive time:\t\t900 ms\n\tchannel BSS receive time:\t300 ms\n\tchannel transmit time:\t\t600 ms\nSurvey data from phy1-ap0\n\tfrequency:\t\t\t5200 MHz\n\tnoise:\t\t\t\t-80 dBm\n";
        let expected = Survey {
            noise_dbm: Some(-92),
            active_ms: Some(9000),
            busy_ms: Some(2000),
            transmit_ms: Some(600),
            receive_ms: Some(900),
            own_receive_ms: Some(300),
        };
        assert_eq!(parse_survey(text, 5180), Some(expected));
        assert_eq!(parse_survey(text, 5200).unwrap().active_ms, None);
        assert_eq!(parse_survey(text, 5220), None);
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
