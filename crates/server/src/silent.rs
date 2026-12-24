//! Wi-Fi that a router should have on the air, but does not. It accepts a channel it
//! may not use, or a country it does not know, without a word, and only its Wi-Fi
//! stays off.

use crate::App;
use crate::fleet::Plan;
use crate::own::is_from_site;
use crate::render::{band_names, band_of, is_off, scalar};
use openwrt_mgmt_proto::settings::Band;
use openwrt_mgmt_proto::v1::{Apply, Report};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use tokio::time::Instant;

/// Listening for radar takes up to ten minutes, and once more if there is some.
/// A router connects anew after it has started, and with each new config.
const PATIENCE: Duration = Duration::from_secs(12 * 60);

type Network = (String, Band);

/// When each network was on the air last, since the router has connected.
#[derive(Clone)]
pub struct OnAir {
    since: Instant,
    heard: HashMap<Network, Instant>,
}

impl Default for OnAir {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            heard: HashMap::new(),
        }
    }
}

impl OnAir {
    pub fn hear(&mut self, report: &Report) {
        let now = Instant::now();
        // More would only be old names.
        self.heard.retain(|_, at| now - *at <= PATIENCE);
        for ap in report.access_points.iter().filter(|a| a.frequency_mhz > 0) {
            let band = match ap.frequency_mhz {
                ..3000 => Band::Band2g,
                3000..5925 => Band::Band5g,
                _ => Band::Band6g,
            };
            self.heard.insert((ap.ssid.clone(), band), now);
        }
    }

    fn lacks(&self, network: &Network) -> bool {
        let last = self.heard.get(network).unwrap_or(&self.since);
        last.elapsed() > PATIENCE
    }
}

/// The Wi-Fi of the site in what a router has applied: the radio and the name.
pub type Applied = Vec<(String, String)>;

/// Nothing if nobody knows what the router has.
pub fn applied(plan: &Plan) -> Applied {
    match plan.unknown {
        true => Vec::new(),
        false => networks(&plan.current),
    }
}

fn networks(config: &Apply) -> Applied {
    let wireless = config.packages.iter().filter(|p| p.name == "wireless");
    (wireless.flat_map(|p| &p.sections))
        .filter(|s| s.r#type == "wifi-iface" && is_from_site(&s.name) && !is_off(s))
        .map(|s| (scalar(s, "device").into(), scalar(s, "ssid").into()))
        .collect()
}

/// Those that are not on the air, for example "Home on 5 GHz".
pub fn names(app: &App, id: i64, applied: &Applied) -> Vec<String> {
    let (Some(on_air), Some(report)) = (app.0.online.on_air(id), app.0.online.report(id)) else {
        return Vec::new();
    };
    let missing = wanted(applied, &report);
    let missing = missing.into_iter().filter(|n| on_air.lacks(n));
    let name = |(ssid, band): Network| format!("{ssid} on {}", band_names(&[band]));
    missing.map(name).collect()
}

fn wanted(applied: &Applied, report: &Report) -> BTreeSet<Network> {
    // Without the tool, the router cannot tell.
    let mut packages = report.packages.iter();
    if !packages.any(|p| ["iw", "iw-full"].contains(&p.name.as_str())) {
        return BTreeSet::new();
    }
    let network = |(name, ssid): &(String, String)| {
        let mut radios = report.radios.iter();
        let radio = radios.find(|r| r.name == *name)?;
        // Others have tools of their own.
        let known = scalar(radio, "type") == "mac80211" && !is_off(radio);
        known
            .then(|| Some((ssid.clone(), band_of(radio)?)))
            .flatten()
    };
    applied.iter().filter_map(network).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{package, section};
    use openwrt_mgmt_proto::v1::{AccessPoint, InstalledPackage};

    #[tokio::test(start_paused = true)]
    async fn waits_for_radar() {
        let radio = |name, options: &[(&str, &str)]| {
            let all = [&[("type", "mac80211")], options].concat();
            section("wifi-device", name, &all)
        };
        let wifi =
            |name, radio, ssid| section("wifi-iface", name, &[("device", radio), ("ssid", ssid)]);
        let applied = Apply {
            packages: vec![package(
                "wireless",
                vec![
                    wifi("mgw1_radio0", "radio0", "Home"),
                    wifi("mgw1_radio1", "radio1", "Home"),
                    wifi("mgw1_radio2", "radio2", "Home"),
                    wifi("default_radio0", "radio0", "OpenWrt"),
                ],
            )],
            ..Default::default()
        };
        let applied = networks(&applied);
        let ap = |frequency_mhz| AccessPoint {
            ssid: "Home".into(),
            frequency_mhz,
            ..Default::default()
        };
        let mut report = Report {
            radios: vec![
                radio("radio0", &[("band", "2g")]),
                radio("radio1", &[("band", "5g")]),
                radio("radio2", &[("band", "6g"), ("disabled", "1")]),
            ],
            access_points: vec![ap(2412), ap(0)],
            ..Default::default()
        };
        assert!(wanted(&applied, &report).is_empty());
        report.packages = vec![InstalledPackage {
            name: "iw".into(),
            ..Default::default()
        }];
        let wanted = wanted(&applied, &report);
        let home = |band| ("Home".to_string(), band);
        assert_eq!(wanted, [home(Band::Band2g), home(Band::Band5g)].into());

        let mut on_air = OnAir::default();
        let minutes = |n: u64| tokio::time::advance(Duration::from_secs(60 * n));
        let silent = |on_air: &OnAir| -> Vec<Band> {
            let missing = wanted.iter().filter(|n| on_air.lacks(n));
            missing.map(|n| n.1).collect()
        };
        minutes(11).await;
        on_air.hear(&report);
        assert!(silent(&on_air).is_empty());
        minutes(2).await;
        assert_eq!(silent(&on_air), [Band::Band5g]);
        // It has found a channel, and loses it later.
        report.access_points = vec![ap(2412), ap(5500)];
        on_air.hear(&report);
        assert!(silent(&on_air).is_empty());
        report.access_points = vec![ap(2412)];
        for _ in 0..13 {
            minutes(1).await;
            on_air.hear(&report);
        }
        assert_eq!(silent(&on_air), [Band::Band5g]);
    }
}
