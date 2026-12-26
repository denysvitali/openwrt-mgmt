//! Whether a radio may use a channel. The router knows, but only for the country it
//! has now, so otherwise nobody does before the config is there.

use crate::render::{band_of, scalar};
use openwrt_mgmt_proto::settings::{Band, Radio, SiteSettings};
use openwrt_mgmt_proto::v1::{RadioChannels, Report, Section};
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Fine,
    /// It has to listen first, and has to leave when it hears something.
    Radar,
    /// The Wi-Fi would stay off, because of this channel. Wide ones use several.
    Forbidden(u32),
}

/// The band and the number of a channel.
pub fn at(mhz: u32) -> (Band, u32) {
    match mhz {
        2484 => (Band::Band2g, 14),
        ..3000 => (Band::Band2g, mhz.saturating_sub(2407) / 5),
        3000..5925 => (Band::Band5g, mhz.saturating_sub(5000) / 5),
        _ => (Band::Band6g, (mhz - 5925).saturating_sub(25) / 5),
    }
}

/// What the router says about a radio, if that is about the country it is to have.
pub fn known<'a>(router: &'a Report, radio: &str, country: &str) -> Option<&'a RadioChannels> {
    let mut all = router.radio_channels.iter();
    // Without any, the router could not tell.
    all.find(|c| c.radio == radio && c.country == country && !c.channels.is_empty())
}

/// Some radios have a country of their own that no setting changes, so [`known`] never knows
/// them. If the router runs with the right one already, this has those channels that are fine
/// almost anywhere. Only good to propose some: others may be too.
pub fn usual(router: &Report, radio: &Section, country: &str) -> Option<RadioChannels> {
    if country.is_empty() || scalar(radio, "country") != country {
        return None;
    }
    let mut all = router
        .radio_channels
        .iter()
        .filter(|c| c.radio == radio.name);
    // Without a country, the kernel is still waiting for one.
    let said = all.find(|c| !["", "00", country].contains(&&*c.country))?;
    let allowed = match band_of(radio)? {
        Band::Band2g => 1..=11,
        Band::Band5g => 36..=64,
        _ => return None,
    };
    let mut usual = said.clone();
    usual.channels.retain(|c| allowed.contains(c));
    Some(usual).filter(|u| !u.channels.is_empty())
}

/// `None` if nobody knows, or if the radio chooses by itself.
pub fn judge(known: &RadioChannels, band: Band, channel: &str, width: u32) -> Option<Verdict> {
    let channel = channel.parse().ok()?;
    let used = used(band, channel, width);
    if let Some(bad) = used.iter().find(|c| !known.channels.contains(c)) {
        return Some(Verdict::Forbidden(*bad));
    }
    Some(match used.iter().any(|c| known.radar.contains(c)) {
        true => Verdict::Radar,
        false => Verdict::Fine,
    })
}

/// All channels of 20 MHz that a wider one covers.
pub fn used(band: Band, channel: u32, width: u32) -> Vec<u32> {
    let first = match (band, channel) {
        (Band::Band5g, 36..=64) => 36,
        (Band::Band5g, 100..=144) => 100,
        (Band::Band5g, 149..) => 149,
        (Band::Band6g, 1..) => 1,
        // OpenWrt finds a second one that fits, or does without.
        _ => return vec![channel],
    };
    let count = (width / 20).max(1);
    let start = (channel - first) / 4 / count * count;
    (start..start + count).map(|i| first + 4 * i).collect()
}

/// The number in a mode such as VHT80. OpenWrt's default is 20.
pub fn width(mode: &str) -> u32 {
    let width = mode.trim_start_matches(|c: char| !c.is_ascii_digit());
    width.parse().unwrap_or(20)
}

pub fn country<'a>(site: &'a SiteSettings, radio: &'a Section) -> &'a str {
    match site.country.as_str() {
        "" => scalar(radio, "country"),
        country => country,
    }
}

/// Of all radios, for the country they are to have.
pub fn all_known(router: &Report, site: &SiteSettings) -> Vec<RadioChannels> {
    let radios = router.radios.iter();
    let known = radios.filter_map(|r| known(router, &r.name, country(site, r)));
    known.cloned().collect()
}

/// Refuses a new choice that would only turn off the Wi-Fi.
pub fn check(
    router: &Report,
    site: &SiteSettings,
    old: &[Radio],
    new: &[Radio],
) -> Result<(), String> {
    for wanted in new.iter().filter(|r| !r.disabled && !old.contains(r)) {
        let radio = router.radios.iter().find(|r| r.name == wanted.name);
        let Some((radio, band)) = radio.and_then(|r| Some((r, band_of(r)?))) else {
            continue;
        };
        let country = country(site, radio);
        let Some(known) = known(router, &radio.name, country) else {
            continue;
        };
        let channel = match wanted.channel.as_str() {
            "" => scalar(radio, "channel"),
            channel => channel,
        };
        let width = match wanted.width {
            0 => width(scalar(radio, "htmode")),
            width => width,
        };
        if let Some(Verdict::Forbidden(bad)) = judge(known, band, channel, width) {
            return Err(forbidden(&radio.name, country, channel, width, bad));
        }
    }
    Ok(())
}

pub fn forbidden(radio: &str, country: &str, channel: &str, width: u32, bad: u32) -> String {
    let place = match country {
        "" => "without a country".to_string(),
        country => format!("in {country}"),
    };
    match channel == bad.to_string() {
        true => {
            format!("{radio} may not use channel {channel} {place}, so its Wi-Fi would stay off")
        }
        false => format!(
            "With a width of {width} MHz, channel {channel} also needs channel {bad}, which {radio} \
             may not use {place}. Its Wi-Fi would stay off"
        ),
    }
}

/// By router, if its 2.4 GHz channel reaches into that of another one next to it. On the
/// same channel, they would take turns. Each with its name, all of one site.
pub fn overlaps(routers: &[(i64, &str, &Report)]) -> HashMap<i64, String> {
    /// How far a channel reaches.
    const NEXT: u32 = 5;
    let channels: Vec<BTreeSet<u32>> = (routers.iter())
        .map(|(_, _, report)| {
            let on_air = report.access_points.iter().filter(|a| a.frequency_mhz > 0);
            let on_air = on_air.map(|a| at(a.frequency_mhz));
            on_air
                .filter(|(b, _)| *b == Band::Band2g)
                .map(|(_, c)| c)
                .collect()
        })
        .collect();
    let mut found = HashMap::new();
    for (i, (id, ..)) in routers.iter().enumerate() {
        for own in &channels[i] {
            let others = (0..routers.len()).filter(|o| *o != i);
            let mut pairs = others.flat_map(|o| channels[o].iter().map(move |c| (o, *c)));
            if let Some((other, channel)) =
                pairs.find(|(_, c)| (1..NEXT).contains(&c.abs_diff(*own)))
            {
                let name = routers[other].1;
                found.insert(
                    *id,
                    format!("Channel {own} reaches into channel {channel} of {name}"),
                );
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::section;

    fn router(country: &str) -> Report {
        let options = [("band", "5g"), ("channel", "36"), ("htmode", "HE80")];
        Report {
            radios: vec![section("wifi-device", "radio0", &options)],
            radio_channels: vec![RadioChannels {
                radio: "radio0".into(),
                country: country.into(),
                channels: (36..=64).step_by(4).chain((100..=140).step_by(4)).collect(),
                radar: (52..=64).step_by(4).chain((100..=140).step_by(4)).collect(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_silent_radio_forbids_no_channel() {
        let mut router = router("CH");
        assert!(known(&router, "radio0", "CH").is_some());
        router.radio_channels[0].channels.clear();
        assert_eq!(known(&router, "radio0", "CH"), None);
    }

    #[test]
    fn wide_channels_need_all_their_parts() {
        let router = router("CH");
        let judge = |channel, width| judge(&router.radio_channels[0], Band::Band5g, channel, width);
        assert_eq!(judge("36", 80), Some(Verdict::Fine));
        assert_eq!(judge("48", 160), Some(Verdict::Radar));
        assert_eq!(judge("100", 20), Some(Verdict::Radar));
        assert_eq!(judge("140", 20), Some(Verdict::Radar));
        assert_eq!(judge("132", 80), Some(Verdict::Forbidden(144)));
        assert_eq!(judge("149", 20), Some(Verdict::Forbidden(149)));
        assert_eq!(judge("auto", 80), None);
        assert_eq!(used(Band::Band2g, 11, 40), [11]);
        assert_eq!(used(Band::Band5g, 157, 80), [149, 153, 157, 161]);
        assert_eq!(used(Band::Band6g, 37, 80), [33, 37, 41, 45]);
        assert_eq!(at(2437), (Band::Band2g, 6));
        assert_eq!(at(5500), (Band::Band5g, 100));
        assert_eq!(at(5975), (Band::Band6g, 5));
        assert_eq!((width("HE80"), width("NOHT"), width("")), (80, 20, 20));
    }

    #[test]
    fn refuses_only_new_mistakes() {
        let site = SiteSettings {
            country: "CH".into(),
            ..Default::default()
        };
        let radio = |channel: &str, disabled| Radio {
            name: "radio0".into(),
            channel: channel.into(),
            disabled,
            ..Default::default()
        };
        let set =
            |router, old: &[Radio], channel| check(router, &site, old, &[radio(channel, false)]);
        let here = router("CH");
        set(&here, &[], "36").unwrap();
        assert!(
            set(&here, &[], "149")
                .unwrap_err()
                .contains("channel 149 in CH")
        );
        assert!(
            set(&here, &[], "132")
                .unwrap_err()
                .contains("needs channel 144")
        );
        // It was saved before the router could tell, and nothing else can be saved otherwise.
        set(&here, &[radio("149", false)], "149").unwrap();
        check(&here, &site, &[], &[radio("149", true)]).unwrap();
        // The router will have another country, and then others.
        set(&router("00"), &[], "149").unwrap();
        assert_eq!(all_known(&router("00"), &site), []);
        assert_eq!(all_known(&here, &site).len(), 1);
    }

    #[test]
    fn finds_channels_that_reach_into_each_other() {
        let on = |mhz: &[u32]| Report {
            access_points: (mhz.iter())
                .map(|mhz| openwrt_mgmt_proto::v1::AccessPoint {
                    frequency_mhz: *mhz,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        // On 6 and 36, 7 and 100, twice on 1, and one that is silent.
        let all = [&[2437, 5180][..], &[2442, 5500], &[2412], &[2412], &[0]].map(on);
        let of = |ids: &[usize]| {
            let routers = ids
                .iter()
                .map(|i| (*i as i64, ["a", "b", "c", "d", "e"][*i], &all[*i]));
            overlaps(&routers.collect::<Vec<_>>())
        };
        let found = of(&[0, 1, 2, 3, 4]);
        assert_eq!(found.len(), 2);
        assert_eq!(found[&0], "Channel 6 reaches into channel 7 of b");
        assert_eq!(found[&1], "Channel 7 reaches into channel 6 of a");
        assert!(of(&[0, 2, 3, 4]).is_empty());
    }
}
