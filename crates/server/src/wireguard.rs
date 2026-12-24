//! Single tunnels with phones, computers and other routers.
//!
//! The server knows no private key: the router makes its own, and the browser that adds
//! a phone makes that of the phone. Only private networks go through a tunnel, as the
//! way to the server must not.

use crate::own::Own;
use crate::render::{Output, Subnet, name, one};
use openwrt_mgmt_proto::policy::{self, WIREGUARD, WIREGUARD_PEER};
use openwrt_mgmt_proto::settings::{SiteSettings, WireGuard, WireGuardPeer};
use openwrt_mgmt_proto::v1::{StringList, option::Value};
use std::collections::BTreeSet;
use std::net::Ipv4Addr;

type Result<T> = std::result::Result<T, String>;

const MAX_NETWORKS: usize = 16;

fn network(text: &str) -> Option<Subnet> {
    Subnet::parse(text).filter(|_| policy::is_private_network(text))
}

/// Of a tunnel. All have the same size, so the last number of an address tells the
/// other ends apart.
fn tunnel(text: &str) -> Result<Subnet> {
    let subnet = network(text).filter(|s| s.prefix == 24 && is_host(s.address));
    subnet.ok_or_else(|| "The address in the tunnel has to look like 10.9.0.1/24".into())
}

fn is_host(address: Ipv4Addr) -> bool {
    (1..=254).contains(&address.octets()[3])
}

/// Checks what came from the portal.
pub fn check(settings: &mut WireGuard) -> Result<()> {
    let own = tunnel(&settings.address)?;
    let port = |port: u32| (1..=65535).contains(&port);
    if !port(settings.port) {
        return Err("The port of WireGuard is a number from 1 to 65535".into());
    }
    if !settings.endpoint.is_empty() && !policy::is_host(&settings.endpoint) {
        return Err("Others need a name or an address to find the router, without a port".into());
    }
    let (mut keys, mut hosts) = (BTreeSet::new(), BTreeSet::from([own.address]));
    let mut networks = vec![own];
    // The last number of their addresses is what limits them.
    for peer in &mut settings.peers {
        peer.name = name(&peer.name, "A device for WireGuard")?;
        let name = &peer.name;
        if !policy::is_wireguard_key(&peer.public_key) {
            return Err(format!("{name}: this is not a public key of WireGuard"));
        }
        if !keys.insert(peer.public_key.clone()) {
            return Err(format!("{name}: another device has this key already"));
        }
        let address = peer.address.parse().ok().filter(|a| {
            let inside = Subnet {
                address: *a,
                prefix: 24,
            }
            .overlaps(&own);
            inside && is_host(*a)
        });
        if !address.is_some_and(|a| hosts.insert(a)) {
            return Err(format!(
                "{name}: it needs an address of its own in the network of the tunnel"
            ));
        }
        if peer.networks.len() > MAX_NETWORKS {
            return Err(format!("{name}: at most {MAX_NETWORKS} networks"));
        }
        for text in &peer.networks {
            let found = network(text).filter(|n| {
                let rest = u32::MAX.checked_shr(n.prefix).unwrap_or(0);
                n.address.to_bits() & rest == 0
            });
            let found = found.ok_or_else(|| {
                format!(
                    "{name}: {text} cannot go through the tunnel. It has to be a private network \
                     such as 192.168.7.0/24, as anything else could cut the router off from this \
                     server"
                )
            })?;
            if networks.iter().any(|n| n.overlaps(&found)) {
                return Err(format!(
                    "{name}: {text} overlaps with another network of a tunnel"
                ));
            }
            networks.push(found);
        }
        if peer.endpoint.is_empty() {
            peer.endpoint_port = 0;
        } else if !policy::is_host(&peer.endpoint) || !port(peer.endpoint_port) {
            return Err(format!(
                "{name}: its address needs a name or an address, and a port"
            ));
        }
    }
    Ok(())
}

pub fn render(
    out: &mut Output,
    settings: &WireGuard,
    site: &SiteSettings,
    own: &Own,
) -> Result<()> {
    if own.device.access_point {
        return Err("WireGuard belongs on the gateway of the site. Turn it off here.".into());
    }
    let subnet = tunnel(&settings.address)?;
    let of_peers = settings.peers.iter().flat_map(|p| &p.networks);
    let mut all = of_peers.filter_map(|n| Subnet::parse(n)).chain([subnet]);
    let overlapping = all.find_map(|network| {
        let of_site = site.networks.iter().find(|n| {
            let address = Subnet::parse(&n.address);
            address.is_some_and(|a| a.overlaps(&network))
        });
        let name = of_site.map(|n| n.name.as_str());
        let name = name.or_else(|| own.overlapping(&network))?;
        Some(format!(
            "{}/{} of WireGuard overlaps with {name}",
            network.address, network.prefix
        ))
    });
    if let Some(problem) = overlapping {
        return Err(problem);
    }

    let interface = [
        ("proto", one("wireguard")),
        ("listen_port", one(settings.port)),
        ("addresses", list([settings.address.clone()])),
        // Also fits through PPPoE, over IPv6.
        ("mtu", one(1412)),
    ];
    out.add("network", "interface", WIREGUARD.into(), interface);
    for peer in &settings.peers {
        add_peer(out, peer)?;
    }

    let zone = [
        ("name", one(WIREGUARD)),
        ("network", list([WIREGUARD.into()])),
        // For DNS, and LuCI.
        ("input", one("ACCEPT")),
        ("output", one("ACCEPT")),
        ("forward", one("REJECT")),
        ("mtu_fix", one(1)),
    ];
    out.add("firewall", "zone", "mgvz".into(), zone);
    let (lan, way_out) = (own.lan_zone()?, own.way_out()?);
    let mut forward = |section: &str, from: &str, to: &str| {
        let options = [("src", one(from)), ("dest", one(to))];
        out.add("firewall", "forwarding", section.into(), options);
    };
    if settings.reaches_lan {
        forward("mgvl", WIREGUARD, lan);
    }
    if settings.reaches_internet && !(settings.reaches_lan && lan == way_out) {
        forward("mgvi", WIREGUARD, way_out);
    }
    if settings.peers.iter().any(|p| !p.networks.is_empty()) {
        forward("mgvo", lan, WIREGUARD);
    }
    let rule = [
        ("name", one("WireGuard")),
        ("src", one(way_out)),
        ("proto", one("udp")),
        ("dest_port", one(settings.port)),
        ("target", one("ACCEPT")),
    ];
    out.add("firewall", "rule", "mgvr".into(), rule);
    Ok(())
}

fn add_peer(out: &mut Output, peer: &WireGuardPeer) -> Result<()> {
    let address: Ipv4Addr = (peer.address.parse()).map_err(|_| "A device has no address")?;
    let own = [format!("{address}/32")];
    let mut options = vec![
        ("description", one(&peer.name)),
        ("public_key", one(&peer.public_key)),
        (
            "allowed_ips",
            list(own.into_iter().chain(peer.networks.clone())),
        ),
    ];
    if !peer.networks.is_empty() {
        options.push(("route_allowed_ips", one(1)));
    }
    if !peer.endpoint.is_empty() {
        options.push(("endpoint_host", one(&peer.endpoint)));
        options.push(("endpoint_port", one(peer.endpoint_port)));
        // Whoever calls keeps the way back open.
        options.push(("persistent_keepalive", one(25)));
    }
    let section = format!("mgvp{}", address.octets()[3]);
    out.add("network", WIREGUARD_PEER, section, options);
    Ok(())
}

fn list(values: impl IntoIterator<Item = String>) -> Value {
    let values = values.into_iter().collect();
    Value::List(StringList { values })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render;
    use crate::samples::gateway;
    use openwrt_mgmt_proto::settings::{DeviceSettings, OwnNetwork};
    use openwrt_mgmt_proto::v1::Apply;

    const KEYS: [&str; 2] = [
        "8UoTVVI1ChP2XJ/RHhGF2DVYGMkcZeXlIeVxZ7bfr1o=",
        "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=",
    ];

    fn settings() -> WireGuard {
        let peer = |i: usize, name: &str| WireGuardPeer {
            name: name.into(),
            public_key: KEYS[i].into(),
            address: format!("10.9.0.{}", i + 2),
            ..Default::default()
        };
        WireGuard {
            address: "10.9.0.1/24".into(),
            port: 51820,
            endpoint: "home.example".into(),
            reaches_lan: true,
            reaches_internet: true,
            peers: vec![
                peer(0, "phone"),
                WireGuardPeer {
                    networks: vec!["192.168.7.0/24".into()],
                    endpoint: "198.51.100.7".into(),
                    endpoint_port: 51821,
                    ..peer(1, "cabin")
                },
            ],
        }
    }

    #[test]
    fn refuses_what_could_take_the_way_to_the_server() {
        let checked = |change: &dyn Fn(&mut WireGuard)| {
            let mut settings = settings();
            change(&mut settings);
            check(&mut settings)
        };
        assert_eq!(checked(&|_| {}), Ok(()));
        for bad in [
            "0.0.0.0/0",
            "128.0.0.0/1",
            "203.0.113.0/24",
            "192.168.7.1/24",
            "10.0.0.0/8",
            "10.9.0.0/25",
            "x",
        ] {
            let result = checked(&|s| s.peers[1].networks = vec![bad.into()]);
            assert!(result.is_err(), "{bad}");
        }
        assert!(checked(&|s| s.peers[1].address = "10.9.0.2".into()).is_err());
        assert!(checked(&|s| s.peers[1].address = "10.9.0.1".into()).is_err());
        assert!(checked(&|s| s.peers[1].address = "10.9.1.3".into()).is_err());
        assert!(checked(&|s| s.peers[1].public_key = KEYS[0].into()).is_err());
        assert!(checked(&|s| s.peers[1].endpoint = "a b".into()).is_err());
        assert!(checked(&|s| s.peers[1].endpoint_port = 0).is_err());
        assert!(checked(&|s| s.address = "10.9.0.1/16".into()).is_err());
        assert!(checked(&|s| s.address = "9.9.0.1/24".into()).is_err());
        assert!(checked(&|s| s.port = 0).is_err());
        assert!(checked(&|s| s.endpoint = "https://home.example".into()).is_err());
    }

    #[test]
    fn makes_a_config_that_the_agent_takes() {
        let router = gateway();
        let render = |settings: WireGuard, access_point| {
            let device = DeviceSettings {
                wireguard: Some(settings),
                access_point,
                own_networks: vec![OwnNetwork {
                    network: 0,
                    interface: "VLAN30".into(),
                }],
                ..Default::default()
            };
            render::render(&Default::default(), &device, &router, &[], 1)
        };
        let config = Apply {
            packages: render(settings(), false).unwrap(),
            ..Default::default()
        };
        assert_eq!(policy::check(&config), Ok(()));
        assert_eq!(
            policy::features(&config.packages),
            [policy::Feature::WireGuard]
        );
        let lines: Vec<String> = (render::diff(&Default::default(), &config).into_iter())
            .map(|(_, line)| line)
            .filter(|line| line.contains(".mgv"))
            .collect();
        let text = lines.join("\n");
        for line in [
            "network.mgv.listen_port='51820'",
            "network.mgvp2.allowed_ips='10.9.0.2/32'",
            "network.mgvp3.allowed_ips='10.9.0.3/32' '192.168.7.0/24'",
            "network.mgvp3.route_allowed_ips='1'",
            "network.mgvp3.endpoint_port='51821'",
            "firewall.mgvr.dest_port='51820'",
            "firewall.mgvo.dest='mgv'",
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
        assert!(!text.contains("mgvp2.route") && !text.contains("private_key"));

        assert!(render(settings(), true).is_err());
        let mut near = settings();
        // Where its LAN is.
        near.peers[1].networks = vec!["10.1.30.0/24".into()];
        let problem = render(near, false).unwrap_err();
        assert!(problem.contains("overlaps with VLAN30"), "{problem}");
    }
}
