//! What the firewall of a router lets in, judging by its config.
//!
//! Rules are judged one by one, so this may name something that an earlier rule
//! forbids. It says so if an option that matters came without a value. Scripts
//! and programs that change the firewall by themselves are not in the config.

use crate::edits;
use crate::own::{Own, is_from_site};
use crate::render::{Subnet, scalar, values};
use crate::review::describe;
use openwrt_mgmt_proto::policy;
use openwrt_mgmt_proto::portal::{Opening, OpeningKind};
use openwrt_mgmt_proto::settings::DeviceSettings;
use openwrt_mgmt_proto::v1::{Apply, Report, Section};
use std::collections::BTreeSet;

const MAX_TEXT: usize = 200;
/// Of one router.
const MAX_OPENINGS: usize = 20;
/// With one of these, a rule is about less than it seems. The server may not set
/// them, so the router only says that they are there.
const CONDITIONS: [&str; 11] = [
    "ipset",
    "device",
    "direction",
    "mark",
    "dscp",
    "start_date",
    "stop_date",
    "start_time",
    "stop_time",
    "weekdays",
    "helper",
];
/// They carry no connections to a service: ICMP, IGMP, ESP and AH.
const HARMLESS: [&str; 11] = [
    "icmp",
    "icmpv6",
    "ipv6-icmp",
    "igmp",
    "esp",
    "ah",
    "1",
    "2",
    "50",
    "51",
    "58",
];
const EVERYTHING: [&str; 4] = ["all", "any", "*", "0"];

pub struct Firewall<'a> {
    own: Own<'a>,
    sections: Vec<Section>,
}

/// The worst comes first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    /// The router itself in a way that others look for, or many devices at once.
    Risky,
    /// Some options are only known by name.
    Unknown,
    /// Probably on purpose, such as a port forward.
    Port,
}

/// Something that is let in.
struct Hole {
    level: Level,
    /// Such as "lets the internet reach 192.168.1.20 on TCP 443".
    text: String,
    /// It leads to the router and not to a device behind it.
    to_router: bool,
    /// Only certain addresses get in.
    limited: bool,
    /// The address, if it is about a single device.
    device: Option<String>,
}

impl Hole {
    fn new(level: Level, text: impl Into<String>, to_router: bool) -> Self {
        Self {
            level,
            text: text.into(),
            to_router,
            limited: false,
            device: None,
        }
    }
}

/// An opening, and the device in a network of the router that it leads to.
pub struct Found {
    opening: Opening,
    device: Option<String>,
}

impl Found {
    /// `now` is what the router says right now, if it is connected.
    pub fn at(&self, now: Option<&Report>) -> Opening {
        let mut opening = self.opening.clone();
        let is_away = |ip: &String| now.is_some_and(|now| is_away(now, ip));
        if self.device.as_ref().is_some_and(is_away) {
            opening.text += ". No device has this address now";
        }
        if let Some(network) = now.and_then(in_front) {
            let from = opening.text.strip_prefix("Lets the internet reach");
            opening.text = from.map_or(opening.text.clone(), |rest| {
                format!("Lets {network} reach{rest}")
            });
        }
        opening
    }
}

/// The network between this router and another one in front of it. `None` if the internet
/// reaches this one directly, also over IPv6, or if that is not clear.
pub fn in_front(now: &Report) -> Option<String> {
    let mut ways = now.interfaces.iter().filter(|i| !i.gateways.is_empty());
    let addresses: Vec<&String> = ways.by_ref().flat_map(|i| &i.addresses).collect();
    let is_public = |a: &&String| a.contains(':') && a.starts_with(['2', '3']);
    // Also of networks without a gateway of their own, as routers hand out parts of one.
    if now
        .interfaces
        .iter()
        .flat_map(|i| &i.addresses)
        .any(|a| is_public(&a))
    {
        return None;
    }
    let mut networks = addresses.iter().filter(|a| !a.contains(':'));
    let network = Subnet::parse(networks.next()?).filter(|_| networks.next().is_none())?;
    let mask = u32::MAX.checked_shl(32 - network.prefix).unwrap_or(0);
    let first = std::net::Ipv4Addr::from_bits(network.address.to_bits() & mask);
    // Providers use others too, but share those among customers.
    (network.address.is_private()).then(|| format!("{first}/{}", network.prefix))
}

fn is_away(now: &Report, ip: &str) -> bool {
    // An old agent, or it had to leave them out.
    let is_known = !now.neighbors.is_empty();
    let mut known = now.neighbors.iter().map(|n| &n.ip);
    let mut leases = now.leases.iter().map(|l| &l.ip);
    is_known && !known.any(|k| k == ip) && !leases.any(|l| l == ip)
}

impl<'a> Firewall<'a> {
    /// What the router has right now, as far as it is known.
    pub fn reported(device: &'a DeviceSettings, router: &'a Report) -> Self {
        let sections = |package| edits::sections(router, package).cloned().collect();
        Self::new(device, router, sections("network"), sections("firewall"))
    }

    /// What the router has once it got `config`, after the one from `before`.
    pub fn planned(
        device: &'a DeviceSettings,
        router: &'a Report,
        before: &Apply,
        config: &Apply,
    ) -> Self {
        let sections = |package| configured(router, package, before, config);
        Self::new(device, router, sections("network"), sections("firewall"))
    }

    fn new(
        device: &'a DeviceSettings,
        router: &'a Report,
        mut network: Vec<Section>,
        sections: Vec<Section>,
    ) -> Self {
        let is_own = |s: &Section| !is_from_site(&s.name);
        network.retain(is_own);
        let firewall = sections.iter().filter(|s| is_own(s)).cloned().collect();
        Self {
            own: Own::with(device, router, network, firewall),
            sections,
        }
    }

    fn of_kind(&self, kind: &str) -> impl Iterator<Item = &Section> {
        let sections = self.sections.iter().filter(move |s| s.r#type == kind);
        sections.filter(|s| !is_no(s, "enabled"))
    }

    fn zone(&self, name: &str) -> Option<&Section> {
        self.of_kind("zone").find(|z| scalar(z, "name") == name)
    }

    /// The zone of the internet. An access point has none, as another router is
    /// in front of it. `Err` says why it is not clear.
    fn internet(&self) -> Result<Option<&str>, String> {
        let zone = match self.own.way_out() {
            Ok(zone) => zone,
            Err(_) if !self.own.has_way_out() => return Ok(None),
            Err(problem) => return Err(problem),
        };
        let is_lan = self.own.lan_zone() == Ok(zone);
        Ok(Some(zone).filter(|z| !is_lan && self.zone(z).is_some()))
    }

    /// Whether it lets through what no zone or rule is about.
    fn forwards_by_default(&self) -> bool {
        let mut defaults = self.of_kind("defaults");
        defaults.next().is_some_and(|d| accepts(d, "forward"))
    }

    fn holes(&self) -> Vec<Hole> {
        let internet = match self.internet() {
            Ok(Some(zone)) => zone,
            Ok(None) => return Vec::new(),
            Err(problem) => return vec![Hole::new(Level::Unknown, problem, false)],
        };
        let mut holes = Vec::new();
        let defaults = self.of_kind("defaults").next();
        // What a zone does not say comes from the defaults.
        let zone = self.zone(internet).filter(|z| has(z, "input")).or(defaults);
        if zone.is_some_and(|z| accepts(z, "input")) {
            let text = "lets the internet reach everything on the router itself";
            holes.push(Hole::new(Level::Risky, text, true));
        }
        if self.forwards_by_default() {
            let text = "lets the internet reach every device behind the router, because the \
                        defaults of the firewall allow it";
            holes.push(Hole::new(Level::Risky, text, false));
        }
        for (section, option) in [(zone, "input"), (defaults, "forward")] {
            if section.is_some_and(|s| is_hidden(s, option)) {
                let text = format!(
                    "Cannot tell what the firewall lets in, because the server does not know its \
                     {option} policy"
                );
                holes.push(Hole::new(Level::Unknown, text, false));
            }
        }
        holes.extend(self.sections.iter().filter_map(|s| self.hole(s, internet)));
        holes
    }

    /// What a single section lets in from the internet.
    fn hole(&self, section: &Section, internet: &str) -> Option<Hole> {
        let kind = section.r#type.as_str();
        let forward = kind == "redirect";
        if !["rule", "redirect", "forwarding"].contains(&kind) || is_no(section, "enabled") {
            return None;
        }
        // What is not known may be about the internet.
        let may_be = |option, wanted: &dyn Fn(&str) -> bool| {
            is_hidden(section, option) || wanted(scalar(section, option))
        };
        let accepted = |target: &str| match kind {
            "rule" => target.eq_ignore_ascii_case("ACCEPT"),
            "redirect" => !target.eq_ignore_ascii_case("SNAT"),
            _ => true,
        };
        if !may_be("src", &|zone| zone == internet || zone == "*" && !forward)
            || !may_be("dest", &|zone| zone != internet)
            || !may_be("target", &accepted)
        {
            return None;
        }

        let to_zone = scalar(section, "dest");
        let to = values(section, "dest_ip");
        let to_router = match kind {
            "redirect" => to.iter().all(|ip| self.is_own_address(ip)),
            "rule" => to_zone.is_empty(),
            _ => false,
        };
        let protocols = Protocols::of(section);
        let outside = values(section, "src_dport");
        let mut ports = values(section, "dest_port");
        if forward && ports.is_empty() {
            ports = outside.clone();
        }
        // The router asks for its address, and devices for a VPN. OpenWrt allows
        // the answers from the start.
        let usual: &[&str] = if to_router { &["68", "546"] } else { &["500"] };
        let is_usual = kind == "rule"
            && protocols.names == ["udp"]
            && !ports.is_empty()
            && ports.iter().all(|p| usual.contains(p));
        if protocols.is_empty() || is_usual {
            return None;
        }

        let mut from = values(section, "src_ip");
        if from.is_empty() {
            from = values(section, "src_mac");
        }
        let is_wide = |address: &&str| address.starts_with('!') || address.ends_with("/0");
        let limited = !from.is_empty() && !from.iter().any(is_wide);
        let allowed = policy::allowed("firewall", kind).unwrap_or_default();
        let matters = |name: &str| {
            !["name", "limit", "reflection"].contains(&name)
                && (allowed.contains(&name) || CONDITIONS.contains(&name))
        };
        let mut options = section.options.iter();
        let unknown = options.find(|o| is_hidden(section, &o.name) && matters(&o.name));
        if let Some(option) = unknown
            && !limited
        {
            let what = describe(kind, scalar(section, "name"));
            let text = format!(
                "Cannot tell what {what} lets in, because the server does not know its {}",
                option.name
            );
            return Some(Hole::new(Level::Unknown, text, to_router));
        }

        let everyone = !to_router && (to.is_empty() || to.iter().any(is_wide));
        let sensitive = [22, 53, 80, 443].iter().any(|p| covers(&ports, *p));
        let many = everyone || !to_router && to.iter().any(|ip| is_many(ip));
        let level = match many || to_router && protocols.have_ports() && sensitive {
            true => Level::Risky,
            false => Level::Port,
        };
        let from = match limited {
            true => from.join(" and "),
            false => "the internet".into(),
        };
        let target = match () {
            () if to_router => "the router itself".into(),
            () if everyone => format!("every device {}", self.place(to_zone)),
            () => to.join(" and "),
        };
        let mut text = format!("lets {from} reach {target}{}", protocols.on(&ports));
        if forward && outside != ports {
            text += &match outside.is_empty() {
                true => ", through every port".into(),
                false => format!(", through port {}", outside.join(", ")),
            };
        }
        text += match ports[..] {
            ["22"] if to_router => ", usually SSH",
            ["53"] if to_router => ", which others can use for attacks",
            ["80"] | ["443"] | ["80", "443"] if to_router => ", usually its web interface",
            _ => "",
        };
        if scalar(section, "family") == "ipv6" {
            text += ", over IPv6";
        }
        Some(Hole {
            limited,
            device: (to.first().filter(|_| to.len() == 1 && !to_router)).map(|ip| ip.to_string()),
            ..Hole::new(level, text, to_router)
        })
    }

    fn is_own_address(&self, ip: &str) -> bool {
        let mut own = self.own.interfaces().flat_map(edits::addresses);
        own.any(|address| address.split('/').next() == Some(ip))
    }

    fn place(&self, zone: &str) -> String {
        match zone {
            "*" | "" => "behind the router".into(),
            zone if self.own.lan_zone() == Ok(zone) => "on the LAN".into(),
            zone if is_from_site(zone) => "in a network of the site".into(),
            zone => format!("in the zone {zone}"),
        }
    }

    /// What a section lets in from the internet, to go on with after its name.
    pub fn explain(&self, name: &str) -> Option<String> {
        let section = self.sections.iter().find(|s| s.name == name)?;
        let internet = self.internet().ok()??;
        let hole = self.hole(section, internet)?;
        (hole.level != Level::Unknown).then(|| clip(&hole.text))
    }

    /// What to warn about before a router gets this. Single ports of devices are
    /// what port forwards are for.
    pub fn dangers(&self) -> Vec<String> {
        let holes = self.holes().into_iter();
        holes
            .filter(|h| !h.limited && (h.to_router || h.level != Level::Port))
            .map(|h| format!("{}.", sentence(&h.text)))
            .collect()
    }

    /// What anyone can use, each once.
    fn open(&self) -> Vec<Hole> {
        let mut seen = BTreeSet::new();
        let mut holes = self.holes();
        holes.retain(|h| !h.limited && seen.insert(h.text.clone()));
        holes
    }

    pub fn count(&self) -> usize {
        let holes = self.open().into_iter();
        holes.filter(|h| h.level != Level::Unknown).count()
    }

    /// For the portal, the worst first.
    pub fn openings(&self) -> Vec<Found> {
        let mut holes = self.open();
        holes.sort_by_key(|h| h.level);
        let more = holes.len().saturating_sub(MAX_OPENINGS);
        holes.truncate(MAX_OPENINGS);
        if more > 0 {
            holes.push(Hole::new(Level::Unknown, format!("And {more} more"), false));
        }
        let found = |hole: Hole| Found {
            opening: Opening {
                kind: match hole.level {
                    Level::Risky => OpeningKind::Risky,
                    Level::Unknown => OpeningKind::Unknown,
                    Level::Port => OpeningKind::Port,
                }
                .into(),
                text: sentence(&hole.text),
            },
            device: hole.device.filter(|ip| self.is_near(ip)),
        };
        holes.into_iter().map(found).collect()
    }

    /// Whether the address is in one of the networks of the router.
    fn is_near(&self, ip: &str) -> bool {
        let Some(device) = Subnet::parse(&format!("{ip}/32")) else {
            return false;
        };
        let mut near = self.own.interfaces().flat_map(edits::addresses);
        near.any(|a| Subnet::parse(&a).is_some_and(|s| s.overlaps(&device)))
    }

    /// The networks next to the LAN whose devices reach everything on it.
    pub fn reach_lan(&self) -> BTreeSet<String> {
        let (Ok(lan), Ok(internet)) = (self.own.lan_zone(), self.internet()) else {
            return BTreeSet::new();
        };
        let leads = |section: &Section, from: &str| {
            let is = |option, zone| [zone, "*"].contains(&scalar(section, option));
            let only = ["src_ip", "src_mac", "dest_ip"];
            let whole = section.r#type == "forwarding"
                || accepts(section, "target")
                    && Protocols::of(section).any
                    && !only.iter().any(|option| has(section, option));
            is("src", from) && is("dest", lan) && whole
        };
        let mut networks = BTreeSet::new();
        for zone in self.of_kind("zone") {
            let name = scalar(zone, "name");
            // Tailscale and WireGuard have words of their own.
            if Some(name) == internet || ["mgtz", "mgvz"].contains(&&*zone.name) {
                continue;
            }
            let mut ways = self.of_kind("forwarding").chain(self.of_kind("rule"));
            let reaches = match name == lan {
                true => accepts(zone, "forward"),
                false => self.forwards_by_default() || ways.any(|s| leads(s, name)),
            };
            if reaches {
                networks.extend(values(zone, "network").into_iter().map(String::from));
            }
        }
        networks.remove(self.own.name(0).unwrap_or_default());
        networks
    }
}

/// What the router has in a package once it got `config`. Its report has what
/// `before` changed, or the state from before that.
fn configured(router: &Report, package: &str, before: &Apply, config: &Apply) -> Vec<Section> {
    fn of<'b>(config: &'b Apply, package: &'b str) -> impl Iterator<Item = &'b Section> {
        let packages = config.packages.iter().filter(move |p| p.name == package);
        packages.flat_map(|p| &p.sections)
    }
    // The server created them, so they only stay if they are in the new one.
    let created = |s: &Section| {
        let is_whole = |b: &Section| !(b.adopt || b.patch || b.remove);
        is_from_site(&s.name) || of(before, package).any(|b| b.name == s.name && is_whole(b))
    };
    let own = edits::sections(router, package).filter(|s| !created(s));
    let mut sections: Vec<Section> = own.cloned().collect();
    for wanted in of(config, package) {
        let found = sections.iter().position(|s| {
            s.name == wanted.name
                || s.name.is_empty()
                    && (&s.r#type, &s.fingerprint) == (&wanted.r#type, &wanted.fingerprint)
        });
        let old = found.map(|i| sections.remove(i));
        if wanted.remove {
            continue;
        }
        let mut section = wanted.clone();
        if let Some(old) = old.filter(|_| wanted.patch) {
            let kept = (old.options.into_iter())
                .filter(|o| !wanted.options.iter().any(|w| w.name == o.name));
            section.options.extend(kept);
        }
        section.options.retain(|o| o.value.is_some() || o.hidden);
        sections.push(section);
    }
    sections
}

/// What a section is about, without what is harmless.
struct Protocols {
    any: bool,
    names: Vec<String>,
}

impl Protocols {
    fn of(section: &Section) -> Self {
        let words = values(section, "proto").into_iter();
        let words = words.flat_map(str::split_whitespace).map(str::to_lowercase);
        let mut names: Vec<String> = words.collect();
        let any = section.r#type == "forwarding"
            || names.iter().any(|n| EVERYTHING.contains(&n.as_str()));
        if names.is_empty() || names == ["tcpudp"] {
            names = vec!["tcp".into(), "udp".into()];
        }
        names.retain(|n| !HARMLESS.contains(&n.as_str()));
        Self { any, names }
    }

    fn is_empty(&self) -> bool {
        !self.any && self.names.is_empty()
    }

    fn have_ports(&self) -> bool {
        self.any || self.names.iter().any(|n| n == "tcp" || n == "udp")
    }

    /// The end of a sentence.
    fn on(&self, ports: &[&str]) -> String {
        if self.any {
            return String::new();
        }
        let names = self.names.iter().map(|n| n.to_uppercase());
        let names = names.collect::<Vec<_>>().join(" and ");
        match ports {
            _ if !self.have_ports() => format!(" with {names}"),
            [] => format!(" on every {names} port"),
            ports => format!(" on {names} {}", ports.join(", ").replace('!', "except ")),
        }
    }
}

/// Whether a list of ports and ranges has this one. All do if it is empty.
fn covers(ports: &[&str], port: u16) -> bool {
    let within = |range: &str| {
        let (first, last) = range.split_once(['-', ':']).unwrap_or((range, range));
        let number = |text: &str| text.trim().parse::<u16>().ok();
        matches!((number(first), number(last)), (Some(a), Some(b)) if a <= port && port <= b)
    };
    ports.is_empty()
        || ports.iter().any(|p| match p.strip_prefix('!') {
            Some(other) => !within(other),
            None => within(p),
        })
}

/// Whether it is a range or a network, and not a single device. IPv6 can also
/// have a mask for the end of an address (`::20/-64`), which is about one.
fn is_many(address: &str) -> bool {
    let Some((ip, mask)) = address.split_once('/') else {
        return address.contains('-');
    };
    match mask.parse::<u8>() {
        Ok(bits) => bits < if ip.contains(':') { 128 } else { 32 },
        Err(_) => mask.contains('.') && mask != "255.255.255.255",
    }
}

fn has(section: &Section, option: &str) -> bool {
    section.options.iter().any(|o| o.name == option)
}

/// It is set, but the server does not get to know the value.
fn is_hidden(section: &Section, option: &str) -> bool {
    let mut options = section.options.iter();
    options.any(|o| o.name == option && o.hidden && o.value.is_none())
}

fn is_no(section: &Section, option: &str) -> bool {
    ["0", "no", "off", "false"].contains(&scalar(section, option))
}

fn accepts(section: &Section, option: &str) -> bool {
    scalar(section, option).eq_ignore_ascii_case("ACCEPT")
}

/// Starts it with a capital letter, and without what ends it.
fn sentence(text: &str) -> String {
    let mut rest = text.trim_end_matches('.').chars();
    let first = rest.next().map(|c| c.to_ascii_uppercase());
    clip(&first.into_iter().chain(rest).collect::<String>())
}

/// The router decides how long its lists of addresses are.
fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{access_point, defaults, gateway, section};

    fn openings(firewall: &Firewall, now: Option<&Report>) -> Vec<Opening> {
        firewall.openings().iter().map(|o| o.at(now)).collect()
    }

    /// What is warned about with these sections next to those of the router.
    fn dangers(router: &Report, more: &[(&str, &[(&str, &str)])]) -> Vec<String> {
        let mut sections = configured(router, "firewall", &NOTHING, &NOTHING);
        sections.extend(
            more.iter()
                .map(|(kind, options)| section(kind, "", options)),
        );
        let network = configured(router, "network", &NOTHING, &NOTHING);
        Firewall::new(&Default::default(), router, network, sections).dangers()
    }

    const NOTHING: Apply = Apply {
        revision: 0,
        confirm_timeout_secs: 0,
        overwrite_local_changes: false,
        packages: Vec::new(),
        tailscale: None,
    };

    #[test]
    fn the_usual_routers_are_closed() {
        for router in [defaults(), gateway(), access_point(), Report::default()] {
            let device = DeviceSettings::default();
            let openings = openings(&Firewall::reported(&device, &router), Some(&router));
            assert!(openings.is_empty(), "{openings:?}");
        }
    }

    #[test]
    fn warns_about_what_is_open_to_everyone() {
        let accept = ("target", "ACCEPT");
        let wan = ("src", "wan");
        let router = "Lets the internet reach the router itself";
        for (kind, options, expected) in [
            (
                "rule",
                &[wan, ("proto", "tcp"), ("dest_port", "20-25"), accept][..],
                format!("{router} on TCP 20-25."),
            ),
            // The default of the firewall.
            (
                "rule",
                &[wan, accept],
                format!("{router} on every TCP and UDP port."),
            ),
            (
                "rule",
                &[("src", "*"), ("proto", "all"), ("target", "accept")],
                format!("{router}."),
            ),
            (
                "rule",
                &[wan, ("proto", "udp"), ("dest_port", "51820"), accept],
                format!("{router} on UDP 51820."),
            ),
            (
                "redirect",
                &[
                    wan,
                    ("proto", "tcp"),
                    ("src_dport", "8443"),
                    ("dest_port", "443"),
                ],
                format!("{router} on TCP 443, through port 8443, usually its web interface."),
            ),
            (
                "redirect",
                &[
                    wan,
                    ("proto", "tcp"),
                    ("src_dport", "22"),
                    ("dest_ip", "192.168.1.1"),
                ],
                format!("{router} on TCP 22, usually SSH."),
            ),
            (
                "rule",
                &[
                    wan,
                    ("dest", "lan"),
                    ("proto", "tcp"),
                    ("dest_port", "22"),
                    ("family", "ipv6"),
                    accept,
                ],
                "Lets the internet reach every device on the LAN on TCP 22, over IPv6.".into(),
            ),
            (
                "forwarding",
                &[wan, ("dest", "lan")],
                "Lets the internet reach every device on the LAN.".into(),
            ),
            (
                "defaults",
                &[("forward", "ACCEPT")],
                "Lets the internet reach every device behind the router, because the defaults \
                 of the firewall allow it."
                    .into(),
            ),
        ] {
            let mut own = defaults();
            // Only the first one counts.
            own.config[1].sections.retain(|s| s.r#type != kind);
            assert_eq!(dangers(&own, &[(kind, options)]), [expected]);
        }
        // A zone without a policy has that of the defaults.
        let mut own = defaults();
        for section in &mut own.config[1].sections {
            if section.r#type == "zone" {
                section.options.retain(|o| o.name != "input");
            }
        }
        assert!(dangers(&own, &[]).is_empty());
        let input = &mut own.config[1].sections[0].options[1];
        input.value = section("", "", &[("input", "ACCEPT")]).options[0]
            .value
            .clone();
        assert_eq!(
            dangers(&own, &[]),
            ["Lets the internet reach everything on the router itself."]
        );
    }

    #[test]
    fn stays_calm_about_the_rest() {
        let accept = ("target", "ACCEPT");
        let ssh = [("proto", "tcp"), ("dest_port", "22")];
        let router = defaults();
        for (kind, options) in [
            ("rule", &[("src", "lan"), accept][..]),
            ("rule", &[("src", "wan"), ("target", "DROP")]),
            ("rule", &[("src", "wan"), ("enabled", "0"), accept]),
            // It only counts.
            ("rule", &[("src", "wan")]),
            // From the router itself.
            ("rule", &[("dest", "wan"), accept]),
            (
                "rule",
                &[
                    ("src", "wan"),
                    ssh[0],
                    ssh[1],
                    ("src_ip", "192.0.2.7"),
                    accept,
                ],
            ),
            ("redirect", &[("src", "lan"), ("src_dport", "53")]),
            (
                "redirect",
                &[
                    ("src", "wan"),
                    ("src_dport", "443"),
                    ("dest_ip", "192.168.1.20"),
                ],
            ),
            ("forwarding", &[("src", "lan"), ("dest", "wan")]),
        ] {
            let found = dangers(&router, &[(kind, options)]);
            assert!(found.is_empty(), "{options:?} {found:?}");
        }
        // But this is anyone.
        for from in ["0.0.0.0/0", "!192.0.2.7"] {
            let rule = [("src", "wan"), ssh[0], ssh[1], ("src_ip", from), accept];
            assert_eq!(dangers(&router, &[("rule", &rule)]).len(), 1, "{from}");
        }
    }

    #[test]
    fn a_whole_network_is_more_than_a_device() {
        let router = defaults();
        for (to, warned) in [
            ("192.168.1.0/24", true),
            ("192.168.1.0/255.255.255.0", true),
            ("192.168.1.20-192.168.1.90", true),
            ("2001:db8::/64", true),
            ("192.168.1.20", false),
            ("192.168.1.20/32", false),
            ("2001:db8::20/128", false),
            ("::20/-64", false),
            ("::20/::ffff:ffff:ffff:ffff", false),
        ] {
            let options = [
                ("src", "wan"),
                ("dest", "lan"),
                ("proto", "tcp"),
                ("dest_ip", to),
                ("target", "ACCEPT"),
            ];
            let found = dangers(&router, &[("rule", &options)]);
            assert_eq!(!found.is_empty(), warned, "{to}: {found:?}");
        }
    }

    #[test]
    fn says_if_it_cannot_tell() {
        let hide = |router: &mut Report, kind: &str, option: &str| {
            let mut sections = router.config[1].sections.iter_mut();
            let section = sections.find(|s| s.r#type == kind).unwrap();
            section.options.retain(|o| o.name != option);
            let mut hidden = crate::samples::section("", "", &[(option, "x")]).options;
            hidden[0].value = None;
            hidden[0].hidden = true;
            section.options.extend(hidden);
        };
        let with_rule = |target| {
            let mut router = defaults();
            let options = [("name", "Night"), ("src", "wan"), ("target", target)];
            router.config[1]
                .sections
                .insert(0, section("rule", "", &options));
            router
        };
        let expected = |option| {
            format!(
                "Cannot tell what the firewall rule Night lets in, because the server does not \
                 know its {option}."
            )
        };
        for option in ["start_time", "ipset", "proto", "src", "target"] {
            let mut router = with_rule("ACCEPT");
            hide(&mut router, "rule", option);
            assert_eq!(dangers(&router, &[]), [expected(option)]);
        }
        // The rest is enough to know, or it does not matter.
        for (target, option) in [("DROP", "start_time"), ("ACCEPT", "counter")] {
            let mut router = with_rule(target);
            hide(&mut router, "rule", option);
            let found = dangers(&router, &[]);
            assert!(!found.contains(&expected(option)), "{found:?}");
        }
        let mut router = defaults();
        hide(&mut router, "defaults", "forward");
        assert!(dangers(&router, &[])[0].contains("does not know its forward policy"));

        // Two ways to the internet, and neither is called wan.
        let mut router = gateway();
        let vlan = section("interface", "VLAN20", &[("proto", "dhcp")]);
        router.config[0].sections.retain(|s| s.name != "VLAN20");
        router.config[0].sections.push(vlan);
        let zones = router.config[2].sections.iter_mut();
        zones.for_each(|z| z.options.retain(|o| o.name != "masq"));
        assert!(dangers(&router, &[])[0].contains("Call it wan"));
    }

    #[test]
    fn the_portal_shows_the_worst_first() {
        let mut router = defaults();
        let forward = |port: &str, ip: &str| {
            let options = [("src", "wan"), ("src_dport", port), ("dest_ip", ip)];
            section(
                "redirect",
                "",
                &[&options[..], &[("proto", "tcp")]].concat(),
            )
        };
        let ssh = [("src", "wan"), ("dest_port", "22"), ("target", "ACCEPT")];
        router.config[1].sections.extend([
            forward("443", "192.168.1.20"),
            forward("8080", "192.168.1.30"),
            // Behind another router.
            forward("8081", "10.9.0.5"),
            section("rule", "", &ssh),
            // Created by the server, which makes no difference.
            section("rule", "mgd1", &[("src", "mg1"), ("target", "ACCEPT")]),
        ]);
        // It is not there yet, so it is not open.
        let mut device = DeviceSettings::default();
        device.edits.push(openwrt_mgmt_proto::settings::Edit {
            action: openwrt_mgmt_proto::settings::Action::Add.into(),
            package: "firewall".into(),
            r#type: "forwarding".into(),
            name: "later".into(),
            options: section("", "", &[("src", "wan"), ("dest", "lan")]).options,
            ..Default::default()
        });
        let firewall = Firewall::reported(&device, &router);
        let texts = |now: Option<&Report>| -> Vec<String> {
            let openings = openings(&firewall, now).into_iter();
            openings
                .map(|o| format!("{:?} {}", o.kind(), o.text))
                .collect()
        };
        let ssh = "Risky Lets the internet reach the router itself on TCP and UDP 22, usually SSH";
        let nas = "Port Lets the internet reach 192.168.1.20 on TCP 443";
        let game = "Port Lets the internet reach 192.168.1.30 on TCP 8080";
        let far = "Port Lets the internet reach 10.9.0.5 on TCP 8081";
        assert_eq!(texts(None), [ssh, nas, game, far]);

        let mut now = Report::default();
        assert_eq!(texts(Some(&now)), [ssh, nas, game, far]);
        now.neighbors.push(openwrt_mgmt_proto::v1::Neighbor {
            ip: "192.168.1.20".into(),
            ..Default::default()
        });
        let gone = format!("{game}. No device has this address now");
        assert_eq!(texts(Some(&now)), [ssh, nas, &gone, far]);

        // The same twice, and too many.
        let mut router = router.clone();
        let own = &mut router.config[1].sections;
        own.push(forward("443", "192.168.1.20"));
        own.extend((1..=20).map(|port| forward(&port.to_string(), "192.168.1.40")));
        let firewall = Firewall::reported(&device, &router);
        assert_eq!(firewall.count(), 24);
        let openings = openings(&firewall, None);
        assert_eq!(openings.len(), MAX_OPENINGS + 1);
        assert_eq!(openings[MAX_OPENINGS].text, "And 4 more");
    }

    #[test]
    fn knows_a_router_in_front() {
        let wan = |addresses: &[&str]| Report {
            interfaces: vec![
                openwrt_mgmt_proto::v1::Interface {
                    addresses: vec!["10.1.1.1/24".into()],
                    ..Default::default()
                },
                openwrt_mgmt_proto::v1::Interface {
                    addresses: addresses.iter().map(|a| a.to_string()).collect(),
                    gateways: vec!["192.168.1.1".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let front = |addresses: &[&str]| in_front(&wan(addresses));
        assert_eq!(front(&["192.168.1.101/24"]).unwrap(), "192.168.1.0/24");
        assert_eq!(
            front(&["192.168.1.101/24", "fe80::1/64"]).unwrap(),
            "192.168.1.0/24"
        );
        for open in [
            &["203.0.113.7/24"][..],
            &["100.64.3.7/10"],
            &["192.168.1.101/24", "2001:db8::1/64"],
            &[],
        ] {
            assert_eq!(front(open), None, "{open:?}");
        }
        assert_eq!(in_front(&Report::default()), None);

        let mut router = defaults();
        let ssh = [("src", "wan"), ("dest_port", "22"), ("target", "ACCEPT")];
        router.config[1].sections.push(section("rule", "", &ssh));
        let device = DeviceSettings::default();
        let found = Firewall::reported(&device, &router).openings();
        let text = found[0].at(Some(&wan(&["192.168.1.101/24"]))).text;
        assert!(
            text.starts_with("Lets 192.168.1.0/24 reach the router itself"),
            "{text}"
        );
    }

    #[test]
    fn long_lists_are_cut_off() {
        let many = vec!["192.168.1.20"; 64].join(" ");
        let rule = [
            ("src", "wan"),
            ("dest", "*"),
            ("dest_ip", &many),
            ("target", "ACCEPT"),
        ];
        let mut router = defaults();
        router.config[1]
            .sections
            .push(section("rule", "long", &rule));
        let device = DeviceSettings::default();
        let firewall = Firewall::reported(&device, &router);
        let text = firewall.explain("long").unwrap();
        assert!(
            text.ends_with('…') && text.chars().count() == MAX_TEXT + 1,
            "{text}"
        );
    }
}
