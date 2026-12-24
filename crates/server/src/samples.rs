//! Routers for tests. These two are set up like a real pair: nothing on the
//! gateway is called lan, and it has its VLANs on one bridge. The access point
//! gets one of them without a tag.

use openwrt_mgmt_proto::v1::{
    Option as UciOption, Package, Report, Section, StringList, option::Value,
};

/// A value with spaces is a list.
pub fn section(kind: &str, name: &str, options: &[(&str, &str)]) -> Section {
    let option = |(name, value): &(&str, &str)| UciOption {
        name: name.to_string(),
        value: Some(match value.contains(' ') {
            true => Value::List(StringList {
                values: value.split(' ').map(String::from).collect(),
            }),
            false => Value::Scalar(value.to_string()),
        }),
        ..Default::default()
    };
    Section {
        r#type: kind.into(),
        name: name.into(),
        options: options.iter().map(option).collect(),
        fingerprint: vec![7; 32],
        ..Default::default()
    }
}

pub fn package(name: &str, sections: Vec<Section>) -> Package {
    Package {
        name: name.into(),
        sections,
    }
}

fn radio(name: &str, band: &str, channel: &str, mode: &str) -> Section {
    let options = [
        ("type", "mac80211"),
        ("band", band),
        ("channel", channel),
        ("htmode", mode),
        ("country", "CH"),
    ];
    section("wifi-device", name, &options)
}

fn wifi(name: &str, radio: &str, ssid: &str, network: &str) -> Section {
    let options = [
        ("device", radio),
        ("mode", "ap"),
        ("ssid", ssid),
        ("encryption", "psk2"),
        ("network", network),
    ];
    section("wifi-iface", name, &options)
}

fn zone(name: &str, network: &str, masq: &str) -> Section {
    let options = [("name", name), ("network", network), ("masq", masq)];
    section("zone", "", &options)
}

pub fn gateway() -> Report {
    let interface = |name, proto, device, address| {
        let mut options = vec![("proto", proto), ("device", device)];
        if proto == "static" {
            options.extend([("ipaddr", address), ("netmask", "255.255.255.0")]);
        }
        section("interface", name, &options)
    };
    let vlan = |vlan, ports| {
        let options = [("device", "br-lan"), ("vlan", vlan), ("ports", ports)];
        section("bridge-vlan", "", &options)
    };
    let pool = |name| section("dhcp", name, &[("interface", name), ("start", "100")]);
    let mut spare = wifi("default_radio0", "radio0", "Office", "VLAN30");
    spare.options.push(UciOption {
        name: "disabled".into(),
        value: Some(Value::Scalar("1".into())),
        ..Default::default()
    });
    Report {
        radios: vec![
            radio("radio0", "2g", "1", "HT40"),
            radio("radio1", "5g", "36", "VHT80"),
        ],
        other_wifi: vec![
            spare,
            wifi("wifinet0", "radio0", "Home", "VLAN30"),
            wifi("wifinet1", "radio1", "Home", "VLAN30"),
            wifi("wifinet2", "radio0", "Things", "VLAN20"),
        ],
        uplink_device: "br-lan.40".into(),
        config: vec![
            package(
                "network",
                vec![
                    interface("loopback", "static", "lo", "127.0.0.1"),
                    section(
                        "device",
                        "",
                        &[
                            ("name", "br-lan"),
                            ("type", "bridge"),
                            ("ports", "lan1 lan2 lan3 lan4"),
                        ],
                    ),
                    vlan("20", "lan1:t lan4:u*"),
                    vlan("30", "lan1:u* lan2:u* lan3:u*"),
                    vlan("40", "lan1:t"),
                    vlan("50", "lan1:t"),
                    interface("VLAN20", "static", "br-lan.20", "10.1.20.1"),
                    interface("VLAN30", "static", "br-lan.30", "10.1.30.1"),
                    interface("VLAN40", "dhcp", "br-lan.40", ""),
                ],
            ),
            package("dhcp", vec![pool("VLAN20"), pool("VLAN30")]),
            package(
                "firewall",
                vec![
                    // Left over from the defaults.
                    zone("lan", "", "0"),
                    zone("wan", "wan wan6", "1"),
                    zone("home", "VLAN30", "0"),
                    zone("things", "VLAN20", "0"),
                    zone("uplink", "VLAN40", "1"),
                ],
            ),
        ],
        ..Default::default()
    }
}

pub fn access_point() -> Report {
    let lan = [("device", "br-lan"), ("proto", "dhcp")];
    let bridge = [("name", "br-lan"), ("type", "bridge"), ("ports", "eth0")];
    Report {
        radios: vec![
            radio("radio0", "5g", "100", "VHT80"),
            radio("radio1", "2g", "11", "HT20"),
        ],
        other_wifi: vec![
            wifi("default_radio0", "radio0", "Home", "lan"),
            wifi("default_radio1", "radio1", "Home", "lan"),
            wifi("things", "radio1", "Things", "lan"),
        ],
        lan_device: "br-lan".into(),
        uplink_device: "br-lan".into(),
        config: vec![
            package(
                "network",
                vec![
                    section("device", "", &bridge),
                    section("interface", "lan", &lan),
                ],
            ),
            // The defaults, although there is no wan.
            package(
                "firewall",
                vec![zone("lan", "lan", "0"), zone("wan", "wan wan6", "1")],
            ),
        ],
        ..Default::default()
    }
}

/// A router as OpenWrt 25.12 sets it up.
pub fn defaults() -> Report {
    let interface = |name, device, proto| {
        let mut options = vec![("device", device), ("proto", proto)];
        if proto == "static" {
            let address = match name {
                "loopback" => "127.0.0.1/8",
                _ => "192.168.1.1/24",
            };
            options.push(("ipaddr", address));
        }
        section("interface", name, &options)
    };
    let bridge = [("name", "br-lan"), ("type", "bridge"), ("ports", "lan1")];
    let zone = |name, network, input, forward, masq| {
        let options = [
            ("name", name),
            ("network", network),
            ("input", input),
            ("output", "ACCEPT"),
            ("forward", forward),
            ("masq", masq),
        ];
        section("zone", "", &options)
    };
    let rule = |name, options: &[(&str, &str)]| {
        let all = [&[("name", name), ("src", "wan")], options].concat();
        section("rule", "", &all)
    };
    let accept = ("target", "ACCEPT");
    let (ipv4, ipv6) = (("family", "ipv4"), ("family", "ipv6"));
    let icmp = ("proto", "icmp");
    let mut firewall = vec![
        section(
            "defaults",
            "",
            &[
                ("synflood_protect", "1"),
                ("input", "REJECT"),
                ("output", "ACCEPT"),
                ("forward", "REJECT"),
            ],
        ),
        zone("lan", "lan", "ACCEPT", "ACCEPT", "0"),
        zone("wan", "wan wan6", "REJECT", "REJECT", "1"),
        section("forwarding", "", &[("src", "lan"), ("dest", "wan")]),
        rule(
            "Allow-DHCP-Renew",
            &[("proto", "udp"), ("dest_port", "68"), ipv4, accept],
        ),
        rule(
            "Allow-Ping",
            &[icmp, ("icmp_type", "echo-request"), ipv4, accept],
        ),
        rule("Allow-IGMP", &[("proto", "igmp"), ipv4, accept]),
        rule(
            "Allow-DHCPv6",
            &[
                ("proto", "udp"),
                ("dest_ip", "fe80::/10"),
                ("dest_port", "546"),
                ipv6,
                accept,
            ],
        ),
        rule(
            "Allow-MLD",
            &[
                icmp,
                ("src_ip", "fe80::/10"),
                ("icmp_type", "130/0 131/0 132/0 143/0"),
                ipv6,
                accept,
            ],
        ),
        rule(
            "Allow-ICMPv6-Input",
            &[icmp, ("limit", "1000/sec"), ipv6, accept],
        ),
        rule(
            "Allow-ICMPv6-Forward",
            &[("dest", "*"), icmp, ("limit", "1000/sec"), ipv6, accept],
        ),
        rule(
            "Allow-IPSec-ESP",
            &[("dest", "lan"), ("proto", "esp"), accept],
        ),
        rule(
            "Allow-ISAKMP",
            &[
                ("dest", "lan"),
                ("dest_port", "500"),
                ("proto", "udp"),
                accept,
            ],
        ),
    ];
    // Sections without a name are told apart by it.
    for (i, section) in firewall.iter_mut().enumerate() {
        section.fingerprint = vec![i as u8; 32];
    }
    Report {
        lan_device: "br-lan".into(),
        uplink_device: "wan".into(),
        config: vec![
            package(
                "network",
                vec![
                    section("device", "", &bridge),
                    interface("loopback", "lo", "static"),
                    interface("lan", "br-lan", "static"),
                    interface("wan", "wan", "dhcp"),
                    interface("wan6", "wan", "dhcpv6"),
                ],
            ),
            package("firewall", firewall),
        ],
        ..Default::default()
    }
}

/// A server whose only router is approved.
pub async fn app_with_router(db: &sqlx::PgPool) -> (crate::App, i64) {
    let device = sqlx::query_scalar(
        "WITH home AS (INSERT INTO site (org_id, name)
             SELECT id, 'Home' FROM org RETURNING id, org_id)
         INSERT INTO device (org_id, site_id, public_key, approved, hostname)
         SELECT org_id, id, '', true, 'router' FROM home RETURNING id",
    );
    let device = device.fetch_one(db).await.unwrap();
    let config = crate::Config {
        public_url: "https://portal.example".into(),
        admin_password: Some("correct horse battery".into()),
        ..Default::default()
    };
    (crate::App::new(db.clone(), config).unwrap(), device)
}
