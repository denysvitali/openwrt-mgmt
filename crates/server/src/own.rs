//! The networks a router has itself, and which of them the site uses.
//!
//! This looks at the config as it will be once an admin's edits are applied,
//! and never at the current state: what a router gets must not change because
//! a cable is out.

use crate::edits;
use crate::render::{Subnet, is_off, scalar, values};
use openwrt_mgmt_proto::settings::{DeviceSettings, Network};
use openwrt_mgmt_proto::v1::{Report, Section};

type Result<T> = std::result::Result<T, String>;

const LAN: &str = "lan";

/// What a section that the server created stands for, by its name: a letter for
/// the kind and an id from the settings of the site. A router may well have a
/// network called mgmt, which is not one of them.
pub fn from_site(name: &str) -> Option<(&str, u32)> {
    let rest = name.strip_prefix("mg")?;
    // The firewall for Tailscale.
    if ["tz", "ti", "to", "tw"].contains(&rest) {
        return Some(("t", 0));
    }
    let id = rest.trim_start_matches(|c: char| c.is_ascii_lowercase());
    let kind = &rest[..rest.len() - id.len()];
    let id = match kind {
        "w" => id.split('_').next()?,
        "" | "b" | "z" | "f" | "l" | "d" | "e" | "h" => id,
        _ => return None,
    };
    let digits = id.bytes().all(|b| b.is_ascii_digit());
    Some((kind, id.parse().ok().filter(|_| digits)?))
}

pub fn is_from_site(name: &str) -> bool {
    from_site(name).is_some()
}

pub struct Own<'a> {
    pub device: &'a DeviceSettings,
    pub router: &'a Report,
    network: Vec<Section>,
    /// Of the firewall.
    pub zones: Vec<Section>,
}

impl<'a> Own<'a> {
    pub fn new(device: &'a DeviceSettings, router: &'a Report) -> Self {
        let sections = |package| edits::applied(device, router, package);
        let mut zones = sections("firewall");
        zones.retain(|s| s.r#type == "zone" && scalar(s, "enabled") != "0");
        Self {
            device,
            router,
            network: sections("network"),
            zones,
        }
    }

    /// Those that are not turned off.
    pub fn interfaces(&self) -> impl Iterator<Item = &Section> {
        let interfaces = self.network.iter().filter(|s| s.r#type == "interface");
        interfaces.filter(|s| !is_off(s))
    }

    /// Older agents do not report them, and some routers have too much config
    /// for one report.
    fn is_known(&self) -> bool {
        self.interfaces().next().is_some()
    }

    /// What the router calls a network of the site, with 0 for the LAN. `None`
    /// if it is one that the site creates.
    pub fn name(&self, network: u32) -> Option<&'a str> {
        let mut chosen = self.device.own_networks.iter();
        let chosen = chosen.find(|o| o.network == network);
        let chosen = chosen.map(|o| o.interface.as_str());
        chosen.or((network == 0).then_some(LAN))
    }

    /// Which network of the site this is, the other way around.
    pub fn id(&self, name: &str) -> Option<u32> {
        if self.name(0) == Some(name) {
            return Some(0);
        }
        let mut chosen = self.device.own_networks.iter();
        chosen.find(|o| o.interface == name).map(|o| o.network)
    }

    /// Like `name`, but it has to exist: Wi-Fi in a missing network is on the
    /// air and leads nowhere. `label` is what the site calls it.
    pub fn find(&self, network: u32, label: &str) -> Result<Option<&'a str>> {
        let Some(name) = self.name(network) else {
            return Ok(None);
        };
        if self.interfaces().any(|s| s.name == name) {
            return Ok(Some(name));
        }
        // All that older agents say.
        if !self.is_known() && name == LAN && !self.router.lan_device.is_empty() {
            return Ok(Some(name));
        }
        Err(if !self.is_known() {
            "This router has no network called lan, and did not tell which ones it has. \
             Update its agent, then choose its LAN under Network."
                .into()
        } else if network == 0 {
            format!(
                "This router has no network called {name}. \
                 Choose which of its networks is the LAN of the site."
            )
        } else {
            format!(
                "This router has no network called {name}. \
                 Choose another one for {label}, under Network."
            )
        })
    }

    /// The same for Wi-Fi, which can only join a bridge or a VLAN of one.
    pub fn find_for_wifi(&self, network: u32, label: &str) -> Result<Option<&'a str>> {
        let name = self.find(network, label)?;
        let Some(own) = self.interfaces().find(|s| Some(&*s.name) == name) else {
            return Ok(name);
        };
        let device = scalar(own, "device");
        let below = self.split(device).map_or(device, |(below, _)| below);
        let kind = self.device(below).map_or("", |d| scalar(d, "type"));
        // Bridges used to be an option of the interface.
        let old_bridge = own.options.iter().any(|o| o.name == "type");
        if !kind.is_empty() || old_bridge || device.is_empty() || device.starts_with('@') {
            return Ok(name);
        }
        Err(format!(
            "The network {} of this router is on {device}, which is not a bridge, so Wi-Fi cannot \
             join it. Add a bridge under Network first.",
            own.name
        ))
    }

    /// Why the router does not offer a network of the site as it should.
    pub fn problem(&self, network: &Network) -> Option<String> {
        let name = match self.find(network.id, &network.name) {
            Ok(Some(name)) => name,
            Ok(None) => return self.trunk(network).err(),
            Err(problem) => return Some(problem),
        };
        let own = self.interfaces().find(|s| s.name == name)?;
        let vlan = self.vlan(own).filter(|_| network.id != 0)?;
        (vlan != network.vlan).then(|| {
            format!(
                "{name} is on VLAN {vlan}, but {} on VLAN {}",
                network.name, network.vlan
            )
        })
    }

    fn lan(&self) -> Option<&Section> {
        self.interfaces().find(|s| Some(&*s.name) == self.name(0))
    }

    /// The device of the LAN, such as br-lan.
    pub fn lan_device(&self) -> &str {
        match self.lan() {
            Some(lan) => scalar(lan, "device"),
            None if self.is_known() => "",
            None => &self.router.lan_device,
        }
    }

    fn device(&self, name: &str) -> Option<&Section> {
        let mut devices = self.network.iter().filter(|s| s.r#type == "device");
        devices.find(|s| scalar(s, "name") == name)
    }

    fn bridge(&self, name: &str) -> Option<&Section> {
        self.device(name).filter(|d| scalar(d, "type") == "bridge")
    }

    /// The device below a VLAN and its number, such as br-lan and 20 for br-lan.20.
    fn split<'b>(&'b self, device: &'b str) -> Option<(&'b str, u32)> {
        let (below, vlan) = match self.device(device) {
            Some(own) if scalar(own, "type").starts_with("8021") => {
                (scalar(own, "ifname"), scalar(own, "vid"))
            }
            _ => device.rsplit_once('.')?,
        };
        Some((below, vlan.parse().ok()?))
    }

    /// The VLANs a network is on, with the device below each.
    fn vlans<'b>(&'b self, interface: &'b Section) -> impl Iterator<Item = (&'b str, u32)> {
        let device = scalar(interface, "device");
        let ports = self.bridge(device).map(|b| values(b, "ports"));
        let ports = ports.unwrap_or_default().into_iter();
        std::iter::once(device)
            .chain(ports)
            .filter_map(|d| self.split(d))
    }

    /// The VLAN of a network, if it is on one.
    pub fn vlan(&self, interface: &Section) -> Option<u32> {
        self.vlans(interface).next().map(|(_, vlan)| vlan)
    }

    /// The device to create a network of the site on, as a VLAN next to the LAN.
    pub fn trunk(&self, network: &Network) -> Result<&str> {
        let Network { name, vlan, .. } = network;
        self.find(0, "")?;
        let lan = self.lan_device();
        if lan.is_empty() {
            return Err("This router has no LAN to add networks to".into());
        }
        // The LAN can be a VLAN itself. Only a bridge surely takes another one.
        let trunk = match self.split(lan) {
            None => lan,
            Some((below, _)) if self.bridge(below).is_some() => below,
            Some(_) => {
                return Err("This router's LAN is a VLAN, so networks cannot be added".into());
            }
        };
        let ports = self.bridge(trunk).map(|b| values(b, "ports"));
        let ports = ports.unwrap_or_default();
        let taken = |s: &&Section| {
            self.vlans(s)
                .any(|(below, v)| v == *vlan && (below == trunk || ports.contains(&below)))
        };
        if let Some(own) = self.interfaces().find(taken) {
            return Err(format!(
                "This router has VLAN {vlan} already, as {}. Choose that one for {name}, under Network.",
                own.name
            ));
        }
        let filter = |s: &&Section| s.r#type == "bridge-vlan" && scalar(s, "device") == trunk;
        let mut listed = self.network.iter().filter(filter).peekable();
        if listed.peek().is_some() && !listed.any(|s| scalar(s, "vlan").parse() == Ok(*vlan)) {
            return Err(format!(
                "{trunk} of this router only lets through the VLANs on its list, and {vlan} for {name} \
                 is not one of them. Add it under Network first."
            ));
        }
        // Access points have no address in it.
        if !self.device.access_point
            && let Some(own) = Subnet::parse(&network.address).and_then(|s| self.overlapping(&s))
        {
            return Err(format!(
                "{name} overlaps with a network of this router, {own}"
            ));
        }
        Ok(trunk)
    }

    /// A network of the router that shares addresses with this one.
    fn overlapping(&self, subnet: &Subnet) -> Option<&str> {
        let overlaps = |address: &str| Subnet::parse(address).is_some_and(|s| s.overlaps(subnet));
        if !self.is_known() {
            return overlaps(&self.router.lan_address).then_some(LAN);
        }
        let own = |s: &&Section| edits::addresses(s).iter().any(|a| overlaps(a));
        self.interfaces().find(own).map(|s| s.name.as_str())
    }

    /// The firewall zone of the LAN.
    pub fn lan_zone(&self) -> Result<&str> {
        if self.zones.is_empty() {
            return Ok(LAN);
        }
        let lan = self.name(0).unwrap_or(LAN);
        let zone = (self.zones.iter()).find(|z| values(z, "network").contains(&lan));
        zone.map(|z| scalar(z, "name"))
            .ok_or_else(|| format!("The firewall of this router has no zone with its LAN, {lan}"))
    }

    /// The firewall zone of the internet: the one called wan, or the only one
    /// that hides what is behind it.
    pub fn internet_zone(&self) -> Result<&str> {
        const WAN: &str = "wan";
        if self.zones.is_empty() || self.zones.iter().any(|z| scalar(z, "name") == WAN) {
            return Ok(WAN);
        }
        let mut hiding = self.zones.iter().filter(|z| scalar(z, "masq") == "1");
        match (hiding.next(), hiding.next()) {
            (Some(zone), None) => Ok(scalar(zone, "name")),
            _ => Err("The firewall of this router has no zone called wan, for the internet".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{access_point, gateway};
    use openwrt_mgmt_proto::settings::OwnNetwork;

    #[test]
    fn knows_its_own_names() {
        assert_eq!(from_site("mg1"), Some(("", 1)));
        assert_eq!(from_site("mgb12"), Some(("b", 12)));
        assert_eq!(from_site("mgw3_radio0"), Some(("w", 3)));
        assert_eq!(from_site("mgtz"), Some(("t", 0)));
        for name in [
            "mg",
            "mgmt",
            "mgx1a2b3c4d",
            "mgw_radio0",
            "mg+1",
            "mgq1",
            "lan",
            "Mg1",
        ] {
            assert_eq!(from_site(name), None, "{name}");
        }
    }

    fn choice(network: u32, interface: &str) -> DeviceSettings {
        DeviceSettings {
            own_networks: vec![OwnNetwork {
                network,
                interface: interface.into(),
            }],
            ..Default::default()
        }
    }

    fn network(vlan: u32, address: &str) -> Network {
        Network {
            id: 5,
            name: "Guests".into(),
            vlan,
            address: address.into(),
            ..Default::default()
        }
    }

    #[test]
    fn asks_for_the_lan_if_nothing_is_called_that() {
        let router = gateway();
        let device = DeviceSettings::default();
        let own = Own::new(&device, &router);
        let guests = network(50, "10.1.50.1/24");
        for error in [
            own.find(0, "").unwrap_err(),
            own.trunk(&guests).unwrap_err(),
        ] {
            assert!(error.contains("no network called lan. Choose"), "{error}");
        }
        assert_eq!(own.find(5, "Guests"), Ok(None));

        // An older agent does not say what there is.
        let mut old = gateway();
        old.config.clear();
        let error = Own::new(&device, &old).find(0, "").unwrap_err();
        assert!(error.contains("Update its agent"), "{error}");
        let mut old = access_point();
        old.config.clear();
        assert_eq!(Own::new(&device, &old).find(0, ""), Ok(Some("lan")));
    }

    #[test]
    fn a_vlan_can_be_the_lan() {
        let router = gateway();
        let device = choice(0, "VLAN30");
        let own = Own::new(&device, &router);
        assert_eq!(own.find(0, ""), Ok(Some("VLAN30")));
        assert_eq!(own.find_for_wifi(0, ""), Ok(Some("VLAN30")));
        assert_eq!((own.id("VLAN30"), own.id("lan")), (Some(0), None));
        assert_eq!(own.lan_device(), "br-lan.30");
        assert_eq!(own.lan_zone(), Ok("home"));
        assert_eq!(own.internet_zone(), Ok("uplink"));

        // The bridge has to know a VLAN, and nothing else may use it or its addresses.
        let trunk = |vlan, address| {
            own.trunk(&network(vlan, address))
                .map_err(|e| e.to_string())
        };
        assert_eq!(trunk(50, "10.1.50.1/24"), Ok("br-lan"));
        assert!(
            trunk(60, "10.1.50.1/24")
                .unwrap_err()
                .contains("not one of them")
        );
        assert!(
            trunk(20, "10.1.50.1/24")
                .unwrap_err()
                .contains("as VLAN20. Choose")
        );
        assert!(trunk(50, "10.1.20.9/24").unwrap_err().contains("overlaps"));

        let gone = choice(0, "VLAN31");
        let error = Own::new(&gone, &router).find(0, "").unwrap_err();
        assert!(error.contains("no network called VLAN31"), "{error}");
        let gone = choice(5, "guest");
        let error = Own::new(&gone, &router).find(5, "Guests").unwrap_err();
        assert!(error.contains("another one for Guests"), "{error}");
    }

    #[test]
    fn sees_networks_on_the_ports_of_bridges() {
        let mut router = access_point();
        let sections = &mut router.config[0].sections;
        let section = crate::samples::section;
        // The VLAN 20 of the LAN, bridged with a port of its own, and one of another port.
        sections.extend([
            section(
                "device",
                "",
                &[
                    ("name", "br-guest"),
                    ("type", "bridge"),
                    ("ports", "eth0.20 lan4"),
                ],
            ),
            section(
                "interface",
                "guest",
                &[("device", "br-guest"), ("proto", "none")],
            ),
            section(
                "interface",
                "wan",
                &[("device", "eth1.30"), ("proto", "dhcp")],
            ),
            section(
                "interface",
                "old",
                &[("device", "br-lan.40"), ("disabled", "1")],
            ),
        ]);
        let device = DeviceSettings::default();
        let own = Own::new(&device, &router);
        assert_eq!(own.find_for_wifi(0, ""), Ok(Some("lan")));
        let trunk = |vlan| own.trunk(&network(vlan, "10.1.50.1/24"));
        assert!(trunk(20).unwrap_err().contains("as guest"));
        assert_eq!((trunk(30), trunk(40)), (Ok("br-lan"), Ok("br-lan")));

        // A LAN without a bridge may be on a switch that drops other VLANs.
        router.config[0].sections[1] = section(
            "interface",
            "lan",
            &[("device", "eth0.1"), ("proto", "static")],
        );
        let own = Own::new(&device, &router);
        assert!(own.trunk(&network(50, "10.1.50.1/24")).is_err());
        // And it takes no Wi-Fi.
        let error = own.find_for_wifi(0, "").unwrap_err();
        assert!(error.contains("eth0.1, which is not a bridge"), "{error}");
    }
}
