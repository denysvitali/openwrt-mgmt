//! Looks for other Wi-Fi networks, when someone asks for it. The radios leave
//! their channel for that again and again, which interrupts everyone.

use crate::report::{Finished, execute, first_number, parse_interfaces, run, unescape};
use openwrt_mgmt_proto::v1::{HeardNetwork, WifiScan};
use std::collections::BTreeMap;
use std::process::Child;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

/// Radios keep returning to their clients in between, so the 2.4 GHz band alone
/// can take 6 seconds. For all together, and the server waits a little longer.
const TIMEOUT: Duration = Duration::from_secs(40);
/// Keeps the answer well below the 256 KiB the server takes.
const MAX_NETWORKS: usize = 300;

#[derive(Default)]
pub struct Scanner {
    running: Option<Receiver<WifiScan>>,
}

impl Scanner {
    /// Does it in the background, because a change must never wait for this.
    /// Asking again before it is done changes nothing.
    pub fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        let (sender, receiver) = channel();
        self.running = Some(receiver);
        thread::spawn(move || {
            let mut stuck = Vec::new();
            let _ = sender.send(scan(&mut stuck));
            // Until then, `sender` is still there, and no other scan starts.
            for mut child in stuck {
                let _ = child.wait();
            }
        });
    }

    /// The result, once.
    pub fn finish(&mut self) -> Option<WifiScan> {
        match self.running.as_ref()?.try_recv() {
            Ok(found) => Some(found),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.running = None;
                None
            }
        }
    }
}

/// One radio after the other. That way, the other bands keep working, and radios
/// on the same band can hear each other.
fn scan(stuck: &mut Vec<Child>) -> WifiScan {
    let deadline = Instant::now() + TIMEOUT;
    // One network of each radio is enough.
    let mut radios = BTreeMap::new();
    for ap in parse_interfaces(&run("iw", &["dev"])) {
        radios.entry(ap.phy).or_insert(ap.interface);
    }
    let mut found = WifiScan::default();
    let mut networks: BTreeMap<String, HeardNetwork> = BTreeMap::new();
    for interface in radios.into_values() {
        let left = deadline.saturating_duration_since(Instant::now());
        let args = ["dev", &interface, "scan", "ap-force"];
        let Finished { text, ok, child } = execute("iw", &args, left);
        stuck.extend(child);
        if !ok {
            found.failed.push(interface);
            continue;
        }
        for network in parse(&text) {
            // Two radios can hear the same one.
            let known = networks.entry(network.bssid.clone()).or_default();
            if known.bssid.is_empty() || known.signal_dbm < network.signal_dbm {
                *known = network;
            }
        }
    }
    found.networks = networks.into_values().collect();
    found.networks.sort_by_key(|n| -n.signal_dbm);
    found.networks.truncate(MAX_NETWORKS);
    found
}

fn parse(text: &str) -> Vec<HeardNetwork> {
    let mut found: Vec<HeardNetwork> = Vec::new();
    for line in text.lines() {
        // BSS 02:00:00:00:00:01(on phy0-ap0)
        if let Some(rest) = line.strip_prefix("BSS ") {
            found.push(HeardNetwork {
                bssid: rest.chars().take(17).collect(),
                ..Default::default()
            });
            continue;
        }
        let (Some(network), Some((key, value))) = (found.last_mut(), line.split_once(':')) else {
            continue;
        };
        match key.trim_start_matches(['\t', ' ', '*']) {
            // Newer versions write 5180.0.
            "freq" => network.frequency_mhz = first_number(value) as u32,
            "signal" => network.signal_dbm = first_number(value).round() as i32,
            // Only of the network itself, not of others it tells about.
            "SSID" if line.starts_with("\tSSID") => {
                network.ssid = unescape(value.strip_prefix(' ').unwrap_or(value));
            }
            "capability" => network.encrypted |= value.split(' ').any(|w| w == "Privacy"),
            "RSN" | "WPA" => network.encrypted = true,
            "station count" => network.stations = Some(first_number(value) as u32),
            "channel utilisation" => {
                let busy = value.trim().trim_end_matches("/255");
                network.channel_use = busy.parse::<f64>().ok().map(|b| b / 255.0);
            }
            _ => {}
        }
    }
    found.retain(|n| n.frequency_mhz > 0 && n.signal_dbm < 0);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_networks() {
        let found = parse(
            "BSS 02:00:00:00:00:01(on phy0-ap0)\n\tfreq: 2437.0\n\tcapability: ESS Privacy ShortSlotTime (0x0411)\n\tsignal: -61.50 dBm\n\tlast seen: 30 ms ago\n\tSSID: Caf\\xc3\\xa9 5\n\tBSS Load:\n\t\t * station count: 3\n\t\t * channel utilisation: 51/255\n\tRSN:\t * Version: 1\n\t\tSSID: other\nBSS 02:00:00:00:00:02(on phy0-ap0)\n\tfreq: 5180\n\tcapability: ESS (0x0401)\n\tsignal: -30.00 dBm\n\tSSID: \\x00\\x00\n",
        );
        assert_eq!(
            found,
            [
                HeardNetwork {
                    bssid: "02:00:00:00:00:01".into(),
                    ssid: "Café 5".into(),
                    frequency_mhz: 2437,
                    signal_dbm: -62,
                    encrypted: true,
                    stations: Some(3),
                    channel_use: Some(0.2),
                },
                HeardNetwork {
                    bssid: "02:00:00:00:00:02".into(),
                    frequency_mhz: 5180,
                    signal_dbm: -30,
                    ..Default::default()
                }
            ]
        );
    }
}
