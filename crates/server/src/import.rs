//! Moves what a router has itself to the settings of its site.
//!
//! The router's own version is only turned off, except for fixed addresses,
//! which have no switch. Like all settings, this reaches the router once an
//! admin applies it: both happen in one step there, or not at all.

use crate::auth::DeviceId;
use crate::config::{load_device, load_site};
use crate::device::Event;
use crate::http::{Body, Proto, Result, refuse};
use crate::render::{Subnet, is_off, mac, scalar, values};
use crate::{App, edits, fleet, render};
use axum::extract::State;
use axum::http::StatusCode;
use openwrt_mgmt_proto::portal::{Import, ImportItem, ImportKind, ImportRequest};
use openwrt_mgmt_proto::settings::{
    Action, Band, DeviceSettings, Edit, Network, Reservation, Security, SiteSettings, Wifi,
};
use openwrt_mgmt_proto::v1::{Option as UciOption, Report, Section, WifiSecrets, option::Value};
use std::collections::BTreeMap;
use std::time::Duration;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// Something the router has, and what becomes of it.
struct Found<'a> {
    item: ImportItem,
    what: What<'a>,
}

enum What<'a> {
    Country(String),
    /// With the id of the site's own one, if it has it already.
    Network(&'a Section, Network),
    /// One section per radio.
    Wifi(Vec<&'a Section>, Wifi),
    Reservation(&'a Section, Reservation),
}

impl<'a> Found<'a> {
    fn new(kind: ImportKind, id: &str, name: &str, detail: String, what: What<'a>) -> Self {
        let item = ImportItem {
            key: format!("{} {id}", kind.as_str_name()),
            kind: kind.into(),
            name: name.into(),
            detail,
            ..Default::default()
        };
        Self { item, what }
    }
}

fn find<'a>(site: &SiteSettings, device: &DeviceSettings, router: &'a Report) -> Vec<Found<'a>> {
    let mut found = Vec::new();
    let country = router.radios.iter().map(|r| scalar(r, "country"));
    let country = country.into_iter().find(|c| !c.is_empty());
    if let Some(country) = country.filter(|c| site.country.is_empty() && *c != "00") {
        let what = What::Country(country.into());
        let detail = "Country for Wi-Fi".into();
        found.push(Found::new(ImportKind::Country, "", country, detail, what));
    }
    let is_new = |package: &str, section: &&Section| {
        !section.name.starts_with("mg") && !edits::has(device, package, section)
    };
    let networks = edits::sections(router, "network").filter(|s| s.r#type == "interface");
    found.extend(
        networks
            .filter(|s| is_new("network", s) && !is_off(s))
            .filter_map(|s| network(site, router, s)),
    );
    // Those that are not on the air are leftovers, such as the default one.
    let is_on = |s: &&Section| {
        let radios = values(s, "device");
        let mut radios = router.radios.iter().filter(|r| radios.contains(&&*r.name));
        !is_off(s) && ["", "ap"].contains(&scalar(s, "mode")) && radios.any(|r| !is_off(r))
    };
    let mut by_name: BTreeMap<&str, Vec<&Section>> = BTreeMap::new();
    for section in (router.other_wifi.iter()).filter(|s| is_new("wireless", s) && is_on(s)) {
        by_name
            .entry(scalar(section, "ssid"))
            .or_default()
            .push(section);
    }
    found.extend(
        by_name
            .into_iter()
            .map(|(ssid, sections)| wifi(site, router, ssid, sections)),
    );
    let hosts = edits::sections(router, "dhcp").filter(|s| s.r#type == "host");
    found.extend(
        hosts
            .filter(|s| is_new("dhcp", s))
            .filter_map(|s| reservation(site, s)),
    );
    found
}

fn network<'a>(site: &SiteSettings, router: &Report, section: &'a Section) -> Option<Found<'a>> {
    let own = ["lan", "wan", "wan6", "loopback"].contains(&section.name.as_str());
    if own || scalar(section, "proto") != "static" {
        return None;
    }
    let address = edits::address(section)?;
    let subnet = Subnet::parse(&address)?;
    let device = scalar(section, "device");
    // The VLAN is in the name of the device, or of a port of the bridge.
    let vlan_of = |name: &str| {
        name.rsplit_once('.')
            .and_then(|(_, vlan)| vlan.parse().ok())
    };
    let bridge = edits::sections(router, "network")
        .find(|s| s.r#type == "device" && scalar(s, "name") == device);
    let ports = bridge.map(|b| values(b, "ports")).unwrap_or_default();
    let vlan: Option<u32> = vlan_of(device).or_else(|| ports.into_iter().find_map(vlan_of));
    let known = site.networks.iter().find(|n| {
        Some(n.vlan) == vlan || Subnet::parse(&n.address).is_some_and(|s| s.overlaps(&subnet))
    });
    let free = || {
        site.networks
            .iter()
            .map(|n| n.vlan)
            .max()
            .unwrap_or(0)
            .max(10)
            + 10
    };
    let vlan = vlan.unwrap_or_else(free);
    let wanted = known.cloned().unwrap_or(Network {
        name: section.name.clone(),
        vlan,
        address: address.clone(),
        ..Default::default()
    });
    let detail = match known {
        Some(n) => format!("{address}, the site has it as {}", n.name),
        None => format!("{address}, VLAN {vlan}"),
    };
    let what = What::Network(section, wanted);
    let mut found = Found::new(
        ImportKind::Network,
        &section.name,
        &section.name,
        detail,
        what,
    );
    found.item.in_site = known.is_some();
    Some(found)
}

fn wifi<'a>(
    site: &SiteSettings,
    router: &Report,
    ssid: &str,
    sections: Vec<&'a Section>,
) -> Found<'a> {
    let known = site.wifi.iter().find(|w| w.ssid == ssid);
    let mut problem = String::new();
    let mut security = Vec::new();
    let mut bands = Vec::new();
    for section in &sections {
        security.push(match scalar(section, "encryption").split('+').next() {
            Some("" | "none") => Security::Open,
            Some("psk2" | "psk-mixed" | "psk") => Security::Wpa2,
            Some("sae-mixed") => Security::Wpa2Wpa3,
            Some("sae") => Security::Wpa3,
            _ => {
                problem = "Its kind of security is not supported here".into();
                Security::Unspecified
            }
        });
        let radios = values(section, "device");
        for radio in router.radios.iter().filter(|r| radios.contains(&&*r.name)) {
            bands.push(match scalar(radio, "band") {
                "2g" => Band::Band2g,
                "5g" => Band::Band5g,
                "6g" => Band::Band6g,
                _ => continue,
            });
        }
    }
    security.dedup();
    let security = match security[..] {
        [one] => one,
        _ if security.contains(&Security::Open) => {
            problem = "It is open on one band and needs a password on another".into();
            Security::Unspecified
        }
        _ => Security::Wpa2Wpa3,
    };
    let network = values(sections[0], "network")
        .first()
        .copied()
        .unwrap_or("lan");
    let names: Vec<&str> = (bands.iter())
        .map(|b| match b {
            Band::Band2g => "2.4 GHz",
            Band::Band5g => "5 GHz",
            _ => "6 GHz",
        })
        .collect();
    let mut detail = format!("{}, in {network}", names.join(" and "));
    if known.is_some() {
        detail += ", the site has one with this name";
        problem.clear();
    }
    let on = |option: &str| sections.iter().any(|s| scalar(s, option) == "1");
    let wanted = known.cloned().unwrap_or(Wifi {
        ssid: ssid.into(),
        security: security.into(),
        bands: bands.iter().map(|b| *b as i32).collect(),
        hidden: on("hidden"),
        isolate: on("isolate"),
        ..Default::default()
    });
    let what = What::Wifi(sections, wanted);
    let mut found = Found::new(ImportKind::Wifi, ssid, ssid, detail, what);
    found.item.in_site = known.is_some();
    found.item.problem = problem;
    found
}

fn reservation<'a>(site: &SiteSettings, section: &'a Section) -> Option<Found<'a>> {
    let (ip, macs) = (scalar(section, "ip"), values(section, "mac"));
    if ip.is_empty() || macs.is_empty() {
        return None;
    }
    let name: String = (scalar(section, "name").chars())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let name = match name.trim_matches('-') {
        "" => format!("device-{}", ip.replace(['.', ':'], "-")),
        name => name.chars().take(63).collect(),
    };
    let mac = mac(macs[0]);
    let known = (site.reservations.iter()).find(|r| Some(&r.mac) == mac.as_ref() && r.ip == ip);
    let clash = |r: &&Reservation| Some(&r.mac) == mac.as_ref() || r.ip == ip;
    let problem = if known.is_some() {
        String::new()
    } else if macs.len() > 1 || mac.is_none() {
        "It has several MAC addresses or patterns".into()
    } else if let Some(other) = site.reservations.iter().find(clash) {
        format!("The site has another fixed address for it: {}", other.name)
    } else if ip.parse::<std::net::Ipv4Addr>().is_err() {
        "Its address is not valid".into()
    } else {
        String::new()
    };
    let wanted = known.cloned().unwrap_or(Reservation {
        name: name.clone(),
        mac: mac.unwrap_or_default(),
        ip: ip.into(),
        ..Default::default()
    });
    let detail = format!("{ip}, {}", macs.join(" "));
    let what = What::Reservation(section, wanted);
    let id = format!("{ip} {}", macs.join(" "));
    let mut found = Found::new(ImportKind::Reservation, &id, &name, detail, what);
    found.item.in_site = known.is_some();
    found.item.problem = problem;
    Some(found)
}

/// Turns off something of the router, or removes it without a value.
fn retire(package: &str, section: &Section, option: Option<&str>, label: &str) -> Edit {
    let options = option.map(|name| UciOption {
        name: name.into(),
        value: Some(Value::Scalar("1".into())),
        ..Default::default()
    });
    Edit {
        action: match option {
            Some(_) => Action::Change,
            None => Action::Remove,
        }
        .into(),
        package: package.into(),
        r#type: section.r#type.clone(),
        name: section.name.clone(),
        origin: match section.name.is_empty() {
            true => edits::reference(section),
            false => Vec::new(),
        },
        options: options.into_iter().collect(),
        label: label.into(),
    }
}

/// Moves the chosen things. `secrets` has the passwords.
fn merge(
    site: &SiteSettings,
    device: &DeviceSettings,
    router: &Report,
    keys: &[String],
    secrets: &WifiSecrets,
) -> std::result::Result<(SiteSettings, DeviceSettings), String> {
    let (mut new_site, mut new_device) = (site.clone(), device.clone());
    let mut found = find(site, device, router);
    found.retain(|f| keys.contains(&f.item.key));
    if found.len() != keys.len() || found.is_empty() {
        return Err("The router changed in the meantime, look at it again".into());
    }
    if let Some(bad) = found.iter().find(|f| !f.item.problem.is_empty()) {
        return Err(format!("{}: {}", bad.item.name, bad.item.problem));
    }
    // Networks first, because Wi-Fi refers to them. They get their ids here.
    let mut networks: BTreeMap<&str, u32> = BTreeMap::from([("lan", 0), ("", 0)]);
    for found in &found {
        match &found.what {
            What::Country(country) => new_site.country.clone_from(country),
            What::Network(section, network) => {
                if network.id == 0 {
                    let mut network = network.clone();
                    let vlans: Vec<u32> = new_site.networks.iter().map(|n| n.vlan).collect();
                    // Two without a VLAN of their own got the same free one.
                    if vlans.contains(&network.vlan) {
                        network.vlan = vlans.into_iter().max().unwrap_or_default() + 10;
                    }
                    network.id = next_id(&mut new_site);
                    networks.insert(&section.name, network.id);
                    new_site.networks.push(network);
                } else {
                    networks.insert(&section.name, network.id);
                }
                let edits = &mut new_device.edits;
                edits.push(retire("network", section, Some("disabled"), &section.name));
                let pools = edits::sections(router, "dhcp")
                    .filter(|s| s.r#type == "dhcp" && scalar(s, "interface") == section.name);
                for pool in pools.filter(|s| !edits::has(device, "dhcp", s)) {
                    edits.push(retire("dhcp", pool, Some("ignore"), &section.name));
                }
            }
            _ => {}
        }
    }
    for found in &found {
        match &found.what {
            What::Wifi(sections, wifi) => {
                if wifi.id == 0 {
                    let mut wifi = wifi.clone();
                    let network = values(sections[0], "network");
                    let network = network.first().copied().unwrap_or_default();
                    wifi.network = *networks.get(network).ok_or_else(|| {
                        format!("{} is in the network {network}, import that too", wifi.ssid)
                    })?;
                    if wifi.security() != Security::Open {
                        wifi.password = password(sections, secrets)
                            .map_err(|e| format!("{}: {e}", wifi.ssid))?;
                    }
                    wifi.id = next_id(&mut new_site);
                    new_site.wifi.push(wifi);
                }
                for section in sections {
                    let label = scalar(section, "ssid");
                    let edit = retire("wireless", section, Some("disabled"), label);
                    new_device.edits.push(edit);
                }
            }
            What::Reservation(section, reservation) => {
                if reservation.id == 0 {
                    let mut reservation = reservation.clone();
                    reservation.id = next_id(&mut new_site);
                    new_site.reservations.push(reservation);
                }
                let edit = retire("dhcp", section, None, &reservation.name);
                new_device.edits.push(edit);
            }
            _ => {}
        }
    }
    // Everything has its id already, so there is nothing newer to compare with.
    let new_site = render::check_site(new_site.clone(), &new_site)?;
    render::check_device(&mut new_device, device)?;
    Ok((new_site, new_device))
}

fn next_id(site: &mut SiteSettings) -> u32 {
    site.last_id += 1;
    site.last_id
}

fn password(sections: &[&Section], secrets: &WifiSecrets) -> std::result::Result<String, String> {
    let mut keys: Vec<&str> = (sections.iter())
        .filter_map(|section| {
            let same =
                |s: &&Section| s.name == section.name && s.fingerprint == section.fingerprint;
            Some(scalar(secrets.networks.iter().find(same)?, "key"))
        })
        .collect();
    let complete = keys.len() == sections.len();
    keys.sort();
    keys.dedup();
    match keys[..] {
        [key] if complete && !key.is_empty() => Ok(key.into()),
        [_, _, ..] => Err("it has different passwords on its bands".into()),
        _ => Err("it changed on the router in the meantime, try again in a minute".into()),
    }
}

pub async fn list(State(app): State<App>, DeviceId(id): DeviceId) -> Result<Proto<Import>> {
    let device = load_device(&app, id).await?;
    let (_, sealed, _) = load_site(&app, device.site).await?;
    let site = fleet::open_site(&app, device.site, sealed.as_deref()).map_err(refuse)?;
    let found = match device.full_control {
        true => find(&site, &device.settings, &device.report),
        false => Vec::new(),
    };
    Ok(Proto(Import {
        items: found.into_iter().map(|f| f.item).collect(),
    }))
}

pub async fn import(
    State(app): State<App>,
    DeviceId(id): DeviceId,
    Body(request): Body<ImportRequest>,
) -> Result<StatusCode> {
    let device = load_device(&app, id).await?;
    let (_, sealed, version) = load_site(&app, device.site).await?;
    let site = fleet::open_site(&app, device.site, sealed.as_deref()).map_err(refuse)?;
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    if !device.full_control {
        return Err(refuse("Update the agent on this router first"));
    }
    let wifi = |key: &String| key.starts_with(ImportKind::Wifi.as_str_name());
    let secrets = match request.keys.iter().any(wifi) {
        true => {
            let (sender, answer) = tokio::sync::oneshot::channel();
            app.0.online.send(id, Event::ReadWifi(sender));
            // Dropped at once if the router is not connected.
            let answer = tokio::time::timeout(ANSWER_TIMEOUT, answer).await;
            answer.ok().and_then(|a| a.ok()).ok_or_else(|| {
                refuse("The router has to be online, as it has the Wi-Fi passwords")
            })?
        }
        false => WifiSecrets::default(),
    };
    let old = device.settings;
    let merged = merge(&site, &old, &device.report, &request.keys, &secrets);
    let (new_site, new_device) = merged.map_err(refuse)?;

    let mut tx = app.0.db.begin().await?;
    let saved = sqlx::query(
        "UPDATE site SET settings = $2, settings_version = settings_version + 1
         WHERE id = $1 AND settings_version = $3",
    )
    .bind(device.site)
    .bind(vault.seal(&fleet::site_place(device.site), &new_site))
    .bind(version)
    .execute(&mut *tx)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(refuse("Someone else changed the site, try again"));
    }
    crate::config::store_device(vault, &mut *tx, id, &new_device).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::v1::Package;

    fn section(kind: &str, name: &str, options: &[(&str, &str)]) -> Section {
        let option = |(name, value): &(&str, &str)| UciOption {
            name: name.to_string(),
            value: Some(Value::Scalar(value.to_string())),
            ..Default::default()
        };
        Section {
            r#type: kind.into(),
            name: name.into(),
            options: options.iter().map(option).collect(),
            ..Default::default()
        }
    }

    fn router() -> Report {
        let wifi = |name, radio, ssid, network| {
            let options = [
                ("device", radio),
                ("mode", "ap"),
                ("ssid", ssid),
                ("encryption", "sae-mixed"),
                ("network", network),
            ];
            section("wifi-iface", name, &options)
        };
        let package = |name: &str, sections| Package {
            name: name.into(),
            sections,
        };
        Report {
            radios: vec![
                section(
                    "wifi-device",
                    "radio0",
                    &[("band", "2g"), ("country", "CH")],
                ),
                section("wifi-device", "radio1", &[("band", "5g")]),
                section(
                    "wifi-device",
                    "radio2",
                    &[("band", "5g"), ("disabled", "1")],
                ),
            ],
            other_wifi: vec![
                wifi("wifinet0", "radio0", "Home", "lan"),
                wifi("wifinet1", "radio1", "Home", "lan"),
                wifi("wifinet2", "radio1", "Visitors", "guest"),
                wifi("default_radio2", "radio2", "OpenWrt", "lan"),
            ],
            lan_device: "br-lan".into(),
            lan_address: "192.168.1.1/24".into(),
            config: vec![
                package(
                    "network",
                    vec![
                        section("interface", "lan", &[("proto", "static")]),
                        section(
                            "interface",
                            "guest",
                            &[
                                ("proto", "static"),
                                ("device", "br-lan.30"),
                                ("ipaddr", "10.0.30.1"),
                                ("netmask", "255.255.255.0"),
                            ],
                        ),
                    ],
                ),
                package(
                    "dhcp",
                    vec![
                        section("dhcp", "guest", &[("interface", "guest")]),
                        section(
                            "host",
                            "",
                            &[
                                ("name", "My TV"),
                                ("mac", "02:00:00:AA:BB:CC"),
                                ("ip", "192.168.1.20"),
                            ],
                        ),
                    ],
                ),
            ],
            ..Default::default()
        }
    }

    fn secrets(router: &Report) -> WifiSecrets {
        let networks = router.other_wifi.iter().map(|s| Section {
            options: section("", "", &[("key", "correct horse")]).options,
            ..s.clone()
        });
        WifiSecrets {
            networks: networks.collect(),
        }
    }

    fn keys(site: &SiteSettings, device: &DeviceSettings, router: &Report) -> Vec<String> {
        let found = find(site, device, router).into_iter();
        found.map(|f| f.item.key).collect()
    }

    #[test]
    fn everything_moves_to_an_empty_site() {
        let router = router();
        let (site, device) = Default::default();
        let all = keys(&site, &device, &router);
        // Without the leftover that is not on the air.
        assert_eq!(all.len(), 5, "{all:?}");
        let (site, device) = merge(&site, &device, &router, &all, &secrets(&router)).unwrap();
        assert_eq!(site.country, "CH");
        let guest = &site.networks[0];
        assert_eq!((guest.vlan, guest.address.as_str()), (30, "10.0.30.1/24"));
        assert_eq!(site.wifi.len(), 2);
        assert_eq!((site.wifi[0].bands.len(), site.wifi[0].network), (2, 0));
        assert_eq!(site.wifi[1].network, guest.id);
        assert_eq!(site.wifi[1].password, "correct horse");
        assert_eq!(site.reservations[0].name, "My-TV");

        // Everything is dealt with, and what the router gets fits together.
        assert!(keys(&site, &device, &router).is_empty());
        let packages = render::render(&site, &device, &router, &[], 1).unwrap();
        let sections = |name: &str| {
            let package = packages.iter().find(|p| p.name == name).unwrap();
            package.sections.iter()
        };
        assert!(sections("network").any(|s| s.name == "guest" && s.patch));
        assert!(sections("dhcp").any(|s| s.r#type == "host" && s.remove));
        assert!(sections("wireless").any(|s| s.name == "wifinet0" && s.patch));
        for package in &packages {
            let mut names: Vec<_> = package.sections.iter().map(|s| &s.name).collect();
            names.sort();
            let count = names.len();
            names.dedup();
            assert_eq!(names.len(), count, "{}", package.name);
        }
    }

    #[test]
    fn blends_with_what_the_site_has() {
        let router = router();
        let (empty, device) = Default::default();
        let all = keys(&empty, &device, &router);
        let (site, _) = merge(&empty, &device, &router, &all, &secrets(&router)).unwrap();
        // A second router with the same config only turns off its own.
        let found = find(&site, &device, &router);
        assert_eq!(found.len(), 4);
        assert!(
            found
                .iter()
                .all(|f| f.item.in_site && f.item.problem.is_empty())
        );
        let all = keys(&site, &device, &router);
        let (same, second) = merge(&site, &device, &router, &all, &Default::default()).unwrap();
        assert_eq!(same, site);
        assert!(!second.edits.is_empty());

        // Something else with the same address.
        let mut other = site.clone();
        other.reservations[0].mac = "02:00:00:00:00:01".into();
        let found = find(&other, &device, &router);
        assert!(found.iter().any(|f| f.item.problem.contains("My-TV")));
    }

    #[test]
    fn nothing_is_moved_halfway() {
        let router = router();
        let (site, device): (SiteSettings, DeviceSettings) = Default::default();
        let all = keys(&site, &device, &router);
        let try_merge = |keys: &[String], secrets: &WifiSecrets| {
            merge(&site, &device, &router, keys, secrets).unwrap_err()
        };
        let visitors: Vec<_> = (all.iter())
            .filter(|k| k.contains("Visitors"))
            .cloned()
            .collect();
        assert!(try_merge(&visitors, &secrets(&router)).contains("import that too"));
        assert!(try_merge(&all, &Default::default()).contains("try again"));
        let mut different = secrets(&router);
        different.networks[1].options[0].value = Some(Value::Scalar("another one".into()));
        assert!(try_merge(&all, &different).contains("different passwords"));
        assert!(try_merge(&["x".into()], &Default::default()).contains("look at it again"));
    }
}
