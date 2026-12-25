//! Which channels each radio may use. That depends on the hardware, on the country,
//! and on what the kernel knows about both, so nobody else can tell.

use crate::report::{first_number, run, scalar};
use crate::uci::Section;
use openwrt_mgmt_proto::v1::RadioChannels;
use std::fs;
use std::path::Path;

/// Of all bands together.
const MAX_CHANNELS: usize = 200;

/// Of these sections of /etc/config/wireless. Without those that have no hardware. Those that
/// say nothing are there, but without channels.
pub fn collect<'a>(radios: impl Iterator<Item = (&'a str, &'a Section)>) -> Vec<RadioChannels> {
    let mut countries = None;
    let mut channels = |(name, section): (&str, &Section)| {
        let (phy, index) = find(Path::new("/sys"), section)?;
        let countries = countries.get_or_insert_with(|| run("iw", &["reg", "get"]));
        let text = run("iw", &["phy", &phy, "channels"]);
        let info = run("iw", &["phy", &phy, "info"]);
        let country = country(countries, index);
        let band = scalar(section, "band")?;
        Some(describe(name, &band, country, &text, &info))
    };
    radios.filter_map(&mut channels).collect()
}

fn describe(radio: &str, band: &str, country: String, channels: &str, info: &str) -> RadioChannels {
    let (channels, radar) = parse(channels, band);
    RadioChannels {
        radio: radio.into(),
        country,
        channels,
        radar,
        several_networks: has_vlans(info),
    }
}

/// The name and number of a radio's hardware, found as OpenWrt does.
fn find(sys: &Path, radio: &Section) -> Option<(String, u32)> {
    let all = sys.join("class/ieee80211");
    let phys = |dir: &Path| {
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        let phy = |name: String| {
            let index = fs::read_to_string(all.join(&name).join("index")).ok()?;
            Some((name, index.trim().parse().ok()?))
        };
        let names = entries.filter_map(|e| e.file_name().into_string().ok());
        let mut found: Vec<(String, u32)> = names.filter_map(phy).collect();
        found.sort_by_key(|(_, index)| *index);
        found
    };
    if let Some(path) = scalar(radio, "path") {
        // A second one of the same device ends with +1.
        let (path, number) = path.rsplit_once('+').unwrap_or((&path, "0"));
        let devices = [sys.join("devices"), sys.join("devices/platform")];
        let mut found = (devices.iter()).map(|d| phys(&d.join(path).join("ieee80211")));
        let mut found = found.find(|f| !f.is_empty())?;
        let number: usize = number.parse().ok()?;
        return (number < found.len()).then(|| found.swap_remove(number));
    }
    if let Some(name) = scalar(radio, "phy") {
        return phys(&all).into_iter().find(|(phy, _)| *phy == name);
    }
    let mac = scalar(radio, "macaddr")?.to_lowercase();
    let address = |phy: &str| fs::read_to_string(all.join(phy).join("macaddress"));
    (phys(&all).into_iter()).find(|(phy, _)| address(phy).is_ok_and(|a| a.trim() == mac))
}

/// Those of a band that are allowed, and which of them need a check for radar.
fn parse(text: &str, band: &str) -> (Vec<u32>, Vec<u32>) {
    let of_band = |mhz: f64| match band {
        "2g" => mhz < 3000.0,
        "5g" => (3000.0..5925.0).contains(&mhz),
        "6g" => (5925.0..8000.0).contains(&mhz),
        _ => false,
    };
    let (mut channels, mut radar) = (Vec::new(), Vec::new());
    // Each starts like "* 5260 MHz [52]", and the lines after that are about it.
    for entry in text.split("* ").skip(1).take(MAX_CHANNELS) {
        let number = entry.split(['[', ']']).nth(1).and_then(|n| n.parse().ok());
        let Some(number) = number.filter(|_| of_band(first_number(entry))) else {
            continue;
        };
        let has_radar = entry.contains("Radar detection");
        // Only to listen on. Where there may be radar, that is just until it is checked.
        let is_silent = entry.contains("No IR") || entry.contains("Passive scan");
        if entry.contains("(disabled)") || is_silent && !has_radar {
            continue;
        }
        channels.push(number);
        if has_radar {
            radar.push(number);
        }
    }
    (channels, radar)
}

/// Whether it can have another interface for some devices of a Wi-Fi. Some drivers cannot,
/// and hostapd would leave the whole Wi-Fi off.
fn has_vlans(info: &str) -> bool {
    info.lines().any(|l| l.trim() == "* AP/VLAN")
}

/// Some radios have one of their own.
fn country(text: &str, index: u32) -> String {
    let of = |start: &str| {
        let mut lines = text.lines();
        lines.find(|l| l.split(' ').next() == Some(start))?;
        // The next one is about another radio.
        let mut lines = lines.take_while(|l| !l.starts_with("phy#") && *l != "global");
        let country = lines.find_map(|l| l.strip_prefix("country "))?;
        country.split(':').next()
    };
    let country = of(&format!("phy#{index}")).or_else(|| of("global"));
    country.unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uci::Document;

    #[test]
    fn reads_channels() {
        let text = "Band 1:\n\t* 2412 MHz [1] \n\t  Maximum TX power: 20.0 dBm\n\t  Channel widths: 20MHz HT40+\n\t* 2484 MHz [14] (disabled)\nBand 2:\n\t* 5180 MHz [36] \n\t  Maximum TX power: 23.0 dBm\n\t  Channel widths: 20MHz HT40+ VHT80\n\t* 5260 MHz [52] \n\t  No IR\n\t  Radar detection\n\t  DFS state: usable (for 12 sec)\n\t* 5745 MHz [149] \n\t  No IR\n\t* 5825 MHz [165] (disabled)\n";
        assert_eq!(parse(text, "2g"), (vec![1], vec![]));
        assert_eq!(parse(text, "5g"), (vec![36, 52], vec![52]));
        assert_eq!(parse(text, "6g"), (vec![], vec![]));
    }

    #[test]
    fn knows_who_can_have_several_networks() {
        let can = "\tSupported interface modes:\n\t\t * AP\n\t\t * AP/VLAN\n";
        // Only what it would combine.
        let cannot = "\tSupported interface modes:\n\t\t * AP\n\tvalid interface combinations:\n\t\t * #{ AP, AP/VLAN } <= 8\n";
        assert!(has_vlans(can) && !has_vlans(cannot) && !has_vlans(""));
    }

    /// Without an answer, the server would take it for one that is not there.
    #[test]
    fn a_silent_radio_is_there_but_can_do_nothing() {
        let radio = describe("radio0", "5g", "CH".into(), "", "");
        assert!(radio.channels.is_empty() && !radio.several_networks);
    }

    #[test]
    fn reads_the_country() {
        let text = "global\ncountry CH: DFS-ETSI\n\t(2402 - 2482 @ 40), (N/A, 20), (N/A)\n\nphy#1 (self-managed)\ncountry US: DFS-FCC\n\t(2402 - 2472 @ 40), (6, 20), (N/A)\n";
        assert_eq!(
            (country(text, 0), country(text, 1)),
            ("CH".into(), "US".into())
        );
        assert_eq!(country("", 0), "");
    }

    #[test]
    fn finds_the_hardware() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path();
        for (device, phy, index) in [
            ("platform/soc/wifi", "phy1", 1),
            ("platform/soc/wifi", "phy0", 0),
            ("pci0000:00/0000:01:00.0", "phy2", 2),
        ] {
            let of_device = format!("devices/{device}/ieee80211");
            fs::create_dir_all(sys.join(of_device).join(phy)).unwrap();
            let phy = sys.join("class/ieee80211").join(phy);
            fs::create_dir_all(&phy).unwrap();
            fs::write(phy.join("index"), format!("{index}\n")).unwrap();
            fs::write(phy.join("macaddress"), format!("02:00:00:00:00:0{index}\n")).unwrap();
        }
        let found = |option: &str| {
            let text = format!("config wifi-device 'radio0'\n\toption {option}\n");
            let document = Document::parse(text).unwrap();
            let (_, radio) = document.of_kind("wifi-device").next().unwrap();
            find(sys, radio).map(|(name, _)| name)
        };
        assert_eq!(found("path 'soc/wifi'").unwrap(), "phy0");
        assert_eq!(found("path 'platform/soc/wifi+1'").unwrap(), "phy1");
        assert_eq!(found("path 'soc/wifi+2'"), None);
        assert_eq!(found("path 'pci0000:00/0000:01:00.0'").unwrap(), "phy2");
        assert_eq!(found("phy 'phy1'").unwrap(), "phy1");
        assert_eq!(found("macaddr '02:00:00:00:00:02'").unwrap(), "phy2");
        assert_eq!(found("path '../../x'"), None);
    }
}
