//! What the server may configure. The agent runs as root and some UCI options
//! run scripts or load files, so anything not listed here is refused.

use openwrt_mgmt_proto::v1::{Apply, option::Value};
use std::collections::BTreeSet;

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
        ],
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
    // Not "include", which runs scripts.
    (
        "firewall",
        "zone",
        &["name", "network", "input", "output", "forward"],
    ),
    ("firewall", "forwarding", &["src", "dest"]),
    (
        "firewall",
        "rule",
        &["name", "src", "proto", "dest_port", "family", "target"],
    ),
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
        ],
    ),
];

pub fn check(apply: &Apply) -> Result<(), String> {
    let mut packages = BTreeSet::new();
    for package in &apply.packages {
        let p = &package.name;
        if !packages.insert(p) {
            return Err(format!("package '{p}' listed twice"));
        }
        let mut sections = BTreeSet::new();
        for section in &package.sections {
            let (kind, name) = (&section.r#type, &section.name);
            let allowed = ALLOWED
                .iter()
                .find(|(ap, ak, _)| ap == p && ak == kind)
                .ok_or_else(|| format!("'{p}' sections of type '{kind}' are not allowed"))?
                .2;
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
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
    use openwrt_mgmt_proto::v1::{Option, Package, Section};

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
            apply("../passwd", "host", "x", "ip", "1"),
            apply("network", "interface", "wan", "pppd_options", "x"),
            apply("dhcp", "host", "a'b", "ip", "1"),
            apply("wireless", "wifi-iface", "x", "ssid", "a\nwpa=0"),
        ] {
            assert!(check(&bad).is_err(), "{bad:?}");
        }
    }
}
