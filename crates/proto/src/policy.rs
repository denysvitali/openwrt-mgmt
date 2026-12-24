//! What the server may configure and see. The agent runs as root and some UCI
//! options run scripts or load files, so it refuses anything not listed here.
//! The server uses the same list to refuse things early.

use crate::v1::{Apply, Section, Tailscale, option::Value};
use std::collections::BTreeSet;
use std::net::IpAddr;

/// The server may set these, but routers never report their values.
const SECRETS: &[&str] = &["key", "password"];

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
        ],
    ),
];

pub fn allowed(package: &str, kind: &str) -> Option<&'static [&'static str]> {
    let found = ALLOWED.iter().find(|(p, k, _)| *p == package && *k == kind);
    found.map(|(_, _, options)| *options)
}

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
