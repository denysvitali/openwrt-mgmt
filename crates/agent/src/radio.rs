//! How well the Wi-Fi works: the channel of each radio, and the way to each
//! client.

use crate::metrics::{Output, Point};
use openwrt_mgmt_proto::v1::{AccessPoint, Report, Station};
use std::collections::BTreeMap;

/// Each is eight values, and a message must stay below 256 KiB.
const MAX_CLIENTS: usize = 64;

/// Packets sent, sent again, and lost.
type Packets = [u64; 3];
/// Phy and band. Networks on the same radio share its channel.
type Radio = (u32, &'static str);

#[derive(Default)]
pub struct Radios {
    /// What each client had the last time, by interface and address.
    clients: BTreeMap<(String, String), Packets>,
    /// Of all clients so far. Adding up what the current ones have would jump
    /// back whenever one leaves.
    packets: BTreeMap<Radio, Packets>,
}

impl Radios {
    pub fn measure(&mut self, report: &Report, out: &mut Output) {
        let on_air = || report.access_points.iter().filter(|a| a.frequency_mhz > 0);
        self.count(on_air());

        let mut radios: BTreeMap<Radio, Vec<&AccessPoint>> = BTreeMap::new();
        for ap in on_air() {
            radios.entry(radio(ap)).or_default().push(ap);
        }
        let mut points: BTreeMap<&str, Vec<Point>> = BTreeMap::new();
        let mut times = Vec::new();
        for (radio, aps) in &radios {
            let mut add = |name, value: Option<f64>| {
                points
                    .entry(name)
                    .or_default()
                    .extend(value.map(|v| (attributes(radio), v)));
            };
            add("wifi.channel", Some(aps[0].channel.into()));
            let stations = aps.iter().flat_map(|a| &a.stations);
            let signals: Vec<_> = stations.filter_map(signal).collect();
            let sum: f64 = signals.iter().sum();
            let average = (!signals.is_empty()).then(|| sum / signals.len() as f64);
            add("wifi.signal.average", average);
            add(
                "wifi.signal.lowest",
                signals.iter().copied().reduce(f64::min),
            );
            let Some(survey) = &aps[0].survey else {
                continue;
            };
            add("wifi.noise", survey.noise_dbm.map(f64::from));
            for (state, time) in [
                ("active", survey.active_ms),
                ("busy", survey.busy_ms),
                ("transmit", survey.transmit_ms),
                ("receive", survey.receive_ms),
                ("own_receive", survey.own_receive_ms),
            ] {
                let mut attributes = attributes(radio);
                attributes.push(("wifi.channel.state", state.into()));
                times.extend(time.map(|t| (attributes, t as f64 / 1000.0)));
            }
        }
        for (name, points) in points {
            let unit = if name == "wifi.channel" { "1" } else { "dBm" };
            out.gauge(name, unit, points);
        }
        out.sum("wifi.channel.time", "s", times);
        let names = ["wifi.packets", "wifi.retries", "wifi.losses"];
        for (i, name) in names.into_iter().enumerate() {
            let all = self.packets.iter();
            let current = all.filter(|(radio, _)| radios.contains_key(radio));
            let points = current.map(|(radio, p)| (attributes(radio), p[i] as f64));
            out.sum(name, "{packet}", points);
        }

        let clients = || {
            on_air()
                .flat_map(|ap| ap.stations.iter().map(move |s| (ap, s)))
                .take(MAX_CLIENTS)
        };
        let each = |value: fn(&Station) -> Option<f64>| {
            let points = clients().filter_map(|(ap, station)| {
                let mut attributes = attributes(&radio(ap));
                // A client can be on two networks of a radio, if one is left over.
                attributes.push(("network.interface.name", ap.interface.clone()));
                attributes.push(("wifi.client.mac", station.mac.clone()));
                Some((attributes, value(station)?))
            });
            points.collect::<Vec<_>>()
        };
        out.gauge("wifi.client.signal", "dBm", each(signal));
        out.gauge(
            "wifi.client.transmit.bitrate",
            "bit/s",
            each(|s| known(s.tx_bitrate)),
        );
        out.gauge(
            "wifi.client.receive.bitrate",
            "bit/s",
            each(|s| known(s.rx_bitrate)),
        );
        out.sum(
            "wifi.client.packets",
            "{packet}",
            each(|s| Some(s.tx_packets as f64)),
        );
        out.sum(
            "wifi.client.retries",
            "{packet}",
            each(|s| Some(s.tx_retries as f64)),
        );
        out.sum(
            "wifi.client.losses",
            "{packet}",
            each(|s| Some(s.tx_failed as f64)),
        );
        // As the router sees it. Not one with a direction, as there is no room for another
        // attribute. Older servers take fewer values, so these come last.
        out.sum(
            "wifi.client.transmit",
            "By",
            each(|s| Some(s.tx_bytes as f64)),
        );
        out.sum(
            "wifi.client.receive",
            "By",
            each(|s| Some(s.rx_bytes as f64)),
        );
    }

    /// Adds what was sent since the last time. The first minute of a client is
    /// left out, as nobody knows when its packets were sent.
    fn count<'a>(&mut self, access_points: impl Iterator<Item = &'a AccessPoint>) {
        let mut clients = BTreeMap::new();
        for ap in access_points {
            let total = self.packets.entry(radio(ap)).or_default();
            for station in &ap.stations {
                let key = (ap.interface.clone(), station.mac.clone());
                let now = [station.tx_packets, station.tx_retries, station.tx_failed];
                if let Some(before) = self.clients.get(&key) {
                    for i in 0..now.len() {
                        // They start over when it connects again.
                        total[i] += now[i].saturating_sub(before[i]);
                    }
                }
                clients.insert(key, now);
            }
        }
        self.clients = clients;
    }
}

fn radio(ap: &AccessPoint) -> Radio {
    let band = match ap.frequency_mhz {
        ..3000 => "2.4 GHz",
        3000..5925 => "5 GHz",
        _ => "6 GHz",
    };
    (ap.phy, band)
}

fn attributes((phy, band): &Radio) -> Vec<(&'static str, String)> {
    vec![
        ("wifi.radio", format!("phy{phy}")),
        ("wifi.band", band.to_string()),
    ]
}

/// Drivers that do not know it say 0.
fn signal(station: &Station) -> Option<f64> {
    (station.signal_dbm < 0).then(|| station.signal_dbm.into())
}

fn known(bitrate: u64) -> Option<f64> {
    (bitrate > 0).then_some(bitrate as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_go_on_when_clients_leave() {
        let ap = |clients: &[(&str, u64)]| AccessPoint {
            interface: "phy1-ap0".into(),
            phy: 1,
            frequency_mhz: 5180,
            stations: (clients.iter())
                .map(|(mac, packets)| Station {
                    mac: mac.to_string(),
                    tx_packets: *packets,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let mut radios = Radios::default();
        let mut sent = |clients: &[(&str, u64)]| {
            radios.count([&ap(clients)].into_iter());
            radios.packets[&(1, "5 GHz")][0]
        };
        assert_eq!(sent(&[("a", 1000), ("b", 50)]), 0);
        assert_eq!(sent(&[("a", 1010), ("b", 55)]), 15);
        assert_eq!(sent(&[("b", 60)]), 20);
        // Connected again, and a new one.
        assert_eq!(sent(&[("b", 3), ("c", 500)]), 20);
        assert_eq!(sent(&[("b", 4), ("c", 501)]), 22);
    }
}
