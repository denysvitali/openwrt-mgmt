//! Ports of the LAN that an admin gave to a network of the site, without a tag,
//! such as the one with a camera.
//!
//! This changes the bridge of the LAN, which is the router's own. The server stops
//! setting its ports if nothing is said about them, and then they would stay as
//! they are. So a port that goes back to the LAN is remembered too.

use crate::edits;
use crate::own::Own;
use crate::render::{self, Output, scalar, values};
use openwrt_mgmt_proto::settings::{Action, DeviceSettings, Port, SiteSettings};
use openwrt_mgmt_proto::v1::{Option as UciOption, Report};
use std::collections::BTreeSet;

type Result<T> = std::result::Result<T, String>;

const PACKAGE: &str = "network";
/// The bridge of OpenWrt has no name of its own.
const NAME: &str = "mgxports";

/// The ports that a network of the site gets.
pub fn of(device: &DeviceSettings, network: u32) -> impl Iterator<Item = String> {
    let ports = device.ports.iter().filter(move |p| p.network == network);
    ports.map(|p| p.name.clone())
}

/// What stays in the bridge of the LAN.
fn left(own: &Own) -> Result<Vec<String>> {
    let bridge = own.lan_bridge()?;
    let mut left: Vec<String> = (values(bridge, "ports").into_iter().map(String::from)).collect();
    for port in &own.device.ports {
        if port.network != 0 {
            left.retain(|p| *p != port.name);
        } else if !left.contains(&port.name) && !own.is_used(&port.name, bridge) {
            left.push(port.name.clone());
        }
    }
    Ok(left)
}

/// Takes the ports from the bridge of the LAN, or gives them back. The networks
/// add them to their own.
pub fn render(out: &mut Output, site: &SiteSettings, own: &Own) -> Result<()> {
    let device = own.device;
    if device.ports.is_empty() {
        return Ok(());
    }
    let bridge = own.lan_bridge()?;
    for Port { name, network } in device.ports.iter().filter(|p| p.network != 0) {
        let Some(network) = site.networks.iter().find(|n| n.id == *network) else {
            return Err(format!(
                "Port {name} is for a network that the site does not have anymore. Choose \
                 another one under Network."
            ));
        };
        if own.name(network.id).is_some() {
            return Err(format!(
                "Port {name} cannot be for {}, which is this router's own network. Choose \
                 another one under Network.",
                network.name
            ));
        }
        if own.is_used(name, bridge) {
            return Err(format!(
                "Port {name} is part of something else on this router, so it cannot be for {}",
                network.name
            ));
        }
    }
    let ports = left(own)?;
    if ports.is_empty() {
        return Err("The LAN of this router needs at least one port".into());
    }
    let ports = Some(render::list(ports));

    let of = scalar(bridge, "name");
    let mut there = edits::sections(own.router, PACKAGE);
    let there = there.find(|s| s.r#type == "device" && scalar(s, "name") == of);
    // An admin may change the rest of it.
    let edit = device.edits.iter().find(|e| {
        e.package == PACKAGE
            && e.action() != Action::Remove
            && (e.name == bridge.name || there.is_some_and(|s| edits::is_about(e, s)))
    });
    if let Some(section) = edit.and_then(|e| out.find(PACKAGE, &e.name)) {
        section.options.retain(|o| o.name != "ports");
        section.options.push(UciOption {
            name: "ports".into(),
            value: ports,
            ..Default::default()
        });
        return Ok(());
    }
    let mut section = there
        .ok_or("The router did not say what its LAN is")?
        .clone();
    if section.name.is_empty() {
        section.name = NAME.into();
    }
    out.patch(PACKAGE, &section, vec![("ports", ports)]);
    Ok(())
}

/// The port of the LAN that leads to the internet now. `Err` if there must be one
/// but the router does not know which.
fn uplink(own: &Own) -> Result<Option<String>> {
    let router = own.router;
    let bridge = scalar(own.lan_bridge()?, "name");
    let device = router.uplink_device.split('.').next().unwrap_or_default();
    let is_behind_lan = own.device.access_point || own.way_out() == own.lan_zone();
    if device != bridge && !(device.is_empty() && is_behind_lan) {
        return Ok(Some(device.into()));
    }
    let mut uplinks = router.interfaces.iter().filter(|i| !i.gateways.is_empty());
    let gateways = uplinks
        .find(|i| i.device == router.uplink_device)
        .map(|i| i.gateways.as_slice())
        .unwrap_or_default();
    let mut neighbors = router.neighbors.iter();
    let gateway = neighbors.find(|n| gateways.contains(&n.ip) && !n.port.is_empty());
    let port = gateway.ok_or(
        "The router does not say which of its ports leads to the internet. Try again once it is \
         online.",
    )?;
    Ok(Some(port.port.clone()))
}

/// For the portal: the ports to choose from, and what is on them.
pub fn list(own: &Own) -> Result<Vec<Port>> {
    let bridge = own.lan_bridge()?;
    let uplink = uplink(own)?;
    let lan = left(own)?.into_iter().map(|name| Port { name, network: 0 });
    let given = own.device.ports.iter().filter(|p| p.network != 0).cloned();
    let mut ports: Vec<Port> = lan.chain(given).collect();
    ports.retain(|p| {
        Some(&p.name) != uplink.as_ref()
            && !p.name.contains(['.', ':'])
            && (p.network != 0 || !own.is_used(&p.name, bridge))
    });
    ports.sort_by(|a, b| a.name.cmp(&b.name));
    ports.dedup_by(|a, b| a.name == b.name);
    Ok(ports)
}

/// Checks what came from the portal. `old` is what was there before.
pub fn check(
    settings: &mut DeviceSettings,
    old: &[Port],
    site: &SiteSettings,
    router: &Report,
) -> Result<()> {
    if settings.ports == old {
        return Ok(());
    }
    // It never left.
    (settings.ports).retain(|p| p.network != 0 || old.iter().any(|o| o.name == p.name));
    let mut names = BTreeSet::new();
    if !settings.ports.iter().all(|p| names.insert(p.name.clone())) {
        return Err("A port can only be in one network".into());
    }
    let known = DeviceSettings {
        ports: old.to_vec(),
        ..settings.clone()
    };
    let known = list(&Own::new(&known, router))?;
    // One at a time, even if several are left without their network.
    let mut tried = settings.clone();
    let exists = |id: u32| id == 0 || site.networks.iter().any(|n| n.id == id);
    (tried.ports).retain(|p| exists(p.network) || !old.contains(p));
    for port in settings.ports.iter().filter(|p| !old.contains(p)) {
        if !known.iter().any(|k| k.name == port.name) {
            return Err(format!(
                "Port {} cannot be given to another network",
                crate::device::clean(&port.name)
            ));
        }
    }
    render(&mut Output::default(), site, &Own::new(&tried, router))
}

/// What to know before ports change their network. `others` are the names and
/// reports of the other routers of the site. Only those that are online say what
/// is behind a port, or who they are.
pub fn warnings(
    device: &DeviceSettings,
    site: &SiteSettings,
    router: &Report,
    others: &[(&str, Report)],
) -> Vec<String> {
    let own = Own::new(device, router);
    let Ok(bridge) = own.lan_bridge() else {
        return Vec::new();
    };
    let uplink = uplink(&own).ok().flatten();
    let ports = values(bridge, "ports");
    // The others have been there for a while.
    let moving = device.ports.iter().filter(|p| p.network != 0);
    let moving = moving.filter(|p| ports.contains(&p.name.as_str()));
    let mut warnings = Vec::new();
    for Port { name, network } in moving {
        let network = site.networks.iter().find(|n| n.id == *network);
        let network = network.map_or("", |n| &n.name);
        warnings.push(format!(
            "What is plugged into port {name} moves from the LAN to {network} and gets another \
             address."
        ));
        if uplink.as_ref() == Some(name) {
            warnings.push(format!(
                "Port {name} leads to the internet now. Without it, the router goes back."
            ));
        }
        let behind = router.neighbors.iter().filter(|n| n.port == *name);
        let behind: BTreeSet<&str> = behind.map(|n| n.mac.as_str()).collect();
        let is_behind = |report: &Report| {
            let mut devices = report.devices.iter();
            devices.any(|d| behind.contains(d.mac.as_str()))
        };
        for (other, _) in others.iter().filter(|(_, report)| is_behind(report)) {
            warnings.push(format!(
                "{other} is behind port {name}. It would only have {network} there, also for its \
                 Wi-Fi, and devices on it lose the LAN and all other networks."
            ));
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::diff;
    use crate::samples::{access_point, defaults, gateway, section};
    use openwrt_mgmt_proto::settings::{Edit, Network};
    use openwrt_mgmt_proto::v1::{Apply, Interface, Neighbor, NetworkDevice};

    const CAMERAS: u32 = 5;

    fn site() -> SiteSettings {
        SiteSettings {
            networks: vec![Network {
                id: CAMERAS,
                name: "Cameras".into(),
                vlan: 20,
                address: "10.0.20.1/24".into(),
                ..Default::default()
            }],
            last_id: CAMERAS,
            ..Default::default()
        }
    }

    fn with_ports(mut router: Report, ports: &str) -> Report {
        let sections = &mut router.config[0].sections;
        let bridge = sections.iter_mut().find(|s| s.r#type == "device").unwrap();
        bridge.options.retain(|o| o.name != "ports");
        let ports = section("", "", &[("ports", ports)]).options;
        bridge.options.extend(ports);
        router
    }

    fn router() -> Report {
        with_ports(defaults(), "lan1 lan2 lan3")
    }

    fn port(name: &str, network: u32) -> Port {
        Port {
            name: name.into(),
            network,
        }
    }

    fn wanted(device: &DeviceSettings, router: &Report) -> std::result::Result<Apply, String> {
        let packages = render::render(&site(), device, router, &[], 1)?;
        Ok(Apply {
            packages,
            ..Default::default()
        })
    }

    fn device(ports: &[Port]) -> DeviceSettings {
        DeviceSettings {
            ports: ports.into(),
            ..Default::default()
        }
    }

    /// The router with the ports it has after `config`, like the agent does it.
    fn after(router: &Report, config: &Apply) -> Report {
        let patches = config.packages.iter().filter(|p| p.name == PACKAGE);
        let patch = patches.flat_map(|p| &p.sections).find(|s| s.patch).unwrap();
        let mut router = router.clone();
        let sections = &mut router.config[0].sections;
        let bridge = sections.iter_mut().find(|s| s.r#type == "device").unwrap();
        bridge.name = patch.name.clone();
        bridge.options.retain(|o| o.name != "ports");
        bridge.options.extend(patch.options.clone());
        router
    }

    fn lines(old: &Apply, new: &Apply) -> Vec<String> {
        let changes = diff(old, new).into_iter().filter(|(added, _)| *added);
        changes.map(|(_, line)| line).collect()
    }

    #[test]
    fn a_port_moves_to_a_network_and_back() {
        let router = router();
        let without = wanted(&device(&[]), &router).unwrap();
        let first = wanted(&device(&[port("lan3", CAMERAS)]), &router).unwrap();
        assert_eq!(
            lines(&without, &first),
            [
                "network.mgb5.ports='br-lan.20' 'lan3'",
                "network.mgxports.ports='lan1' 'lan2'",
            ]
        );
        // It shows no change forever.
        let router = after(&router, &first);
        let again = wanted(&device(&[port("lan3", CAMERAS)]), &router).unwrap();
        assert!(diff(&first, &again).is_empty());

        let back = wanted(&device(&[port("lan3", 0)]), &router).unwrap();
        assert_eq!(
            lines(&first, &back),
            [
                "network.mgb5.ports='br-lan.20'",
                "network.mgxports.ports='lan1' 'lan2' 'lan3'",
            ]
        );
        let router = after(&router, &back);
        let again = wanted(&device(&[port("lan3", 0)]), &router).unwrap();
        assert!(diff(&back, &again).is_empty());
    }

    #[test]
    fn an_edit_of_the_same_bridge_stays() {
        let router = router();
        let mut bridge = edits::sections(&router, PACKAGE);
        let bridge = bridge.find(|s| s.r#type == "device").unwrap();
        let mut device = device(&[port("lan3", CAMERAS)]);
        device.edits.push(Edit {
            action: Action::Change.into(),
            package: PACKAGE.into(),
            r#type: "device".into(),
            name: "mgx00000001".into(),
            origin: edits::reference(bridge),
            options: section("", "", &[("stp", "1")]).options,
            ..Default::default()
        });
        let config = wanted(&device, &router).unwrap();
        let lines = lines(&Apply::default(), &config);
        assert!(lines.contains(&"network.mgx00000001.stp='1'".into()));
        assert!(lines.contains(&"network.mgx00000001.ports='lan1' 'lan2'".into()));
        assert!(!lines.iter().any(|l| l.contains("mgxports")), "{lines:?}");
        // The agent takes it.
        openwrt_mgmt_proto::policy::check(&config).unwrap();
    }

    #[test]
    fn some_ports_stay_where_they_are() {
        let error = |ports: &[Port], router: &Report| {
            let mut device = device(ports);
            check(&mut device, &[], &site(), router)
                .err()
                .unwrap_or_default()
        };
        let cameras = |name| port(name, CAMERAS);
        let router = router();
        assert_eq!(error(&[cameras("lan3"), cameras("lan1")], &router), "");
        let all = ["lan1", "lan2", "lan3"].map(cameras);
        assert!(error(&all, &router).contains("at least one port"));
        // The internet, and what is no port at all.
        for name in ["wan", "br-lan", "eth9"] {
            let error = error(&[cameras(name)], &router);
            assert!(error.contains("cannot be given"), "{error}");
        }
        let twice = [cameras("lan1"), cameras("lan1")];
        assert!(error(&twice, &router).contains("one network"));
        assert!(error(&[port("lan1", 9)], &router).contains("does not have anymore"));
        let error = error(&[cameras("lan1")], &gateway());
        assert!(error.contains("no network called lan"), "{error}");
        let mut own = device(&[cameras("lan1")]);
        own.own_networks = vec![openwrt_mgmt_proto::settings::OwnNetwork {
            network: 0,
            interface: "VLAN30".into(),
        }];
        let error = check(&mut own, &[], &site(), &gateway()).unwrap_err();
        assert!(error.contains("list of VLANs"), "{error}");
    }

    #[test]
    fn an_access_point_keeps_the_port_it_is_connected_with() {
        let mut router = with_ports(access_point(), "lan1 lan2 lan3");
        let own = |router: &Report| {
            let device = DeviceSettings {
                access_point: true,
                ..Default::default()
            };
            let ports = list(&Own::new(&device, router));
            ports.map(|p| p.into_iter().map(|p| p.name).collect::<Vec<_>>())
        };
        assert!(own(&router).unwrap_err().contains("does not say which"));
        router.interfaces = vec![Interface {
            device: "br-lan".into(),
            gateways: vec!["192.168.1.1".into()],
            ..Default::default()
        }];
        router.neighbors = vec![Neighbor {
            ip: "192.168.1.1".into(),
            port: "lan2".into(),
            ..Default::default()
        }];
        assert_eq!(own(&router).unwrap(), ["lan1", "lan3"]);
    }

    #[test]
    fn a_network_that_is_gone_is_said() {
        let old = [port("lan2", 9), port("lan3", 9)];
        let error = wanted(&device(&old), &router()).unwrap_err();
        assert!(error.contains("Port lan2 is for a network"), "{error}");
        // Each can be changed by itself.
        let mut new = device(&[port("lan2", CAMERAS), port("lan3", 9)]);
        check(&mut new, &old, &site(), &router()).unwrap();
        // One that never was somewhere else is not remembered.
        let mut new = device(&[port("lan1", 0), port("lan2", 0), port("lan3", 9)]);
        check(&mut new, &old, &site(), &router()).unwrap();
        assert_eq!(new.ports, [port("lan2", 0), port("lan3", 9)]);
    }

    #[test]
    fn warns_about_a_router_behind_the_port() {
        let mut router = router();
        router.neighbors = vec![Neighbor {
            mac: "02:00:00:00:00:01".into(),
            port: "lan3".into(),
            ..Default::default()
        }];
        let other = Report {
            devices: vec![NetworkDevice {
                mac: "02:00:00:00:00:01".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let others = [("attic", other), ("cellar", Report::default())];
        let device = |name| device(&[port(name, CAMERAS)]);
        let warnings = |name, router: &Report| warnings(&device(name), &site(), router, &others);
        let about = warnings("lan3", &router);
        assert_eq!(about.len(), 2, "{about:?}");
        assert!(about[1].starts_with("attic is behind port lan3."));
        assert_eq!(warnings("lan2", &router).len(), 1);
        // It is so already.
        let config = wanted(&device("lan3"), &router).unwrap();
        assert!(warnings("lan3", &after(&router, &config)).is_empty());
    }
}
