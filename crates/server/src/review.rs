//! Says in plain words what a config does to a router and to those who use it,
//! for people who do not know UCI.

use crate::channels::{self, Verdict};
use crate::edits;
use crate::exposure::Firewall;
use crate::import;
use crate::own::{Own, PAUSES, from_site, is_from_site};
use crate::render::{
    HTTPS_ONLY, HTTPS_PORT, LOOPBACK, UNSET, band_names, band_of, is_off, is_on, is_set,
    lacks_https, original, scalar, texts, values,
};
use openwrt_mgmt_proto::settings::{Band, DeviceSettings, SiteSettings, Wifi};
use openwrt_mgmt_proto::v1::{Apply, Https, Report, Section, Tailscale};
use openwrt_mgmt_proto::{
    STORAGE_FOR_UPDATES, TAILSCALE_IMAGE, TAILSCALE_MEMORY, TAILSCALE_STORAGE, policy,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub struct Review {
    /// One change each. Never empty if there is a difference.
    pub summary: Vec<String>,
    /// What this means for the devices that use the router.
    pub warnings: Vec<String>,
    /// Wi-Fi that would be on the air twice, as keys for an import.
    pub duplicates: Vec<String>,
}

type Sections<'a> = BTreeMap<(&'a str, &'a str), &'a Section>;

fn index(config: &Apply) -> Sections<'_> {
    let packages = config.packages.iter();
    let sections = packages.flat_map(|p| p.sections.iter().map(|s| ((&*p.name, &*s.name), s)));
    sections.collect()
}

/// What people know about a network of the site.
struct NetworkFacts<'a> {
    vlan: &'a str,
    /// Without a tag.
    ports: Vec<&'a str>,
    /// Empty on access points.
    address: &'a str,
    /// To the internet, to the LAN and from the LAN.
    ways: [bool; 3],
    ipv6: bool,
    /// Empty if it is the router.
    dns: String,
    dns_for_all: bool,
}

struct Reviewer<'a> {
    site: &'a SiteSettings,
    router: &'a Report,
    own: Own<'a>,
    old: Sections<'a>,
    new: Sections<'a>,
    /// Which sections are different.
    changed: BTreeSet<(&'a str, &'a str)>,
    /// All of it, before and after the change.
    firewalls: [Firewall<'a>; 2],
    out: Review,
}

/// `before` includes what the router has itself where `wanted` changes that.
pub fn review(
    site: &SiteSettings,
    device: &DeviceSettings,
    router: &Report,
    before: &Apply,
    wanted: &Apply,
) -> Review {
    let (old, new) = (index(before), index(wanted));
    let same = |a: &Section, b: &Section| {
        let same = (a.remove, a.patch, texts(a)) == (b.remove, b.patch, texts(b));
        same && !lacks_https(router, b)
    };
    let keys: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
    let changed = keys
        .into_iter()
        .filter(|key| !matches!((old.get(key), new.get(key)), (Some(a), Some(b)) if same(a, b)));
    let mut reviewer = Reviewer {
        site,
        router,
        own: Own::new(device, router),
        changed: changed.collect(),
        old,
        new,
        firewalls: [before, wanted].map(|config| Firewall::planned(device, router, before, config)),
        out: Review::default(),
    };
    reviewer.wifi();
    reviewer.passwords();
    reviewer.blocked();
    reviewer.paused();
    reviewer.networks();
    reviewer.fixed_addresses();
    reviewer.radios();
    reviewer.own_config(device);
    reviewer.firewall();
    reviewer.shaping();
    reviewer.wireguard();
    reviewer.tailscale(before.tailscale.as_ref(), wanted.tailscale.as_ref());
    if reviewer.out.summary.is_empty() && !reviewer.changed.is_empty() {
        reviewer.say("Updates some details".into());
    }
    reviewer.out
}

impl<'a> Reviewer<'a> {
    fn say(&mut self, line: String) {
        self.out.summary.push(line);
    }

    fn warn(&mut self, line: String) {
        self.out.warnings.push(line);
    }

    /// The ids of the site's things of these kinds that change.
    fn ids(&self, kinds: &[&str]) -> BTreeSet<u32> {
        let changed = self.changed.iter().filter_map(|(_, name)| from_site(name));
        let changed = changed.filter(|(kind, _)| kinds.contains(kind));
        changed.map(|(_, id)| id).collect()
    }

    fn bands<'b>(&self, radios: impl IntoIterator<Item = &'b str>) -> Vec<Band> {
        let all = &self.router.radios;
        let radios = radios.into_iter();
        let radios = radios.filter_map(|name| all.iter().find(|r| r.name == name));
        radios.filter_map(band_of).collect()
    }

    /// What people call a network of the router.
    fn network_name(&self, name: &str) -> String {
        let id = match from_site(name) {
            Some((_, id)) => Some(id),
            None => self.own.id(name),
        };
        match self.site.networks.iter().find(|n| Some(n.id) == id) {
            Some(network) => network.name.clone(),
            None if id == Some(0) => "the LAN".into(),
            None => name.into(),
        }
    }

    fn wifi(&mut self) {
        let of = |sections: &Sections<'a>, id: u32| -> BTreeMap<&'a str, &'a Section> {
            let ours = |(package, name): &(&str, &str)| {
                *package == "wireless" && from_site(name) == Some(("w", id))
            };
            let sections = sections.iter().filter(|(key, _)| ours(key));
            sections.map(|(_, s)| (scalar(s, "device"), *s)).collect()
        };
        let mut retired = self.own_wifi(true);
        let mut revived = self.own_wifi(false);
        for id in self.ids(&["w"]) {
            let (was, is) = (of(&self.old, id), of(&self.new, id));
            let (Some(first), Some(last)) = (
                was.values().chain(is.values()).next().copied(),
                is.values().chain(was.values()).next().copied(),
            ) else {
                continue;
            };
            let name = scalar(last, "ssid");
            let added = is.keys().filter(|r| !was.contains_key(*r)).copied();
            let added = band_names(&self.bands(added));
            if is.is_empty() {
                match revived.remove(name) {
                    Some(own) => {
                        self.say(format!(
                            "Replaces the site's Wi-Fi {name} with the router's own"
                        ));
                        self.compare(first, own[0]);
                    }
                    None => self.say(format!("Removes the Wi-Fi {name}")),
                }
                continue;
            }
            if was.is_empty() {
                let network = match self.network_name(scalar(last, "network")).as_str() {
                    "the LAN" => String::new(),
                    network => format!(", in the network {network}"),
                };
                match retired.remove(name) {
                    Some(own) => {
                        self.say(format!(
                            "Replaces the router's own Wi-Fi {name} with that of the site, on \
                             {added}{network}"
                        ));
                        self.compare(own[0], last);
                    }
                    None => self.say(format!("Adds the Wi-Fi {name} on {added}{network}")),
                }
                continue;
            }
            if is.keys().any(|r| !was.contains_key(r)) {
                self.say(format!("Adds the Wi-Fi {name} on {added}"));
            }
            let gone: Vec<_> = was.keys().filter(|r| !is.contains_key(*r)).collect();
            if !gone.is_empty() {
                let gone = band_names(&self.bands(gone.into_iter().copied()));
                self.say(format!("Removes the Wi-Fi {name} from {gone}"));
            }
            let both = is.iter().filter_map(|(r, new)| Some((*was.get(r)?, *new)));
            let mut parts = BTreeSet::new();
            for (old, new) in both.clone() {
                let (old, new) = (texts(old), texts(new));
                let names = old.keys().chain(new.keys());
                parts.extend(names.filter(|n| old.get(**n) != new.get(**n)).copied());
            }
            let old_name = scalar(first, "ssid");
            if parts.remove("ssid") {
                self.say(format!("Renames the Wi-Fi {old_name} to {name}"));
                self.warn(format!(
                    "{old_name} becomes {name}. Every device has to join again."
                ));
            }
            if parts.contains("key") {
                self.warn(format!(
                    "{name} gets a new password. Every device has to join again with it."
                ));
            }
            let both: Vec<_> = both.collect();
            if let Some((old, new)) = both.first() {
                self.compare(old, new);
            }
            // Others say what is behind these.
            parts.retain(|p| !["macfilter", "maclist", "nasid", "dynamic_vlan"].contains(p));
            let mut parts: Vec<_> = parts.into_iter().map(wifi_option).collect();
            // Some stand for several options.
            let mut said = BTreeSet::new();
            parts.retain(|p| said.insert(*p));
            if !parts.is_empty() {
                let parts = and(&parts);
                self.say(format!("Changes the {parts} of the Wi-Fi {name}"));
            }
        }
        for (name, sections) in retired {
            let line = match sections.iter().any(|s| self.has_radio(s, false)) {
                true => format!("Turns off the router's own Wi-Fi {name}"),
                false => format!("Keeps the router's own Wi-Fi {name} off the air"),
            };
            self.say(line);
        }
        for (name, sections) in revived {
            if sections.iter().any(|s| self.has_radio(s, true)) {
                self.say(format!("Turns on the router's own Wi-Fi {name}"));
            }
        }
        self.duplicates();
    }

    /// The passwords of a Wi-Fi next to its own one.
    fn passwords(&mut self) {
        for wifi in &self.site.wifi {
            let ours = |sections: &Sections<'a>, kind| {
                let mut sections = sections.keys();
                sections.any(|(_, name)| from_site(name) == Some((kind, wifi.id)))
            };
            self.password_networks(wifi);
            // Otherwise, the rest says it all.
            if !ours(&self.new, "w") || !ours(&self.old, "w") {
                continue;
            }
            let ssid = &wifi.ssid;
            let [mut added, mut changed] = [Vec::new(), Vec::new()];
            let mut gone = 0;
            let sections = self.changed.iter();
            for key in sections.filter(|(_, name)| from_site(name) == Some(("k", wifi.id))) {
                let id = key.1.rsplit('_').next().and_then(|id| id.parse().ok());
                let known = wifi.passwords.iter().find(|p| Some(p.id) == id);
                let name = known.map_or("someone", |p| p.name.as_str());
                match (self.old.get(key), self.new.get(key)) {
                    (None, _) => added.push(name),
                    (_, None) => gone += 1,
                    // Or it is only on another band.
                    (Some(old), Some(new)) => {
                        let same = |o| values(old, o) == values(new, o);
                        if !(same("key") && same("mac")) {
                            changed.push(name);
                        }
                    }
                }
            }
            let of = |names: &[&str]| match names.len() {
                ..=4 => and(names),
                n => format!("{n} people or devices"),
            };
            if !added.is_empty() {
                let line = format!("Adds a password for {} to the Wi-Fi {ssid}", of(&added));
                self.out.summary.push(line);
            }
            if !changed.is_empty() {
                let who = of(&changed);
                let line = format!("Changes the password of {who} for the Wi-Fi {ssid}");
                self.out.summary.push(line);
                self.out.warnings.push(format!(
                    "Devices that use the old password of {who} have to join {ssid} again."
                ));
            }
            if gone > 0 {
                let what = match gone {
                    1 => "a password".into(),
                    n => format!("{n} passwords"),
                };
                let line = format!("Takes {what} away from the Wi-Fi {ssid}");
                self.out.summary.push(line);
                self.out.warnings.push(format!(
                    "Devices that joined {ssid} with a password that is taken away are disconnected."
                ));
            }
        }
    }

    /// Which passwords of a Wi-Fi lead to another network than before.
    fn password_networks(&mut self, wifi: &Wifi) {
        let all = |sections: &Sections<'a>, kind| -> Vec<(&'a str, &'a Section)> {
            let ours =
                (sections.iter()).filter(|((_, name), _)| from_site(name) == Some((kind, wifi.id)));
            ours.map(|((_, name), section)| (*name, *section)).collect()
        };
        // By the section of the password. Nothing for that of the Wi-Fi.
        let of = |sections: &Sections<'a>| -> BTreeMap<&'a str, Option<&'a str>> {
            let networks = all(sections, "y");
            let network = |vid: &str| {
                let mut networks = networks.iter().map(|(_, s)| *s);
                Some(scalar(
                    networks.find(|s| scalar(s, "vid") == vid)?,
                    "network",
                ))
            };
            let passwords = all(sections, "k").into_iter();
            passwords
                .map(|(name, s)| (name, network(scalar(s, "vid"))))
                .collect()
        };
        let (old, new) = (of(&self.old), of(&self.new));
        let mut moved: BTreeMap<Option<&str>, Vec<&str>> = BTreeMap::new();
        for (section, network) in &new {
            if old.get(section).copied().flatten() == *network {
                continue;
            }
            let id = section.rsplit('_').next().and_then(|id| id.parse().ok());
            let known = wifi.passwords.iter().find(|p| Some(p.id) == id);
            let name = known.map_or("someone", |p| p.name.as_str());
            moved.entry(*network).or_default().push(name);
        }
        for (network, names) in moved {
            let who = match names.len() {
                ..=4 => and(&names),
                n => format!("{n} people or devices"),
            };
            let network = match network {
                Some(network) => self.network_name(network),
                None => format!("the network of {}", wifi.ssid),
            };
            self.say(format!(
                "Puts devices with the password of {who} for the Wi-Fi {} in {network}",
                wifi.ssid
            ));
        }
        // See `render::add_passwords`.
        let state = |sections| -> BTreeMap<&str, (&str, &str)> {
            let networks = all(sections, "w").into_iter();
            networks
                .map(|(name, s)| (name, (scalar(s, "nasid"), scalar(s, "dynamic_vlan"))))
                .collect()
        };
        let (old, new) = (state(&self.old), state(&self.new));
        let both = || (new.iter()).filter_map(|(name, now)| Some((*old.get(name)?, *now)));
        // From a server that did not know this option yet.
        if both().any(|(was, now)| !was.0.is_empty() && was.1.is_empty() && !now.1.is_empty()) {
            self.say(format!(
                "Keeps devices apart whose passwords for the Wi-Fi {} lead to different networks, \
                 also if the router has the full wpad",
                wifi.ssid
            ));
            self.warn(
                "Apply this soon if the router has the full wpad, such as wpad-mbedtls. Until \
                 then, devices with a password for another network may get no address, and if \
                 several Wi-Fi networks have such passwords, devices of different networks could \
                 reach each other."
                    .into(),
            );
        }
        if both().any(|(was, now)| was != now) {
            self.warn(format!(
                "Everyone on {} is disconnected for a few seconds, so that all devices end up in \
                 the right network.",
                wifi.ssid
            ));
        }
    }

    /// What people call these devices, if there are any.
    fn names(&self, macs: BTreeSet<&str>) -> Option<String> {
        let known: Vec<_> = (self.site.blocked.iter())
            .chain(&self.site.paused)
            .collect();
        let names: Vec<&str> = (macs.into_iter())
            .map(|mac| match known.iter().find(|b| b.mac == mac) {
                Some(device) if !device.name.is_empty() => &device.name,
                _ => mac,
            })
            .collect();
        (!names.is_empty()).then(|| match names.len() {
            ..=4 => and(&names),
            n => format!("{n} devices"),
        })
    }

    /// The same devices are kept off each Wi-Fi of the site.
    fn blocked(&mut self) {
        let of = |sections: &Sections<'a>| -> BTreeSet<&'a str> {
            let sites = sections.iter().filter(|((_, name), _)| is_from_site(name));
            sites.flat_map(|(_, s)| values(s, "maclist")).collect()
        };
        let (old, new) = (of(&self.old), of(&self.new));
        // With the last Wi-Fi, there is nothing left to block.
        let has_wifi = self
            .new
            .values()
            .any(|s| s.r#type == "wifi-iface" && is_from_site(&s.name));
        if let Some(names) = self.names(&new - &old) {
            self.say(format!("Keeps {names} off its Wi-Fi"));
        }
        if let Some(names) = self.names(&old - &new).filter(|_| has_wifi) {
            self.say(format!("Lets {names} on its Wi-Fi again"));
        }
    }

    fn paused(&mut self) {
        // The times of each device, or none if it is always paused.
        let of = |sections: &Sections<'a>| {
            let mut pauses: BTreeMap<&'a str, BTreeSet<[&'a str; 3]>> = BTreeMap::new();
            for ((_, name), section) in sections {
                let kind = from_site(name).map(|(kind, _)| kind);
                if !kind.is_some_and(|kind| kind == "p" || PAUSES.contains(&kind)) {
                    continue;
                }
                let times = ["start_time", "stop_time", "weekdays"].map(|o| scalar(section, o));
                for mac in values(section, "src_mac") {
                    let pause = pauses.entry(mac).or_default();
                    pause.extend((kind != Some("p")).then_some(times));
                }
            }
            pauses
        };
        let (old, new) = (of(&self.old), of(&self.new));
        let mut said: [BTreeSet<&str>; 4] = Default::default();
        for mac in old.keys().chain(new.keys()) {
            let (was, is) = (old.get(mac), new.get(mac));
            let line = match is {
                _ if was == is => continue,
                Some(times) if times.is_empty() => 0,
                Some(_) if was.is_some_and(|times| !times.is_empty()) => 2,
                Some(_) => 1,
                None => 3,
            };
            said[line].insert(mac);
        }
        let has_new_times = !said[1].is_empty() || !said[2].is_empty();
        for (line, macs) in said.into_iter().enumerate() {
            let Some(names) = self.names(macs) else {
                continue;
            };
            self.say(match line {
                0 => format!("Pauses the internet for {names}"),
                1 => format!("Pauses the internet for {names} at certain times"),
                2 => format!("Changes when the internet is paused for {names}"),
                _ => format!("Lets {names} reach the internet again"),
            });
        }
        if has_new_times && self.is_on_utc() {
            self.warn(
                "The clock of this router is on UTC, and so are the times of the pause. Choose its \
                 time zone under System."
                    .into(),
            );
        }
    }

    /// Whether nobody has chosen a time zone, now or with the new config.
    fn is_on_utc(&self) -> bool {
        let mut systems = edits::sections(self.router, "system").filter(|s| s.r#type == "system");
        let own = systems.next();
        let new = self.new.values().find(|s| s.r#type == "system");
        let zone = match new.filter(|s| is_set(s, "timezone")) {
            Some(new) => scalar(new, "timezone"),
            None => own.map_or("", |own| scalar(own, "timezone")),
        };
        ["", "UTC", "GMT0", "UTC0"].contains(&zone)
    }

    /// The router's own Wi-Fi that this turns off, or on, by name.
    fn own_wifi(&self, off: bool) -> BTreeMap<&'a str, Vec<&'a Section>> {
        let mut found: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for key in self.changed.iter().filter(|(p, _)| *p == "wireless") {
            let Some(new) = self.new.get(key) else {
                continue;
            };
            let was_off = self.old.get(key).is_some_and(|s| is_off(s));
            if new.r#type == "wifi-iface"
                && !is_from_site(key.1)
                && (was_off, is_off(new)) == (!off, off)
                && let Some(own) = original(self.router, key.0, new)
            {
                found.entry(scalar(own, "ssid")).or_default().push(own);
            }
        }
        found
    }

    /// Whether one of its radios is on, now or with the new config.
    fn has_radio(&self, wifi: &Section, new: bool) -> bool {
        let names = values(wifi, "device");
        let mut radios = self.router.radios.iter();
        radios.any(|radio| {
            let key = ("wireless", radio.name.as_str());
            let changed = self.new.get(&key).filter(|_| new);
            names.contains(&key.1) && !is_off(changed.unwrap_or(&radio))
        })
    }

    /// What a device notices that knows the old version of a Wi-Fi network.
    fn compare(&mut self, old: &Section, new: &Section) {
        let name = scalar(new, "ssid");
        let (before, after) = (security(old), security(new));
        match (before, after) {
            (a, b) if a == b => {}
            ("WPA2", "WPA2/WPA3") => self.warn(format!(
                "{name} goes from WPA2 to WPA2/WPA3. Some older devices cannot join that, such as \
                 smart plugs and printers. If one is missing afterwards, choose WPA2 for it in \
                 the settings of the site."
            )),
            (_, "WPA3") => self.warn(format!(
                "{name} goes from {before} to WPA3. Older devices cannot join it anymore."
            )),
            ("no password", _) | (_, "no password") => self.warn(format!(
                "{name} goes from {before} to {after}. Every device has to join again."
            )),
            _ => {}
        }
        let roams = |s| scalar(s, "ieee80211r") == "1";
        if roams(new) && !roams(old) {
            self.warn(format!(
                "Some older devices cannot join {name} with fast roaming. If one is missing \
                 afterwards, turn it off in the settings of the site."
            ));
        }
        let (from, to) = (scalar(old, "network"), scalar(new, "network"));
        if from != to {
            let (from, to) = (self.network_name(from), self.network_name(to));
            self.warn(format!(
                "Devices on {name} move from {from} to {to} and get other addresses."
            ));
        }
    }

    /// Wi-Fi of the site next to one of the router with the same name.
    fn duplicates(&mut self) {
        let wireless = self.new.iter().filter(|((p, _), _)| *p == "wireless");
        let (sites, own): (Vec<_>, Vec<_>) = wireless
            .map(|(_, s)| *s)
            .filter(|s| s.r#type == "wifi-iface")
            .partition(|s| is_from_site(&s.name));
        let changed = own.iter().filter_map(|new| {
            let own = original(self.router, "wireless", new)?;
            Some((&own.name, &own.fingerprint, is_off(new)))
        });
        let changed: Vec<_> = changed.collect();
        let mut names = BTreeSet::new();
        for own in &self.router.other_wifi {
            let new = changed
                .iter()
                .find(|c| (c.0, c.1) == (&own.name, &own.fingerprint));
            let off = new.map_or(is_off(own), |c| c.2);
            let twice = sites.iter().any(|site| {
                scalar(site, "ssid") == scalar(own, "ssid")
                    && values(own, "device").contains(&scalar(site, "device"))
            });
            let is_ap = ["", "ap"].contains(&scalar(own, "mode"));
            if twice && !off && is_ap && !is_from_site(&own.name) {
                names.insert(scalar(own, "ssid"));
            }
        }
        for name in names {
            self.warn(format!(
                "{name} would be on the air twice, because the router has its own Wi-Fi with \
                 this name."
            ));
            self.out.duplicates.push(import::wifi_key(name));
        }
    }

    fn networks(&mut self) {
        for id in self.ids(&[
            "", "b", "z", "f", "l", "r", "d", "e", "i", "a", "n", "o", "s",
        ]) {
            let find = |sections: &Sections<'a>, package, kind: &str| {
                let name = format!("mg{kind}{id}");
                let mut sections = sections.iter();
                let found = sections.find(|((p, n), _)| *p == package && *n == name);
                found.map(|(_, s)| *s)
            };
            let facts = |sections: &Sections<'a>| {
                let bridge = find(sections, "network", "b");
                let mut ports = bridge
                    .map(|b| values(b, "ports"))
                    .unwrap_or_default()
                    .into_iter();
                let vlan = ports.next().and_then(|p| p.rsplit('.').next());
                let interface = find(sections, "network", "");
                let address = interface.map_or("", |s| scalar(s, "ipaddr"));
                let ipv6 = interface.is_some_and(|s| is_set(s, "ip6assign"));
                let ways = ["f", "l", "r"].map(|way| find(sections, "firewall", way).is_some());
                let dhcp = find(sections, "dhcp", "");
                let options = dhcp.map_or("", |s| scalar(s, "dhcp_option"));
                let dns: Vec<_> = options.split(',').skip(1).collect();
                bridge.map(|_| NetworkFacts {
                    vlan: vlan.unwrap_or_default(),
                    ports: ports.collect(),
                    address,
                    ways,
                    ipv6,
                    dns: and(&dns),
                    dns_for_all: find(sections, "firewall", "n").is_some(),
                })
            };
            let known = self.site.networks.iter().find(|n| n.id == id);
            let (old, new) = (facts(&self.old), facts(&self.new));
            let line = match (&old, &new) {
                (None, Some(new)) => {
                    let name = known.map_or("", |n| &n.name);
                    let mut line = format!("Adds the network {name} on VLAN {}", new.vlan);
                    if !new.ports.is_empty() {
                        line += &format!(" and port {}", and(&new.ports));
                    }
                    if !new.address.is_empty() {
                        line += &format!(" with the address {}", new.address);
                    }
                    if new.ipv6 {
                        line += " and IPv6";
                    }
                    // There is a warning if it reaches the LAN.
                    let [internet, _, from_lan] = new.ways;
                    if !new.address.is_empty() && !internet {
                        line += ", without access to the internet";
                    }
                    if from_lan {
                        line += ", with access from the LAN";
                    }
                    if !new.dns.is_empty() {
                        line += &format!(", with the DNS service {}", new.dns);
                    }
                    if new.dns_for_all {
                        line += " for all devices";
                    }
                    line
                }
                (Some(old), None) => match known {
                    Some(known) => format!("Removes the network {}", known.name),
                    None => format!("Removes the network on VLAN {}", old.vlan),
                },
                (Some(old), Some(new)) => {
                    let name = known.map_or("", |n| &n.name);
                    let mut parts = Vec::new();
                    if old.vlan != new.vlan {
                        parts.push(format!("VLAN {} instead of {}", new.vlan, old.vlan));
                    }
                    let gone = old.ports.iter().filter(|p| !new.ports.contains(p));
                    parts.extend(gone.map(|p| format!("without port {p}")));
                    let added = new.ports.iter().filter(|p| !old.ports.contains(p));
                    parts.extend(added.map(|p| format!("port {p}")));
                    match (old.address, new.address) {
                        (a, b) if a == b => {}
                        ("", b) => parts.push(format!("its own address {b}")),
                        (_, "") => parts.push("no address, as an access point".into()),
                        (a, b) => parts.push(format!("address {b} instead of {a}")),
                    }
                    // Only a gateway decides who reaches whom.
                    if !new.address.is_empty() && !old.address.is_empty() {
                        let ways = ["to the internet", "to the LAN", "from the LAN"];
                        for (i, way) in ways.iter().enumerate() {
                            if old.ways[i] != new.ways[i] {
                                let not = if new.ways[i] { "" } else { "no " };
                                parts.push(format!("{not}access {way}"));
                            }
                        }
                        if old.ipv6 != new.ipv6 {
                            parts.push(if new.ipv6 { "IPv6" } else { "no IPv6" }.into());
                        }
                        if old.dns != new.dns {
                            parts.push(match new.dns.as_str() {
                                "" => "DNS from the router".into(),
                                dns => format!("the DNS service {dns}"),
                            });
                        }
                        if old.dns_for_all != new.dns_for_all && !new.dns.is_empty() {
                            let who = if new.dns_for_all {
                                "for all"
                            } else {
                                "not for all"
                            };
                            parts.push(format!("DNS service {who} devices"));
                        }
                    }
                    match parts.is_empty() {
                        true => format!("Updates the network {name}"),
                        false => format!("Changes the network {name}: {}", parts.join(", ")),
                    }
                }
                (None, None) => continue,
            };
            self.say(line);
            let begins = |is: fn(&NetworkFacts) -> bool| {
                new.as_ref().is_some_and(is) && !old.as_ref().is_some_and(is)
            };
            if begins(|n| n.ipv6) {
                self.prefixes(&format!("mg{id}"));
            }
            if begins(|n| n.dns_for_all) {
                let name = self.network_name(&format!("mg{id}"));
                self.warn(format!(
                    "Devices in the network {name} that insist on an encrypted DNS service of \
                     their own have no internet there, such as phones with \"Private DNS\"."
                ));
            }
        }
    }

    /// OpenWrt hands out the prefix of the provider by size, and then by name. If
    /// there is only one, a new network could get what one of the router had.
    fn prefixes(&mut self, new: &str) {
        let later = self.own.interfaces().filter(|s| {
            scalar(s, "ip6assign") == "64" && !is_set(s, "ip6hint") && s.name.as_str() > new
        });
        let later: Vec<_> = later.map(|s| self.network_name(&s.name)).collect();
        for name in later {
            let line = format!(
                "The IPv6 addresses of {name} change, and if the provider only gives out one \
                 network, {name} has none anymore. To keep them, choose 60 as the size of its \
                 IPv6 network, under Network."
            );
            if !self.out.warnings.contains(&line) {
                self.warn(line);
            }
        }
    }

    /// The router's own fixed addresses that this removes, or brings back, by
    /// their address.
    fn own_hosts(&self, gone: bool) -> BTreeMap<&'a str, (&'a str, &'a str)> {
        let hosts = self.changed.iter().filter_map(|key| {
            let (old, new) = (self.old.get(key)?, self.new.get(key)?);
            let (there, not) = if gone { (old, new) } else { (new, old) };
            let found = key.0 == "dhcp" && new.r#type == "host" && not.remove && !there.remove;
            found.then(|| (scalar(there, "ip"), *key))
        });
        hosts.collect()
    }

    fn fixed_addresses(&mut self) {
        let (mut gone, mut back) = (self.own_hosts(true), self.own_hosts(false));
        let (mut added, mut replaced) = (Vec::new(), Vec::new());
        let (mut changed, mut removed, mut returned) = (Vec::new(), Vec::new(), Vec::new());
        for id in self.ids(&["h"]) {
            let name = format!("mgh{id}");
            let get = |sections: &Sections<'a>| {
                let mut sections = sections.iter();
                sections
                    .find(|((p, n), _)| *p == "dhcp" && *n == name)
                    .map(|(_, s)| *s)
            };
            match (get(&self.old), get(&self.new)) {
                (None, Some(new)) => match gone.remove(scalar(new, "ip")) {
                    Some(key) => {
                        self.changed.remove(&key);
                        replaced.push(scalar(new, "name"));
                    }
                    None => added.push(scalar(new, "name")),
                },
                (Some(old), None) => match back.remove(scalar(old, "ip")) {
                    Some(key) => {
                        self.changed.remove(&key);
                        returned.push(scalar(old, "name"));
                    }
                    None => removed.push(scalar(old, "name")),
                },
                (_, Some(new)) => changed.push(scalar(new, "name")),
                _ => {}
            }
        }
        for (verb, names, by) in [
            ("Adds the", &added, None),
            ("Changes the", &changed, None),
            ("Removes the", &removed, None),
            ("Replaces the router's own", &replaced, Some("of the site")),
            ("Replaces the site's", &returned, Some("of the router")),
        ] {
            let which = match &names[..] {
                [] => continue,
                [name] => format!("fixed address of {name}"),
                names if names.len() <= 4 => format!("fixed addresses of {}", and(names)),
                names => format!("fixed addresses of {} devices", names.len()),
            };
            let that = if names.len() == 1 { "that" } else { "those" };
            let end = by.map(|by| format!(" with {that} {by}"));
            self.say(format!("{verb} {which}{}", end.unwrap_or_default()));
        }
    }

    fn radios(&mut self) {
        let keys: Vec<_> = (self.changed.iter())
            .filter(|key| {
                let section = self.new.get(*key).or(self.old.get(*key));
                section.is_some_and(|s| s.r#type == "wifi-device")
            })
            .copied()
            .collect();
        let mut country = None;
        for key in keys {
            let bands = self.bands([key.1]);
            let several = self.bands(self.router.radios.iter().map(|r| &*r.name));
            let several = several.iter().filter(|b| bands.contains(b)).count() > 1;
            let radio = match several {
                true => format!("{} radio {}", band_names(&bands), key.1),
                false => format!("{} radio", band_names(&bands)),
            };
            let (old, new) = (self.old.get(&key).copied(), self.new.get(&key).copied());
            let (Some(old), Some(new)) = (old, new) else {
                self.say(format!(
                    "No longer manages the {radio}, which stays as it is"
                ));
                continue;
            };
            // What a patch does not mention stays as it is on the router.
            let sets = |option: &str| !new.patch || new.options.iter().any(|o| o.name == option);
            if sets("disabled") && is_off(old) != is_off(new) {
                let verb = if is_off(new) { "off" } else { "on" };
                self.say(format!("Turns {verb} the {radio}"));
            }
            let mut parts = Vec::new();
            let differs = |option| {
                (
                    sets(option) && scalar(old, option) != scalar(new, option),
                    scalar(new, option),
                )
            };
            if let (true, channel) = differs("channel") {
                parts.push(match channel {
                    "" => "its default channel".into(),
                    "auto" => "a channel it chooses itself".into(),
                    channel => format!("channel {channel}"),
                });
            }
            if let (true, mode) = differs("htmode") {
                parts.push(
                    match mode.trim_start_matches(|c: char| !c.is_ascii_digit()) {
                        "" => "its default width".into(),
                        width => format!("a width of {width} MHz"),
                    },
                );
            }
            if let (true, power) = differs("txpower") {
                parts.push(match power {
                    "" => "full power".into(),
                    power => format!("a power of {power} dBm"),
                });
            }
            let starts = is_off(old) || differs("country").0 || !parts.is_empty();
            if starts && !is_off(new) {
                self.channel(new, &radio);
            }
            if !parts.is_empty() {
                let parts: Vec<_> = parts.iter().map(String::as_str).collect();
                self.say(format!("Sets the {radio} to {}", and(&parts)));
            }
            let left = (old.options.iter()).filter(|o| !sets(&o.name) && o.value.is_some());
            let left: Vec<_> = left.map(|o| radio_option(&o.name)).collect();
            if !left.is_empty() {
                let left = and(&left);
                self.say(format!(
                    "No longer sets the {left} of the {radio}, which stays as it is"
                ));
            }
            if let (true, code) = differs("country") {
                country = Some(match (scalar(old, "country"), code) {
                    ("", code) => format!("Sets the country of Wi-Fi to {code}"),
                    (old, "") => format!("Does not set the country of Wi-Fi anymore, was {old}"),
                    (old, code) => format!("Changes the country of Wi-Fi from {old} to {code}"),
                });
            }
        }
        self.out.summary.extend(country);
    }

    /// Whether a radio can have the channel and width it gets.
    fn channel(&mut self, new: &Section, name: &str) {
        let Some(radio) = self.router.radios.iter().find(|r| r.name == new.name) else {
            return;
        };
        let will_have = |option| match is_set(new, option) || !new.patch {
            true => scalar(new, option),
            false => scalar(radio, option),
        };
        let country = will_have("country");
        let (channel, width) = (will_have("channel"), channels::width(will_have("htmode")));
        let verdict = channels::known(self.router, &radio.name, country)
            .zip(band_of(radio))
            .and_then(|(known, band)| channels::judge(known, band, channel, width));
        match verdict {
            Some(Verdict::Forbidden(bad)) => {
                let name = format!("The {name}");
                let why = channels::forbidden(&name, country, channel, width, bad);
                self.warn(format!("{why}."));
            }
            Some(Verdict::Radar) => self.warn(format!(
                "The {name} has to listen for radar first, so its Wi-Fi is off for one to ten \
                 minutes. If it hears any later, it moves to another channel."
            )),
            Some(Verdict::Fine) | None => {}
        }
    }

    /// What an admin changed on this router only.
    fn own_config(&mut self, device: &DeviceSettings) {
        let mut lines = Vec::new();
        for key @ (package, name) in &self.changed {
            let (old, new) = (self.old.get(key).copied(), self.new.get(key).copied());
            let Some(kind) = new.or(old).map(|s| s.r#type.as_str()) else {
                continue;
            };
            // The loopback only makes OpenWrt share out its addresses.
            if is_from_site(name) || ["wifi-device", "queue"].contains(&kind) || *name == LOOPBACK {
                continue;
            }
            let mut edits = device.edits.iter();
            let edit = edits.find(|e| e.package == *package && e.name == *name);
            let own = new.and_then(|s| original(self.router, package, s));
            let label = match edit {
                Some(edit) => &edit.label,
                // Ports that go to a network of the site, or come back.
                None if kind == "device" => own.map_or("", |s| scalar(s, "name")),
                None => "",
            };
            let what = describe(kind, if label.is_empty() { name } else { label });
            if let Some(luci) = new.filter(|s| is_on(s, HTTPS_ONLY)) {
                let own = original(self.router, package, luci);
                let has_port = own.is_some_and(|s| is_set(s, HTTPS_PORT));
                self.out.warnings.extend(match self.router.https() {
                    _ if !has_port => Some(format!(
                        "The config of {what} has no address for HTTPS (listen_https), so it stays \
                         as it is."
                    )),
                    Https::PortTaken => Some(format!(
                        "Another program on this router uses the port for HTTPS, so {what} stays \
                         as it is."
                    )),
                    Https::Unsupported => Some(format!(
                        "This router cannot do HTTPS yet, so {what} stays as it is for now. \
                         Install the package luci-ssl on it, and restart it."
                    )),
                    _ => None,
                });
            }
            let line = match (old, new) {
                // Said already, together with the Wi-Fi of the site.
                (_, Some(_)) if kind == "wifi-iface" => None,
                (Some(old), None) if kind == "wifi-iface" => {
                    let own = original(self.router, package, old);
                    let name = own.map_or(*name, |s| scalar(s, "ssid"));
                    let state = if is_off(old) { "off" } else { "on" };
                    Some(format!(
                        "No longer manages the router's own Wi-Fi {name}, which stays {state}"
                    ))
                }
                (_, Some(new)) if new.remove => Some(format!("Removes {what}")),
                (Some(old), Some(new)) if old.remove => Some(match scalar(new, "name") {
                    "" => format!("Brings back {what}"),
                    name => format!("Brings back {}", describe(kind, name)),
                }),
                (Some(old), Some(new)) => Some(compare_options(&what, old, new)),
                (None, Some(_)) => Some(format!("Adds {what}")),
                (Some(old), None) if old.remove => None,
                (Some(old), None) if old.patch || old.adopt => {
                    Some(format!("No longer manages {what}, which stays as it is"))
                }
                (Some(_), None) => Some(format!("Removes {what}")),
                (None, None) => None,
            };
            let [was, opens] = (self.firewalls.each_ref())
                .map(|f| f.explain(name).filter(|_| *package == "firewall"));
            let opens = opens.filter(|o| was.as_ref() != Some(o));
            let opens = opens.map(|o| format!(", which {o}")).unwrap_or_default();
            lines.extend(line.map(|line| line + &opens));
        }
        // The same Wi-Fi on two radios.
        lines.dedup();
        self.out.summary.extend(lines);
    }

    /// Whom the change lets in. The router still reaches the server then, so it
    /// would not go back by itself.
    fn firewall(&mut self) {
        let [old, new] = &self.firewalls;
        let known = old.dangers();
        let mut lines = new.dangers();
        lines.retain(|line| !known.contains(line));
        let known = old.reach_lan();
        for network in new.reach_lan().difference(&known) {
            let name = self.network_name(network);
            lines.push(format!(
                "Devices in the network {name} can reach everything on the LAN."
            ));
        }
        lines.into_iter().for_each(|line| self.warn(line));
    }

    fn shaping(&mut self) {
        let router = self.router;
        let get = |section: &'a Section, option: &str| -> &'a str {
            let own = original(router, "sqm", section).filter(|_| section.patch);
            match (is_set(section, option), own) {
                (false, Some(own)) => scalar(own, option),
                _ => scalar(section, option),
            }
        };
        // Of what, down and up, if it is on.
        let line = |section: Option<&&'a Section>| {
            let section = section.filter(|s| !s.remove && get(s, "enabled") != "0")?;
            Some(["interface", "download", "upload"].map(|o| get(section, o)))
        };
        let changed: Vec<_> = (self.changed.iter().copied())
            .filter(|(package, _)| *package == "sqm")
            .collect();
        let mut is_new = false;
        for key in changed {
            let speeds = |down: &str, up: &str| format!("{} down and {} up", mbit(down), mbit(up));
            match (line(self.old.get(&key)), line(self.new.get(&key))) {
                (old, Some([device, down, up])) if old != Some([device, down, up]) => {
                    is_new = true;
                    let speeds = speeds(down, up);
                    self.say(format!(
                        "Shapes the traffic of {device} to {speeds}, so that nobody else lags when \
                         someone uses all of the line"
                    ));
                }
                (Some([device, ..]), None) => self.say(format!(
                    "Turns off traffic shaping for {device}. Its software stays on the router"
                )),
                _ => {}
            }
        }
        if !is_new {
            return;
        }
        let package = policy::Feature::Shaping.package();
        if !self.router.packages.iter().any(|p| p.name == package) {
            self.say(format!(
                "Installs {package} from OpenWrt before anything else changes, which takes a few \
                 minutes"
            ));
        }
        let new = self.new.values().copied();
        let own = edits::sections(self.router, "firewall");
        // The new one counts, if it says anything about it.
        let defaults = new.chain(own).filter(|s| s.r#type == "defaults");
        let mut defaults = defaults.filter(|s| is_set(s, "flow_offloading"));
        if defaults.next().is_some_and(|s| is_on(s, "flow_offloading")) {
            self.warn(
                "Flow offloading is on, and traffic shaping does not see these connections. Turn \
                 it off under Firewall."
                    .into(),
            );
        }
    }

    fn wireguard(&mut self) {
        let ours = |name: &str| from_site(name).is_some_and(|(kind, _)| kind == "vp");
        let changed: Vec<_> = (self.changed.iter())
            .filter(|(_, name)| ours(name))
            .map(|key| (self.old.get(key).copied(), self.new.get(key).copied()))
            .collect();
        let tunnel = ("network", policy::WIREGUARD);
        let mut is_said = !changed.is_empty();
        match (self.old.get(&tunnel), self.new.get(&tunnel)) {
            (None, Some(new)) => {
                let port = scalar(new, "listen_port");
                self.say(format!("Sets up WireGuard on UDP port {port}"));
                is_said = true;
                let package = policy::Feature::WireGuard.package();
                if !self.router.packages.iter().any(|p| p.name == package) {
                    self.warn(format!(
                        "The router first installs {package} from OpenWrt, and then restarts to know \
                         it. Everyone is offline for a minute or two."
                    ));
                }
            }
            (Some(_), None) => return self.say("Turns off WireGuard".into()),
            _ => {}
        }
        for (old, new) in changed {
            let name = new.or(old).map_or("", |s| scalar(s, "description"));
            self.say(match (old, new) {
                (None, _) => format!("Lets {name} connect over WireGuard"),
                (_, None) => format!("No longer lets {name} connect over WireGuard"),
                _ => format!("Changes the WireGuard tunnel with {name}"),
            });
        }
        if !is_said && !self.ids(&["v"]).is_empty() {
            self.say("Changes the port or address of WireGuard, or what it reaches".into());
        }
    }

    fn tailscale(&mut self, old: Option<&Tailscale>, new: Option<&Tailscale>) {
        let routes = |t: &Tailscale| t.advertise_routes.join(" and ");
        let line = match (old, new) {
            (None, Some(new)) => {
                let mut line = String::from("Sets up Tailscale");
                if !new.advertise_routes.is_empty() {
                    line += &format!(", which makes {} reachable from the tailnet", routes(new));
                }
                if new.advertise_exit_node {
                    line += ", as an exit node";
                }
                line
            }
            (Some(_), None) => "Turns off Tailscale and leaves the tailnet".into(),
            (Some(old), Some(new)) if old != new => {
                let mut parts = Vec::new();
                if old.advertise_routes != new.advertise_routes {
                    parts.push(match routes(new).as_str() {
                        "" => "no networks to offer".into(),
                        routes => format!("offers {routes}"),
                    });
                }
                if old.advertise_exit_node != new.advertise_exit_node {
                    let not = if new.advertise_exit_node { "" } else { "no " };
                    parts.push(format!("{not}exit node"));
                }
                if old.accept_routes != new.accept_routes {
                    let not = if new.accept_routes { "uses" } else { "ignores" };
                    parts.push(format!("{not} the networks of others"));
                }
                if old.hostname != new.hostname {
                    parts.push(format!("name {}", new.hostname));
                }
                match parts.is_empty() {
                    true => "Tries to set up Tailscale again".into(),
                    false => format!("Changes Tailscale: {}", parts.join(", ")),
                }
            }
            _ if self.ids(&["t"]).is_empty() => return,
            _ => "Updates the firewall for Tailscale".into(),
        };
        self.say(line);
    }
}

/// What to know before a router installs what a config needs and shapes its traffic,
/// going by what it said last.
pub fn about_software(router: &Report, wanted: &Apply) -> Vec<String> {
    let mut notes = Vec::new();
    let Some(system) = &router.system else {
        return notes;
    };
    let is_there = |name: &str| router.packages.iter().any(|p| p.name == name);
    let mut missing = policy::features(&wanted.packages);
    missing.retain(|f| !is_there(f.package()));
    let needed: u64 = missing.iter().map(|f| f.storage()).sum();
    let needed = needed + STORAGE_FOR_UPDATES;
    if !missing.is_empty() && system.storage_total > 0 && system.storage_available < needed {
        let missing: Vec<_> = missing.iter().map(|f| f.package()).collect();
        notes.push(format!(
            "There is not enough storage left on this router for {}, so it will refuse this.",
            and(&missing)
        ));
    }
    let queues = wanted.packages.iter().filter(|p| p.name == "sqm");
    let speed = |s: &Section| {
        let of = |option| scalar(s, option).parse().unwrap_or(0u32);
        of("download").saturating_add(of("upload"))
    };
    let fastest = (queues.flat_map(|p| &p.sections)).map(speed).max();
    // Roughly what others have measured, in kbit/s. Each packet goes through the
    // processor, and it is worse without flow offloading.
    let name = system.processor.to_lowercase();
    let limit = match name.as_str() {
        n if ["mips", "atheros", "mt762"].iter().any(|m| n.contains(m)) => 150_000,
        n if n.contains("armv7") => 400_000,
        _ => u32::MAX,
    };
    if fastest > Some(limit) {
        notes.push(format!(
            "Routers with this processor often cannot shape more than about {}, and the internet \
             gets slower than the line. Watch its load, and choose less if it is high.",
            mbit(&limit.to_string())
        ));
    }
    notes
}

/// From kbit/s.
fn mbit(speed: &str) -> String {
    format!("{} Mbit/s", speed.parse().unwrap_or(0.0) / 1000.0)
}

/// What to know before Tailscale gets onto a router where OpenWrt's package does not
/// fit, or why it cannot, going by what the router said last.
pub fn room_for_tailscale(router: &Report) -> Option<Result<String, String>> {
    let mb = |bytes: u64| format!("{:.0} MB", bytes as f64 / 1_000_000.0);
    let system = router.system.as_ref().filter(|s| s.storage_total > 0)?;
    let (storage, memory) = (system.storage_available, system.memory_available);
    let status = router.tailscale.clone().unwrap_or_default();
    if !status.version.is_empty() || storage >= TAILSCALE_STORAGE {
        return None;
    }
    if !status.small && !status.in_memory {
        let problem = "OpenWrt's Tailscale does not fit on this router. A newer version of its \
                       agent comes with a smaller one.";
        return Some(Err(problem.into()));
    }
    // Agents refuse it with less.
    let needed = match status.in_memory {
        true => TAILSCALE_MEMORY + TAILSCALE_IMAGE,
        false => TAILSCALE_MEMORY,
    };
    if memory < needed {
        return Some(Err(format!(
            "Tailscale needs {} of free memory to start, and this router has {}.",
            mb(needed),
            mb(memory)
        )));
    }
    status.in_memory.then(|| {
        Ok(format!(
            "Tailscale does not fit on the flash of this router, so it will be in memory. It takes \
             about 20 MB of the {} that are free, and the router downloads it again after each \
             restart.",
            mb(memory)
        ))
    })
}

fn security(network: &Section) -> &'static str {
    match scalar(network, "encryption").split('+').next() {
        Some("" | "none") => "no password",
        Some("psk" | "psk2" | "psk-mixed") => "WPA2",
        Some("sae-mixed") => "WPA2/WPA3",
        Some("sae") => "WPA3",
        _ => "another kind of security",
    }
}

fn wifi_option(name: &str) -> &str {
    match name {
        "key" => "password",
        "encryption" => "security",
        "hidden" => "visibility",
        "isolate" | "bridge_isolate" => "isolation",
        "ieee80211r" | "ieee80211k" => "fast roaming",
        name => name,
    }
}

fn radio_option(name: &str) -> &str {
    match name {
        "htmode" => "width",
        "disabled" => "state",
        "txpower" => "power",
        name => name,
    }
}

/// What a section of the router's own config is called in a sentence.
pub fn describe(kind: &str, label: &str) -> String {
    let noun = match kind {
        "interface" => "the network",
        "device" => "the device",
        "route" | "route6" => "the route to",
        "dhcp" => "the address pool of",
        "host" => "the fixed address of",
        "domain" => "the local name",
        "dnsmasq" => return "the DNS settings".into(),
        "defaults" => return "the defaults of the firewall".into(),
        "zone" => "the firewall zone",
        "forwarding" => "the forwarding",
        "rule" => "the firewall rule",
        "redirect" => "the port forward",
        "system" => return "the system settings".into(),
        "timeserver" => return "the time servers".into(),
        "uhttpd" => return "the web interface LuCI".into(),
        "wifi-iface" => "the router's own Wi-Fi",
        // Such as "VLAN 20".
        _ => "",
    };
    format!("{noun} {label}").trim().into()
}

fn compare_options(what: &str, old: &Section, new: &Section) -> String {
    if new.r#type == "uhttpd" {
        return match is_on(new, HTTPS_ONLY) {
            true => {
                format!("Turns on HTTPS for {what}, so browsers may warn about its certificate")
            }
            false => format!("Lets {what} open without HTTPS"),
        };
    }
    let (old, new) = (texts(old), texts(new));
    let names: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
    let differ: Vec<_> = names
        .into_iter()
        .filter(|n| old.get(n) != new.get(n))
        .collect();
    if let [name @ ("disabled" | "ignore" | "enabled")] = differ[..] {
        let set = new.get(name).is_some_and(|v| v == "'1'");
        let verb = if set == (name == "enabled") {
            "on"
        } else {
            "off"
        };
        return format!("Turns {verb} {what}");
    }
    let value = |options: &BTreeMap<&str, String>, name| {
        let value = options.get(name).filter(|v| *v != UNSET);
        value.map(|v| v.replace('\'', ""))
    };
    let mut parts: Vec<String> = (differ.iter().take(3))
        .map(|name| match (value(&old, name), value(&new, name)) {
            _ if policy::is_secret(name) => name.to_string(),
            (Some(old), Some(new)) => format!("{name} {new} instead of {old}"),
            (None, Some(new)) => format!("{name} {new}"),
            (_, None) => format!("no {name}"),
        })
        .collect();
    if differ.len() > 3 {
        parts.push(format!("and {} more", differ.len() - 3));
    }
    format!("Changes {what}: {}", parts.join(", "))
}

/// For example "a, b and c".
fn and(words: &[&str]) -> String {
    match words {
        [] => String::new(),
        [word] => word.to_string(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{access_point, defaults, gateway, package, section};
    use crate::{history, render};
    use openwrt_mgmt_proto::settings::{
        Action, BlockedDevice, Edit, Hours, Network, OwnNetwork, Port, Radio, Reservation,
        Security, WifiPassword, WireGuard, WireGuardPeer,
    };
    use openwrt_mgmt_proto::v1::{
        InstalledPackage, Option as UciOption, Package, RadioChannels, System, TailscaleStatus,
        option::Value,
    };

    fn site() -> SiteSettings {
        let wifi = |id, ssid: &str, bands: &[Band], network| Wifi {
            id,
            ssid: ssid.into(),
            security: Security::Wpa2Wpa3.into(),
            password: "correct horse".into(),
            bands: bands.iter().map(|b| *b as i32).collect(),
            network,
            ..Default::default()
        };
        SiteSettings {
            wifi: vec![
                wifi(1, "Home", &[Band::Band2g, Band::Band5g], 0),
                wifi(2, "Guests", &[Band::Band2g], 3),
            ],
            networks: vec![Network {
                id: 3,
                name: "Visitors".into(),
                vlan: 50,
                address: "10.1.50.1/24".into(),
                ..Default::default()
            }],
            reservations: vec![Reservation {
                id: 4,
                name: "tv".into(),
                mac: "02:00:00:aa:bb:cc".into(),
                ip: "10.1.30.20".into(),
            }],
            last_id: 4,
            ..Default::default()
        }
    }

    fn edit(action: Action, kind: (&str, &str), name: &str, options: &[(&str, &str)]) -> Edit {
        Edit {
            action: action.into(),
            package: kind.0.into(),
            r#type: kind.1.into(),
            name: name.into(),
            options: section("", "", options).options,
            label: name.replace("mgx", "Allow-"),
            ..Default::default()
        }
    }

    fn wanted(site: &SiteSettings, device: &DeviceSettings, router: &Report, now: &Apply) -> Apply {
        let packages = render::render(site, device, router, &now.packages, 1);
        Apply {
            packages: packages.unwrap(),
            tailscale: device.tailscale.clone(),
            ..Default::default()
        }
    }

    /// Reviews what a router gets that has `now` already.
    fn of(site: &SiteSettings, device: &DeviceSettings, router: &Report, now: &Apply) -> Review {
        let wanted = wanted(site, device, router, now);
        let before = render::before(now, &wanted, router);
        let review = review(site, device, router, &before, &wanted);
        // A certificate for LuCI is not in the config.
        let is_same = render::diff(&before, &wanted).is_empty() && router.https() != Https::Off;
        assert_eq!(review.summary.is_empty(), is_same, "{review:?}");
        review
    }

    const NEW: Apply = Apply {
        revision: 0,
        confirm_timeout_secs: 0,
        overwrite_local_changes: false,
        packages: Vec::new(),
        tailscale: None,
    };

    #[test]
    fn says_who_is_blocked() {
        let (mut site, router) = (site(), access_point());
        let device = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        let now = wanted(&site, &device, &router, &NEW);
        let blocked = |id, name: &str, mac: &str| BlockedDevice {
            id,
            name: name.into(),
            mac: mac.into(),
            ..Default::default()
        };
        site.blocked = vec![
            blocked(5, "phone", "02:00:00:00:00:01"),
            blocked(6, "", "02:00:00:00:00:02"),
        ];
        let summary = of(&site, &device, &router, &now).summary;
        assert_eq!(summary, ["Keeps phone and 02:00:00:00:00:02 off its Wi-Fi"]);
        let now = wanted(&site, &device, &router, &now);
        site.blocked.pop();
        let summary = of(&site, &device, &router, &now).summary;
        assert_eq!(summary, ["Lets 02:00:00:00:00:02 on its Wi-Fi again"]);

        let (router, device) = (defaults(), DeviceSettings::default());
        let now = wanted(&site, &device, &router, &NEW);
        site.paused = vec![blocked(7, "console", "02:00:00:00:00:03")];
        let review = of(&site, &device, &router, &now);
        assert_eq!(review.summary, ["Pauses the internet for console"]);
        assert!(review.warnings.is_empty(), "{:?}", review.warnings);
        let now = wanted(&site, &device, &router, &now);
        site.paused.clear();
        let summary = of(&site, &device, &router, &now).summary;
        assert_eq!(summary, ["Lets 02:00:00:00:00:03 reach the internet again"]);

        site.paused = vec![blocked(7, "console", "02:00:00:00:00:03")];
        site.paused[0].hours = vec![Hours {
            days: vec![1],
            start: 21 * 60,
            end: 6 * 60,
        }];
        let review = of(&site, &device, &router, &now);
        let line = "Pauses the internet for console at certain times";
        assert_eq!(review.summary, [line]);
        assert_eq!(review.warnings.len(), 1, "{:?}", review.warnings);
        assert!(review.warnings[0].contains("UTC"));
        let mut there = router.clone();
        let system = Section {
            r#type: "system".into(),
            options: vec![UciOption {
                name: "timezone".into(),
                value: Some(Value::Scalar("CET-1CEST,M3.5.0,M10.5.0/3".into())),
                ..Default::default()
            }],
            ..Default::default()
        };
        there.config.retain(|p| p.name != "system");
        there.config.push(Package {
            name: "system".into(),
            sections: vec![system],
        });
        assert!(of(&site, &device, &there, &now).warnings.is_empty());
        let now = wanted(&site, &device, &router, &now);
        site.paused[0].hours[0].end = 7 * 60;
        let summary = of(&site, &device, &router, &now).summary;
        assert_eq!(summary, ["Changes when the internet is paused for console"]);
    }

    #[test]
    fn says_whose_password_changes() {
        let (mut site, router) = (site(), access_point());
        let device = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        site.wifi[0].security = Security::Wpa2.into();
        let password = |id, name: &str| WifiPassword {
            id,
            name: name.into(),
            password: format!("the one of {name}"),
            ..Default::default()
        };
        let old = wanted(&site, &device, &router, &NEW);
        site.wifi[0].passwords = vec![password(1, "Anna"), password(2, "Ben")];
        let review = of(&site, &device, &router, &old);
        let line = "Adds a password for Anna and Ben to the Wi-Fi Home";
        assert_eq!(review.summary, [line]);
        // Its own Wi-Fi is still there.
        let before = review.warnings.len();
        let now = wanted(&site, &device, &router, &old);
        site.wifi[0].passwords.remove(0);
        site.wifi[0].passwords[0].password = "another one".into();
        let review = of(&site, &device, &router, &now);
        assert_eq!(
            review.summary,
            [
                "Changes the password of Ben for the Wi-Fi Home",
                "Takes a password away from the Wi-Fi Home",
            ]
        );
        assert_eq!(review.warnings.len(), before + 2, "{:?}", review.warnings);
    }

    #[test]
    fn says_where_a_password_leads() {
        let (mut site, router) = (site(), access_point());
        let device = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        site.wifi[0].security = Security::Wpa2.into();
        let password = |id, name: &str, network| WifiPassword {
            id,
            name: name.into(),
            password: format!("the one of {name}"),
            network,
            ..Default::default()
        };
        site.wifi[0].passwords = vec![password(1, "Anna", None), password(2, "Ben", None)];
        let old = wanted(&site, &device, &router, &NEW);
        let (id, name) = (site.networks[0].id, site.networks[0].name.clone());
        site.wifi[0].passwords[1].network = Some(id);
        let review = of(&site, &device, &router, &old);
        assert_eq!(
            review.summary,
            [format!(
                "Puts devices with the password of Ben for the Wi-Fi Home in {name}"
            )]
        );
        let line = "Everyone on Home is disconnected for a few seconds";
        assert!(
            review.warnings.iter().any(|w| w.starts_with(line)),
            "{:?}",
            review.warnings
        );

        let now = wanted(&site, &device, &router, &old);
        // As protocol version 11 got it.
        let mut before = now.clone();
        for section in before.packages.iter_mut().flat_map(|p| &mut p.sections) {
            section.options.retain(|o| o.name != "dynamic_vlan");
        }
        let review = of(&site, &device, &router, &before);
        assert_eq!(review.summary.len(), 1, "{:?}", review.summary);
        assert!(review.summary[0].starts_with("Keeps devices apart"));
        assert!(review.warnings.iter().any(|w| w.starts_with(line)));
        let reach = "devices of different networks could reach each other";
        assert!(review.warnings.iter().any(|w| w.contains(reach)));
        assert!(of(&site, &device, &router, &now).summary.is_empty());

        site.wifi[0].passwords[1].network = None;
        let review = of(&site, &device, &router, &now);
        assert_eq!(
            review.summary,
            ["Puts devices with the password of Ben for the Wi-Fi Home in the network of Home"]
        );
    }

    #[test]
    fn says_what_shaping_does_and_what_is_in_its_way() {
        let (site, mut router) = (SiteSettings::default(), gateway());
        let mut device = DeviceSettings::default();
        let shape = |down, enabled| {
            let options = [
                ("interface", "eth1"),
                ("download", down),
                ("upload", "9500"),
                ("script", "piece_of_cake.qos"),
                ("enabled", enabled),
            ];
            edit(Action::Add, ("sqm", "queue"), "mgx1", &options)
        };
        let package = |name: &str, section| Package {
            name: name.into(),
            sections: vec![section],
        };
        let offload = section("defaults", "", &[("flow_offloading", "1")]);
        router.config.push(package("firewall", offload.clone()));
        device.edits = vec![shape("95000", "1")];
        let first = of(&site, &device, &router, &NEW);
        assert!(
            first.summary[0].contains("eth1 to 95 Mbit/s down and 9.5 Mbit/s up"),
            "{first:?}"
        );
        assert!(first.summary[1].contains("Installs sqm-scripts"));
        assert!(first.warnings[0].contains("Flow offloading is on"));

        // With it turned off in the same change, and everything installed.
        let mut off = edit(
            Action::Change,
            ("firewall", "defaults"),
            "mgx2",
            &[("flow_offloading", "0")],
        );
        off.origin = edits::reference(&offload);
        device.edits.push(off);
        router.packages = vec![InstalledPackage {
            name: "sqm-scripts".into(),
            ..Default::default()
        }];
        let second = of(&site, &device, &router, &NEW);
        assert_eq!(second.summary.len(), 2, "{second:?}");
        assert!(second.warnings.is_empty(), "{second:?}");

        let now = wanted(&site, &device, &router, &NEW);
        for (package, section) in now.packages.iter().flat_map(|p| {
            let sections = p.sections.iter();
            sections.map(|s| (p.name.clone(), s.clone()))
        }) {
            router.config.retain(|p| p.name != package);
            router.config.push(Package {
                name: package,
                sections: vec![section],
            });
        }
        assert!(of(&site, &device, &router, &now).summary.is_empty());
        device.edits[0] = shape("95000", "0");
        let third = of(&site, &device, &router, &now);
        assert!(third.summary[0].contains("Turns off traffic shaping for eth1"));
        device.edits.clear();
        let gone = of(&site, &device, &router, &now).summary;
        assert!(
            gone.iter().any(|l| l.contains("Turns off traffic shaping")),
            "{gone:?}"
        );

        // What the router can do.
        let mut system = System {
            processor: "Qualcomm Atheros QCA9558 ver 1 rev 0".into(),
            storage_total: 9_000_000,
            // Enough for it, but not for an update of the agent after that.
            storage_available: 4_000_000,
            ..Default::default()
        };
        let about = |system: &System| {
            let router = Report {
                system: Some(system.clone()),
                ..Default::default()
            };
            about_software(&router, &now)
        };
        assert!(about(&system)[0].contains("not enough storage") && about(&system).len() == 1);
        system.storage_available = 5_000_000;
        assert!(about(&system).is_empty());
        let mut fast = now.clone();
        let sqm = fast.packages.iter_mut().find(|p| p.name == "sqm").unwrap();
        sqm.sections[0].options[1] = section("", "", &[("download", "500000")]).options.remove(0);
        router.system = Some(system);
        assert!(about_software(&router, &fast)[0].contains("more than about 150 Mbit/s"));
    }

    #[test]
    fn says_who_can_connect_over_wireguard() {
        let (site, router) = (SiteSettings::default(), gateway());
        let peer = |name: &str, host: u8, key: &str| WireGuardPeer {
            name: name.into(),
            public_key: key.into(),
            address: format!("10.9.0.{host}"),
            ..Default::default()
        };
        let mut device = DeviceSettings {
            own_networks: vec![OwnNetwork {
                network: 0,
                interface: "VLAN30".into(),
            }],
            wireguard: Some(WireGuard {
                address: "10.9.0.1/24".into(),
                port: 51820,
                reaches_lan: true,
                peers: vec![peer("phone", 2, "a"), peer("laptop", 3, "b")],
                ..Default::default()
            }),
            ..Default::default()
        };
        let first = of(&site, &device, &router, &NEW);
        assert_eq!(
            first.summary,
            [
                "Sets up WireGuard on UDP port 51820",
                "Lets phone connect over WireGuard",
                "Lets laptop connect over WireGuard",
            ]
        );
        assert_eq!(first.warnings.len(), 2, "{first:?}");
        assert!(first.warnings[0].contains("reach the router itself on UDP 51820"));
        assert!(first.warnings[1].contains("then restarts"));
        let now = wanted(&site, &device, &router, &NEW);
        let settings = device.wireguard.as_mut().unwrap();
        settings.peers[0].public_key = "c".into();
        settings.peers.pop();
        let second = of(&site, &device, &router, &now);
        assert_eq!(
            second.summary,
            [
                "Changes the WireGuard tunnel with phone",
                "No longer lets laptop connect over WireGuard",
            ]
        );
        assert!(second.warnings.is_empty(), "{second:?}");
        device.wireguard = None;
        let third = of(&site, &device, &router, &now).summary;
        assert_eq!(third, ["Turns off WireGuard"]);
    }

    #[test]
    fn a_router_joins_a_site() {
        let (site, router) = (site(), access_point());
        let mut device = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        let first = of(&site, &device, &router, &NEW);
        assert_eq!(
            first.summary,
            [
                "Adds the Wi-Fi Home on 2.4 and 5 GHz",
                "Adds the Wi-Fi Guests on 2.4 GHz, in the network Visitors",
                "Adds the network Visitors on VLAN 50",
            ]
        );
        assert_eq!(first.warnings.len(), 1);
        assert!(first.warnings[0].contains("Home would be on the air twice"));
        assert_eq!(first.duplicates, ["IMPORT_KIND_WIFI Home"]);

        // Without the router's own.
        let off = ["default_radio0", "default_radio1", "things"];
        let off = off.map(|name| {
            edit(
                Action::Change,
                ("wireless", "wifi-iface"),
                name,
                &[("disabled", "1")],
            )
        });
        device.edits = off.into();
        let second = of(&site, &device, &router, &NEW);
        assert_eq!(
            second.summary,
            [
                "Replaces the router's own Wi-Fi Home with that of the site, on 2.4 and 5 GHz",
                "Adds the Wi-Fi Guests on 2.4 GHz, in the network Visitors",
                "Turns off the router's own Wi-Fi Things",
                "Adds the network Visitors on VLAN 50",
            ]
        );
        assert_eq!(second.warnings.len(), 1);
        assert!(second.warnings[0].contains("Home goes from WPA2 to WPA2/WPA3."));
        assert!(second.duplicates.is_empty());

        // Once it has that, only what is new counts.
        let now = wanted(&site, &device, &router, &NEW);
        assert!(of(&site, &device, &router, &now).summary.is_empty());
        let mut later = site.clone();
        later.wifi[0].ssid = "New Home".into();
        later.wifi[0].password = "battery staple".into();
        later.wifi[1].network = 0;
        later.wifi[1].bands = vec![Band::Band5g.into()];
        later.networks.clear();
        device.radios.push(Radio {
            name: "radio1".into(),
            channel: "6".into(),
            width: 40,
            ..Default::default()
        });
        let third = of(&later, &device, &router, &now);
        assert_eq!(
            third.summary,
            [
                "Renames the Wi-Fi Home to New Home",
                "Changes the password of the Wi-Fi New Home",
                "Adds the Wi-Fi Guests on 5 GHz",
                "Removes the Wi-Fi Guests from 2.4 GHz",
                "Removes the network on VLAN 50",
                "Sets the 2.4 GHz radio to channel 6 and a width of 40 MHz",
            ]
        );
        assert_eq!(third.warnings.len(), 2, "{:?}", third.warnings);
        let now_third = wanted(&later, &device, &router, &now);
        device.radios.clear();
        assert_eq!(
            of(&later, &device, &router, &now_third).summary,
            ["No longer sets the channel and width of the 2.4 GHz radio, which stays as it is"]
        );

        // Nothing for it anymore. That is not the same as going back.
        let fourth = of(&Default::default(), &Default::default(), &router, &now);
        assert_eq!(
            fourth.summary,
            [
                "Removes the Wi-Fi Home",
                "Removes the Wi-Fi Guests",
                "Removes the network on VLAN 50",
                "No longer manages the 5 GHz radio, which stays as it is",
                "No longer manages the 2.4 GHz radio, which stays as it is",
                "No longer manages the router's own Wi-Fi Home, which stays off",
                "No longer manages the router's own Wi-Fi Things, which stays off",
            ]
        );
    }

    #[test]
    fn says_if_there_is_little_room_for_tailscale() {
        let with = |storage, memory, status: TailscaleStatus| {
            room_for_tailscale(&Report {
                system: Some(System {
                    storage_total: 8_200_000,
                    storage_available: storage,
                    memory_available: memory,
                    ..Default::default()
                }),
                tailscale: Some(status),
                ..Default::default()
            })
        };
        let small = || TailscaleStatus {
            small: true,
            ..Default::default()
        };
        let in_memory = || TailscaleStatus {
            in_memory: true,
            ..small()
        };
        assert_eq!(with(6_800_000, 30_000_000, small()), None);
        let text = with(6_800_000, 20_000_000, small()).unwrap().unwrap_err();
        assert!(text.contains("27 MB") && text.contains("20 MB"), "{text}");
        let text = with(4_000_000, 43_000_000, in_memory()).unwrap().unwrap();
        assert!(text.contains("of the 43 MB"), "{text}");
        let text = with(4_000_000, 30_000_000, in_memory());
        let text = text.unwrap().unwrap_err();
        assert!(text.contains("33 MB") && text.contains("30 MB"), "{text}");
        let text = with(6_800_000, 43_000_000, Default::default());
        assert!(text.unwrap().unwrap_err().contains("newer version"));

        assert_eq!(with(30_000_000, 43_000_000, Default::default()), None);
        // It is there already, or the router is offline.
        let installed = TailscaleStatus {
            version: "1.92.3".into(),
            ..in_memory()
        };
        assert_eq!(with(6_800_000, 9_000_000, installed), None);
        assert_eq!(room_for_tailscale(&gateway()), None);
    }

    #[test]
    fn a_gateway_changes_its_own_config() {
        let mut router = gateway();
        let host = [("name", "tv"), ("ip", "10.1.30.20")];
        let host = section("host", "tv", &host);
        router.config[1].sections.push(host);
        let mut site = site();
        site.country = "DE".into();
        site.wifi.remove(1);
        let mut device = DeviceSettings {
            own_networks: vec![OwnNetwork {
                network: 0,
                interface: "VLAN20".into(),
            }],
            tailscale: Some(Tailscale {
                advertise_routes: vec!["10.1.20.0/24".into()],
                advertise_exit_node: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        device.edits = vec![
            edit(Action::Remove, ("dhcp", "host"), "tv", &[]),
            edit(
                Action::Change,
                ("network", "interface"),
                "VLAN20",
                &[("ipaddr", "10.1.20.2"), ("mtu", "1400")],
            ),
            edit(
                Action::Add,
                ("firewall", "rule"),
                "mgxPing",
                &[("src", "uplink"), ("target", "ACCEPT")],
            ),
            edit(
                Action::Change,
                ("dhcp", "dhcp"),
                "VLAN20",
                &[("ignore", "1")],
            ),
        ];
        for name in ["wifinet0", "wifinet1"] {
            let wifi = ("wireless", "wifi-iface");
            let off = edit(Action::Change, wifi, name, &[("disabled", "1")]);
            device.edits.push(off);
        }
        let first = of(&site, &device, &router, &NEW);
        assert_eq!(
            first.summary,
            [
                "Replaces the router's own Wi-Fi Home with that of the site, on 2.4 and 5 GHz",
                "Adds the network Visitors on VLAN 50 with the address 10.1.50.1/24",
                "Replaces the router's own fixed address of tv with that of the site",
                "Changes the country of Wi-Fi from CH to DE",
                "Turns off the address pool of VLAN20",
                "Adds the firewall rule Allow-Ping, which lets the internet reach the router itself \
                 on every TCP and UDP port",
                "Changes the network VLAN20: ipaddr 10.1.20.2 instead of 10.1.20.1, mtu 1400",
                "Sets up Tailscale, which makes 10.1.20.0/24 reachable from the tailnet, as an \
                 exit node",
            ]
        );
        // It was in another network.
        assert_eq!(first.warnings.len(), 3);
        assert!(first.warnings[1].contains("Home move from VLAN30 to the LAN"));
        // The rule says nothing about pings.
        assert!(first.warnings[2].contains("reach the router itself on every TCP"));

        let now = wanted(&site, &device, &router, &NEW);
        let replaced = render::replaced(&NEW, &now, &router);
        let (back, unknown) = history::with_own(NEW, vec![replaced], &router);
        assert!(unknown.is_empty(), "{unknown:?}");
        let before = render::before(&now, &back, &router);
        let undone = review(&site, &device, &router, &before, &back);
        assert_eq!(
            undone.summary,
            [
                "Replaces the site's Wi-Fi Home with the router's own",
                "Removes the network Visitors",
                "Replaces the site's fixed address of tv with that of the router",
                "Changes the country of Wi-Fi from DE to CH",
                "Turns on the address pool of VLAN20",
                "Removes the firewall rule Allow-Ping",
                "Changes the network VLAN20: ipaddr 10.1.20.1 instead of 10.1.20.2, no mtu",
                "Turns off Tailscale and leaves the tailnet",
            ]
        );
        assert_eq!(undone.warnings.len(), 1, "{:?}", undone.warnings);
        assert!(undone.warnings[0].contains("Home move from the LAN to VLAN30"));

        site.networks[0].address = "10.1.51.1/24".into();
        site.networks[0].reaches_lan = true;
        site.reservations.clear();
        device.tailscale = None;
        device.edits.truncate(3);
        let second = of(&site, &device, &router, &now);
        assert_eq!(
            second.summary,
            [
                "Changes the network Visitors: address 10.1.51.1/24 instead of 10.1.50.1/24, \
                 access to the LAN",
                "Removes the fixed address of tv",
                "No longer manages the address pool of VLAN20, which stays as it is",
                "No longer manages the router's own Wi-Fi Home, which stays off",
                "Turns off Tailscale and leaves the tailnet",
            ]
        );
    }

    #[test]
    fn says_what_https_means() {
        let router = |port: &[(&str, &str)], only: &str, https: Https| {
            let options = [port, &[(HTTPS_ONLY, only)]].concat();
            let mut luci = section("uhttpd", "main", &options);
            policy::redact("uhttpd", &mut luci);
            Report {
                config: vec![package("uhttpd", vec![luci])],
                https: https.into(),
                ..Default::default()
            }
        };
        let usual = |only, https| router(&[(HTTPS_PORT, "[::]:443")], only, https);
        let (mut site, device) = (SiteSettings::default(), DeviceSettings::default());
        let on = "Turns on HTTPS for the web interface LuCI, so browsers may warn about its \
                  certificate";
        // In the last case, the router was told to already, but has no certificate.
        for (only, https) in [("0", Https::On), ("0", Https::Off), ("1", Https::Off)] {
            let review = of(&site, &device, &usual(only, https), &NEW);
            assert_eq!(
                (review.summary, review.warnings.len()),
                (vec![on.into()], 0)
            );
        }
        let cannot = of(&site, &device, &usual("0", Https::Unsupported), &NEW);
        assert!(cannot.warnings[0].contains("luci-ssl"));

        let now = wanted(&site, &device, &usual("0", Https::On), &NEW);
        let same = of(&site, &device, &usual("1", Https::On), &now);
        assert_eq!(same.summary, [""; 0]);
        site.without_https = true;
        let off = of(&site, &device, &usual("1", Https::On), &now);
        assert_eq!(
            off.summary,
            ["Lets the web interface LuCI open without HTTPS"]
        );
        assert_eq!(off.warnings, [""; 0]);

        // Only an admin can want it for a router that has no port left for it.
        let edit = Edit {
            action: Action::Change.into(),
            package: "uhttpd".into(),
            r#type: "uhttpd".into(),
            name: "main".into(),
            options: section("", "", &[(HTTPS_ONLY, "1")]).options,
            ..Default::default()
        };
        let device = DeviceSettings {
            edits: vec![edit],
            ..Default::default()
        };
        let useless = of(&site, &device, &router(&[], "0", Https::Off), &NEW);
        assert!(useless.warnings[0].contains("listen_https"));
        let useless = of(&site, &device, &usual("0", Https::PortTaken), &NEW);
        assert!(useless.warnings[0].contains("Another program"));
    }

    #[test]
    fn a_radio_that_comes_on_is_said() {
        let mut router = access_point();
        let off = section("", "", &[("disabled", "1")]).options.remove(0);
        router.radios[0].options.push(off);
        let open = &mut router.other_wifi[0].options;
        open[2] = section("", "", &[("ssid", "OpenWrt")]).options.remove(0);
        open[3] = section("", "", &[("encryption", "none")]).options.remove(0);
        let mut site = site();
        site.wifi.remove(1);
        let device = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        assert_eq!(
            of(&site, &device, &router, &NEW).summary,
            [
                "Adds the Wi-Fi Home on 2.4 and 5 GHz",
                "Keeps the router's own Wi-Fi OpenWrt off the air",
                "Adds the network Visitors on VLAN 50",
                "Turns on the 5 GHz radio",
            ]
        );
        // Even what has no words of its own does not go unnoticed.
        let odd = |value| Apply {
            packages: vec![Package {
                name: "firewall".into(),
                sections: vec![section("zone", "mgq", &[("mtu_fix", value)])],
            }],
            ..Default::default()
        };
        let review = review(&site, &device, &router, &odd("0"), &odd("1"));
        assert_eq!(
            review.summary,
            ["Changes the firewall zone mgq: mtu_fix 1 instead of 0"]
        );
    }

    /// An edit of what the default config has, found by its name.
    fn patch(router: &Report, name: &str, options: &[(&str, &str)]) -> Edit {
        let mut sections = router.config.iter().flat_map(|p| &p.sections);
        let own = sections.find(|s| scalar(s, "name") == name).unwrap();
        Edit {
            origin: crate::edits::reference(own),
            label: name.into(),
            ..edit(
                Action::Change,
                ("firewall", &own.r#type),
                &format!("mgx{}", name.to_lowercase().replace('-', "")),
                options,
            )
        }
    }

    #[test]
    fn says_what_a_firewall_change_opens() {
        let router = defaults();
        let of = |edits: Vec<Edit>| {
            let device = DeviceSettings {
                edits,
                ..Default::default()
            };
            of(&Default::default(), &device, &router, &NEW)
        };
        let add = |kind, options: &[(&str, &str)]| {
            edit(Action::Add, ("firewall", kind), "mgxWeb", options)
        };
        let forward = [
            ("src", "wan"),
            ("dest", "lan"),
            ("proto", "tcp"),
            ("src_dport", "443"),
            ("dest_ip", "192.168.1.20"),
            ("target", "DNAT"),
        ];
        let review = of(vec![add("redirect", &forward)]);
        assert_eq!(
            review.summary,
            [
                "Adds the port forward Allow-Web, which lets the internet reach 192.168.1.20 on \
                 TCP 443"
            ]
        );
        // That is what a port forward is for.
        assert!(review.warnings.is_empty(), "{:?}", review.warnings);

        // The router itself.
        let ssh = [
            ("src", "wan"),
            ("proto", "tcp"),
            ("dest_port", "22"),
            ("target", "ACCEPT"),
        ];
        let review = of(vec![add("rule", &ssh)]);
        let opens = "lets the internet reach the router itself on TCP 22, usually SSH";
        assert_eq!(
            review.summary,
            [format!("Adds the firewall rule Allow-Web, which {opens}")]
        );
        assert_eq!(review.warnings, [opens.replacen("lets", "Lets", 1) + "."]);

        let review = of(vec![patch(&router, "wan", &[("input", "ACCEPT")])]);
        assert_eq!(
            review.summary,
            ["Changes the firewall zone wan: input ACCEPT instead of REJECT"]
        );
        assert_eq!(
            review.warnings,
            ["Lets the internet reach everything on the router itself."]
        );
        // Less than before is nothing to warn about.
        let review = of(vec![patch(&router, "wan", &[("input", "DROP")])]);
        assert!(review.warnings.is_empty(), "{:?}", review.warnings);

        // Guests on the LAN.
        let zone = [
            ("name", "guest"),
            ("network", "guest"),
            ("input", "REJECT"),
            ("output", "ACCEPT"),
            ("forward", "REJECT"),
        ];
        let guests = edit(Action::Add, ("firewall", "zone"), "mgxguest", &zone);
        let review = of(vec![guests.clone()]);
        assert!(review.warnings.is_empty(), "{:?}", review.warnings);
        let lan = [("src", "guest"), ("dest", "lan")];
        let review = of(vec![guests, add("forwarding", &lan)]);
        assert_eq!(
            review.warnings,
            ["Devices in the network guest can reach everything on the LAN."]
        );
    }

    #[test]
    fn says_who_reaches_whom() {
        let router = defaults();
        let mut site = site();
        site.wifi.clear();
        site.reservations.clear();
        let device = DeviceSettings::default();
        let open = wanted(&site, &device, &router, &NEW);
        site.networks[0].without_internet = true;
        site.networks[0].reached_from_lan = true;
        let first = of(&site, &device, &router, &NEW);
        assert_eq!(
            first.summary,
            [
                "Adds the network Visitors on VLAN 50 with the address 10.1.50.1/24, without \
                 access to the internet, with access from the LAN"
            ]
        );
        let later = of(&site, &device, &router, &open);
        assert_eq!(
            later.summary,
            ["Changes the network Visitors: no access to the internet, access from the LAN"]
        );
        // The LAN reaches the network, and not the other way around.
        assert!(first.warnings.is_empty() && later.warnings.is_empty());
        let closed = wanted(&site, &device, &router, &open);
        site.networks[0] = Network {
            without_internet: false,
            reached_from_lan: false,
            ..site.networks[0].clone()
        };
        assert_eq!(
            of(&site, &device, &router, &closed).summary,
            ["Changes the network Visitors: access to the internet, no access from the LAN"]
        );
    }

    #[test]
    fn says_what_ipv6_means() {
        let router = defaults();
        let mut site = site();
        let mut device = DeviceSettings::default();
        let before = wanted(&site, &device, &router, &NEW);
        site.networks[0].ipv6 = true;
        let review = of(&site, &device, &router, &before);
        assert_eq!(review.summary, ["Changes the network Visitors: IPv6"]);
        assert!(review.warnings.is_empty(), "{:?}", review.warnings);

        // OpenWrt goes by name if the size is the same.
        let option = [("proto", "static"), ("ip6assign", "64")];
        let mut office = edit(Action::Add, ("network", "interface"), "office", &option);
        device.edits.push(office.clone());
        let warnings = of(&site, &device, &router, &before).warnings;
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("IPv6 addresses of office change")),
            "{warnings:?}"
        );
        office.name = "attic".into();
        device.edits = vec![office];
        assert!(of(&site, &device, &router, &before).warnings.is_empty());
    }

    #[test]
    fn says_what_a_dns_service_means() {
        let router = defaults();
        let mut site = site();
        let device = DeviceSettings::default();
        let before = wanted(&site, &device, &router, &NEW);
        site.networks[0].dns = vec!["9.9.9.9".into(), "149.112.112.112".into()];
        let review = of(&site, &device, &router, &before);
        assert_eq!(
            review.summary,
            ["Changes the network Visitors: the DNS service 9.9.9.9 and 149.112.112.112"]
        );
        assert!(review.warnings.is_empty(), "{:?}", review.warnings);
        site.networks[0].dns_for_all = true;
        let before = wanted(&site, &device, &router, &before);
        site.networks[0].dns.clear();
        site.networks[0].dns_for_all = false;
        assert_eq!(
            of(&site, &device, &router, &before).summary,
            ["Changes the network Visitors: DNS from the router"]
        );
        site.networks[0].dns = vec!["9.9.9.9".into()];
        site.networks[0].dns_for_all = true;
        let review = of(&site, &device, &router, &NEW);
        assert!(review.warnings.iter().any(|w| w.contains("Private DNS")));
        assert!(review.summary.iter().any(|l| {
            l.ends_with("10.1.50.1/24, with the DNS service 9.9.9.9 for all devices")
        }));
    }

    #[test]
    fn says_which_ports_move() {
        let mut router = defaults();
        let bridge = &mut router.config[0].sections[0];
        *bridge = section(
            "device",
            "",
            &[
                ("name", "br-lan"),
                ("type", "bridge"),
                ("ports", "lan1 lan2"),
            ],
        );
        let site = site();
        let mut device = DeviceSettings::default();
        let before = wanted(&site, &device, &router, &NEW);
        device.ports = vec![Port {
            name: "lan2".into(),
            network: 3,
        }];
        assert_eq!(
            of(&site, &device, &router, &before).summary,
            [
                "Changes the network Visitors: port lan2",
                "Changes the device br-lan: ports lan1 instead of lan1 lan2"
            ]
        );
    }

    #[test]
    fn a_network_of_the_site_that_reaches_the_lan_is_a_warning() {
        let router = defaults();
        let mut site = site();
        site.wifi.clear();
        let device = DeviceSettings::default();
        let first = of(&site, &device, &router, &NEW);
        assert!(first.warnings.is_empty(), "{:?}", first.warnings);
        let now = wanted(&site, &device, &router, &NEW);
        site.networks[0].reaches_lan = true;
        assert_eq!(
            of(&site, &device, &router, &now).warnings,
            ["Devices in the network Visitors can reach everything on the LAN."]
        );
        // It is so already.
        let now = wanted(&site, &device, &router, &NEW);
        site.networks[0].address = "10.1.51.1/24".into();
        let later = of(&site, &device, &router, &now);
        assert!(later.warnings.is_empty(), "{:?}", later.warnings);
    }

    #[test]
    fn warns_about_channels() {
        let mut site = site();
        site.country = "CH".into();
        site.wifi[0].ssid = "Other".into();
        let mut router = access_point();
        router.radio_channels = vec![RadioChannels {
            radio: "radio0".into(),
            country: "CH".into(),
            channels: (36..=64).step_by(4).chain((100..=140).step_by(4)).collect(),
            radar: (52..=64).step_by(4).chain((100..=140).step_by(4)).collect(),
            ..Default::default()
        }];
        let warnings = |router: &Report, channel: &str, disabled| {
            let radio = Radio {
                name: "radio0".into(),
                channel: channel.into(),
                disabled,
                ..Default::default()
            };
            let device = DeviceSettings {
                radios: vec![radio],
                access_point: true,
                ..Default::default()
            };
            let before = DeviceSettings {
                radios: vec![],
                ..device.clone()
            };
            let now = wanted(&site, &before, router, &NEW);
            of(&site, &device, router, &now).warnings
        };
        assert!(warnings(&router, "40", false).is_empty());
        assert!(warnings(&router, "auto", false).is_empty());
        let radar = warnings(&router, "52", false);
        assert!(radar[0].contains("has to listen for radar"), "{radar:?}");
        let forbidden = warnings(&router, "149", false);
        assert_eq!(
            forbidden,
            ["The 5 GHz radio may not use channel 149 in CH, so its Wi-Fi would stay off."]
        );
        assert!(warnings(&router, "149", true).is_empty());
        // As it is still set up for another country.
        router.radio_channels[0].country = "00".into();
        assert!(warnings(&router, "149", false).is_empty());
    }
}
