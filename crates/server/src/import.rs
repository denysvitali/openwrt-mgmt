//! Brings what a router has itself to the settings of its site.
//!
//! Its networks stay as they are. The site only learns about them, so that
//! access points can offer them too. Wi-Fi and fixed addresses move: the
//! router's own version is turned off, or removed if it has no switch. Like all
//! settings, this reaches the router once an admin applies it, and then the new
//! version comes in the same step as the old one goes.

use crate::auth::{Access, DeviceId};
use crate::config::{load_device, load_site};
use crate::device::Event;
use crate::events::{self, About};
use crate::http::{Body, Proto, Result, refuse};
use crate::own::{Own, is_from_site};
use crate::render::{Subnet, is_off, mac, scalar, values};
use crate::{App, edits, fleet, render};
use axum::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use openwrt_mgmt_proto::portal::{EventKind, Import, ImportItem, ImportKind, ImportRequest};
use openwrt_mgmt_proto::settings::{
    Action, DeviceSettings, Edit, Network, OwnNetwork, Radio, Reservation, Security, SiteSettings,
    Wifi,
};
use openwrt_mgmt_proto::v1::{Option as UciOption, Report, Section, WifiSecrets, option::Value};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// Which options of Wi-Fi are moved, or do not matter for the site.
const MOVED: [&str; 9] = [
    "device",
    "mode",
    "network",
    "ssid",
    "encryption",
    "key",
    "hidden",
    "isolate",
    "disabled",
];
/// What fast roaming stands for. Routers work out the last ones themselves.
const ROAMING: [&str; 4] = [
    "ieee80211r",
    "ieee80211k",
    "mobility_domain",
    "ft_psk_generate_local",
];
const OLD_AGENT: &str = "Update the agent on this router first, because it does not report \
                         everything about its Wi-Fi, such as a MAC filter";
const KEEPS_PASSWORDS: &str = "The router does not give out Wi-Fi passwords. Only someone on the \
                               router itself can change that.";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// Something the router has, and what becomes of it. Without an id, the site
/// does not have it yet.
struct Found<'a> {
    item: ImportItem,
    what: What<'a>,
}

enum What<'a> {
    Country(String),
    /// With what the router calls it.
    Network(&'a str, Network),
    /// One section per radio.
    Wifi(Vec<&'a Section>, Wifi),
    Reservation(&'a Section, Reservation),
}

impl<'a> Found<'a> {
    fn new(kind: ImportKind, id: &str, name: &str, detail: String, what: What<'a>) -> Self {
        let item = ImportItem {
            key: key(kind, id),
            kind: kind.into(),
            name: name.into(),
            detail,
            ..Default::default()
        };
        Self { item, what }
    }
}

fn key(kind: ImportKind, id: &str) -> String {
    format!("{} {id}", kind.as_str_name())
}

pub fn wifi_key(ssid: &str) -> String {
    key(ImportKind::Wifi, ssid)
}

/// The router's own Wi-Fi networks that are on the air, by name. The others are
/// leftovers, such as the default one.
fn own_wifi<'a>(own: &Own<'a>) -> BTreeMap<&'a str, Vec<&'a Section>> {
    let radios = &own.router.radios;
    let is_on = |s: &&Section| {
        let on = values(s, "device");
        let mut radios = radios.iter().filter(|r| on.contains(&&*r.name));
        !is_off(s) && ["", "ap"].contains(&scalar(s, "mode")) && radios.any(|r| !is_off(r))
    };
    let mut by_name: BTreeMap<&str, Vec<&Section>> = BTreeMap::new();
    let all = own.router.other_wifi.iter();
    for section in all.filter(|s| is_new(own, "wireless", s) && is_on(s)) {
        let name = scalar(section, "ssid");
        by_name.entry(name).or_default().push(section);
    }
    by_name
}

/// Neither from the site nor changed by an admin.
fn is_new(own: &Own, package: &str, section: &Section) -> bool {
    !is_from_site(&section.name) && !edits::has(own.device, package, section)
}

fn find<'a>(site: &SiteSettings, own: &'a Own) -> Vec<Found<'a>> {
    let mut found = Vec::new();
    let country = own.router.radios.iter().map(|r| scalar(r, "country"));
    let country = country.into_iter().find(|c| !c.is_empty());
    if let Some(country) = country.filter(|c| site.country.is_empty() && *c != "00") {
        let what = What::Country(country.into());
        let detail = "Country for Wi-Fi".into();
        found.push(Found::new(ImportKind::Country, "", country, detail, what));
    }
    let networks: Vec<Found> = own
        .interfaces()
        .filter_map(|s| network(site, own, s))
        .collect();
    let importable: Vec<&str> = (networks.iter())
        .filter(|f| f.item.problem.is_empty())
        .map(|f| f.item.name.as_str())
        .collect();
    let wifi = own_wifi(own).into_iter();
    let wifi: Vec<Found> = wifi
        .map(|(ssid, sections)| wifi_network(site, own, ssid, sections, &importable))
        .collect();
    let hosts = edits::sections(own.router, "dhcp").filter(|s| s.r#type == "host");
    let hosts = hosts.filter(|s| is_new(own, "dhcp", s));
    found.extend(networks);
    found.extend(wifi);
    found.extend(hosts.filter_map(|s| reservation(site, s)));
    found
}

fn network<'a>(site: &SiteSettings, own: &Own, section: &'a Section) -> Option<Found<'a>> {
    let name = section.name.as_str();
    let uplink = &own.router.uplink_device;
    // The way to the internet is not for the site.
    let is_uplink = ["loopback", "wan", "wan6"].contains(&name)
        || !scalar(section, "gateway").is_empty()
        || !uplink.is_empty() && scalar(section, "device") == uplink;
    let normal = ["static", "dhcp", "none"].contains(&scalar(section, "proto"));
    if is_uplink || !normal || own.id(name).is_some() {
        return None;
    }
    let vlan = own.vlan(section).filter(|v| (2..=4094).contains(v));
    let address = edits::addresses(section).into_iter().next();
    let subnet = address.as_deref().and_then(Subnet::parse);
    let same = |n: &&Network| {
        let theirs = Subnet::parse(&n.address);
        Some(n.vlan) == vlan || matches!((theirs, subnet), (Some(a), Some(b)) if a.overlaps(&b))
    };
    let known = site.networks.iter().find(same);
    let mut detail: Vec<String> = address.iter().cloned().collect();
    detail.push(match vlan {
        Some(vlan) => format!("VLAN {vlan}"),
        None => "not on a VLAN, so access points cannot offer it".into(),
    });
    let mut problem = String::new();
    let wanted = match (known, address) {
        (Some(known), _) => {
            detail.push(format!("the site has it as {}", known.name));
            if let Some(vlan) = vlan.filter(|v| *v != known.vlan) {
                problem = format!(
                    "{} is on VLAN {} in the site, not {vlan}",
                    known.name, known.vlan
                );
            }
            known.clone()
        }
        (None, Some(address)) => {
            if render::network_address(&address).is_none() {
                problem = "A network of a site has a private address, with 16 to 29 bits for the \
                           network"
                    .into();
            }
            let highest = site.networks.iter().map(|n| n.vlan).max();
            Network {
                name: name.chars().take(32).collect(),
                vlan: vlan.unwrap_or_else(|| highest.unwrap_or(0).max(10) + 10),
                address,
                ..Default::default()
            }
        }
        // An access point only has those that the gateway hands out.
        (None, None) => return None,
    };
    let what = What::Network(name, wanted);
    let mut found = Found::new(ImportKind::Network, name, name, detail.join(", "), what);
    found.item.in_site = known.is_some();
    found.item.problem = problem;
    Some(found)
}

fn wifi_network<'a>(
    site: &SiteSettings,
    own: &Own,
    ssid: &str,
    sections: Vec<&'a Section>,
    importable: &[&str],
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
        let radios = (own.router.radios.iter()).filter(|r| radios.contains(&&*r.name));
        bands.extend(radios.filter_map(render::band_of));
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
    let networks: BTreeSet<&str> = sections.iter().map(|s| scalar(s, "network")).collect();
    let network = networks.first().copied().unwrap_or_default();
    let mut detail = vec![render::band_names(&bands)];
    detail.push(match own.id(network) {
        Some(0) => "in the LAN".into(),
        _ if network.is_empty() => "in no network".into(),
        _ => format!("in {network}"),
    });
    if let Some(known) = known {
        let there = site.networks.iter().find(|n| n.id == known.network);
        let there = there.map_or("the LAN", |n| &n.name);
        detail.push(match own.id(network) == Some(known.network) {
            true => "the site has it too".into(),
            false => format!("the site has it in {there}"),
        });
    } else if networks.len() > 1 {
        problem = "It is in different networks on its bands".into();
    } else if own.id(network).is_none() && !importable.contains(&network) {
        problem = "Its network is not one of the site and cannot be imported".into();
    }
    let has = |names: &[&str]| {
        let mut options = sections.iter().flat_map(|s| &s.options);
        options.any(|o| names.contains(&&*o.name))
    };
    // Without these, more devices could join than before, or fewer.
    let protection = if has(&["macfilter"]) {
        Some("a MAC filter")
    } else if has(&["wifi_station", "wpa_psk_file", "sae_password_file", "ppsk"]) {
        Some("passwords per device")
    } else {
        None
    };
    if let Some(protection) = protection {
        problem = format!("It has {protection}, which the Wi-Fi of a site cannot have");
    }
    let on = |option: &str| sections.iter().any(|s| scalar(s, option) == "1");
    let wanted = known.cloned().unwrap_or(Wifi {
        ssid: ssid.into(),
        security: security.into(),
        bands: bands.iter().map(|b| *b as i32).collect(),
        hidden: on("hidden"),
        isolate: on("isolate"),
        fast_roaming: security != Security::Open && on("ieee80211r"),
        ..Default::default()
    });
    let options = sections.iter().flat_map(|s| &s.options);
    let left: BTreeSet<&str> = options
        .map(|o| o.name.as_str())
        .filter(|name| !MOVED.contains(name))
        .filter(|name| !(wanted.fast_roaming && ROAMING.contains(name)))
        .map(|name| match name {
            "maxassoc" => "the client limit",
            "ieee80211r" => "fast roaming",
            name => name,
        })
        .collect();
    if protection.is_none() && !left.is_empty() {
        let left: Vec<_> = left.into_iter().collect();
        detail.push(format!("not taken over: {}", left.join(", ")));
    }
    let what = What::Wifi(sections, wanted);
    let mut found = Found::new(ImportKind::Wifi, ssid, ssid, detail.join(", "), what);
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
    let own = Own::new(device, router);
    // Everything else depends on which one it is.
    own.find(0, "")?;
    let mut found = find(site, &own);
    found.retain(|f| keys.contains(&f.item.key));
    if found.len() != keys.len() || found.is_empty() {
        return Err("The router changed in the meantime, look at it again".into());
    }
    if let Some(bad) = found.iter().find(|f| !f.item.problem.is_empty()) {
        return Err(format!("{}: {}", bad.item.name, bad.item.problem));
    }
    // Networks first, because Wi-Fi refers to them. They get their ids here.
    for found in &found {
        match &found.what {
            What::Country(country) => new_site.country.clone_from(country),
            What::Network(name, network) => {
                let mut network = network.clone();
                if network.id == 0 {
                    let vlans: Vec<u32> = new_site.networks.iter().map(|n| n.vlan).collect();
                    // Two without a VLAN of their own got the same free one.
                    if vlans.contains(&network.vlan) {
                        network.vlan = vlans.into_iter().max().unwrap_or_default() + 10;
                    }
                    network.id = next_id(&mut new_site);
                    new_site.networks.push(network.clone());
                }
                new_device.own_networks.push(OwnNetwork {
                    network: network.id,
                    interface: name.to_string(),
                });
            }
            _ => {}
        }
    }
    let own = Own::new(&new_device, router);
    let mut retired = Vec::new();
    for found in &found {
        match &found.what {
            What::Wifi(sections, wifi) => {
                let password = match scalar(sections[0], "encryption") {
                    "" | "none" => String::new(),
                    _ => password(sections, secrets).map_err(|e| format!("{}: {e}", wifi.ssid))?,
                };
                if wifi.id == 0 {
                    let network = scalar(sections[0], "network");
                    let mut wifi = wifi.clone();
                    wifi.network = own.id(network).ok_or_else(|| {
                        format!("{} is in the network {network}, import that too", wifi.ssid)
                    })?;
                    wifi.password = password;
                    wifi.id = next_id(&mut new_site);
                    new_site.wifi.push(wifi);
                } else if wifi.password != password {
                    return Err(format!(
                        "{} has another password on this router than in the site, so devices could \
                         not join anymore. Make them the same first, or turn off the router's own \
                         one under Wi-Fi.",
                        wifi.ssid
                    ));
                }
                let label = &wifi.ssid;
                let edits = sections.iter();
                retired.extend(edits.map(|s| retire("wireless", s, Some("disabled"), label)));
            }
            What::Reservation(section, reservation) => {
                if reservation.id == 0 {
                    let mut reservation = reservation.clone();
                    reservation.id = next_id(&mut new_site);
                    new_site.reservations.push(reservation);
                }
                retired.push(retire("dhcp", section, None, &reservation.name));
            }
            _ => {}
        }
    }
    new_device.edits.extend(retired);
    // Its own one goes, so it needs that of the site.
    (new_device.left_out_wifi).retain(|id| {
        !(found.iter()).any(|f| matches!(&f.what, What::Wifi(_, wifi) if wifi.id == *id))
    });
    // A radio that is off stays off, although the site has Wi-Fi for it now.
    let has_wifi = found.iter().any(|f| matches!(f.what, What::Wifi(..)));
    for radio in router.radios.iter().filter(|r| has_wifi && is_off(r)) {
        if !new_device.radios.iter().any(|r| r.name == radio.name) {
            new_device.radios.push(Radio {
                name: radio.name.clone(),
                disabled: true,
                ..Default::default()
            });
        }
    }
    // Everything has its id already, so there is nothing newer to compare with.
    let new_site = render::check_site(new_site.clone(), &new_site)?;
    render::check_device(&mut new_device, device, &new_site)?;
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
    let limits = device.report.limits.unwrap_or_default();
    let items = match device.full_control {
        true => find(&site, &Own::new(&device.settings, &device.report))
            .into_iter()
            .map(|mut f| {
                if matches!(f.what, What::Wifi(..)) && !device.all_wifi_options {
                    f.item.problem = OLD_AGENT.into();
                }
                if matches!(f.what, What::Wifi(..)) && limits.no_wifi_passwords {
                    f.item.problem = KEEPS_PASSWORDS.into();
                }
                f.item
            })
            .collect(),
        false => Vec::new(),
    };
    Ok(Proto(Import { items }))
}

pub async fn import(
    State(app): State<App>,
    Extension(access): Extension<Access>,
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
    let has_wifi = request.keys.iter().any(wifi);
    if has_wifi && !device.all_wifi_options {
        return Err(refuse(OLD_AGENT));
    }
    let limits = device.report.limits.unwrap_or_default();
    if has_wifi && limits.no_wifi_passwords {
        return Err(refuse(KEEPS_PASSWORDS));
    }
    let secrets = match has_wifi {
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
    let kind = EventKind::Imported;
    events::record(&mut tx, About::Device(id), kind, &access.actor.name, "").await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{access_point, gateway, package, section};
    use openwrt_mgmt_proto::v1::Package;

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
                        section("device", "", &[("name", "br-lan"), ("type", "bridge")]),
                        section(
                            "interface",
                            "lan",
                            &[("proto", "static"), ("device", "br-lan")],
                        ),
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
                                ("name", "My-TV"),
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
            options: section("", "", &[("key", "correct-horse")]).options,
            ..s.clone()
        });
        WifiSecrets {
            networks: networks.collect(),
        }
    }

    fn items(site: &SiteSettings, device: &DeviceSettings, router: &Report) -> Vec<ImportItem> {
        let own = Own::new(device, router);
        let found = find(site, &own).into_iter();
        found.map(|f| f.item).collect()
    }

    fn keys(site: &SiteSettings, device: &DeviceSettings, router: &Report) -> Vec<String> {
        let items = items(site, device, router).into_iter();
        items
            .filter(|i| i.problem.is_empty())
            .map(|i| i.key)
            .collect()
    }

    fn names<'a>(packages: &'a [Package], package: &str) -> Vec<&'a str> {
        let mut packages = packages.iter().filter(|p| p.name == package);
        let sections = packages.next().map(|p| &p.sections);
        let names = sections.into_iter().flatten().map(|s| s.name.as_str());
        names.collect()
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
        assert_eq!(site.wifi[1].password, "correct-horse");
        assert_eq!(site.reservations[0].name, "My-TV");

        // Everything is dealt with, and what the router gets fits together.
        assert!(items(&site, &device, &router).is_empty());
        let packages = render::render(&site, &device, &router, &[], 1).unwrap();
        // Its own network stays as it is, and the site's Wi-Fi goes there.
        assert_eq!(names(&packages, "network"), [""; 0]);
        let wifi = names(&packages, "wireless");
        assert_eq!(
            wifi,
            [
                "wifinet0",
                "wifinet1",
                "wifinet2",
                "radio0",
                "mgw2_radio0",
                "radio1",
                "mgw2_radio1",
                "mgw3_radio1",
                "radio2",
            ]
        );
        let wireless = &packages.iter().find(|p| p.name == "wireless").unwrap();
        let network = |i: usize| scalar(&wireless.sections[i], "network");
        assert_eq!((network(4), network(7)), ("lan", "guest"));
        // The one that was off stays off.
        assert!(is_off(&wireless.sections[8]) && !is_off(&wireless.sections[5]));
        let dhcp = &packages.iter().find(|p| p.name == "dhcp").unwrap();
        assert!(dhcp.sections[0].remove && dhcp.sections[1].name == "mgh4");
    }

    #[test]
    fn two_routers_of_a_real_site_blend() {
        let (router, ap) = (gateway(), access_point());
        let (empty, mut device): (SiteSettings, DeviceSettings) = Default::default();
        let all = keys(&empty, &device, &router);
        let error = merge(&empty, &device, &router, &all, &secrets(&router)).unwrap_err();
        assert!(error.contains("no network called lan"), "{error}");

        device.own_networks.push(OwnNetwork {
            network: 0,
            interface: "VLAN30".into(),
        });
        let all = keys(&empty, &device, &router);
        // Without the way to the internet.
        assert_eq!(all.len(), 4, "{all:?}");
        let (site, device) = merge(&empty, &device, &router, &all, &secrets(&router)).unwrap();
        let things = &site.networks[0];
        assert_eq!((things.name.as_str(), things.vlan), ("VLAN20", 20));
        assert_eq!(
            (site.wifi[0].ssid.as_str(), site.wifi[0].network),
            ("Home", 0)
        );
        assert_eq!(site.wifi[1].network, things.id);
        let packages = render::render(&site, &device, &router, &[], 1).unwrap();
        assert_eq!(names(&packages, "network"), [""; 0]);
        let wireless = &packages.iter().find(|p| p.name == "wireless").unwrap();
        let networks: Vec<_> = (wireless.sections.iter())
            .filter(|s| is_from_site(&s.name))
            .map(|s| (s.name.as_str(), scalar(s, "network")))
            .collect();
        assert_eq!(
            networks,
            [
                ("mgw2_radio0", "VLAN30"),
                ("mgw3_radio0", "VLAN20"),
                ("mgw2_radio1", "VLAN30")
            ]
        );

        // The access point gets the same Wi-Fi, in its own LAN and in the VLAN.
        let mut device = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        let found = items(&site, &device, &ap);
        let details: Vec<_> = found.iter().map(|i| i.detail.as_str()).collect();
        assert_eq!(
            details,
            [
                "2.4 and 5 GHz, in the LAN, the site has it too",
                "2.4 GHz, in the LAN, the site has it in VLAN20",
            ]
        );
        let all = keys(&site, &device, &ap);
        let mut different = secrets(&ap);
        different.networks[0].options[0].value = Some(Value::Scalar("something-else".into()));
        different.networks[1].options[0].value = Some(Value::Scalar("something-else".into()));
        let error = merge(&site, &device, &ap, &all, &different).unwrap_err();
        assert!(error.contains("Home has another password"), "{error}");
        let (same, merged) = merge(&site, &device, &ap, &all, &secrets(&ap)).unwrap();
        assert_eq!(same, site);
        device = merged;
        let packages = render::render(&site, &device, &ap, &[], 1).unwrap();
        let own = format!("mg{}", things.id);
        assert_eq!(
            names(&packages, "network"),
            [&format!("mgb{}", things.id), &own]
        );
        let bridge = &packages[0].sections[0];
        assert_eq!(values(bridge, "ports"), ["br-lan.20"]);
    }

    #[test]
    fn blends_with_what_the_site_has() {
        let router = router();
        let (empty, device) = Default::default();
        let all = keys(&empty, &device, &router);
        let (site, _) = merge(&empty, &device, &router, &all, &secrets(&router)).unwrap();
        // A second router with the same config only turns off its own.
        let found = items(&site, &device, &router);
        assert_eq!(found.len(), 4);
        assert!(found.iter().all(|i| i.in_site && i.problem.is_empty()));
        let all = keys(&site, &device, &router);
        let (same, second) = merge(&site, &device, &router, &all, &secrets(&router)).unwrap();
        assert_eq!(same, site);
        assert_eq!((second.own_networks.len(), second.edits.len()), (1, 4));
        // It did not have the one of the site, but its own is turned off now.
        let without = DeviceSettings {
            left_out_wifi: vec![site.wifi[0].id],
            ..Default::default()
        };
        let (_, second) = merge(&site, &without, &router, &all, &secrets(&router)).unwrap();
        assert!(second.left_out_wifi.is_empty());

        // Something else with the same address, and the same network elsewhere.
        let mut other = site.clone();
        other.reservations[0].mac = "02:00:00:00:00:01".into();
        other.networks[0].vlan = 20;
        let problems = |text: &str| {
            let found = items(&other, &device, &router);
            found.iter().filter(|i| i.problem.contains(text)).count()
        };
        assert_eq!((problems("My-TV"), problems("VLAN 20 in the site")), (1, 1));
    }

    #[test]
    fn protections_do_not_get_lost() {
        let mut router = router();
        let mut set = |i: usize, name: &str| {
            router.other_wifi[i].options.push(UciOption {
                name: name.into(),
                hidden: true,
                ..Default::default()
            });
        };
        set(0, "maxassoc");
        set(1, "wmm");
        set(1, "key");
        set(2, "macfilter");
        for own in &mut router.other_wifi[..2] {
            let roaming = section("", "", &[("ieee80211r", "1"), ("mobility_domain", "4f57")]);
            own.options.extend(roaming.options);
        }
        let (site, device) = Default::default();
        let found = items(&site, &device, &router);
        let find = |name: &str| found.iter().find(|i| i.name == name).unwrap();
        assert_eq!(find("Home").problem, "");
        let left = "not taken over: the client limit, wmm";
        assert!(find("Home").detail.ends_with(left), "{found:?}");
        assert!(find("Visitors").problem.contains("a MAC filter"));
        let home = [find("Home").key.clone()];
        let (merged, _) = merge(&site, &device, &router, &home, &secrets(&router)).unwrap();
        assert!(merged.wifi[0].fast_roaming);

        router.other_wifi[2].options.pop();
        let passwords = section("", "", &[("wifi_station", "")]).options;
        router.other_wifi[2].options.extend(passwords);
        let found = items(&site, &device, &router);
        let visitors = found.iter().find(|i| i.name == "Visitors").unwrap();
        assert!(visitors.problem.contains("passwords per device"));

        // Also if the site has it, as that would let in everyone with the password.
        let site = SiteSettings {
            wifi: vec![Wifi {
                ssid: "Visitors".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let found = items(&site, &device, &router);
        let visitors = found.iter().find(|i| i.name == "Visitors").unwrap();
        assert!(visitors.in_site && !visitors.problem.is_empty());
    }

    #[test]
    fn nothing_is_moved_halfway() {
        let router = router();
        let (site, device): (SiteSettings, DeviceSettings) = Default::default();
        let all = keys(&site, &device, &router);
        let try_merge = |keys: &[String], secrets: &WifiSecrets| {
            merge(&site, &device, &router, keys, secrets).unwrap_err()
        };
        let visitors = [key(ImportKind::Wifi, "Visitors")];
        assert!(try_merge(&visitors, &secrets(&router)).contains("import that too"));
        assert!(try_merge(&all, &Default::default()).contains("try again"));
        let mut different = secrets(&router);
        different.networks[1].options[0].value = Some(Value::Scalar("another one".into()));
        assert!(try_merge(&all, &different).contains("different passwords"));
        assert!(try_merge(&["x".into()], &Default::default()).contains("look at it again"));

        // What cannot be imported says why.
        let mut odd = router.clone();
        let guest = &mut odd.config[0].sections[2];
        guest.options[2].value = Some(Value::Scalar("8.8.8.8".into()));
        let problems: Vec<_> = (items(&site, &device, &odd).into_iter())
            .filter(|i| !i.problem.is_empty())
            .map(|i| i.name)
            .collect();
        assert_eq!(problems, ["guest", "Visitors"]);
    }
}
