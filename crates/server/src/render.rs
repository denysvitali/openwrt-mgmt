//! Checks settings and turns them into the UCI sections of one router.
//!
//! What belongs to the site never touches the router's own networks. Extra ones
//! are bridges of their own on a VLAN of the LAN device, unless the router has
//! one that an admin chose for it. All sections created here have names starting
//! with `mg` and the id of what they stand for. The router's own sections only
//! change through `edits`, except for radios and the web interface.

use crate::own::{Own, PAUSES, from_site, is_from_site};
use crate::{auth, edits, hex, ports, wireguard};
use openwrt_mgmt_proto::policy;
use openwrt_mgmt_proto::settings::{
    Band, DeviceSettings, Hours, Network, Radio, Security, SiteSettings, Wifi,
};
use openwrt_mgmt_proto::v1::{
    Apply, Https, Option as UciOption, Package, Report, Section, StringList, Tailscale,
    option::Value,
};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};

type Result<T> = std::result::Result<T, String>;

const MAX_ITEMS: usize = 256;
/// See `share_out_ipv6`.
pub const LOOPBACK: &str = "loopback";
/// On one Wi-Fi. Routers compute a key from each, which takes the small ones a while.
const MAX_PASSWORDS: usize = 32;
/// In place of the address of a device: all of them.
const ANYONE: &str = "00:00:00:00:00:00";
/// How hostapd tells the networks of a Wi-Fi apart. Nothing with these numbers is ever sent,
/// so they are some that nobody uses for something else on the router.
const FIRST_VID: usize = 4001;
/// Each can go over midnight, and takes two rules then.
const MAX_HOURS: usize = PAUSES.len() / 2;
/// In minutes.
const DAY: u32 = 24 * 60;
/// As the firewall calls them.
pub const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
/// Options of the router's web server: whether it sends everyone from HTTP to
/// HTTPS, and where it would.
pub const HTTPS_ONLY: &str = "redirect_https";
pub const HTTPS_PORT: &str = "listen_https";

/// Checks what came from the portal, numbers new items and fills in the
/// passwords the portal does not know.
pub fn check_site(mut new: SiteSettings, old: &SiteSettings) -> Result<SiteSettings> {
    let country = &new.country;
    if !(country.is_empty()
        || country.len() == 2 && country.bytes().all(|b| b.is_ascii_uppercase()))
    {
        return Err("The country is a code of two capital letters, such as CH".into());
    }
    let lengths = [
        new.wifi.len(),
        new.networks.len(),
        new.reservations.len(),
        new.blocked.len(),
        new.paused.len(),
    ];
    if (lengths.into_iter()).any(|n| n > MAX_ITEMS) {
        return Err(format!("At most {MAX_ITEMS} entries of each kind"));
    }

    new.last_id = old.last_id;
    let mut last = old.last_id;
    let mut number = |id: &mut u32, known: Vec<u32>| {
        if *id == 0 {
            last += 1;
            *id = last;
            Ok(())
        } else if known.contains(id) {
            Ok(())
        } else {
            Err("Someone else changed these settings, reload the page".to_string())
        }
    };
    let mut ids = BTreeSet::new();
    for n in &mut new.networks {
        number(&mut n.id, old.networks.iter().map(|o| o.id).collect())?;
        ids.insert(n.id);
    }
    for w in &mut new.wifi {
        number(&mut w.id, old.wifi.iter().map(|o| o.id).collect())?;
        ids.insert(w.id);
    }
    for r in &mut new.reservations {
        number(&mut r.id, old.reservations.iter().map(|o| o.id).collect())?;
        ids.insert(r.id);
    }
    for b in &mut new.blocked {
        number(&mut b.id, old.blocked.iter().map(|o| o.id).collect())?;
        ids.insert(b.id);
    }
    for p in &mut new.paused {
        number(&mut p.id, old.paused.iter().map(|o| o.id).collect())?;
        ids.insert(p.id);
    }
    new.last_id = last;
    if ids.len() != lengths.iter().sum::<usize>() {
        return Err("The same entry was sent twice".into());
    }

    let mut subnets: Vec<(Subnet, &str)> = Vec::new();
    let mut vlans = BTreeSet::new();
    for n in &mut new.networks {
        n.name = name(&n.name, "A network")?;
        if !(2..=4094).contains(&n.vlan) {
            return Err(format!("{}: the VLAN is a number from 2 to 4094", n.name));
        }
        if !vlans.insert(n.vlan) {
            return Err(format!("{}: VLAN {} is used twice", n.name, n.vlan));
        }
        n.address = n.address.trim().into();
        check_dns(n).map_err(|problem| format!("{}: {problem}", n.name))?;
    }
    for n in &new.networks {
        let subnet = network_address(&n.address).ok_or_else(|| {
            format!(
                "{}: the address must be private and look like 10.0.20.1/24",
                n.name
            )
        })?;
        if let Some((_, other)) = subnets.iter().find(|(s, _)| s.overlaps(&subnet)) {
            return Err(format!("{} and {other} overlap", n.name));
        }
        subnets.push((subnet, &n.name));
    }

    for w in &mut new.wifi {
        if w.ssid.is_empty() || w.ssid.len() > 32 || w.ssid.chars().any(char::is_control) {
            return Err("A Wi-Fi name has 1 to 32 characters".into());
        }
        let ssid = &w.ssid;
        if w.security() == Security::Unspecified {
            return Err(format!("{ssid}: choose the security"));
        }
        if w.security() == Security::Open {
            w.password.clear();
            w.fast_roaming = false;
        } else if w.password.is_empty() {
            let known = old.wifi.iter().find(|o| o.id == w.id);
            w.password = known.map(|o| o.password.clone()).unwrap_or_default();
        }
        if w.security() != Security::Open && !is_wifi_password(&w.password) {
            return Err(format!(
                "{ssid}: the password needs 8 to 63 letters, digits or symbols, without accents"
            ));
        }
        w.bands.sort();
        w.bands.dedup();
        if w.bands.is_empty() || w.bands().any(|b| b == Band::Unspecified) {
            return Err(format!("{ssid}: choose at least one band"));
        }
        if w.bands().any(|b| b == Band::Band6g)
            && !matches!(w.security(), Security::Wpa3 | Security::Wpa2Wpa3)
        {
            return Err(format!("{ssid}: 6 GHz needs WPA3"));
        }
        if w.network != 0 && !new.networks.iter().any(|n| n.id == w.network) {
            return Err(format!("{ssid}: its network does not exist"));
        }
    }

    for w in &mut new.wifi {
        let known = old.wifi.iter().find(|o| o.id == w.id);
        check_passwords(w, known, &new.networks, &mut new.last_id)
            .map_err(|problem| format!("{}: {problem}", w.ssid))?;
    }

    let (mut macs, mut ips) = (BTreeSet::new(), BTreeSet::new());
    for r in &mut new.reservations {
        r.name = r.name.trim().into();
        let label = r.name.len() <= 63
            && !r.name.starts_with('-')
            && (r.name.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if r.name.is_empty() || !label {
            return Err("A reservation's name has letters, digits and dashes only".into());
        }
        r.mac = mac(&r.mac).ok_or(format!(
            "{}: a MAC address looks like 02:00:00:aa:bb:cc",
            r.name
        ))?;
        let ip: Ipv4Addr = (r.ip.trim().parse())
            .map_err(|_| format!("{}: an IP address looks like 192.168.1.20", r.name))?;
        r.ip = ip.to_string();
        if !macs.insert(r.mac.clone()) || !ips.insert(ip) {
            return Err(format!("{}: its MAC or IP address is used twice", r.name));
        }
    }

    for device in &mut new.blocked {
        device.hours.clear();
    }
    let mut macs = BTreeSet::new();
    for device in new.blocked.iter_mut().chain(&mut new.paused) {
        device.name = device.name.trim().into();
        if device.name.len() > 128 || device.name.chars().any(char::is_control) {
            return Err("The name of a device is too long".into());
        }
        device.mac = mac(&device.mac).ok_or("A MAC address looks like 02:00:00:aa:bb:cc")?;
        if !macs.insert(device.mac.clone()) {
            return Err(format!("{} is paused or blocked already", device.mac));
        }
        check_hours(&mut device.hours)?;
    }
    Ok(new)
}

/// The portal never gets them.
pub fn hide_passwords(settings: &mut SiteSettings) {
    for wifi in &mut settings.wifi {
        wifi.password.clear();
        for other in &mut wifi.passwords {
            other.password.clear();
        }
    }
}

fn is_wifi_password(text: &str) -> bool {
    (8..=63).contains(&text.len()) && text.bytes().all(|b| (b' '..=b'~').contains(&b))
}

/// The passwords of a Wi-Fi next to its own one. None gets the id of one that is gone, as
/// a router may still have that.
fn check_passwords(
    wifi: &mut Wifi,
    old: Option<&Wifi>,
    networks: &[Network],
    last_id: &mut u32,
) -> Result<()> {
    if wifi.passwords.is_empty() {
        return Ok(());
    }
    // With WPA3, a router has to know which password a device will use before it says so.
    if wifi.security() != Security::Wpa2 {
        return Err("several passwords only work with WPA2".into());
    }
    if wifi.passwords.len() > MAX_PASSWORDS {
        return Err(format!("at most {MAX_PASSWORDS} other passwords"));
    }
    let old = old.map_or(&[][..], |o| &o.passwords);
    // Those from a blueprint have its numbers.
    let highest = old.iter().map(|p| p.id).max().unwrap_or_default();
    *last_id = highest.max(*last_id);
    let mut ids = BTreeSet::new();
    let mut used = BTreeSet::from([wifi.password.clone()]);
    for other in &mut wifi.passwords {
        let known = old.iter().find(|o| o.id == other.id);
        if other.id == 0 {
            *last_id += 1;
            other.id = *last_id;
        } else if known.is_none() {
            return Err("someone else changed its passwords, reload the page".into());
        }
        if !ids.insert(other.id) {
            return Err("the same password was sent twice".into());
        }
        other.name = other.name.trim().into();
        let name = &other.name;
        if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
            return Err("each other password needs a name, such as that of a person".into());
        }
        if other.password.is_empty() {
            other.password = known.map(|o| o.password.clone()).unwrap_or_default();
        }
        // It ends up in a file with spaces between the columns.
        if !is_wifi_password(&other.password) || other.password.trim() != other.password {
            return Err(format!(
                "the password of {name} needs 8 to 63 letters, digits or symbols, without accents, \
                 and no space at its start or end"
            ));
        }
        if !used.insert(other.password.clone()) {
            return Err(format!("the password of {name} is used twice"));
        }
        if !other.mac.trim().is_empty() {
            other.mac = (mac(&other.mac).filter(|mac| mac != ANYONE))
                .ok_or("a MAC address looks like 02:00:00:aa:bb:cc")?;
        } else {
            other.mac.clear();
        }
        let exists = |id| id == 0 || networks.iter().any(|n| n.id == id);
        if other.network.is_some_and(|id| !exists(id)) {
            return Err(format!(
                "the network for the password of {name} does not exist"
            ));
        }
    }
    if password_networks(wifi).is_empty() {
        return Ok(());
    }
    // OpenWrt before 25.12.7 puts whoever moves to another router in the network of the Wi-Fi.
    if wifi.fast_roaming {
        return Err("a password for another network does not work with fast roaming".into());
    }
    // Linux only does this among those in the network of the Wi-Fi.
    if wifi.isolate {
        return Err(
            "devices with a password for another network cannot be separated from each other"
                .into(),
        );
    }
    Ok(())
}

/// Those that some of its passwords lead to, except for its own one.
fn password_networks(wifi: &Wifi) -> BTreeSet<u32> {
    let networks = wifi.passwords.iter().filter_map(|p| p.network);
    networks.filter(|id| *id != wifi.network).collect()
}

fn check_hours(hours: &mut [Hours]) -> Result<()> {
    if hours.len() > MAX_HOURS {
        return Err(format!("At most {MAX_HOURS} times for each device"));
    }
    for hours in hours {
        hours.days.sort();
        hours.days.dedup();
        if hours.days.is_empty() || hours.days.iter().any(|day| !(1..=7).contains(day)) {
            return Err("Choose at least one day for the pause, from 1 to 7".into());
        }
        if hours.start >= DAY || hours.end >= DAY {
            return Err("A pause starts and ends at a time of the day".into());
        }
    }
    Ok(())
}

/// Whether the DNS service of a network works, and for all of its devices.
fn check_dns(network: &mut Network) -> Result<()> {
    const MAX_SERVERS: usize = 8;
    let mut servers = Vec::new();
    for text in &network.dns {
        let ip: IpAddr = (text.trim().parse())
            .map_err(|_| "the DNS service needs addresses such as 9.9.9.9".to_string())?;
        let is_one = match ip {
            IpAddr::V4(ip) => !(ip.is_link_local() || ip.is_broadcast()),
            IpAddr::V6(ip) => !ip.is_unicast_link_local() && ip.to_ipv4_mapped().is_none(),
        };
        if !is_one || ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
            return Err(format!("{ip} cannot be a DNS service"));
        }
        if !servers.contains(&ip) {
            servers.push(ip);
        }
    }
    if servers.len() > MAX_SERVERS {
        return Err(format!("at most {MAX_SERVERS} addresses of a DNS service"));
    }
    network.dns = servers.iter().map(IpAddr::to_string).collect();
    if servers.is_empty() {
        network.dns_for_all = false;
        return Ok(());
    }
    if !servers.iter().any(IpAddr::is_ipv4) {
        return Err("the DNS service needs an IPv4 address".into());
    }
    if network.ipv6 && !servers.iter().any(IpAddr::is_ipv6) {
        return Err(
            "with IPv6, the DNS service needs an IPv6 address too, or devices would ask \
                    the router instead"
                .into(),
        );
    }
    let is_near = |ip: &IpAddr| match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.is_unique_local(),
    };
    if network.without_internet && !servers.iter().all(is_near) {
        return Err(
            "without access to the internet, the DNS service has to be in a network of \
                    your own"
                .into(),
        );
    }
    let subnet = Subnet::parse(&network.address);
    let is_inside = |ip: &IpAddr| match ip {
        IpAddr::V4(address) => subnet.is_some_and(|s| {
            s.overlaps(&Subnet {
                address: *address,
                prefix: 32,
            })
        }),
        IpAddr::V6(_) => false,
    };
    // Its own questions would come back to it.
    if network.dns_for_all && servers.iter().any(is_inside) {
        return Err(
            "the DNS service is in this network itself, so it cannot be for devices that \
                    ask another one"
                .into(),
        );
    }
    Ok(())
}

/// What a network of a site may have.
pub fn network_address(text: &str) -> Option<Subnet> {
    Subnet::parse(text)
        .filter(|s| (16..=29).contains(&s.prefix) && s.address.is_private() && s.is_host())
}

/// Checks what came from the portal and fills in what it does not know.
pub fn check_device(
    settings: &mut DeviceSettings,
    old: &DeviceSettings,
    site: &SiteSettings,
) -> Result<()> {
    edits::check(settings, old)?;
    if let Some(tunnel) = &mut settings.wireguard {
        wireguard::check(tunnel)?;
    }
    // Those of networks that are gone, and what counts anyway.
    settings.own_networks.retain(|o| match o.network {
        0 => o.interface != "lan",
        id => site.networks.iter().any(|n| n.id == id),
    });
    (settings.left_out_wifi).retain(|id| site.wifi.iter().any(|w| w.id == *id));
    settings.left_out_wifi.sort();
    settings.left_out_wifi.dedup();
    let (mut ids, mut interfaces) = (BTreeSet::new(), BTreeSet::new());
    for own in &settings.own_networks {
        let name = &own.interface;
        if !policy::is_section_name(name) || name.len() > 64 || is_from_site(name) {
            return Err("The network of the router is not valid".into());
        }
        if !ids.insert(own.network) || !interfaces.insert(name) {
            return Err(format!("{name} can only be one network of the site"));
        }
    }
    let mut names = BTreeSet::new();
    for radio in &settings.radios {
        let channel: std::result::Result<u8, _> = radio.channel.parse();
        let known = ["", "auto"].contains(&radio.channel.as_str());
        if !known && !channel.is_ok_and(|c| (1..=233).contains(&c)) {
            return Err("The channel is not valid".into());
        }
        if ![0, 20, 40, 80, 160, 320].contains(&radio.width) {
            return Err("The channel width is not valid".into());
        }
        let power: std::result::Result<u8, _> = radio.transmit_power.parse();
        let known = ["", "max"].contains(&radio.transmit_power.as_str());
        if !known && !power.is_ok_and(|p| (1..=36).contains(&p)) {
            return Err("The transmit power is not valid".into());
        }
        if !names.insert(&radio.name) || names.len() > 16 {
            return Err("The list of radios is not valid".into());
        }
    }
    Ok(())
}

pub fn name(name: &str, what: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
        return Err(format!("{what} needs a name of 1 to 32 characters"));
    }
    Ok(name.into())
}

pub fn mac(text: &str) -> Option<String> {
    let parts: Vec<&str> = text.trim().split([':', '-']).collect();
    let valid = parts.len() == 6
        && (parts.iter()).all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()));
    valid.then(|| parts.join(":").to_ascii_lowercase())
}

#[derive(Clone, Copy)]
pub struct Subnet {
    pub address: Ipv4Addr,
    pub prefix: u32,
}

impl Subnet {
    pub fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = text.split_once('/')?;
        Some(Self {
            address: address.parse().ok()?,
            prefix: prefix.parse().ok().filter(|p| (1..=32).contains(p))?,
        })
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        let shift = 32 - self.prefix.min(other.prefix);
        self.address.to_bits() >> shift == other.address.to_bits() >> shift
    }

    /// Neither the first nor the last address, which have a special meaning.
    fn is_host(&self) -> bool {
        let mask = u32::MAX >> self.prefix;
        let host = self.address.to_bits() & mask;
        host != 0 && host != mask
    }
}

/// What a router should have. `owned` is what it got last time, `gateways` how
/// many routers of the site are not access points.
pub fn render(
    site: &SiteSettings,
    device: &DeviceSettings,
    router: &Report,
    owned: &[Package],
    gateways: usize,
) -> Result<Vec<Package>> {
    let own = Own::new(device, router);
    let mut out = Output::default();
    edits::render(&mut out, device, router, owned)?;
    if let Some(tailscale) = &device.tailscale {
        add_tailscale(&mut out, tailscale, &own)?;
    }
    if let Some(tunnel) = &device.wireguard {
        wireguard::render(&mut out, tunnel, site, &own)?;
    }
    if gateways > 1
        && !device.access_point
        && !(site.networks.is_empty() && site.reservations.is_empty())
    {
        return Err(own.second_gateway().into());
    }
    for network in &site.networks {
        if own.find(network.id, &network.name)?.is_none() {
            add_network(&mut out, network, &own)?;
        }
    }
    share_out_ipv6(&mut out, owned, &own);
    if !device.access_point {
        for r in &site.reservations {
            let options = [("name", &r.name), ("mac", &r.mac), ("ip", &r.ip)];
            let options = options.map(|(k, v)| (k, one(v)));
            out.add("dhcp", "host", format!("mgh{}", r.id), options);
        }
        add_pause(&mut out, site, &own)?;
    }
    ports::render(&mut out, site, &own)?;
    for radio in &router.radios {
        add_radio(&mut out, radio, site, owned, &own)?;
    }
    add_passwords(&mut out, site, &own)?;
    add_https(&mut out, site, owned, &own);
    let packages = out.0.into_iter();
    Ok(packages
        .map(|(name, sections)| Package { name, sections })
        .collect())
}

#[derive(Default)]
pub struct Output(BTreeMap<String, Vec<Section>>);

impl Output {
    pub fn push(&mut self, package: &str, section: Section) {
        self.0.entry(package.into()).or_default().push(section);
    }

    pub fn find(&mut self, package: &str, name: &str) -> Option<&mut Section> {
        let sections = self.0.get_mut(package)?;
        sections.iter_mut().find(|s| s.name == name)
    }

    pub fn add<'a>(
        &mut self,
        package: &str,
        kind: &str,
        name: String,
        options: impl IntoIterator<Item = (&'a str, Value)>,
    ) {
        let options = options.into_iter().map(|(name, value)| UciOption {
            name: name.into(),
            value: Some(value),
            ..Default::default()
        });
        let section = Section {
            r#type: kind.into(),
            name,
            options: options.collect(),
            ..Default::default()
        };
        self.push(package, section);
    }

    /// Replaces a section the router already has.
    fn adopt(&mut self, package: &str, section: &Section, options: BTreeMap<&str, Value>) {
        self.add(package, &section.r#type, section.name.clone(), options);
        if let Some(added) = self.0.get_mut(package).and_then(|s| s.last_mut()) {
            added.adopt = true;
            added.fingerprint = section.fingerprint.clone();
        }
    }

    /// Changes some options of a section the router already has. Those without a
    /// value are removed.
    pub fn patch(&mut self, package: &str, section: &Section, options: Vec<(&str, Option<Value>)>) {
        let options = options.into_iter().map(|(name, value)| UciOption {
            name: name.into(),
            value,
            ..Default::default()
        });
        let section = Section {
            r#type: section.r#type.clone(),
            name: section.name.clone(),
            fingerprint: section.fingerprint.clone(),
            options: options.collect(),
            patch: true,
            ..Default::default()
        };
        self.push(package, section);
    }
}

pub fn one(value: impl ToString) -> Value {
    Value::Scalar(value.to_string())
}

fn many<const N: usize>(values: [&str; N]) -> Value {
    Value::List(StringList {
        values: values.map(String::from).into(),
    })
}

pub fn list(values: impl IntoIterator<Item = impl ToString>) -> Value {
    let values = values.into_iter().map(|v| v.to_string()).collect();
    Value::List(StringList { values })
}

fn add_network(out: &mut Output, network: &Network, own: &Own) -> Result<()> {
    let id = network.id;
    let (interface, bridge) = (format!("mg{id}"), format!("br-mg{id}"));
    let port = format!("{}.{}", own.trunk(network)?, network.vlan);
    let subnet = Subnet::parse(&network.address).ok_or("A network has no valid address")?;
    let ports = std::iter::once(port).chain(ports::of(own.device, id));
    out.add(
        "network",
        "device",
        format!("mgb{id}"),
        [
            ("name", one(&bridge)),
            ("type", one("bridge")),
            ("ports", list(ports)),
            ("bridge_empty", one(1)),
        ],
    );
    let mut options = vec![("device", one(&bridge))];
    if own.device.access_point {
        options.push(("proto", one("none")));
        out.add("network", "interface", interface, options);
        return Ok(());
    }
    options.push(("proto", one("static")));
    options.push(("ipaddr", many([&network.address])));
    if network.ipv6 {
        // The LAN chooses first, as its part is larger or its name comes earlier.
        options.push(("ip6assign", one(64)));
    }
    out.add("network", "interface", interface.clone(), options);

    let size = 1u32 << (32 - subnet.prefix);
    let mut options = vec![
        ("interface", one(&interface)),
        ("start", one(size * 2 / 5)),
        ("limit", one(size / 2)),
        ("leasetime", one("12h")),
    ];
    if network.ipv6 {
        // Devices choose their addresses themselves, so there is no DHCPv6 to ask.
        options.push(("ra", one("server")));
        options.push(("ra_flags", many(["none"])));
    }
    let (dns, dns6): (Vec<&str>, Vec<&str>) =
        (network.dns.iter().map(String::as_str)).partition(|ip| !ip.contains(':'));
    if !dns.is_empty() {
        options.push(("dhcp_option", list([format!("6,{}", dns.join(","))])));
    }
    if network.ipv6 && !dns6.is_empty() {
        options.push(("dns", list(&dns6)));
    }
    out.add("dhcp", "dhcp", interface.clone(), options);

    let policy = if network.reaches_lan {
        "ACCEPT"
    } else {
        "REJECT"
    };
    out.add(
        "firewall",
        "zone",
        format!("mgz{id}"),
        [
            ("name", one(&interface)),
            ("network", many([&interface])),
            ("input", one(policy)),
            ("output", one("ACCEPT")),
            ("forward", one("REJECT")),
        ],
    );
    let mut forward = |section: String, from: &str, to: &str| {
        let options = [("src", one(from)), ("dest", one(to))];
        out.add("firewall", "forwarding", section, options);
    };
    // Has to be known in any case: the LAN must not be the way there.
    let internet = own.internet_zone()?;
    if !network.without_internet {
        forward(format!("mgf{id}"), &interface, internet);
    }
    if network.reached_from_lan {
        forward(format!("mgr{id}"), own.lan_zone()?, &interface);
    }
    if network.reaches_lan {
        forward(format!("mgl{id}"), &interface, own.lan_zone()?);
    }
    if !network.dns.is_empty() {
        add_dns(out, network, internet);
    }
    if network.reaches_lan {
        return Ok(());
    }
    // Everything else on the router itself stays out of reach.
    for (section, what, proto, port) in [
        (format!("mgd{id}"), "DNS", many(["tcp", "udp"]), 53),
        (format!("mge{id}"), "DHCP", many(["udp"]), 67),
    ] {
        out.add(
            "firewall",
            "rule",
            section,
            [
                ("name", one(format!("{interface} {what}"))),
                ("src", one(&interface)),
                ("proto", proto),
                ("dest_port", one(port)),
                ("target", one("ACCEPT")),
            ],
        );
    }
    if network.ipv6 {
        // How devices find the router. The firewall does not let this in by itself.
        let types = [
            "router-solicitation",
            "neighbour-solicitation",
            "neighbour-advertisement",
        ];
        out.add(
            "firewall",
            "rule",
            format!("mgi{id}"),
            [
                ("name", one(format!("{interface} IPv6"))),
                ("src", one(&interface)),
                ("proto", many(["icmp"])),
                ("icmp_type", many(types)),
                ("family", one("ipv6")),
                ("target", one("ACCEPT")),
            ],
        );
    }
    Ok(())
}

/// The firewall for a network with a DNS service that is not the router.
fn add_dns(out: &mut Output, network: &Network, internet: &str) {
    let Network { id, ipv6, .. } = network;
    let interface = format!("mg{id}");
    let used = network.dns.iter().filter(|ip| *ipv6 || !ip.contains(':'));
    // It can be in the LAN, or another network that this one does not reach.
    let options = [
        ("name", one(format!("{interface} DNS service"))),
        ("src", one(&interface)),
        ("dest", one("*")),
        ("proto", many(["tcp", "udp"])),
        ("dest_ip", list(used.clone())),
        ("dest_port", one(53)),
        ("target", one("ACCEPT")),
    ];
    out.add("firewall", "rule", format!("mga{id}"), options);
    if !network.dns_for_all {
        return;
    }
    // Each only takes one address.
    for (kind, family) in [("n", "ipv4"), ("o", "ipv6")] {
        let mut servers = used.clone();
        let Some(first) = servers.find(|ip| ip.contains(':') == (family == "ipv6")) else {
            continue;
        };
        let options = [
            ("name", one(format!("{interface} DNS for all, {family}"))),
            ("src", one(&interface)),
            ("proto", many(["tcp", "udp"])),
            ("src_dport", one(53)),
            ("dest_ip", one(first)),
            ("family", one(family)),
            ("target", one("DNAT")),
        ];
        out.add("firewall", "redirect", format!("mg{kind}{id}"), options);
    }
    // Encrypted DNS on its own port. Programs that hide it in HTTPS get through.
    let options = [
        ("name", one(format!("{interface} encrypted DNS"))),
        ("src", one(&interface)),
        ("dest", one(internet)),
        ("proto", many(["tcp", "udp"])),
        ("dest_port", one(853)),
        ("target", one("REJECT")),
    ];
    out.add("firewall", "rule", format!("mgs{id}"), options);
}

/// Keeps devices from the internet, whichever network they are in.
fn add_pause(out: &mut Output, site: &SiteSettings, own: &Own) -> Result<()> {
    if site.paused.is_empty() {
        return Ok(());
    }
    let internet = own.way_out()?;
    if own.lan_zone() == Ok(internet) {
        // What its devices send does not pass its firewall.
        return Ok(());
    }
    let rule = |name: String, macs: Value| {
        [
            ("name", one(name)),
            ("src", one("*")),
            ("dest", one(internet)),
            ("src_mac", macs),
            ("proto", one("all")),
            ("target", one("REJECT")),
        ]
    };
    let (always, at_times): (Vec<_>, Vec<_>) = site.paused.iter().partition(|p| p.hours.is_empty());
    if !always.is_empty() {
        let options = rule("Paused devices".into(), list(always.iter().map(|p| &p.mac)));
        out.add("firewall", "rule", "mgp0".into(), options);
    }
    for device in at_times {
        for (kind, times) in PAUSES.iter().zip(times(&device.hours)) {
            let options = rule(format!("Pause of {}", device.mac), list([&device.mac]));
            let options = options.into_iter().chain(times);
            out.add(
                "firewall",
                "rule",
                format!("mg{kind}{}", device.id),
                options,
            );
        }
    }
    Ok(())
}

/// The options of a rule for each of these times. One that goes over midnight takes two,
/// as the firewall looks at the day it is, and not at the one when the pause started.
fn times(hours: &[Hours]) -> Vec<Vec<(&'static str, Value)>> {
    let mut rules = Vec::new();
    let mut add = |days: &[u32], start: u32, end: u32| {
        let mut options = Vec::new();
        if (start, end) != (0, DAY) {
            let clock = |minutes| format!("{:02}:{:02}", minutes / 60, minutes % 60);
            options.push(("start_time", one(format!("{}:00", clock(start)))));
            // The last second is part of it.
            options.push(("stop_time", one(format!("{}:59", clock(end - 1)))));
        }
        if days.len() < DAYS.len() {
            let names = (1..).zip(DAYS).filter(|(day, _)| days.contains(day));
            let names: Vec<_> = names.map(|(_, name)| name).collect();
            options.push(("weekdays", one(names.join(" "))));
        }
        rules.push(options);
    };
    for Hours { days, start, end } in hours {
        if end > start {
            add(days, *start, *end);
            continue;
        }
        add(days, *start, DAY);
        if *end > 0 {
            let next: Vec<_> = days.iter().map(|day| day % 7 + 1).collect();
            add(&next, 0, *end);
        }
    }
    rules
}

/// Lets through what Tailscale's own rules do. They cannot overrule the firewall.
fn add_tailscale(out: &mut Output, tailscale: &Tailscale, own: &Own) -> Result<()> {
    const DEVICE: &str = "tailscale0";
    // Someone set it up on the router, as the documentation of OpenWrt suggests.
    let by_hand = own.zones.iter().any(|zone| {
        scalar(zone, "name") == "tailscale" || values(zone, "device").contains(&DEVICE)
    });
    if by_hand {
        return Ok(());
    }
    let zone = [
        ("name", one("tailscale")),
        ("device", many([DEVICE])),
        ("input", one("ACCEPT")),
        ("output", one("ACCEPT")),
        ("forward", one("REJECT")),
        // Machines on the LAN do not know the way back.
        ("masq", one(1)),
        ("mtu_fix", one(1)),
    ];
    out.add("firewall", "zone", "mgtz".into(), zone);
    let mut forward = |section: &str, from: &str, to: &str| {
        let options = [("src", one(from)), ("dest", one(to))];
        out.add("firewall", "forwarding", section.into(), options);
    };
    if !tailscale.advertise_routes.is_empty() {
        forward("mgti", "tailscale", own.lan_zone()?);
    }
    if tailscale.accept_routes {
        forward("mgto", own.lan_zone()?, "tailscale");
    }
    if tailscale.advertise_exit_node {
        // Tailscale itself keeps those who only want the internet out of the LAN.
        let way_out = own.way_out()?;
        if tailscale.advertise_routes.is_empty() || own.lan_zone() != Ok(way_out) {
            forward("mgtw", "tailscale", way_out);
        }
    }
    Ok(())
}

/// Whether LuCI is told to insist on HTTPS, but has none yet. The agent makes a
/// certificate as soon as it gets this section.
pub fn lacks_https(router: &Report, luci: &Section) -> bool {
    is_on(luci, HTTPS_ONLY) && router.https() == Https::Off
}

/// OpenWrt only gives new networks their part of the IPv6 addresses when it starts, or
/// when an interface that was there before wants something else. Nobody should lose
/// the network for that, so it is the loopback, which never gets any: its suffix for
/// them changes with the networks, and means nothing.
fn share_out_ipv6(out: &mut Output, owned: &[Package], own: &Own) {
    const PACKAGE: &str = "network";
    let mut interfaces = edits::sections(own.router, PACKAGE);
    let Some(loopback) = interfaces.find(|s| s.r#type == "interface" && s.name == LOOPBACK) else {
        return;
    };
    let sections = out.0.get(PACKAGE).into_iter().flatten();
    let networks: Vec<u32> = sections
        .filter(|s| is_set(s, "ip6assign"))
        .filter_map(|s| from_site(&s.name))
        .map(|(_, id)| id)
        .collect();
    let mut taken = (owned.iter().filter(|p| p.name == PACKAGE)).flat_map(|p| &p.sections);
    // Without any, it still has to change, or the next one could be missed.
    if networks.is_empty() && !taken.any(|s| s.name == LOOPBACK) {
        return;
    }
    let sum = (networks.iter()).fold(1u16, |sum, id| {
        sum.wrapping_mul(31).wrapping_add(*id as u16)
    });
    let suffix = one(format!("::{sum:x}"));
    out.patch(PACKAGE, loopback, vec![("ip6ifaceid", Some(suffix))]);
}

/// Decides if LuCI insists on HTTPS.
fn add_https(out: &mut Output, site: &SiteSettings, owned: &[Package], own: &Own) {
    const PACKAGE: &str = "uhttpd";
    let mut servers = edits::sections(own.router, PACKAGE);
    let Some(luci) = servers.find(|s| s.r#type == "uhttpd" && s.name == "main") else {
        return;
    };
    // Decided by an admin.
    if edits::has(own.device, PACKAGE, luci) {
        return;
    }
    let https = !site.without_https;
    let mut taken = (owned.iter().filter(|p| p.name == PACKAGE)).flat_map(|p| &p.sections);
    let is_ours = taken.any(|s| s.name == luci.name);
    let is_so = is_on(luci, HTTPS_ONLY) == https && !lacks_https(own.router, luci);
    // It does not run, or its port may be for something else now.
    let is_useless = !is_set(luci, HTTPS_PORT)
        || matches!(own.router.https(), Https::Unspecified | Https::PortTaken);
    if !is_ours && (is_so || is_useless) {
        return;
    }
    let option = (HTTPS_ONLY, Some(one(u8::from(https))));
    out.patch(PACKAGE, luci, vec![option]);
}

/// All values, also of an option that is not a list.
pub fn values<'a>(section: &'a Section, option: &str) -> Vec<&'a str> {
    let found = section.options.iter().find(|o| o.name == option);
    match found.and_then(|o| o.value.as_ref()) {
        Some(Value::Scalar(value)) => value.split_whitespace().collect(),
        Some(Value::List(list)) => list.values.iter().map(String::as_str).collect(),
        None => Vec::new(),
    }
}

/// The first value, if it is a list.
pub fn scalar<'a>(section: &'a Section, option: &str) -> &'a str {
    let found = section.options.iter().find(|o| o.name == option);
    match found.and_then(|o| o.value.as_ref()) {
        Some(Value::Scalar(value)) => value,
        Some(Value::List(list)) => list.values.first().map_or("", String::as_str),
        None => "",
    }
}

/// Even if we do not know the value.
pub fn is_set(section: &Section, option: &str) -> bool {
    section.options.iter().any(|o| o.name == option)
}

/// For options that are off unless they are set.
pub fn is_on(section: &Section, option: &str) -> bool {
    ["1", "true", "on", "yes", "enabled"].contains(&scalar(section, option))
}

pub fn is_off(section: &Section) -> bool {
    is_on(section, "disabled")
}

pub fn band_of(radio: &Section) -> Option<Band> {
    Some(match scalar(radio, "band") {
        "2g" => Band::Band2g,
        "5g" => Band::Band5g,
        "6g" => Band::Band6g,
        _ => return None,
    })
}

/// For example "2.4 and 5 GHz".
pub fn band_names(bands: &[Band]) -> String {
    let bands: BTreeSet<_> = bands.iter().map(|b| *b as i32).collect();
    let names = bands.into_iter().map(|b| match Band::try_from(b) {
        Ok(Band::Band2g) => "2.4",
        Ok(Band::Band5g) => "5",
        _ => "6",
    });
    format!("{} GHz", names.collect::<Vec<_>>().join(" and "))
}

fn is_on_radio(network: &Section, radio: &str) -> bool {
    values(network, "device").contains(&radio)
}

/// Anyone can join, also with encryption such as OWE.
fn is_open(network: &Section) -> bool {
    let encryption = scalar(network, "encryption");
    !["psk", "sae", "wpa"]
        .iter()
        .any(|e| encryption.starts_with(e))
}

/// Combines what the radio can do with a width, such as HE and 80 to HE80.
fn mode(radio: &Section, band: Band, width: u32) -> Result<String> {
    let current = scalar(radio, "htmode");
    let (mode, max) = match current.trim_end_matches(|c: char| !c.is_ascii_alphabetic()) {
        "EHT" => ("EHT", 320),
        "HE" => ("HE", 160),
        "VHT" => ("VHT", 160),
        _ => ("HT", 40),
    };
    let max = match band {
        Band::Band2g => max.min(40),
        Band::Band5g => max.min(160),
        _ => max,
    };
    if width > max {
        return Err(format!(
            "{} supports a channel width of at most {max} MHz",
            radio.name
        ));
    }
    Ok(format!("{mode}{width}"))
}

fn add_radio(
    out: &mut Output,
    radio: &Section,
    site: &SiteSettings,
    owned: &[Package],
    own: &Own,
) -> Result<()> {
    let Own { device, router, .. } = own;
    let Some(band) = band_of(radio) else {
        return Ok(());
    };
    let none = Radio::default();
    let wanted = device.radios.iter().find(|r| r.name == radio.name);
    let wanted = wanted.unwrap_or(&none);
    let wifi: Vec<&Wifi> = (site.wifi.iter())
        .filter(|w| !w.disabled && w.bands().any(|b| b == band))
        .filter(|w| !device.without_wifi && !device.left_out_wifi.contains(&w.id))
        .collect();
    let untouched = Radio {
        name: String::new(),
        ..wanted.clone()
    } == none;
    if wifi.is_empty() && untouched {
        return Ok(());
    }

    let mut options = Vec::new();
    if !site.country.is_empty() {
        options.push(("country", Some(one(&site.country))));
    }
    if !wanted.channel.is_empty() {
        options.push(("channel", Some(one(&wanted.channel))));
    }
    if wanted.width != 0 {
        options.push(("htmode", Some(one(mode(radio, band, wanted.width)?))));
    }
    match wanted.transmit_power.as_str() {
        "" => {}
        // Without it, the driver takes what the country allows.
        "max" => options.push(("txpower", None)),
        power => options.push(("txpower", Some(one(power)))),
    }
    if wanted.disabled {
        options.push(("disabled", Some(one(1))));
    } else if !wifi.is_empty() {
        options.push(("disabled", None));
    }
    out.patch("wireless", radio, options);
    if wanted.disabled || wifi.is_empty() {
        return Ok(());
    }

    // Turning on a radio must not put an open network on the air that was
    // configured but dormant, such as the default "OpenWrt" one.
    for other in &router.other_wifi {
        // Decided by an admin.
        if edits::has(device, "wireless", other) {
            continue;
        }
        if !is_off(radio) || is_off(other) || !is_open(other) || !is_on_radio(other, &radio.name) {
            continue;
        }
        if other.name.is_empty() {
            return Err(format!(
                "Turning on {} would also turn on the open network \"{}\". \
                 Remove or secure it on the router first.",
                radio.name,
                scalar(other, "ssid")
            ));
        }
        let mut options = current_options(other);
        options.insert("disabled", one(1));
        out.adopt("wireless", other, options);
    }
    // Those from last time belong to the server now, so the router no longer
    // reports them among the others, except in a report from before that.
    let wireless = out.0.entry("wireless".into()).or_default();
    let taken = (owned.iter().filter(|p| p.name == "wireless")).flat_map(|p| &p.sections);
    for section in taken {
        if section.adopt
            && section.r#type == "wifi-iface"
            && is_on_radio(section, &radio.name)
            && !wireless.iter().any(|s| s.name == section.name)
        {
            wireless.push(section.clone());
        }
    }

    for w in wifi {
        let network = network_for_wifi(site, own, w.network)?;
        let encryption = match w.security() {
            Security::Open | Security::Unspecified => "none",
            _ if band == Band::Band6g => "sae",
            Security::Wpa2 => "psk2",
            Security::Wpa2Wpa3 => "sae-mixed",
            Security::Wpa3 => "sae",
        };
        let mut options = vec![
            ("device", one(&radio.name)),
            ("mode", one("ap")),
            ("network", one(network)),
            ("ssid", one(&w.ssid)),
            ("encryption", one(encryption)),
        ];
        if w.security() != Security::Open {
            options.push(("key", one(&w.password)));
        }
        if w.fast_roaming {
            // The rest follows from the name and password, so all routers agree.
            options.push(("ieee80211r", one(1)));
            options.push(("ieee80211k", one(1)));
        }
        if w.hidden {
            options.push(("hidden", one(1)));
        }
        if w.isolate {
            // Each on its band, and then from one band of the router to the other.
            options.push(("isolate", one(1)));
            options.push(("bridge_isolate", one(1)));
        }
        if !site.blocked.is_empty() {
            options.push(("macfilter", one("deny")));
            let macs = site.blocked.iter().map(|b| b.mac.clone());
            let values = macs.collect();
            options.push(("maclist", Value::List(StringList { values })));
        }
        let name = format!("mgw{}_{}", w.id, radio.name);
        out.add("wireless", "wifi-iface", name, options);
    }
    Ok(())
}

/// What the router calls a network of the site that Wi-Fi leads to.
fn network_for_wifi(site: &SiteSettings, own: &Own, id: u32) -> Result<String> {
    let label = site.networks.iter().find(|n| n.id == id);
    Ok(
        match own.find_for_wifi(id, label.map_or("", |n| &n.name))? {
            Some(name) => name.into(),
            None => format!("mg{id}"),
        },
    )
}

/// The other passwords of each Wi-Fi that this router has, and the networks they lead to.
fn add_passwords(out: &mut Output, site: &SiteSettings, own: &Own) -> Result<()> {
    for wifi in site.wifi.iter().filter(|w| !w.passwords.is_empty()) {
        let wireless = out.0.get("wireless").into_iter().flatten();
        let names = wireless.filter(|s| {
            s.r#type == "wifi-iface"
                && matches!(from_site(&s.name), Some(("w", id)) if id == wifi.id)
        });
        let names: Vec<String> = names.map(|s| s.name.clone()).collect();
        // Without a name, they would be good for each Wi-Fi.
        if names.is_empty() {
            continue;
        }
        let mut vids = BTreeMap::new();
        let mut all = String::new();
        for (i, id) in password_networks(wifi).into_iter().enumerate() {
            let (vid, network) = (FIRST_VID + i, network_for_wifi(site, own, id)?);
            all += &format!("{vid} {network}\n");
            vids.insert(id, vid);
            let options = [
                ("iface", list(&names)),
                ("name", one(format!("mg{}", i + 1))),
                ("vid", one(vid)),
                ("network", one(network)),
            ];
            let name = format!("mgy{}_{id}", wifi.id);
            out.add("wireless", policy::WIFI_NETWORK, name, options);
        }
        for other in &wifi.passwords {
            let mac = match other.mac.as_str() {
                "" => ANYONE,
                mac => mac,
            };
            let mut options = vec![
                ("iface", list(&names)),
                ("mac", list([mac])),
                ("key", one(&other.password)),
            ];
            let vid = other.network.and_then(|id| vids.get(&id));
            options.extend(vid.map(|vid| ("vid", one(vid))));
            let vid = vid.copied().unwrap_or_default();
            all += &format!("{} {vid} {mac} {}\n", other.id, other.password);
            let name = format!("mgk{}_{}", wifi.id, other.id);
            out.add("wireless", policy::WIFI_PASSWORD, name, options);
        }
        if vids.is_empty() {
            continue;
        }
        // When only the list changes, hostapd leaves devices where they are, as long as their
        // password is still good for something. So this makes it start the Wi-Fi again, and
        // has no other meaning.
        let digest = hex(&auth::hash(&all)[..16]);
        let sections = out.0.get_mut("wireless").into_iter().flatten();
        for section in sections.filter(|s| names.contains(&s.name)) {
            // Without the second one, the full `wpad` puts these devices into bridges of its own.
            for (name, value) in [("nasid", digest.as_str()), ("dynamic_vlan", "1")] {
                section.options.push(UciOption {
                    name: name.into(),
                    value: Some(one(value)),
                    ..Default::default()
                });
            }
        }
    }
    Ok(())
}

/// Adds what older servers left out for passwords that lead to another network, to a config
/// of theirs that a router gets again. See `add_passwords`.
pub fn complete_password_networks(config: &mut Apply) {
    let sections = config.packages.iter().flat_map(|p| &p.sections);
    let networks = sections.filter(|s| s.r#type == policy::WIFI_NETWORK && !s.remove);
    let wifi: BTreeSet<String> = networks
        .flat_map(|s| values(s, "iface"))
        .map(|name| name.to_string())
        .collect();
    for section in config.packages.iter_mut().flat_map(|p| &mut p.sections) {
        let has_it = section.options.iter().any(|o| o.name == "dynamic_vlan");
        if section.r#type == "wifi-iface" && wifi.contains(&section.name) && !has_it {
            section.options.push(UciOption {
                name: "dynamic_vlan".into(),
                value: Some(one("1")),
                ..Default::default()
            });
        }
    }
}

/// Whether the radios of a router can have devices of one Wi-Fi in several networks. If one
/// cannot, the whole Wi-Fi would stay off the air.
pub fn check_password_networks(packages: &[Package], router: &Report) -> Result<()> {
    let sections = packages.iter().flat_map(|p| &p.sections);
    let used: BTreeSet<_> = (sections.filter(|s| s.r#type == policy::WIFI_NETWORK))
        .flat_map(|s| values(s, "iface"))
        .filter_map(|name| name.split_once('_'))
        .map(|(_, radio)| radio)
        .collect();
    let mut radios = router.radio_channels.iter();
    match radios.find(|r| used.contains(&*r.radio) && !r.several_networks) {
        None => Ok(()),
        Some(radio) => Err(format!(
            "The driver of {} does not support a password for another network. Leave out this \
             Wi-Fi on this router, or let all of its passwords lead to the same network.",
            radio.radio
        )),
    }
}

fn current_options(section: &Section) -> BTreeMap<&str, Value> {
    let options = section.options.iter();
    options
        .filter_map(|o| Some((o.name.as_str(), o.value.clone()?)))
        .collect()
}

/// What changes, as lines of `package.section.option='value'`. Removed lines
/// come first in each section.
pub fn diff(old: &Apply, new: &Apply) -> Vec<(bool, String)> {
    let (old, new) = (lines(&narrowed(old, new)), lines(new));
    let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let mut out = Vec::new();
    for key in keys {
        let (before, after) = (old.get(key), new.get(key));
        if before == after {
            continue;
        }
        let option = key.rsplit('.').next().unwrap_or_default();
        let secret = policy::is_secret(option) || option == "auth_key";
        let show = |value: &String| match secret && value != UNSET {
            true => format!("{key}='(hidden)'"),
            false => format!("{key}={value}"),
        };
        out.extend(before.map(|v| (false, show(v))));
        out.extend(after.map(|v| (true, show(v))));
    }
    out
}

pub const UNSET: &str = "(not set)";

/// The options of a section as a diff shows them.
pub fn texts(section: &Section) -> BTreeMap<&str, String> {
    let text = |option: &UciOption| {
        Some(match &option.value {
            Some(Value::Scalar(v)) => format!("'{v}'"),
            Some(Value::List(l)) => format!("'{}'", l.values.join("' '")),
            None if option.hidden => "(hidden)".into(),
            None if section.patch => UNSET.into(),
            None => return None,
        })
    };
    let options = section.options.iter();
    options
        .filter_map(|o| Some((o.name.as_str(), text(o)?)))
        .collect()
}

fn lines(config: &Apply) -> BTreeMap<String, String> {
    let mut lines = BTreeMap::new();
    for package in &config.packages {
        for section in &package.sections {
            let path = format!("{}.{}", package.name, section.name);
            for (name, value) in texts(section) {
                lines.insert(format!("{path}.{name}"), value);
            }
            if section.remove {
                lines.insert(path, "(removed)".into());
            } else if !section.patch {
                lines.insert(path, section.r#type.clone());
            }
        }
    }
    if let Some(tailscale) = &config.tailscale {
        let routes = tailscale.advertise_routes.join(" ");
        for (name, value) in [
            ("auth_key", tailscale.auth_key.clone()),
            ("login_server", tailscale.login_server.clone()),
            ("hostname", tailscale.hostname.clone()),
            ("advertise_routes", routes),
            (
                "advertise_exit_node",
                tailscale.advertise_exit_node.to_string(),
            ),
            ("accept_routes", tailscale.accept_routes.to_string()),
            ("attempt", tailscale.attempt.to_string()),
        ] {
            if !["", "0"].contains(&value.as_str()) {
                lines.insert(format!("tailscale.{name}"), format!("'{value}'"));
            }
        }
        lines.insert("tailscale".into(), "on".into());
    }
    lines
}

/// What the router has where a section changes something of its own.
pub fn original<'a>(router: &'a Report, package: &str, section: &Section) -> Option<&'a Section> {
    edits::sections(router, package).find(|s| {
        s.name == section.name
            || s.name.is_empty()
                && s.r#type == section.r#type
                && s.fingerprint == section.fingerprint
    })
}

/// The options that a patch changes, with the value they have in `section`.
fn before_patch(section: &Section, patch: &Section) -> Vec<UciOption> {
    let options = patch.options.iter().map(|changed| {
        let found = section.options.iter().find(|o| o.name == changed.name);
        found.cloned().unwrap_or(UciOption {
            name: changed.name.clone(),
            ..Default::default()
        })
    });
    options.collect()
}

/// `old` as seen by `new`. Radios used to be taken over as a whole. Where `new`
/// only patches such a section, the rest of it stays, so that is no change.
fn narrowed(old: &Apply, new: &Apply) -> Apply {
    let mut old = old.clone();
    for package in &mut old.packages {
        let same = new.packages.iter().filter(|p| p.name == package.name);
        let patches: Vec<_> = (same.flat_map(|p| &p.sections))
            .filter(|s| s.patch)
            .collect();
        for section in package.sections.iter_mut().filter(|s| s.adopt) {
            if let Some(patch) = patches.iter().find(|p| p.name == section.name) {
                section.options = before_patch(section, patch);
                (section.adopt, section.patch) = (false, true);
            }
        }
    }
    old
}

/// What the router has itself of what `wanted` changes for the first time:
/// whole sections if they are replaced or removed, or the options of a patch.
pub fn replaced(current: &Apply, wanted: &Apply, router: &Report) -> Apply {
    let of = |package: &Package| {
        let known = current.packages.iter().filter(|p| p.name == package.name);
        let known: Vec<_> = known.flat_map(|p| &p.sections).collect();
        let sections = package.sections.iter().filter_map(|section| {
            let old = known.iter().find(|s| s.name == section.name);
            let taken = section.adopt || section.patch || section.remove;
            if !taken || old.is_some_and(|s| !s.patch) {
                return None;
            }
            let mut own = Section {
                name: section.name.clone(),
                patch: section.patch,
                ..original(router, &package.name, section)?.clone()
            };
            if section.patch {
                own.options = before_patch(&own, section);
                // What the server set counts, not what became of it on the router.
                let set = old.map(|s| s.options.as_slice()).unwrap_or_default();
                (own.options).retain(|o| !set.iter().any(|s| s.name == o.name));
            }
            Some(own)
        });
        Package {
            name: package.name.clone(),
            sections: sections.collect(),
        }
    };
    Apply {
        packages: wanted.packages.iter().map(of).collect(),
        ..Default::default()
    }
}

/// `current` with what the router has itself of what `wanted` changes, so that a
/// diff shows what really happens on the router.
pub fn before(current: &Apply, wanted: &Apply, router: &Report) -> Apply {
    let mut before = narrowed(current, wanted);
    for package in replaced(current, wanted, router).packages {
        let Some(known) = before.packages.iter_mut().find(|p| p.name == package.name) else {
            before.packages.push(package);
            continue;
        };
        for section in package.sections {
            match known.sections.iter_mut().find(|s| s.name == section.name) {
                Some(old) if section.patch => old.options.extend(section.options),
                Some(old) => *old = section,
                None => known.sections.push(section),
            }
        }
    }
    before
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::settings::{
        Action, BlockedDevice, Edit, OwnNetwork, Reservation, WifiPassword,
    };
    use openwrt_mgmt_proto::v1::RadioChannels;

    fn section(kind: &str, name: &str, options: &[(&str, &str)]) -> Section {
        Section {
            r#type: kind.into(),
            name: name.into(),
            options: (options.iter())
                .map(|(k, v)| UciOption {
                    name: k.to_string(),
                    value: Some(one(v)),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn router() -> Report {
        let radio = |name, band, mode| {
            section(
                "wifi-device",
                name,
                &[
                    ("type", "mac80211"),
                    ("path", "platform/soc/x"),
                    ("band", band),
                    ("channel", "36"),
                    ("htmode", mode),
                    ("disabled", "1"),
                ],
            )
        };
        let default = |name, device| {
            section(
                "wifi-iface",
                name,
                &[
                    ("device", device),
                    ("ssid", "OpenWrt"),
                    ("encryption", "none"),
                ],
            )
        };
        Report {
            radios: vec![radio("radio0", "2g", "HE20"), radio("radio1", "5g", "HE80")],
            other_wifi: vec![
                default("default_radio0", "radio0"),
                default("default_radio1", "radio1"),
            ],
            lan_device: "br-lan".into(),
            lan_address: "192.168.1.1/24".into(),
            ..Default::default()
        }
    }

    fn site() -> SiteSettings {
        let wifi = |ssid: &str, network, bands: &[Band]| Wifi {
            ssid: ssid.into(),
            password: "correct horse".into(),
            security: Security::Wpa2Wpa3.into(),
            bands: bands.iter().map(|b| *b as i32).collect(),
            network,
            ..Default::default()
        };
        let mut site = SiteSettings {
            country: "CH".into(),
            wifi: vec![wifi("Home", 0, &[Band::Band5g])],
            networks: vec![Network {
                name: "Guests".into(),
                vlan: 20,
                address: "10.0.20.1/24".into(),
                ..Default::default()
            }],
            reservations: vec![Reservation {
                name: "tv".into(),
                mac: "02-00-00-AA-BB-CC".into(),
                ip: "192.168.1.20".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        site = check_site(site, &SiteSettings::default()).unwrap();
        let mut guests = wifi("Guests", site.networks[0].id, &[Band::Band5g]);
        guests.isolate = true;
        let old = site.clone();
        site.wifi.push(guests);
        check_site(site, &old).unwrap()
    }

    fn config(packages: &[Package]) -> Apply {
        Apply {
            packages: packages.into(),
            ..Default::default()
        }
    }

    fn text(packages: &[Package]) -> String {
        let lines = lines(&config(packages)).into_iter();
        lines.map(|(k, v)| format!("{k}={v}\n")).collect()
    }

    #[test]
    fn renders_a_gateway() {
        let packages = render(&site(), &Default::default(), &router(), &[], 1).unwrap();
        assert_eq!(text(&packages), include_str!("golden/gateway.txt"));
    }

    fn blocked(mac: &str) -> BlockedDevice {
        BlockedDevice {
            mac: mac.into(),
            ..Default::default()
        }
    }

    #[test]
    fn blocks_devices_on_each_wifi() {
        let old = site();
        let mut new = old.clone();
        new.blocked = vec![blocked("02-00-00-00-00-0A")];
        let new = check_site(new, &old).unwrap();
        let render = |site| render(site, &Default::default(), &router(), &[], 1).unwrap();
        let (before, after) = (render(&old), render(&new));
        let changes = diff(&config(&before), &config(&after));
        let changes: Vec<_> = changes.into_iter().map(|(_, line)| line).collect();
        assert_eq!(changes.len(), 2 * new.wifi.len(), "{changes:?}");
        assert!(changes[0].ends_with(".macfilter='deny'"));
        assert!(changes[1].ends_with(".maclist='02:00:00:00:00:0a'"));
    }

    #[test]
    fn a_pause_is_a_rule_of_the_gateway() {
        let old = site();
        let mut new = old.clone();
        new.blocked = vec![blocked("02-00-00-00-00-0A")];
        new.paused = vec![blocked("02-00-00-00-00-0A")];
        let error = check_site(new.clone(), &old).unwrap_err();
        assert!(error.contains("paused or blocked already"), "{error}");
        new.blocked.clear();
        let new = check_site(new, &old).unwrap();
        let changes = |device: &DeviceSettings, router: &Report| {
            let render = |site| render(site, device, router, &[], 1).unwrap();
            let changes = diff(&config(&render(&old)), &config(&render(&new)));
            changes.into_iter().map(|(_, l)| l).collect::<Vec<_>>()
        };
        let mut device = DeviceSettings::default();
        assert_eq!(
            changes(&device, &router()),
            [
                "firewall.mgp0=rule",
                "firewall.mgp0.dest='wan'",
                "firewall.mgp0.name='Paused devices'",
                "firewall.mgp0.proto='all'",
                "firewall.mgp0.src='*'",
                "firewall.mgp0.src_mac='02:00:00:00:00:0a'",
                "firewall.mgp0.target='REJECT'",
            ]
        );
        device.access_point = true;
        assert!(changes(&device, &router()).is_empty());
    }

    #[test]
    fn a_wifi_has_other_passwords() {
        let mut old = site();
        old.wifi[0].security = Security::Wpa2.into();
        old.wifi[0].bands = vec![Band::Band2g.into(), Band::Band5g.into()];
        let old = check_site(old.clone(), &old).unwrap();
        let mut new = old.clone();
        let other = |name: &str, password: &str, mac: &str| WifiPassword {
            name: name.into(),
            password: password.into(),
            mac: mac.into(),
            ..Default::default()
        };
        new.wifi[0].passwords = vec![
            other("Anna", "one of Anna", ""),
            other("Printer", "one of a printer", "02-00-00-00-00-0A"),
        ];
        let bad: [fn(&mut Wifi); 9] = [
            |w| w.security = Security::Wpa2Wpa3.into(),
            |w| w.security = Security::Open.into(),
            |w| w.passwords[0].password = "short".into(),
            |w| w.passwords[0].password = " starts with a space".into(),
            |w| w.passwords[0].password.clear(),
            |w| w.passwords[0].password = w.passwords[1].password.clone(),
            |w| w.passwords[0].password = w.password.clone(),
            |w| w.passwords[0].mac = "nope".into(),
            |w| w.passwords[0].id = 7,
        ];
        for (i, change) in bad.into_iter().enumerate() {
            let mut bad = new.clone();
            change(&mut bad.wifi[0]);
            assert!(check_site(bad, &old).is_err(), "{i}");
        }
        let new = check_site(new, &old).unwrap();
        let mut hidden = new.clone();
        hide_passwords(&mut hidden);
        assert!(!format!("{hidden:?}").contains("one of"));
        assert_eq!(check_site(hidden, &new), Ok(new.clone()));
        let [anna, printer] = [0, 1].map(|i| new.wifi[0].passwords[i].id);
        let mut less = new.clone();
        less.wifi[0].passwords.pop();
        let less = check_site(less, &new).unwrap();
        let mut more = less.clone();
        more.wifi[0]
            .passwords
            .push(other("Carl", "one of Carl", ""));
        let more = check_site(more, &less).unwrap();
        assert!(more.wifi[0].passwords[1].id > printer);

        let device = DeviceSettings::default();
        let render = |site, device| render(site, device, &router(), &[], 1).unwrap();
        let id = new.wifi[0].id;
        let packages = render(&new, &device);
        policy::check(&config(&packages)).unwrap();
        let changes = diff(&config(&render(&old, &device)), &config(&packages));
        let changes: Vec<_> = changes.into_iter().map(|(_, line)| line).collect();
        let on = format!("iface='mgw{id}_radio0' 'mgw{id}_radio1'");
        assert_eq!(
            changes,
            [
                format!("wireless.mgk{id}_{anna}=wifi-station"),
                format!("wireless.mgk{id}_{anna}.{on}"),
                format!("wireless.mgk{id}_{anna}.key='(hidden)'"),
                format!("wireless.mgk{id}_{anna}.mac='00:00:00:00:00:00'"),
                format!("wireless.mgk{id}_{printer}=wifi-station"),
                format!("wireless.mgk{id}_{printer}.{on}"),
                format!("wireless.mgk{id}_{printer}.key='(hidden)'"),
                format!("wireless.mgk{id}_{printer}.mac='02:00:00:00:00:0a'"),
            ]
        );
        // They would open the router's own Wi-Fi if theirs is not here.
        let device = DeviceSettings {
            left_out_wifi: vec![id],
            ..Default::default()
        };
        assert!(!policy::has_passwords(&render(&new, &device)));
    }

    /// Guests as an extra network, and a Wi-Fi whose passwords lead to each network.
    fn with_password_networks() -> SiteSettings {
        let old = site();
        let mut new = old.clone();
        let guests = new.networks[0].id;
        new.wifi[0].security = Security::Wpa2.into();
        new.wifi[0].bands = vec![Band::Band2g.into(), Band::Band5g.into()];
        let other = |name: &str, network| WifiPassword {
            name: name.into(),
            password: format!("one of {name}"),
            network,
            ..Default::default()
        };
        new.wifi[0].passwords = vec![
            other("Anna", None),
            other("Visitors", Some(guests)),
            other("Ben", Some(0)),
        ];
        check_site(new, &old).unwrap()
    }

    #[test]
    fn a_password_leads_to_another_network() {
        let site = with_password_networks();
        let [ap, own] = [true, false].map(|access_point| DeviceSettings {
            access_point,
            // Has it under a name of its own.
            own_networks: match access_point {
                true => Vec::new(),
                false => vec![OwnNetwork {
                    network: site.networks[0].id,
                    interface: "visitors".into(),
                }],
            },
            ..Default::default()
        });
        let packages = render(&site, &ap, &router(), &[], 1).unwrap();
        policy::check(&config(&packages)).unwrap();
        assert_eq!(
            text(&packages),
            include_str!("golden/password_networks.txt")
        );

        let mut router = router();
        let interface =
            |name, device| section("interface", name, &[("device", device), ("proto", "none")]);
        router.config = vec![Package {
            name: "network".into(),
            sections: vec![
                section("device", "", &[("name", "br-visitors"), ("type", "bridge")]),
                section("device", "", &[("name", "br-lan"), ("type", "bridge")]),
                interface("lan", "br-lan"),
                interface("visitors", "br-visitors"),
            ],
        }];
        let packages = render(&site, &own, &router, &[], 1).unwrap();
        assert!(text(&packages).contains("network='visitors'\nwireless.mgy2_1.vid='4001'"));
        // Not on the air without a bridge, as it would lead nowhere.
        router.config[0].sections.remove(0);
        assert!(render(&site, &own, &router, &[], 1).is_err());
    }

    #[test]
    fn a_wifi_starts_again_when_a_password_leads_elsewhere() {
        let old = with_password_networks();
        let digest = |site: &SiteSettings| {
            let device = DeviceSettings {
                access_point: true,
                ..Default::default()
            };
            let packages = render(site, &device, &router(), &[], 1).unwrap();
            let sections = packages.iter().flat_map(|p| &p.sections);
            let ours = sections.filter(|s| s.name.starts_with("mgw2_"));
            let all: BTreeSet<_> = ours.map(|s| scalar(s, "nasid").to_string()).collect();
            assert_eq!(all.len(), 1);
            all.into_iter().next().unwrap()
        };
        let guests = old.networks[0].id;
        assert_eq!(digest(&old), digest(&old));
        let changes: [&dyn Fn(&mut Wifi); 4] = [
            &|w| w.passwords[0].network = Some(guests),
            // The same passwords for other people.
            &|w| {
                let first = w.passwords[0].password.clone();
                w.passwords[0].password = w.passwords[1].password.clone();
                w.passwords[1].password = first;
            },
            &|w| w.passwords[1].mac = "02:00:00:00:00:0a".into(),
            &|w| drop(w.passwords.pop()),
        ];
        for (i, change) in changes.into_iter().enumerate() {
            let mut new = old.clone();
            change(&mut new.wifi[0]);
            let new = check_site(new, &old).unwrap();
            assert_ne!(digest(&old), digest(&new), "{i}");
        }
        // As before this was a choice.
        let mut new = old.clone();
        new.wifi[0].passwords.retain(|p| p.network != Some(guests));
        let new = check_site(new, &old).unwrap();
        assert_eq!(digest(&new), "");
        let packages = render(&new, &Default::default(), &router(), &[], 1).unwrap();
        assert!(!text(&packages).contains("vlan"));
    }

    #[test]
    fn a_password_never_leads_to_the_wrong_network() {
        let old = with_password_networks();
        type Change = fn(&mut SiteSettings);
        let bad: [(Change, &str); 4] = [
            (|s| s.wifi[0].passwords[1].network = Some(99), "Visitors"),
            (
                |s| {
                    s.networks.clear();
                    s.wifi.truncate(1);
                },
                "the network for the password of Visitors does not exist",
            ),
            (|s| s.wifi[0].fast_roaming = true, "fast roaming"),
            (|s| s.wifi[0].isolate = true, "separated"),
        ];
        for (change, problem) in bad {
            let mut new = old.clone();
            change(&mut new);
            let error = check_site(new, &old).unwrap_err();
            assert!(error.contains(problem), "{error}");
        }
        // Both are fine if all are in one network.
        let mut new = old.clone();
        new.wifi[0].passwords.remove(1);
        (new.wifi[0].fast_roaming, new.wifi[0].isolate) = (true, true);
        check_site(new, &old).unwrap();

        let packages = render(&old, &Default::default(), &router(), &[], 1).unwrap();
        let mut router = router();
        let radio = |radio: &str, several_networks| RadioChannels {
            radio: radio.into(),
            several_networks,
            ..Default::default()
        };
        router.radio_channels = vec![radio("radio0", true), radio("radio1", true)];
        assert_eq!(check_password_networks(&packages, &router), Ok(()));
        router.radio_channels[1].several_networks = false;
        let error = check_password_networks(&packages, &router).unwrap_err();
        assert!(error.contains("radio1"), "{error}");
    }

    #[test]
    fn an_old_config_with_password_networks_is_completed() {
        let site = with_password_networks();
        let packages = render(&site, &Default::default(), &router(), &[], 1).unwrap();
        let now = config(&packages);
        let mut old = now.clone();
        for section in old.packages.iter_mut().flat_map(|p| &mut p.sections) {
            section.options.retain(|o| o.name != "dynamic_vlan");
        }
        assert_ne!(text(&old.packages), text(&now.packages));
        complete_password_networks(&mut old);
        assert_eq!(text(&old.packages), text(&now.packages));
        complete_password_networks(&mut old);
        assert_eq!(text(&old.packages), text(&now.packages));
    }

    #[test]
    fn a_pause_at_times_goes_over_midnight() {
        let old = site();
        let mut new = old.clone();
        let hours = |days: &[u32], start, end| Hours {
            days: days.into(),
            start,
            end,
        };
        let mut device = blocked("02:00:00:00:00:0a");
        // School nights, the afternoon of each day, and all of Sunday.
        device.hours = vec![
            hours(&[7, 1, 2, 3, 4], 21 * 60, 6 * 60 + 30),
            hours(&[1, 2, 3, 4, 5, 6, 7], 13 * 60, 14 * 60),
            hours(&[7], 0, 0),
        ];
        new.paused = vec![device];
        let mut bad = new.clone();
        bad.paused[0].hours[0].days = vec![8];
        assert!(check_site(bad, &old).is_err());
        let mut bad = new.clone();
        bad.paused[0].hours[0].end = 24 * 60;
        assert!(check_site(bad, &old).is_err());

        let new = check_site(new, &old).unwrap();
        let id = new.paused[0].id;
        let device = DeviceSettings::default();
        let packages = render(&new, &device, &router(), &[], 1).unwrap();
        assert!(policy::has_times(&packages));
        let apply = Apply {
            packages,
            ..Default::default()
        };
        policy::check(&apply).unwrap();
        let before = config(&render(&old, &device, &router(), &[], 1).unwrap());
        let changes = diff(&before, &apply).into_iter().map(|(_, line)| line);
        let times = changes.filter(|l| l.contains("_time=") || l.contains("weekdays="));
        let name = |kind: &str| format!("firewall.mg{kind}{id}");
        let (a, b, c, d) = (name("pa"), name("pb"), name("pc"), name("pd"));
        assert_eq!(
            times.collect::<Vec<_>>(),
            [
                format!("{a}.start_time='21:00:00'"),
                format!("{a}.stop_time='23:59:59'"),
                format!("{a}.weekdays='Monday Tuesday Wednesday Thursday Sunday'"),
                format!("{b}.start_time='00:00:00'"),
                format!("{b}.stop_time='06:29:59'"),
                format!("{b}.weekdays='Monday Tuesday Wednesday Thursday Friday'"),
                format!("{c}.start_time='13:00:00'"),
                format!("{c}.stop_time='13:59:59'"),
                format!("{d}.weekdays='Sunday'"),
            ]
        );
    }

    #[test]
    fn renders_an_access_point() {
        let device = DeviceSettings {
            access_point: true,
            radios: vec![Radio {
                name: "radio1".into(),
                channel: "100".into(),
                width: 40,
                ..Default::default()
            }],
            ..Default::default()
        };
        let packages = render(&site(), &device, &router(), &[], 1).unwrap();
        assert_eq!(text(&packages), include_str!("golden/access_point.txt"));
    }

    #[test]
    fn an_access_point_can_be_an_exit_node() {
        let router = crate::samples::access_point();
        let config = |access_point, routes: &[&str]| {
            let device = DeviceSettings {
                access_point,
                tailscale: Some(Tailscale {
                    advertise_exit_node: true,
                    advertise_routes: routes.iter().map(|r| r.to_string()).collect(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            text(&render(&Default::default(), &device, &router, &[], 1).unwrap())
        };
        // Its LAN is the way to the internet, also if nobody said what it is.
        for access_point in [true, false] {
            let config = config(access_point, &[]);
            assert!(config.contains("firewall.mgtw.dest='lan'"), "{config}");
        }
        // Once is enough.
        let config = config(true, &["10.1.30.0/24"]);
        assert!(config.contains("firewall.mgti.dest='lan'"), "{config}");
        assert!(!config.contains("mgtw"), "{config}");
    }

    /// Does to the radios what the agent does.
    fn patch_radios(router: &mut Report, packages: &[Package]) {
        let sections = packages.iter().flat_map(|p| &p.sections);
        for patch in sections.filter(|s| s.r#type == "wifi-device") {
            assert!(patch.patch && !patch.adopt);
            let mut radios = router.radios.iter_mut();
            let radio = radios.find(|r| r.name == patch.name).unwrap();
            for option in &patch.options {
                radio.options.retain(|o| o.name != option.name);
                radio
                    .options
                    .extend(option.value.is_some().then(|| option.clone()));
            }
        }
    }

    /// Otherwise every router would show changes to apply forever.
    #[test]
    fn stays_the_same_once_applied() {
        let first = render(&site(), &Default::default(), &router(), &[], 1).unwrap();
        let wireless = first.iter().find(|p| p.name == "wireless").unwrap();
        let mut now = router();
        patch_radios(&mut now, &first);
        (now.other_wifi).retain(|o| !wireless.sections.iter().any(|s| s.name == o.name));
        assert_eq!(now.other_wifi.len(), 1);
        let second = render(&site(), &Default::default(), &now, &first, 1).unwrap();
        assert_eq!(diff(&config(&first), &config(&second)), []);
    }

    /// Servers up to 0.5 took over radios with all their options.
    #[test]
    fn a_radio_taken_over_as_a_whole_shows_no_change() {
        let mut device = DeviceSettings {
            radios: vec![Radio {
                name: "radio1".into(),
                channel: "100".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut now = router();
        let wanted = render(&site(), &device, &now, &[], 1).unwrap();
        patch_radios(&mut now, &wanted);
        let mut old = config(&wanted);
        let packages = old.packages.iter_mut();
        for section in packages.flat_map(|p| &mut p.sections) {
            if let Some(radio) = now.radios.iter().find(|r| r.name == section.name) {
                *section = Section {
                    adopt: true,
                    ..radio.clone()
                };
            }
        }
        let render = |device: &DeviceSettings| {
            config(&render(&site(), device, &now, &old.packages, 1).unwrap())
        };
        let wanted = render(&device);
        assert_eq!(diff(&old, &wanted), []);
        assert_eq!(diff(&before(&old, &wanted, &now), &wanted), []);
        // What it had before the server came is stored with an older revision.
        let taken = replaced(&old, &wanted, &now);
        assert!(taken.packages.iter().all(|p| p.sections.is_empty()));

        // Leaving the channel to the router again is none either.
        device.radios[0].channel.clear();
        assert_eq!(diff(&old, &render(&device)), []);
        device.radios[0].channel = "36".into();
        let line = |added, channel| (added, format!("wireless.radio1.channel='{channel}'"));
        assert_eq!(
            diff(&old, &render(&device)),
            [line(false, 100), line(true, 36)]
        );
    }

    #[test]
    fn a_router_can_leave_out_wifi_and_be_quieter() {
        let site = site();
        let guests = site.wifi[1].id;
        let mut device = DeviceSettings {
            left_out_wifi: vec![guests, 99, guests],
            radios: vec![Radio {
                name: "radio1".into(),
                transmit_power: "10".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        check_device(&mut device, &Default::default(), &site).unwrap();
        assert_eq!(device.left_out_wifi, [guests]);
        let show = |device: &DeviceSettings| {
            text(&render(&site, device, &router(), &[], 1).unwrap()).replace(UNSET, "unset")
        };
        let config = show(&device);
        assert!(config.contains("mgw2_radio1") && !config.contains("mgw4_radio1"));
        assert!(config.contains("wireless.radio1.txpower='10'"), "{config}");
        device.radios[0].transmit_power = "max".into();
        assert!(show(&device).contains("wireless.radio1.txpower=unset"));

        // Without any left, the radio is only set up and not turned on.
        device.left_out_wifi.push(site.wifi[0].id);
        let config = show(&device);
        assert!(!config.contains("mgw") && !config.contains("radio1.disabled"));
        device.radios[0].transmit_power = "99".into();
        assert!(check_device(&mut device, &Default::default(), &site).is_err());
    }

    #[test]
    fn fast_roaming_needs_a_password() {
        let mut site = site();
        let roams = |site: &SiteSettings| {
            let site = check_site(site.clone(), site).unwrap();
            let packages = render(&site, &Default::default(), &router(), &[], 1).unwrap();
            let config = text(&packages);
            ["ieee80211r", "ieee80211k"].map(|o| config.matches(o).count())
        };
        assert_eq!(roams(&site), [0, 0]);
        site.wifi[0].fast_roaming = true;
        assert_eq!(roams(&site), [1, 1]);
        site.wifi[0].security = Security::Open.into();
        assert_eq!(roams(&site), [0, 0]);
    }

    #[test]
    fn fits_in_with_networks_the_router_has() {
        let router = crate::samples::gateway();
        let mut site = site();
        let own = |network, interface: &str| OwnNetwork {
            network,
            interface: interface.into(),
        };
        let mut device = DeviceSettings::default();
        let render = |site: &SiteSettings, device: &DeviceSettings| {
            render(site, device, &router, &[], 1).map(|p| text(&p))
        };
        // Wi-Fi that leads nowhere would be worse than none.
        let error = render(&site, &device).unwrap_err();
        assert!(error.contains("no network called lan"), "{error}");
        device.own_networks.push(own(0, "VLAN30"));
        let error = render(&site, &device).unwrap_err();
        assert!(error.contains("VLAN 20 already"), "{error}");

        device.own_networks.push(own(1, "VLAN20"));
        let config = render(&site, &device).unwrap();
        assert!(config.contains("mgw2_radio1.network='VLAN30'"), "{config}");
        assert!(config.contains("mgw4_radio1.network='VLAN20'"), "{config}");
        assert!(!config.contains("network.mg") && !config.contains("firewall."));

        // Or a new one, which its firewall treats as it should.
        device.own_networks.pop();
        site.networks[0].vlan = 50;
        site.networks[0].reaches_lan = true;
        let config = render(&site, &device).unwrap();
        for line in [
            "network.mgb1.ports='br-lan.50'",
            "firewall.mgf1.dest='uplink'",
            "firewall.mgl1.dest='home'",
        ] {
            assert!(config.contains(line), "{line} {config}");
        }
    }

    #[test]
    fn who_reaches_whom() {
        let ways = |change: &dyn Fn(&mut Network)| -> Vec<(String, String)> {
            let mut site = site();
            change(&mut site.networks[0]);
            let packages = render(&site, &Default::default(), &router(), &[], 1).unwrap();
            let firewall = packages.iter().find(|p| p.name == "firewall").unwrap();
            let forwards = firewall
                .sections
                .iter()
                .filter(|s| s.r#type == "forwarding");
            forwards
                .map(|s| (scalar(s, "src").into(), scalar(s, "dest").into()))
                .collect()
        };
        let way = |from: &str, to: &str| (from.to_string(), to.to_string());
        assert_eq!(ways(&|_| {}), [way("mg1", "wan")]);
        let cameras = ways(&|n| {
            n.without_internet = true;
            n.reached_from_lan = true;
        });
        assert_eq!(cameras, [way("lan", "mg1")]);
        assert_eq!(ways(&|n| n.without_internet = true), []);
        let all = ways(&|n| {
            n.reaches_lan = true;
            n.reached_from_lan = true;
        });
        assert_eq!(
            all,
            [way("mg1", "wan"), way("lan", "mg1"), way("mg1", "lan")]
        );
    }

    #[test]
    fn a_network_with_ipv6_only_lets_devices_find_the_router() {
        let lines = |change: &dyn Fn(&mut Network)| {
            let old = site();
            let mut new = old.clone();
            new.networks[0].ipv6 = true;
            change(&mut new.networks[0]);
            let render = |site| render(site, &Default::default(), &router(), &[], 1).unwrap();
            let changes = diff(&config(&render(&old)), &config(&render(&new)));
            assert!(changes.iter().all(|(added, _)| *added), "{changes:?}");
            changes.into_iter().map(|(_, l)| l).collect::<Vec<_>>()
        };
        assert_eq!(
            lines(&|_| {}),
            [
                "dhcp.mg1.ra='server'",
                "dhcp.mg1.ra_flags='none'",
                "firewall.mgi1=rule",
                "firewall.mgi1.family='ipv6'",
                "firewall.mgi1.icmp_type='router-solicitation' 'neighbour-solicitation' \
                 'neighbour-advertisement'",
                "firewall.mgi1.name='mg1 IPv6'",
                "firewall.mgi1.proto='icmp'",
                "firewall.mgi1.src='mg1'",
                "firewall.mgi1.target='ACCEPT'",
                "network.mg1.ip6assign='64'",
            ]
        );
    }

    #[test]
    fn new_networks_get_their_part_of_the_addresses() {
        let router = crate::samples::defaults();
        let network = |id: u32, ipv6| Network {
            id,
            name: format!("Network {id}"),
            vlan: 10 + id,
            address: format!("10.0.{id}.1/24"),
            ipv6,
            ..Default::default()
        };
        let render = |networks: &[Network], owned: &[Package]| {
            let site = SiteSettings {
                networks: networks.to_vec(),
                ..Default::default()
            };
            render(&site, &Default::default(), &router, owned, 1).unwrap()
        };
        let suffix = |packages: &[Package]| {
            let mut sections = packages.iter().flat_map(|p| &p.sections);
            let loopback = sections.find(|s| s.name == LOOPBACK)?;
            assert!(loopback.patch && loopback.options.len() == 1);
            Some(scalar(loopback, "ip6ifaceid").to_string())
        };
        assert_eq!(suffix(&render(&[network(1, false)], &[])), None);
        let mut seen = vec![String::new()];
        let mut owned = Vec::new();
        // Each step has to look new to OpenWrt.
        for networks in [
            &[network(1, true)][..],
            &[network(1, true), network(2, false)],
            &[network(1, true), network(2, true)],
            &[network(2, true)],
            &[],
            &[network(1, true)],
        ] {
            let is_same = networks.iter().any(|n| !n.ipv6);
            owned = render(networks, &owned);
            let now = suffix(&owned).unwrap();
            assert!(now.parse::<std::net::Ipv6Addr>().is_ok(), "{now}");
            assert_eq!(seen.last() == Some(&now), is_same, "{seen:?} {now}");
            assert_eq!(render(networks, &owned), owned);
            seen.push(now);
        }
    }

    #[test]
    fn a_network_can_have_a_dns_service() {
        let old = site();
        let changes = |change: &dyn Fn(&mut Network)| {
            let mut new = old.clone();
            change(&mut new.networks[0]);
            let new = check_site(new, &old).unwrap();
            let render = |site| render(site, &Default::default(), &router(), &[], 1).unwrap();
            let changes = diff(&config(&render(&old)), &config(&render(&new)));
            let changes = changes.into_iter().map(|(_, line)| line + "\n");
            changes.collect::<String>()
        };
        let dns = |all: &[&str]| all.iter().map(|ip| ip.to_string()).collect::<Vec<_>>();
        let quad9 = ["9.9.9.9", " 149.112.112.112", "2620:FE::FE"];
        let first = changes(&|n| n.dns = dns(&quad9));
        assert!(first.contains("dhcp.mg1.dhcp_option='6,9.9.9.9,149.112.112.112'"));
        assert!(first.contains("mga1.dest_ip='9.9.9.9' '149.112.112.112'\n"));
        assert!(
            !first.contains("redirect") && !first.contains("2620"),
            "{first}"
        );

        let all = changes(&|n| {
            n.dns = dns(&quad9);
            n.ipv6 = true;
            n.dns_for_all = true;
        });
        for line in [
            "dhcp.mg1.dns='2620:fe::fe'",
            "firewall.mga1.dest_ip='9.9.9.9' '149.112.112.112' '2620:fe::fe'",
            "firewall.mgn1=redirect",
            "firewall.mgn1.dest_ip='9.9.9.9'",
            "firewall.mgo1.dest_ip='2620:fe::fe'",
            "firewall.mgs1.dest_port='853'",
        ] {
            assert!(all.contains(&format!("{line}\n")), "{line} {all}");
        }
        // Nothing says so to who is not affected.
        assert_eq!(changes(&|n| n.dns_for_all = true), "");
    }

    #[test]
    fn a_dns_service_has_to_work_for_all_devices() {
        let error = |change: &dyn Fn(&mut Network)| {
            let old = site();
            let mut new = old.clone();
            let network = &mut new.networks[0];
            network.dns = vec!["10.0.20.9".into()];
            change(network);
            check_site(new, &old).err().unwrap_or_default()
        };
        assert_eq!(error(&|_| {}), "");
        assert_eq!(error(&|n| n.without_internet = true), "");
        assert!(error(&|n| n.dns_for_all = true).contains("in this network itself"));
        assert!(error(&|n| n.ipv6 = true).contains("needs an IPv6 address"));
        assert!(error(&|n| n.dns[0] = "::1".into()).contains("cannot be"));
        assert!(error(&|n| n.dns[0] = "fd00::1".into()).contains("needs an IPv4 address"));
        assert!(error(&|n| n.dns[0] = "9.9.9.9,1.1.1.1".into()).contains("such as"));
        let far = error(&|n| {
            n.dns[0] = "9.9.9.9".into();
            n.without_internet = true;
        });
        assert!(far.contains("network of your own"), "{far}");
    }

    /// Nobody may be told to do what they have done already.
    #[test]
    fn following_the_advice_helps() {
        let everything = DeviceSettings {
            tailscale: Some(Tailscale {
                advertise_routes: vec!["10.1.30.0/24".into()],
                advertise_exit_node: true,
                accept_routes: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let (mut gateway, mut ap) = (everything.clone(), everything);
        let own = |network, interface: &str| OwnNetwork {
            network,
            interface: interface.into(),
        };
        let advice = |gateway: &DeviceSettings, ap: &DeviceSettings| {
            let gateways = if ap.access_point { 1 } else { 2 };
            let routers = [
                (gateway, crate::samples::gateway()),
                (ap, crate::samples::access_point()),
            ];
            routers.map(|(device, router)| {
                let config = render(&site(), device, &router, &[], gateways);
                config.err().unwrap_or_default()
            })
        };
        let [first, second] = advice(&gateway, &ap);
        assert!(
            first.contains("Choose which of its networks is the LAN"),
            "{first}"
        );
        assert!(second.contains("Make it an access point"), "{second}");

        ap.access_point = true;
        assert!(advice(&gateway, &ap)[1].is_empty());
        gateway.own_networks.push(own(0, "VLAN30"));
        let [first, second] = advice(&gateway, &ap);
        assert!(first.contains("Choose that one for Guests"), "{first}");
        assert_eq!(second, "");

        gateway.own_networks.push(own(1, "VLAN20"));
        assert_eq!(advice(&gateway, &ap), ["", ""]);
    }

    #[test]
    fn own_networks_are_checked() {
        let old = DeviceSettings::default();
        let check = |list: &[(u32, &str)]| {
            let own = |(network, interface): &(u32, &str)| OwnNetwork {
                network: *network,
                interface: interface.to_string(),
            };
            let mut settings = DeviceSettings {
                own_networks: list.iter().map(own).collect(),
                ..Default::default()
            };
            check_device(&mut settings, &old, &site()).map(|()| settings.own_networks.len())
        };
        assert_eq!(check(&[(0, "VLAN30"), (1, "guest")]), Ok(2));
        // The usual one, and one of a network that is gone.
        assert_eq!(check(&[(0, "lan"), (9, "guest")]), Ok(0));
        for bad in [
            [(0, "VLAN30"), (1, "VLAN30")],
            [(1, "a"), (1, "b")],
            [(0, "mg1"), (1, "b")],
            [(0, "a b"), (1, "b")],
        ] {
            assert!(check(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn open_networks_stay_off_the_air() {
        let render = |router: &Report| render(&site(), &Default::default(), router, &[], 1);
        let off =
            |packages: &[Package]| text(packages).contains("wireless.default_radio1.disabled='1'");
        let mut variant = router();
        variant.radios[1].options.last_mut().unwrap().value = Some(one("true"));
        variant.other_wifi[1].options[0].value = Some(many(["radio1"]));
        variant.other_wifi[1].options[2].value = Some(one("owe"));
        assert!(off(&render(&variant).unwrap()));
        // Not ours to judge, it was on the air before.
        variant.radios[1].options.pop();
        assert!(!off(&render(&variant).unwrap()));

        let mut unnamed = router();
        unnamed.other_wifi[1].name.clear();
        assert!(render(&unnamed).unwrap_err().contains("OpenWrt"));
    }

    #[test]
    fn a_channel_does_not_turn_on_a_radio() {
        let device = |width| DeviceSettings {
            without_wifi: true,
            radios: vec![Radio {
                name: "radio1".into(),
                channel: "100".into(),
                width,
                ..Default::default()
            }],
            ..Default::default()
        };
        let render = |width| render(&site(), &device(width), &router(), &[], 1);
        assert!(!text(&render(160).unwrap()).contains("wireless.radio1.disabled"));
        assert!(render(320).unwrap_err().contains("160 MHz"));
    }

    #[test]
    fn luci_uses_https_unless_told_otherwise() {
        let router = |redirect: &str, port: &[(&str, &str)]| {
            let options = [port, &[(HTTPS_ONLY, redirect)]].concat();
            let other = section("uhttpd", "other", &[(HTTPS_PORT, "[::]:8443")]);
            let mut sections = vec![other, section("uhttpd", "main", &options)];
            // As a router reports it.
            for section in &mut sections {
                policy::redact("uhttpd", section);
            }
            // One that needs more settings before it gets anything else of a site.
            let mut router = crate::samples::gateway();
            (router.config).push(crate::samples::package("uhttpd", sections));
            router.https = Https::On.into();
            router
        };
        let usual = |redirect| router(redirect, &[(HTTPS_PORT, "[::]:443")]);
        let default = SiteSettings::default();
        let without = SiteSettings {
            without_https: true,
            ..Default::default()
        };
        let render = |site: &SiteSettings, router: &Report, owned: &[Package]| {
            render(site, &Default::default(), router, owned, 1).unwrap()
        };
        let (on, off) = (
            "uhttpd.main.redirect_https='1'\n",
            "uhttpd.main.redirect_https='0'\n",
        );

        let first = render(&default, &usual("0"), &[]);
        assert_eq!(text(&first), on);
        assert!(first[0].sections[0].patch);
        assert_eq!(render(&default, &usual("1"), &first), first);
        let second = render(&without, &usual("1"), &first);
        assert_eq!(text(&second), off);
        assert_eq!(render(&without, &usual("0"), &second), second);

        // It was like that already.
        assert_eq!(render(&default, &usual("yes"), &[]), []);
        assert_eq!(render(&without, &usual("0"), &[]), []);
        assert_eq!(text(&render(&without, &usual("1"), &[])), off);
        // It only looks like it, without a certificate.
        let mut fake = usual("yes");
        fake.https = Https::Off.into();
        assert_eq!(text(&render(&default, &fake, &[])), on);
        fake.https = Https::Unsupported.into();
        assert_eq!(render(&default, &fake, &[]), []);
        // Someone uses the port for something else, closed it, or turned off LuCI.
        for https in [Https::PortTaken, Https::Unspecified] {
            let mut router = usual("0");
            router.https = https.into();
            assert_eq!(render(&default, &router, &[]), []);
        }
        assert_eq!(render(&default, &router("0", &[]), &[]), []);

        // For this router, an admin decided something else.
        let edit = Edit {
            action: Action::Change.into(),
            package: "uhttpd".into(),
            r#type: "uhttpd".into(),
            name: "main".into(),
            options: section("", "", &[(HTTPS_ONLY, "0")]).options,
            ..Default::default()
        };
        let device = DeviceSettings {
            edits: vec![edit],
            ..Default::default()
        };
        let packages = super::render(&default, &device, &usual("1"), &first, 1);
        assert_eq!(text(&packages.unwrap()), off);
    }

    #[test]
    fn nothing_wanted_touches_nothing() {
        let packages = render(&Default::default(), &Default::default(), &router(), &[], 3);
        assert_eq!(packages, Ok(Vec::new()));
    }

    #[test]
    fn refuses_what_cannot_work() {
        let mut vlan_lan = router();
        vlan_lan.lan_device = "br-lan.1".into();
        let mut same_subnet = router();
        same_subnet.lan_address = "10.0.0.1/16".into();
        for (router, gateways) in [(vlan_lan, 1), (same_subnet, 1), (router(), 2)] {
            assert!(render(&site(), &Default::default(), &router, &[], gateways).is_err());
        }

        let old = site();
        let bad: [fn(&mut SiteSettings); 13] = [
            |s| s.country = "ch".into(),
            |s| s.wifi[0].ssid = "x".repeat(33),
            |s| s.wifi[0].password = "short".into(),
            |s| s.wifi[0].password = "with\nnewline".into(),
            |s| s.wifi[0].network = 99,
            |s| s.wifi[0].id = 99,
            |s| s.wifi[0].bands.clear(),
            |s| s.networks[0].vlan = 1,
            |s| s.networks[0].address = "8.8.8.8/24".into(),
            |s| s.networks.push(s.networks[0].clone()),
            |s| s.reservations[0].mac = "nope".into(),
            |s| s.blocked = vec![blocked("nope")],
            |s| s.blocked = vec![blocked("02:00:00:00:00:01"), blocked("02-00-00-00-00-01")],
        ];
        for (i, change) in bad.into_iter().enumerate() {
            let mut new = old.clone();
            change(&mut new);
            assert!(check_site(new, &old).is_err(), "{i}");
        }
    }

    #[test]
    fn keeps_unknown_passwords_and_hides_them() {
        let old = site();
        let mut new = old.clone();
        for wifi in &mut new.wifi {
            wifi.password.clear();
        }
        assert_eq!(check_site(new.clone(), &old), Ok(old.clone()));
        new.wifi[0].password = "another one".into();
        let new = check_site(new, &old).unwrap();
        let render = |site| render(site, &Default::default(), &router(), &[], 1).unwrap();
        let changes = diff(&config(&render(&old)), &config(&render(&new)));
        let line = "wireless.mgw3_radio1.key='(hidden)'".to_string();
        assert_eq!(changes.len(), 2);
        assert!(
            changes.iter().all(|(_, l)| !l.contains("another")),
            "{line}"
        );
    }
}
