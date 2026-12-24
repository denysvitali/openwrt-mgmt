//! Changes to the router's own config: its LAN, its firewall and so on.
//!
//! An edit names a section and the options to change, and leaves the rest to
//! the router. Sections without a name are found by what is in them, and get a
//! name starting with `mgx` once they are changed.

use crate::own::is_from_site;
use crate::render::{self, Output, Subnet, scalar, values};
use crate::{hex, random};
use openwrt_mgmt_proto::policy;
use openwrt_mgmt_proto::settings::{Action, DeviceSettings, Edit};
use openwrt_mgmt_proto::v1::{Package, Report, Section, Tailscale, option::Value};
use ring::digest;
use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr};

type Result<T> = std::result::Result<T, String>;

const MAX_EDITS: usize = 200;
const PREFIX: &str = "mgx";

/// What the router has in a package, as far as it reports it.
pub fn sections<'a>(router: &'a Report, package: &str) -> impl Iterator<Item = &'a Section> {
    let wireless = package == "wireless";
    let config = router.config.iter().filter(move |p| p.name == package);
    let wifi = router.radios.iter().chain(&router.other_wifi);
    config
        .flat_map(|p| &p.sections)
        .chain(wifi.filter(move |_| wireless))
        .collect::<Vec<_>>()
        .into_iter()
}

/// What the router has itself in a package once the edits are applied.
pub fn applied(device: &DeviceSettings, router: &Report, package: &str) -> Vec<Section> {
    let own = sections(router, package).filter(|s| !is_from_site(&s.name));
    let mut own: Vec<Section> = own.cloned().collect();
    for edit in device.edits.iter().filter(|e| e.package == package) {
        let named = own.iter().position(|s| s.name == edit.name);
        let found = named.or_else(|| own.iter().position(|s| is_about(edit, s)));
        let i = match (edit.action(), found) {
            (Action::Remove, Some(i)) => {
                own.remove(i);
                continue;
            }
            (Action::Add, None) => {
                own.push(Section {
                    r#type: edit.r#type.clone(),
                    name: edit.name.clone(),
                    ..Default::default()
                });
                own.len() - 1
            }
            (Action::Add | Action::Change, Some(i)) => i,
            _ => continue,
        };
        for option in &edit.options {
            own[i].options.retain(|o| o.name != option.name);
            if option.value.is_some() {
                own[i].options.push(option.clone());
            }
        }
    }
    own
}

/// Identifies a section by what the portal may know about it. The router's own
/// fingerprint includes passwords, so it would allow to guess them.
pub fn reference(section: &Section) -> Vec<u8> {
    let mut text = section.r#type.clone();
    for option in &section.options {
        text += &format!("\n{} {:?}", option.name, option.value);
    }
    let hash = digest::digest(&digest::SHA256, text.as_bytes());
    hash.as_ref().into()
}

pub fn is_about(edit: &Edit, section: &Section) -> bool {
    if section.name.is_empty() {
        edit.r#type == section.r#type && edit.origin == reference(section)
    } else {
        edit.name == section.name
    }
}

/// Whether an admin decided about this section.
pub fn has(device: &DeviceSettings, package: &str, section: &Section) -> bool {
    let mut edits = device.edits.iter().filter(|e| e.package == package);
    edits.any(|e| is_about(e, section))
}

/// Checks edits from the portal, names their sections and fills in the
/// passwords the portal does not know.
pub fn check(settings: &mut DeviceSettings, old: &DeviceSettings) -> Result<()> {
    if settings.edits.len() > MAX_EDITS {
        return Err(format!("At most {MAX_EDITS} changes to one router"));
    }
    let (mut names, mut origins) = (BTreeSet::new(), BTreeSet::new());
    for edit in &mut settings.edits {
        let known = |e: &&Edit| e.package == edit.package && e.name == edit.name;
        let known = old.edits.iter().find(known).filter(|e| !e.name.is_empty());
        check_edit(edit, known)?;
        let package = edit.package.clone();
        if !names.insert((package.clone(), edit.name.clone()))
            || !edit.origin.is_empty() && !origins.insert((package, edit.origin.clone()))
        {
            return Err("The same section was changed twice, reload the page".into());
        }
    }
    (settings.edits).retain(|e| e.action() != Action::Change || !e.options.is_empty());
    if let Some(tailscale) = &mut settings.tailscale {
        check_tailscale(tailscale, old.tailscale.as_ref())?;
    }
    Ok(())
}

pub fn check_tailscale(new: &mut Tailscale, old: Option<&Tailscale>) -> Result<()> {
    if new.auth_key.is_empty() {
        new.auth_key = old.map(|o| o.auth_key.clone()).unwrap_or_default();
    }
    policy::check_tailscale(new)?;
    for route in &new.advertise_routes {
        let (address, prefix) = route.split_once('/').unwrap_or_default();
        let prefix: u32 = prefix.parse().unwrap_or_default();
        let rest = match address.parse() {
            Ok(IpAddr::V4(a)) => a.to_bits().checked_shl(prefix).unwrap_or(0) != 0,
            Ok(IpAddr::V6(a)) => a.to_bits().checked_shl(prefix).unwrap_or(0) != 0,
            Err(_) => true,
        };
        if rest {
            return Err(format!(
                "{route} is not a network. The first one with an address like 192.168.1.1 is 192.168.1.0/24"
            ));
        }
        if prefix == 0 {
            return Err("To offer the whole internet, make the router an exit node".into());
        }
    }
    Ok(())
}

fn check_edit(edit: &mut Edit, old: Option<&Edit>) -> Result<()> {
    let action = edit.action();
    let mut allowed = policy::allowed(&edit.package, &edit.r#type)
        .filter(|_| action != Action::Unspecified)
        .ok_or("This part of the config cannot be changed here")?;
    // The rest of it belongs to the site.
    if edit.package == "wireless" {
        if edit.r#type != "wifi-iface" || action != Action::Change {
            return Err("Change Wi-Fi in the settings of the site".into());
        }
        allowed = &["disabled"];
    }
    if edit.r#type == policy::WIREGUARD_PEER {
        return Err("Change WireGuard in its own settings".into());
    }
    let interface = edit.r#type == "interface";
    if edit.name.is_empty() {
        if interface && action == Action::Add {
            return Err("A network needs a name".into());
        }
        if action != Action::Add && edit.origin.len() != 32 {
            return Err("It is not clear which section to change, reload the page".into());
        }
        edit.name = format!("{PREFIX}{}", hex(&random::<4>()));
    } else if old.is_none() {
        let lower = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
        let good = policy::is_section_name(&edit.name) && edit.name.len() <= 64;
        // Linux limits the names of devices, which are made from this.
        let short = edit.name.len() <= 11 && edit.name.bytes().all(lower);
        if !good || interface && action == Action::Add && !short {
            return Err("A network's name has up to 11 small letters, digits and _".into());
        }
        let reserved = edit.name.starts_with(PREFIX) && action == Action::Add;
        if is_from_site(&edit.name) || reserved {
            return Err("This comes from the site, change it there".into());
        }
    }
    edit.label = crate::device::clean(&edit.label);
    if action == Action::Remove {
        edit.options.clear();
        return Ok(());
    }

    for option in &mut edit.options {
        if option.hidden && option.value.is_none() {
            let old = old.and_then(|e| e.options.iter().find(|o| o.name == option.name));
            option.value = old.and_then(|o| o.value.clone());
        } else if option.value.is_none() && action == Action::Add {
            return Err(format!("{} needs a value", option.name));
        }
    }
    // Nobody changed a password that is only on the router.
    (edit.options).retain(|o| !o.hidden || o.value.is_some());
    let mut names = BTreeSet::new();
    for option in &mut edit.options {
        option.hidden = false;
        let name = option.name.as_str();
        if !allowed.contains(&name) || !names.insert(name) {
            return Err(format!("The option {name} cannot be changed here"));
        }
        let values = match &option.value {
            Some(Value::Scalar(value)) => std::slice::from_ref(value),
            Some(Value::List(list)) if (1..=64).contains(&list.values.len()) => &list.values,
            Some(Value::List(_)) => return Err(format!("{name} needs 1 to 64 values")),
            None => continue,
        };
        for value in values {
            if !is_valid(&edit.r#type, name, value) {
                return Err(match policy::is_secret(name) {
                    true => format!("The {name} is not valid"),
                    false => format!("\"{value}\" is not a valid value for {name}"),
                });
            }
        }
    }
    let has = |name: &str| {
        edit.options
            .iter()
            .any(|o| o.name == name && o.value.is_some())
    };
    if action == Action::Add {
        let needed: &[&str] = match edit.r#type.as_str() {
            "interface" => &["proto"],
            "zone" => &["name", "input", "output", "forward"],
            "forwarding" => &["src", "dest"],
            "rule" => &["src", "target"],
            "redirect" => &["src", "target"],
            "host" => &["mac", "ip"],
            "domain" => &["name", "ip"],
            "route" | "route6" => &["interface", "target"],
            "queue" => &policy::QUEUE_NEEDS,
            _ => &[],
        };
        if let Some(name) = needed.iter().find(|n| !has(n)) {
            return Err(format!("{name} needs a value"));
        }
    }
    Ok(())
}

/// Wrong values rarely cause an error on the router. It just does not do what
/// the admin wants, or takes down a service.
fn is_valid(kind: &str, option: &str, value: &str) -> bool {
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return false;
    }
    let number = |max: u32| {
        value.bytes().all(|b| b.is_ascii_digit()) && value.parse().is_ok_and(|n: u32| n <= max)
    };
    let word = |extra: &str| {
        let good = |c: char| c.is_ascii_alphanumeric() || extra.contains(c);
        value.chars().all(good)
    };
    let ip = |text: &str| text.parse::<IpAddr>().is_ok();
    // Firewall rules can say what they do not match.
    let each = |check: &dyn Fn(&str) -> bool| {
        let mut parts = value.split_whitespace().peekable();
        parts.peek().is_some() && parts.all(|p| check(p.strip_prefix('!').unwrap_or(p)))
    };
    let port = |text: &str| {
        let (first, last) = text.split_once(['-', ':']).unwrap_or((text, text));
        let parse = |t: &str| t.parse::<u16>().ok().filter(|_| !t.starts_with('+'));
        matches!((parse(first), parse(last)), (Some(a), Some(b)) if 0 < a && a <= b)
    };
    match (kind, option) {
        ("queue", _) => policy::is_valid_queue(option, value),
        (
            _,
            "enabled" | "disabled" | "masq" | "masq6" | "mtu_fix" | "syn_flood"
            | "synflood_protect" | "drop_invalid" | "flow_offloading" | "flow_offloading_hw"
            | "ignore" | "force" | "dynamicdhcp" | "peerdns" | "defaultroute" | "delegate" | "auto"
            | "force_link" | "reflection" | "enable_server" | "use_dhcp" | "noresolv"
            | "domainneeded" | "boguspriv" | "expandhosts" | "authoritative" | "localservice"
            | "rebind_protection" | "rebind_localhost" | "nonegcache" | "strictorder"
            | "allservers" | "filter_aaaa" | "stp" | "igmp_snooping" | "bridge_empty"
            | "redirect_https",
        ) => ["0", "1"].contains(&value),
        ("zone" | "defaults", "input" | "output" | "forward") => {
            ["ACCEPT", "REJECT", "DROP"].contains(&value)
        }
        ("rule", "target") => ["ACCEPT", "REJECT", "DROP"].contains(&value),
        ("rule", "start_time" | "stop_time") => {
            let mut parts = value.splitn(3, ':').zip([24, 60, 60]);
            word(":") && parts.all(|(part, max)| part.parse().is_ok_and(|n: u32| n < max))
        }
        ("rule", "weekdays") => each(&|day| render::DAYS.contains(&day)),
        ("redirect", "target") => value == "DNAT",
        ("route" | "route6", "target") => ip(value) || policy::is_network(value),
        (_, "family") => ["any", "ipv4", "ipv6"].contains(&value),
        ("interface", "proto") => ["static", "dhcp", "dhcpv6", "pppoe", "none"].contains(&value),
        ("interface", "ipaddr") => {
            value.parse::<Ipv4Addr>().is_ok() || Subnet::parse(value).is_some()
        }
        ("interface", "ip6addr") => ip(value) || policy::is_network(value),
        ("interface", "dns") => ip(value),
        ("interface", "listen_port") => port(value),
        ("interface", "addresses") => ip(value) || policy::is_network(value),
        (_, "gateway" | "ip6gw" | "ip") => ip(value),
        (_, "netmask") => value
            .parse::<Ipv4Addr>()
            .is_ok_and(|m| m.to_bits().leading_ones() == m.to_bits().count_ones()),
        (_, "src_ip" | "dest_ip" | "src_dip") => each(&|p| ip(p) || policy::is_network(p)),
        (_, "src_port" | "src_dport" | "dest_port") => each(&port),
        (_, "mac" | "src_mac" | "macaddr") => each(&|p| render::mac(p).is_some()),
        (_, "mtu") => number(9216) && value.parse().is_ok_and(|n: u32| n >= 576),
        ("dhcp", "start" | "limit") => number(1 << 24),
        (_, "metric" | "cachesize" | "log_size") => number(1 << 24),
        (_, "leasetime") => {
            let digits = value.trim_end_matches(['m', 'h', 'd', 'w']);
            value == "infinite"
                || !digits.is_empty()
                    && value.len() - digits.len() <= 1
                    && digits.bytes().all(|b| b.is_ascii_digit())
        }
        ("system", "hostname") => value.len() <= 63 && word("-") && !value.starts_with('-'),
        ("zone", "name") => value.len() <= 11 && word("-_"),
        ("host" | "domain", "name") => word("-._"),
        ("timeserver" | "dnsmasq", "server") => word("-._:/#@%"),
        ("dnsmasq", _) => word("-._/"),
        ("system", "timezone") => word("<>+-,./:"),
        ("system", "zonename") => word("_/+- ") && !value.contains(".."),
        _ => true,
    }
}

/// Adds the edits to what the router should have.
pub fn render(
    out: &mut Output,
    device: &DeviceSettings,
    router: &Report,
    owned: &[Package],
) -> Result<()> {
    for edit in &device.edits {
        let label = match edit.label.as_str() {
            "" => &edit.name,
            label => label,
        };
        let had = (owned.iter().filter(|p| p.name == edit.package))
            .flat_map(|p| &p.sections)
            .any(|s| s.name == edit.name);
        let all = || sections(router, &edit.package);
        let named = all().find(|s| s.name == edit.name);
        let mut section = Section {
            r#type: edit.r#type.clone(),
            name: edit.name.clone(),
            options: edit.options.clone(),
            ..Default::default()
        };
        if edit.action() == Action::Add {
            if named.is_some() && !had {
                return Err(format!("This router already has \"{label}\""));
            }
        } else {
            let unnamed = || all().find(|s| s.name.is_empty() && is_about(edit, s));
            let found = named.or_else(unnamed);
            section.remove = edit.action() == Action::Remove;
            section.patch = !section.remove;
            section.fingerprint = found.map(|s| s.fingerprint.clone()).unwrap_or_default();
            if found.is_none() && section.patch && !had {
                return Err(format!(
                    "\"{label}\" was removed or edited on the router since you changed it here. \
                     Undo the change and make it again."
                ));
            }
        }
        out.push(&edit.package, section);
    }
    Ok(())
}

/// What the portal calls sections that got their name here, by package and name.
pub fn labels(device: &DeviceSettings) -> HashMap<String, String> {
    let edits = device.edits.iter();
    edits
        .filter(|e| e.name.starts_with(PREFIX) && !e.label.is_empty())
        .map(|e| (format!("{}.{}", e.package, e.name), e.label.clone()))
        .collect()
}

/// The IPv4 addresses of an interface, with the size of its network.
pub fn addresses(interface: &Section) -> Vec<String> {
    let mask: Option<Ipv4Addr> = scalar(interface, "netmask").parse().ok();
    let addresses = values(interface, "ipaddr").into_iter();
    addresses
        .filter_map(|address| match address.contains('/') {
            true => Some(address.into()),
            false => Some(format!("{address}/{}", mask?.to_bits().count_ones())),
        })
        .collect()
}

/// Older agents ignore `patch` and would replace whole sections, or do
/// something else entirely.
pub fn needs_new_agent(packages: &[Package], tailscale: Option<&Tailscale>) -> bool {
    let mut sections = packages.iter().flat_map(|p| &p.sections);
    tailscale.is_some() || sections.any(|s| s.patch || s.remove)
}

/// Takes out what the portal must not get back.
pub fn hide_secrets(settings: &mut DeviceSettings) {
    let options = settings.edits.iter_mut().flat_map(|e| &mut e.options);
    for option in options.filter(|o| policy::is_secret(&o.name)) {
        option.value = None;
        option.hidden = true;
    }
    if let Some(tailscale) = &mut settings.tailscale {
        tailscale.auth_key.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::v1::{Apply, Option as UciOption};

    fn option(name: &str, value: Option<&str>) -> UciOption {
        UciOption {
            name: name.into(),
            value: value.map(|v| Value::Scalar(v.into())),
            ..Default::default()
        }
    }

    fn router() -> Report {
        let section = |kind: &str, name: &str, options: &[(&str, &str)]| Section {
            r#type: kind.into(),
            name: name.into(),
            fingerprint: vec![7; 32],
            options: options.iter().map(|(k, v)| option(k, Some(v))).collect(),
            ..Default::default()
        };
        let package = |name: &str, sections| Package {
            name: name.into(),
            sections,
        };
        Report {
            lan_device: "br-lan".into(),
            lan_address: "192.168.1.1/24".into(),
            config: vec![
                package(
                    "network",
                    vec![section("interface", "lan", &[("ipaddr", "192.168.1.1/24")])],
                ),
                package(
                    "firewall",
                    vec![section(
                        "rule",
                        "",
                        &[("name", "Allow-Ping"), ("target", "ACCEPT")],
                    )],
                ),
            ],
            ..Default::default()
        }
    }

    fn edit(action: Action, kind: (&str, &str), name: &str, options: Vec<UciOption>) -> Edit {
        Edit {
            action: action.into(),
            package: kind.0.into(),
            r#type: kind.1.into(),
            name: name.into(),
            options,
            ..Default::default()
        }
    }

    fn checked(edits: Vec<Edit>) -> Result<DeviceSettings> {
        let mut settings = DeviceSettings {
            edits,
            ..Default::default()
        };
        check(&mut settings, &Default::default()).map(|()| settings)
    }

    const LAN: (&str, &str) = ("network", "interface");
    const RULE: (&str, &str) = ("firewall", "rule");

    #[test]
    fn edits_become_patches() {
        let router = router();
        let ping = &router.config[1].sections[0];
        let mut drop_ping = edit(
            Action::Change,
            RULE,
            "",
            vec![option("target", Some("DROP"))],
        );
        drop_ping.origin = reference(ping);
        let settings = checked(vec![
            edit(
                Action::Change,
                LAN,
                "lan",
                vec![option("ipaddr", Some("10.1.0.1/24")), option("dns", None)],
            ),
            drop_ping,
        ])
        .unwrap();
        let network = applied(&settings, &router, "network");
        assert_eq!(addresses(&network[0]), ["10.1.0.1/24"]);
        let render = |router: &Report, owned: &[Package]| {
            render::render(&Default::default(), &settings, router, owned, 1)
        };
        let packages = render(&router, &[]).unwrap();
        let config = |packages: &[Package]| Apply {
            packages: packages.into(),
            ..Default::default()
        };
        assert!(needs_new_agent(&packages, None));
        let rule = &packages[0].sections[0];
        assert!(rule.patch && rule.name.starts_with("mgx") && rule.fingerprint == [7; 32]);

        // The diff compares with what the router has, and leaves out the rest.
        let wanted = config(&packages);
        let before = render::before(&Default::default(), &wanted, &router);
        let lines: Vec<String> = render::diff(&before, &wanted)
            .into_iter()
            .map(|(added, text)| format!("{}{text}", if added { "+" } else { "-" }))
            .collect();
        assert_eq!(
            lines,
            [
                format!("-firewall.{}.target='ACCEPT'", rule.name),
                format!("+firewall.{}.target='DROP'", rule.name),
                "-network.lan.ipaddr='192.168.1.1/24'".into(),
                "+network.lan.ipaddr='10.1.0.1/24'".into(),
            ]
        );

        // Once applied, the rule has a name and other content. Nothing changes.
        let mut now = router.clone();
        let own = &mut now.config[1].sections[0];
        own.name = rule.name.clone();
        own.options[1] = option("target", Some("DROP"));
        let again = render(&now, &packages).unwrap();
        assert_eq!(render::diff(&wanted, &config(&again)), []);

        // Edited on the router before that: the admin has to look again.
        let mut other = router.clone();
        other.config[1].sections[0].options[1] = option("target", Some("REJECT"));
        assert!(
            render(&other, &[])
                .unwrap_err()
                .contains("since you changed it")
        );
    }

    #[test]
    fn removals_stay_the_same_once_applied() {
        let router = router();
        let mut removal = edit(Action::Remove, RULE, "", vec![]);
        removal.origin = reference(&router.config[1].sections[0]);
        let settings = checked(vec![removal]).unwrap();
        let render = |router: &Report| {
            render::render(&Default::default(), &settings, router, &[], 1).unwrap()
        };
        let first = render(&router);
        assert!(first[0].sections[0].remove);
        let mut now = router.clone();
        now.config[1].sections.clear();
        let config = |packages| Apply {
            packages,
            ..Default::default()
        };
        assert_eq!(render::diff(&config(first), &config(render(&now))), []);
    }

    #[test]
    fn refuses_what_cannot_work() {
        let change = |kind, name: &str, options: &[(&str, &str)]| {
            let options = options.iter().map(|(k, v)| option(k, Some(v))).collect();
            checked(vec![edit(Action::Change, kind, name, options)])
        };
        for (kind, name, options) in [
            (LAN, "lan", ("ipaddr", "192.168.1.300")),
            (LAN, "lan", ("proto", "wireguard")),
            (LAN, "lan", ("pppd_options", "x")),
            (LAN, "mg3", ("mtu", "1400")),
            (LAN, "a'b", ("mtu", "1400")),
            (RULE, "", ("target", "DROP")),
            (RULE, "x", ("dest_port", "80-22")),
            (RULE, "x", ("dest_port", "0")),
            (RULE, "x", ("target", "ACCEPT\n")),
            (("firewall", "include"), "x", ("path", "/tmp/x")),
            (("system", "system"), "x", ("hostname", "-x")),
            (("wireless", "wifi-iface"), "x", ("ssid", "x")),
            (("wireless", "wifi-device"), "radio0", ("disabled", "1")),
        ] {
            assert!(
                change(kind, name, &[options]).is_err(),
                "{name} {options:?}"
            );
        }
        for (kind, name, options) in [
            (LAN, "lan", ("ipaddr", "10.0.0.1/8")),
            (RULE, "x", ("dest_port", "22 80-90")),
            (RULE, "x", ("src_ip", "!10.0.0.0/8")),
            (("dhcp", "dhcp"), "lan", ("leasetime", "12h")),
            (
                ("dhcp", "dnsmasq"),
                "x",
                ("server", "/lan.example/10.0.0.1#53"),
            ),
            (
                ("system", "system"),
                "x",
                ("timezone", "CET-1CEST,M3.5.0,M10.5.0/3"),
            ),
            (
                ("wireless", "wifi-iface"),
                "default_radio0",
                ("disabled", "1"),
            ),
        ] {
            let result = change(kind, name, &[options]);
            assert!(result.is_ok(), "{options:?} {result:?}");
        }
        let shape = |speed| {
            let options = [
                ("interface", "eth0.2"),
                ("download", speed),
                ("upload", "900"),
                ("script", "piece_of_cake.qos"),
            ];
            let options = options.map(|(k, v)| option(k, Some(v))).into();
            checked(vec![edit(Action::Add, ("sqm", "queue"), "", options)])
        };
        assert!(shape("50000").is_ok() && shape("50").is_err());
        let twice = edit(
            Action::Change,
            LAN,
            "lan",
            vec![option("mtu", Some("1400"))],
        );
        assert!(checked(vec![twice.clone(), twice]).is_err());
        let add = |name: &str| {
            let options = vec![option("proto", Some("none"))];
            checked(vec![edit(Action::Add, LAN, name, options)])
        };
        assert!(add("iot").is_ok());
        assert!(add("").is_err() && add("far_too_long_name").is_err());
        // Taken already.
        let settings = add("lan").unwrap();
        assert!(render::render(&Default::default(), &settings, &router(), &[], 1).is_err());
    }

    #[test]
    fn passwords_are_kept_and_hidden() {
        let password = |value: Option<&str>| {
            let options = vec![UciOption {
                hidden: value.is_none(),
                ..option("password", value)
            }];
            edit(Action::Change, LAN, "wan", options)
        };
        let old = checked(vec![password(Some("secret"))]).unwrap();
        let mut shown = old.clone();
        hide_secrets(&mut shown);
        assert!(!format!("{shown:?}").contains("secret"));
        check(&mut shown, &old).unwrap();
        assert_eq!(shown, old);
        // Without one saved, the router's own stays.
        assert!(checked(vec![password(None)]).unwrap().edits.is_empty());

        let tailscale = |route: &str| {
            let mut settings = DeviceSettings {
                tailscale: Some(Tailscale {
                    advertise_routes: vec![route.into()],
                    ..Default::default()
                }),
                ..Default::default()
            };
            check(&mut settings, &Default::default())
        };
        assert!(tailscale("192.168.1.0/24").is_ok() && tailscale("fd00::/64").is_ok());
        assert!(tailscale("192.168.1.1/24").is_err() && tailscale("0.0.0.0/0").is_err());
    }
}
