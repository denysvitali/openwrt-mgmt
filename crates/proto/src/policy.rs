//! What the server may configure and see. The agent runs as root and some UCI
//! options run scripts or load files, so it refuses anything not listed here.
//! The server uses the same list to refuse things early.

use crate::v1::{Apply, Package, Section, Tailscale, option::Value};
use std::collections::BTreeSet;
use std::net::IpAddr;

/// The server may set these, but routers never report their values.
/// `nasid` is made of the passwords of a Wi-Fi.
const SECRETS: &[&str] = &["key", "password", "nasid"];

/// Package, section type, options.
const ALLOWED: &[(&str, &str, &[&str])] = &[
    (
        "network",
        "interface",
        &[
            "device",
            "proto",
            "ipaddr",
            "netmask",
            "gateway",
            "broadcast",
            "dns",
            "dns_search",
            "ip6addr",
            "ip6gw",
            "ip6prefix",
            "ip6assign",
            "ip6hint",
            "ip6ifaceid",
            "ip6class",
            "metric",
            "mtu",
            "peerdns",
            "defaultroute",
            "delegate",
            "reqaddress",
            "reqprefix",
            "auto",
            "disabled",
            "force_link",
            "macaddr",
            "username",
            "password",
            "ipv6",
            "listen_port",
            "addresses",
        ],
    ),
    (
        "network",
        WIREGUARD_PEER,
        &[
            "description",
            "public_key",
            "allowed_ips",
            "route_allowed_ips",
            "endpoint_host",
            "endpoint_port",
            "persistent_keepalive",
        ],
    ),
    (
        "network",
        "route",
        &[
            "interface",
            "target",
            "netmask",
            "gateway",
            "metric",
            "disabled",
        ],
    ),
    (
        "network",
        "route6",
        &["interface", "target", "gateway", "metric", "disabled"],
    ),
    (
        "network",
        "device",
        &[
            "name",
            "type",
            "ports",
            "ifname",
            "vid",
            "macaddr",
            "mtu",
            "ipv6",
            "stp",
            "igmp_snooping",
            "vlan_filtering",
            "bridge_empty",
        ],
    ),
    (
        "network",
        "bridge-vlan",
        &["device", "vlan", "ports", "local"],
    ),
    (
        "dhcp",
        "dhcp",
        &[
            "interface",
            "start",
            "limit",
            "leasetime",
            "ignore",
            "force",
            "dynamicdhcp",
            "dhcpv4",
            "dhcpv6",
            "ra",
            "ra_flags",
            "ra_slaac",
            "ndp",
            "dns",
            "domain",
            "dhcp_option",
        ],
    ),
    (
        "dhcp",
        "host",
        &["name", "mac", "ip", "duid", "hostid", "leasetime", "dns"],
    ),
    ("dhcp", "domain", &["name", "ip"]),
    // Not "dhcpscript" and what loads files.
    (
        "dhcp",
        "dnsmasq",
        &[
            "domain",
            "local",
            "server",
            "noresolv",
            "domainneeded",
            "boguspriv",
            "expandhosts",
            "authoritative",
            "localservice",
            "rebind_protection",
            "rebind_localhost",
            "rebind_domain",
            "cachesize",
            "nonegcache",
            "strictorder",
            "allservers",
            "filter_aaaa",
        ],
    ),
    // Not "include", which runs scripts, and not "extra".
    (
        "firewall",
        "defaults",
        &[
            "input",
            "output",
            "forward",
            "syn_flood",
            "synflood_protect",
            "drop_invalid",
            "flow_offloading",
            "flow_offloading_hw",
        ],
    ),
    (
        "firewall",
        "zone",
        &[
            "name", "network", "device", "input", "output", "forward", "masq", "masq6", "mtu_fix",
            "family", "enabled",
        ],
    ),
    (
        "firewall",
        "forwarding",
        &["name", "src", "dest", "family", "enabled"],
    ),
    (
        "firewall",
        "rule",
        &[
            "name",
            "src",
            "dest",
            "proto",
            "src_ip",
            "src_mac",
            "src_port",
            "dest_ip",
            "dest_port",
            "icmp_type",
            "start_time",
            "stop_time",
            "weekdays",
            "limit",
            "family",
            "target",
            "enabled",
        ],
    ),
    (
        "firewall",
        "redirect",
        &[
            "name",
            "src",
            "src_ip",
            "src_mac",
            "src_port",
            "src_dip",
            "src_dport",
            "dest",
            "dest_ip",
            "dest_port",
            "proto",
            "family",
            "target",
            "reflection",
            "enabled",
        ],
    ),
    // Not "log_file", which can be anywhere.
    (
        "system",
        "system",
        &[
            "hostname",
            "description",
            "notes",
            "timezone",
            "zonename",
            "log_size",
        ],
    ),
    (
        "system",
        "timeserver",
        &["enabled", "enable_server", "use_dhcp", "server"],
    ),
    // Its scripts put these on command lines, so `is_valid_queue` checks each value.
    (
        "sqm",
        "queue",
        &[
            "enabled",
            "interface",
            "download",
            "upload",
            "qdisc",
            "script",
            "linklayer",
            "overhead",
        ],
    ),
    // The rest runs scripts, gives out files, or decides who gets to see them.
    ("uhttpd", "uhttpd", &["redirect_https"]),
    (
        "wireless",
        "wifi-device",
        &[
            "type",
            "path",
            "phy",
            "radio",
            "band",
            "channel",
            "channels",
            "htmode",
            "country",
            "txpower",
            "cell_density",
            "legacy_rates",
            "disabled",
        ],
    ),
    (
        "wireless",
        "wifi-iface",
        &[
            "device",
            "mode",
            "network",
            "ssid",
            "encryption",
            "key",
            "hidden",
            "isolate",
            "bridge_isolate",
            "wds",
            "disabled",
            "maxassoc",
            "ieee80211w",
            "ieee80211r",
            "mobility_domain",
            "ft_over_ds",
            "ft_psk_generate_local",
            "ieee80211k",
            "ieee80211v",
            "bss_transition",
            "macfilter",
            "maclist",
            "nasid",
            "dynamic_vlan",
        ],
    ),
    // Another password for the Wi-Fi in `iface`.
    ("wireless", WIFI_PASSWORD, &["iface", "mac", "key", "vid"]),
    // The network for those with the same `vid`.
    (
        "wireless",
        WIFI_NETWORK,
        &["iface", "name", "vid", "network"],
    ),
];

pub const WIFI_PASSWORD: &str = "wifi-station";
/// Without the first, it would be good for each Wi-Fi of the router, also its own.
const PASSWORD_NEEDS: [&str; 3] = ["iface", "mac", "key"];
/// Agents since this version of the protocol know such passwords.
pub const PASSWORDS: u32 = 10;

pub const WIFI_NETWORK: &str = "wifi-vlan";
const NETWORK_NEEDS: [&str; 4] = ["iface", "name", "vid", "network"];
/// Agents since this version of the protocol know a network for some of the passwords.
/// With others, devices would end up in the wrong one, or in none.
pub const PASSWORD_NETWORKS: u32 = 12;

pub fn has_password_networks(packages: &[Package]) -> bool {
    let mut sections = packages.iter().flat_map(|p| &p.sections);
    sections.any(|s| {
        let has_one = s.r#type == WIFI_PASSWORD && s.options.iter().any(|o| o.name == "vid");
        !s.remove && (has_one || s.r#type == WIFI_NETWORK)
    })
}

/// They end up in files of hostapd with spaces between the columns, in names of
/// interfaces, and in what decides about the network of a device.
fn is_valid_for_wifi(option: &str, value: &str) -> bool {
    let is_short = |max| (1..=max).contains(&value.len());
    match option {
        "vid" => {
            value.bytes().all(|b| b.is_ascii_digit())
                && value.parse().is_ok_and(|v: u16| (1..=4094).contains(&v))
        }
        // Linux only takes 15 characters, with the name of the Wi-Fi's own interface.
        "name" => is_short(4) && value.bytes().all(|b| b.is_ascii_alphanumeric()),
        "nasid" => is_short(48) && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "network" => is_section_name(value),
        // Not 2, which would turn away everyone else.
        "dynamic_vlan" => value == "1",
        _ => true,
    }
}

pub fn has_passwords(packages: &[Package]) -> bool {
    let mut sections = packages.iter().flat_map(|p| &p.sections);
    sections.any(|s| s.r#type == WIFI_PASSWORD && !s.remove)
}

/// Agents since this version of the protocol know when a rule of the firewall counts, and
/// keep its times right when the clocks change.
pub const TIMES: u32 = 10;

/// What makes a rule of the firewall count at certain times only.
const TIMED: [&str; 3] = ["start_time", "stop_time", "weekdays"];

pub fn has_times(packages: &[Package]) -> bool {
    let firewall = packages.iter().filter(|p| p.name == "firewall");
    (firewall.flat_map(|p| &p.sections))
        .any(|s| !s.remove && s.options.iter().any(|o| TIMED.contains(&&*o.name)))
}

pub fn allowed(package: &str, kind: &str) -> Option<&'static [&'static str]> {
    let found = ALLOWED.iter().find(|(p, k, _)| *p == package && *k == kind);
    found.map(|(_, _, options)| *options)
}

/// What some config needs and OpenWrt does not bring along. The agent installs it from
/// OpenWrt's own repositories before it tries the config. The server never names a
/// package: all it can do is send config, so this list is all it can get installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    Shaping,
    WireGuard,
}

impl Feature {
    pub fn package(self) -> &'static str {
        match self {
            Self::Shaping => "sqm-scripts",
            Self::WireGuard => "wireguard-tools",
        }
    }

    /// What it takes on flash, with everything it needs itself, and some to spare.
    pub fn storage(self) -> u64 {
        match self {
            Self::Shaping => 2 * 1024 * 1024,
            Self::WireGuard => 1024 * 1024,
        }
    }
}

/// Agents since this version of the protocol install features.
pub const FEATURES: u32 = 9;

pub fn features(packages: &[Package]) -> Vec<Feature> {
    let has = |name: &str, needs: fn(&Section) -> bool| {
        let sections = packages.iter().filter(|p| p.name == name);
        (sections.flat_map(|p| &p.sections)).any(|s| !s.remove && needs(s))
    };
    let shapes = has("sqm", |s| scalar(s, "enabled") != Some("0"));
    let tunnels = has("network", is_wireguard);
    let found = [(shapes, Feature::Shaping), (tunnels, Feature::WireGuard)];
    (found.into_iter().filter(|(needed, _)| *needed))
        .map(|(_, feature)| feature)
        .collect()
}

/// Whether this creates an end of a tunnel. The router adds its private key itself, and
/// never tells it.
pub fn is_wireguard(section: &Section) -> bool {
    section.r#type == "interface"
        && !section.patch
        && !section.remove
        && scalar(section, "proto") == Some("wireguard")
}

/// The one that the server creates. The names of the others are up to the router.
pub const WIREGUARD: &str = "mgv";
/// The type of its other ends.
pub const WIREGUARD_PEER: &str = "wireguard_mgv";

pub fn is_wireguard_key(text: &str) -> bool {
    let base64 = |b: u8| b.is_ascii_alphanumeric() || b"+/".contains(&b);
    // 32 bytes leave two bits of the last character unused.
    let last = b"AEIMQUYcgkosw048";
    matches!(text.as_bytes(), [start @ .., end, b'=']
        if start.len() == 42 && start.iter().all(|b| base64(*b)) && last.contains(end))
}

/// A network that nobody on the internet has. Only those go through a tunnel, or it
/// could take the way to the server.
pub fn is_private_network(text: &str) -> bool {
    if !is_network(text) {
        return false;
    }
    let (address, prefix) = text.split_once('/').unwrap_or_default();
    let prefix: u8 = prefix.parse().unwrap_or_default();
    match address.parse() {
        Ok(IpAddr::V4(a)) => match a.octets() {
            [10, ..] => prefix >= 8,
            [172, 16..=31, ..] => prefix >= 12,
            [192, 168, ..] => prefix >= 16,
            _ => false,
        },
        Ok(IpAddr::V6(a)) => a.octets()[0] & 0xfe == 0xfc && prefix >= 7,
        Err(_) => false,
    }
}

pub fn is_host(text: &str) -> bool {
    let good = |b: u8| b.is_ascii_alphanumeric() || b"-.:".contains(&b);
    (1..=253).contains(&text.len()) && !text.starts_with('-') && text.bytes().all(good)
}

/// Whether an option of the other end of a tunnel may have this value. They end up in
/// a script.
fn is_valid_peer(option: &str, value: &str) -> bool {
    let port = || value.bytes().all(|b| b.is_ascii_digit()) && value.parse() != Ok(0u16);
    match option {
        "description" => value.len() <= 128,
        "public_key" => is_wireguard_key(value),
        "allowed_ips" => is_private_network(value),
        "route_allowed_ips" => value == "1",
        "endpoint_host" => is_host(value),
        "endpoint_port" | "persistent_keepalive" => port() && value.parse::<u16>().is_ok(),
        _ => false,
    }
}

/// The script of WireGuard expands `\n` in what it reads, so a port could bring along
/// other ends of a tunnel that nobody checks.
fn is_valid_interface(option: &str, value: &str) -> bool {
    match option {
        "listen_port" => {
            value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u16>().is_ok_and(|p| p > 0)
        }
        "addresses" => value.parse::<IpAddr>().is_ok() || is_network(value),
        _ => true,
    }
}

/// The addresses of a tunnel also say what goes through it.
fn is_valid_tunnel(option: &str, value: &str) -> bool {
    is_valid_interface(option, value) && (option != "addresses" || is_private_network(value))
}

fn scalar<'a>(section: &'a Section, option: &str) -> Option<&'a str> {
    let mut options = section.options.iter();
    match &options.find(|o| o.name == option)?.value {
        Some(Value::Scalar(value)) => Some(value),
        _ => None,
    }
}

/// In kbit/s. With less, hardly anything gets through anymore, and the router could
/// still reach the server, so it would not go back.
pub const MIN_SPEED: u32 = 500;
pub const MAX_SPEED: u32 = 10_000_000;

/// Whether an option of traffic shaping may have this value.
pub fn is_valid_queue(option: &str, value: &str) -> bool {
    match option {
        "enabled" => ["0", "1"].contains(&value),
        "interface" => {
            (1..=15).contains(&value.len())
                && value.starts_with(|c: char| c.is_ascii_alphanumeric())
                && (value.bytes()).all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        }
        "download" | "upload" => {
            let speed = value.parse().ok();
            value.bytes().all(|b| b.is_ascii_digit())
                && speed.is_some_and(|s: u32| (MIN_SPEED..=MAX_SPEED).contains(&s))
        }
        "qdisc" => value == "cake",
        "script" => value == "piece_of_cake.qos",
        "linklayer" => value == "ethernet",
        "overhead" => value == "44",
        _ => false,
    }
}

/// Without them, its scripts would take numbers of their own.
pub const QUEUE_NEEDS: [&str; 4] = ["interface", "download", "upload", "script"];

pub fn is_secret(option: &str) -> bool {
    SECRETS.contains(&option)
}

/// Takes away the values the server must not see. The names stay, so that the
/// portal can say that there is more.
pub fn redact(package: &str, section: &mut Section) {
    let allowed = allowed(package, &section.r#type).unwrap_or_default();
    for option in &mut section.options {
        let name = option.name.as_str();
        if is_secret(name) || !allowed.contains(&name) {
            option.value = None;
            option.hidden = true;
        }
    }
}

pub fn is_section_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// An address with the size of its network.
pub fn is_network(text: &str) -> bool {
    text.split_once('/').is_some_and(|(address, prefix)| {
        let max = match address.parse() {
            Ok(IpAddr::V4(_)) => 32,
            Ok(IpAddr::V6(_)) => 128,
            Err(_) => return false,
        };
        prefix.bytes().all(|b| b.is_ascii_digit()) && prefix.parse().is_ok_and(|p: u8| p <= max)
    })
}

/// These end up on a command line.
pub fn check_tailscale(settings: &Tailscale) -> Result<(), String> {
    let Tailscale {
        auth_key,
        login_server,
        hostname,
        advertise_routes,
        ..
    } = settings;
    let plain = |text: &str, extra: &str| {
        text.len() <= 256 && (text.chars()).all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    if !plain(auth_key, "-_?=&") {
        return Err("The Tailscale key has characters that do not belong there".into());
    }
    let server = login_server.strip_prefix("https://");
    if !login_server.is_empty() && !server.is_some_and(|s| !s.is_empty() && plain(s, "-._:/")) {
        return Err("The Tailscale control server has to look like https://example.com".into());
    }
    if hostname.len() > 63 || !plain(hostname, "-") || hostname.starts_with('-') {
        return Err("The Tailscale name has letters, digits and dashes only".into());
    }
    if advertise_routes.len() > 64 || !advertise_routes.iter().all(|r| is_network(r)) {
        return Err("Networks for Tailscale have to look like 192.168.1.0/24".into());
    }
    Ok(())
}

pub fn check(apply: &Apply) -> Result<(), String> {
    if let Some(tailscale) = &apply.tailscale {
        check_tailscale(tailscale)?;
    }
    let mut packages = BTreeSet::new();
    for package in &apply.packages {
        let p = &package.name;
        if !packages.insert(p) {
            return Err(format!("package '{p}' listed twice"));
        }
        let mut sections = BTreeSet::new();
        for section in &package.sections {
            let (kind, name) = (&section.r#type, &section.name);
            let allowed = allowed(p, kind)
                .ok_or_else(|| format!("'{p}' sections of type '{kind}' are not allowed"))?;
            if !is_section_name(name) {
                return Err(format!("bad section name '{}'", name.escape_debug()));
            }
            if !sections.insert(name) {
                return Err(format!("section '{p}.{name}' listed twice"));
            }
            let needs: &[&str] = match kind.as_str() {
                "queue" => &QUEUE_NEEDS,
                WIFI_PASSWORD => &PASSWORD_NEEDS,
                WIFI_NETWORK => &NETWORK_NEEDS,
                _ => &[],
            };
            let has = |option: &str| match kind.as_str() {
                "queue" => scalar(section, option).is_some(),
                _ => section.options.iter().any(|o| o.name == option),
            };
            if !section.patch
                && !section.remove
                && let Some(option) = needs.iter().find(|n| !has(n))
            {
                return Err(format!("option '{p}.{name}.{option}' is missing"));
            }
            if is_wireguard(section) && name != WIREGUARD {
                return Err(format!("section '{p}.{name}' cannot be a tunnel"));
            }
            let mut options = BTreeSet::new();
            for option in &section.options {
                let path = format!("{p}.{name}.{}", option.name.escape_debug());
                if !allowed.contains(&option.name.as_str()) {
                    return Err(format!("option '{path}' is not allowed"));
                }
                if !options.insert(&option.name) {
                    return Err(format!("option '{path}' listed twice"));
                }
                let values = match &option.value {
                    Some(Value::Scalar(v)) => std::slice::from_ref(v),
                    Some(Value::List(l)) if !l.values.is_empty() => &l.values,
                    None if section.patch => continue,
                    _ => return Err(format!("option '{path}' has no value")),
                };
                // Values end up in line-based files such as hostapd.conf.
                if values.iter().any(|v| v.chars().any(char::is_control)) {
                    return Err(format!("option '{path}' contains control characters"));
                }
                let is_valid = match kind.as_str() {
                    "queue" => is_valid_queue,
                    WIREGUARD_PEER => is_valid_peer,
                    "interface" if is_wireguard(section) => is_valid_tunnel,
                    "interface" => is_valid_interface,
                    WIFI_PASSWORD | WIFI_NETWORK => is_valid_for_wifi,
                    "wifi-iface" if ["nasid", "dynamic_vlan"].contains(&&*option.name) => {
                        is_valid_for_wifi
                    }
                    _ => continue,
                };
                if !values.iter().all(|v| is_valid(&option.name, v)) {
                    return Err(format!("option '{path}' has a value that is not allowed"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v1::{Option, Package};

    fn apply(package: &str, kind: &str, name: &str, option: &str, value: &str) -> Apply {
        Apply {
            packages: vec![Package {
                name: package.into(),
                sections: vec![Section {
                    r#type: kind.into(),
                    name: name.into(),
                    options: vec![Option {
                        name: option.into(),
                        value: Some(Value::Scalar(value.into())),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            }],
            ..Default::default()
        }
    }

    #[test]
    fn only_listed_options_pass() {
        assert_eq!(
            check(&apply("dhcp", "host", "tv", "ip", "10.0.0.2")),
            Ok(())
        );
        for bad in [
            apply("firewall", "include", "x", "path", "/tmp/x"),
            apply("dhcp", "dnsmasq", "x", "dhcpscript", "/tmp/x"),
            apply("uhttpd", "uhttpd", "main", "home", "/"),
            apply("../passwd", "host", "x", "ip", "1"),
            apply("network", "interface", "wan", "pppd_options", "x"),
            apply("dhcp", "host", "a'b", "ip", "1"),
            apply("wireless", "wifi-iface", "x", "ssid", "a\nwpa=0"),
        ] {
            assert!(check(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn shaping_runs_no_other_script_and_leaves_enough() {
        let with = |option: &str, value: &str| {
            let mut apply = apply("sqm", "queue", "mgx1", "enabled", "1");
            let section = &mut apply.packages[0].sections[0];
            for (name, value) in [
                ("interface", "pppoe-wan"),
                ("download", "50000"),
                ("upload", "500"),
                ("script", "piece_of_cake.qos"),
                (option, value),
            ] {
                section.options.retain(|o| o.name != name);
                section.options.push(Option {
                    name: name.into(),
                    value: Some(Value::Scalar(value.into())),
                    ..Default::default()
                });
            }
            apply
        };
        let good = with("overhead", "44");
        assert_eq!(check(&good), Ok(()));
        assert_eq!(features(&good.packages), [Feature::Shaping]);
        assert!(features(&with("enabled", "0").packages).is_empty());
        for (option, value) in [
            ("script", "../../../tmp/x"),
            ("interface", "eth0 root"),
            ("interface", "../x"),
            ("interface", "$(reboot)"),
            ("download", "499"),
            ("upload", "0"),
            ("upload", "+900"),
            ("overhead", "44 x"),
            ("eqdisc_opts", "x"),
        ] {
            assert!(check(&with(option, value)).is_err(), "{option} {value}");
        }
        let mut short = good;
        short.packages[0].sections[0].options.pop();
        short.packages[0].sections[0].options.pop();
        assert!(check(&short).is_err());
    }

    #[test]
    fn another_password_is_for_one_wifi() {
        let mut apply = apply("wireless", WIFI_PASSWORD, "mgk1_1", "key", "correct horse");
        assert!(check(&apply).unwrap_err().contains("iface"));
        let options = &mut apply.packages[0].sections[0].options;
        for (name, value) in [("iface", "mgw1_radio0"), ("mac", "00:00:00:00:00:00")] {
            options.push(Option {
                name: name.into(),
                value: Some(Value::List(crate::v1::StringList {
                    values: vec![value.into()],
                })),
                ..Default::default()
            });
        }
        assert_eq!(check(&apply), Ok(()));
        assert!(has_passwords(&apply.packages));
    }

    #[test]
    fn a_network_for_a_password_is_for_one_wifi() {
        let with = |option: &str, value: &str| {
            let mut apply = apply("wireless", WIFI_NETWORK, "mgy1_2", option, value);
            let options = &mut apply.packages[0].sections[0].options;
            for (name, value) in [
                ("iface", "mgw1_radio0"),
                ("name", "mg1"),
                ("vid", "4001"),
                ("network", "mg2"),
            ] {
                if name != option {
                    options.push(Option {
                        name: name.into(),
                        value: Some(Value::Scalar(value.into())),
                        ..Default::default()
                    });
                }
            }
            apply
        };
        let good = with("vid", "4094");
        assert_eq!(check(&good), Ok(()));
        assert!(has_password_networks(&good.packages) && !has_passwords(&good.packages));
        for (option, value) in [
            ("vid", "0"),
            ("vid", "4095"),
            ("vid", "+1"),
            ("vid", "1 2"),
            ("vid", "*"),
            ("name", "mg1 br-lan"),
            ("name", "../x"),
            ("name", "muchtoolong"),
            ("network", "lan wan"),
            ("vlan_bridge", "br-lan"),
        ] {
            assert!(check(&with(option, value)).is_err(), "{option} {value}");
        }
        for missing in 0..NETWORK_NEEDS.len() {
            let mut short = good.clone();
            short.packages[0].sections[0].options.remove(missing);
            assert!(check(&short).unwrap_err().contains("is missing"));
        }
        let password = |vid| apply("wireless", WIFI_PASSWORD, "mgk1_1", "vid", vid);
        assert!(has_password_networks(&password("1").packages));
        assert!(check(&apply("wireless", "wifi-iface", "x", "nasid", "a1")).is_ok());
        assert!(check(&apply("wireless", "wifi-iface", "x", "nasid", "a b")).is_err());
        let dynamic = |value| apply("wireless", "wifi-iface", "x", "dynamic_vlan", value);
        assert_eq!(check(&dynamic("1")), Ok(()));
        for value in ["", "0", "2", "01", "1 ", "1 vlan_bridge=br-lan"] {
            assert!(check(&dynamic(value)).is_err(), "{value}");
        }
        for option in ["vlan_no_bridge", "vlan_bridge", "vlan_file", "vlan_naming"] {
            assert!(check(&apply("wireless", "wifi-iface", "x", option, "1")).is_err());
        }
    }

    #[test]
    fn tunnels_leave_the_way_to_the_server() {
        let key = "8UoTVVI1ChP2XJ/RHhGF2DVYGMkcZeXlIeVxZ7bfr1o=";
        assert!(is_wireguard_key(key));
        for bad in [
            "",
            &key[1..],
            &key.replace('o', "p"),
            &key.replace('/', "\\"),
        ] {
            assert!(!is_wireguard_key(bad), "{bad}");
        }
        for good in [
            "10.0.0.0/8",
            "192.168.7.0/24",
            "172.31.0.1/32",
            "fd00:1::/64",
        ] {
            assert!(is_private_network(good), "{good}");
        }
        for bad in [
            "0.0.0.0/0",
            "0.0.0.0/1",
            "::/0",
            "10.0.0.0/7",
            "172.32.0.0/16",
            "192.168.0.0/15",
            "203.0.113.7/32",
            "10.0.0.1",
        ] {
            assert!(!is_private_network(bad), "{bad}");
            let apply = apply("network", WIREGUARD_PEER, "mgvp2", "allowed_ips", bad);
            assert!(check(&apply).is_err(), "{bad}");
        }
        let tunnel = |name: &str| apply("network", "interface", name, "proto", "wireguard");
        assert_eq!(check(&tunnel(WIREGUARD)), Ok(()));
        assert_eq!(features(&tunnel(WIREGUARD).packages), [Feature::WireGuard]);
        assert!(check(&tunnel("vpn")).is_err());
        // The router has its own.
        let theirs = apply("network", "interface", WIREGUARD, "private_key", key);
        assert!(check(&theirs).is_err());
        let with = |option: &str, value: &str| {
            let mut tunnel = tunnel(WIREGUARD);
            let more = apply("network", "interface", WIREGUARD, option, value);
            let options = &mut tunnel.packages[0].sections[0].options;
            options.extend(more.packages[0].sections[0].options.clone());
            check(&tunnel)
        };
        assert_eq!(with("listen_port", "51820"), Ok(()));
        assert_eq!(with("addresses", "10.9.0.1/24"), Ok(()));
        // These are no control characters, but the script makes some of them.
        let more = r"51820\n[Peer]\nAllowedIPs=0.0.0.0/0";
        assert!(with("listen_port", more).is_err() && with("listen_port", "0").is_err());
        assert!(with("addresses", "203.0.113.1/1").is_err());
        let own = apply("network", "interface", "vpn", "listen_port", more);
        assert!(check(&own).is_err());
        let own = |value| apply("network", "interface", "vpn", "addresses", value);
        assert!(check(&own("203.0.113.1")).is_ok() && check(&own("x")).is_err());
        let host = |value| apply("network", WIREGUARD_PEER, "mgvp2", "endpoint_host", value);
        assert!(check(&host("a.example")).is_ok() && check(&host("a;reboot")).is_err());
    }

    #[test]
    fn secrets_and_unknown_options_are_not_reported() {
        let mut wan = Section {
            r#type: "interface".into(),
            ..Default::default()
        };
        for name in ["username", "password", "pppd_options"] {
            wan.options.push(Option {
                name: name.into(),
                value: Some(Value::Scalar("x".into())),
                ..Default::default()
            });
        }
        redact("network", &mut wan);
        let hidden: Vec<_> = wan.options.iter().map(|o| o.hidden).collect();
        assert_eq!(hidden, [false, true, true]);
        assert!(wan.options[1].value.is_none() && wan.options[2].value.is_none());
    }

    #[test]
    fn tailscale_gets_no_surprising_arguments() {
        let check = |change: fn(&mut Tailscale)| {
            let mut settings = Tailscale::default();
            change(&mut settings);
            check_tailscale(&settings).is_ok()
        };
        assert!(check(
            |t| t.auth_key = "tskey-auth-k1-abc?ephemeral=false".into()
        ));
        assert!(check(
            |t| t.login_server = "https://hs.example.com:8443".into()
        ));
        assert!(check(|t| t.advertise_routes = vec!["fd00::/64".into()]));
        assert!(!check(|t| t.auth_key = "a b".into()));
        assert!(!check(|t| t.login_server = "http://example.com".into()));
        assert!(!check(|t| t.hostname = "--ssh".into()));
        assert!(!check(
            |t| t.advertise_routes = vec!["10.0.0.0/8,0.0.0.0/0".into()]
        ));
        assert!(!check(|t| t.advertise_routes = vec!["10.0.0.0/33".into()]));
    }
}
