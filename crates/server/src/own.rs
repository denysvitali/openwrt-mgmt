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
const BEHIND_LAN: &str = "This router reaches the internet through its LAN. Make it an access \
                          point, under Network.";

/// What comes before the id in the names of sections, if it is a letter. `config.ts` in
/// the portal has the same ones.
const KINDS: [&str; 14] = [
    "b", "z", "f", "l", "r", "d", "e", "h", "i", "a", "n", "o", "s", "p",
];
/// The same for the times at which a device is paused, which are several for one id.
pub const PAUSES: [&str; 8] = ["pa", "pb", "pc", "pd", "pe", "pf", "pg", "ph"];

/// What a section that the server created stands for, by its name: a letter for
/// the kind and an id from the settings of the site. A router may well have a
/// network called mgmt, which is not one of them.
pub fn from_site(name: &str) -> Option<(&str, u32)> {
    let rest = name.strip_prefix("mg")?;
    // The firewall for Tailscale.
    if ["tz", "ti", "to", "tw"].contains(&rest) {
        return Some(("t", 0));
    }
    // The same for WireGuard.
    if ["v", "vz", "vl", "vi", "vo", "vr"].contains(&rest) {
        return Some(("v", 0));
    }
    let id = rest.trim_start_matches(|c: char| c.is_ascii_lowercase());
    let kind = &rest[..rest.len() - id.len()];
    let id = match kind {
        "w" | "k" | "y" => id.split('_').next()?,
        "" | "vp" => id,
        _ if KINDS.contains(&kind) || PAUSES.contains(&kind) => id,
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
        Self::with(device, router, sections("network"), sections("firewall"))
    }

    /// With other config than the router will have after its edits, but also
    /// without what the server created.
    pub fn with(
        device: &'a DeviceSettings,
        router: &'a Report,
        network: Vec<Section>,
        mut zones: Vec<Section>,
    ) -> Self {
        zones.retain(|s| s.r#type == "zone" && scalar(s, "enabled") != "0");
        Self {
            device,
            router,
            network,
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

    pub fn lan(&self) -> Option<&Section> {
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

    /// The bridge with the ports of the LAN. It must not decide by itself what is on
    /// which port.
    pub fn lan_bridge(&self) -> Result<&Section> {
        self.find(0, "")?;
        let lan = self.lan_device();
        let trunk = self.split(lan).map_or(lan, |(below, _)| below);
        let bridge = self.bridge(trunk).ok_or(
            "The LAN of this router is not a bridge, so it has no ports for other networks",
        )?;
        let mut lists = self.network.iter().filter(|s| s.r#type == "bridge-vlan");
        if lists.any(|s| scalar(s, "device") == trunk) {
            return Err(format!(
                "{trunk} of this router has a list of VLANs, which says what is on which port"
            ));
        }
        Ok(bridge)
    }

    /// Whether something else than the bridge of the LAN is on a port.
    pub fn is_used(&self, port: &str, bridge: &Section) -> bool {
        let is_on = |device: &str| device.split(['.', ':']).next() == Some(port);
        self.network.iter().any(|s| match s.r#type.as_str() {
            "interface" => is_on(scalar(s, "device")),
            "device" if scalar(s, "name") == scalar(bridge, "name") => {
                // As a VLAN, next to the port itself.
                values(s, "ports").iter().any(|p| *p != port && is_on(p))
            }
            "device" => is_on(scalar(s, "ifname")) || values(s, "ports").into_iter().any(is_on),
            _ => false,
        })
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
    pub fn overlapping(&self, subnet: &Subnet) -> Option<&str> {
        let overlaps = |address: &str| Subnet::parse(address).is_some_and(|s| s.overlaps(subnet));
        if !self.is_known() {
            return overlaps(&self.router.lan_address).then_some(LAN);
        }
        let own = |s: &&Section| edits::addresses(s).iter().any(|a| overlaps(a));
        self.interfaces().find(own).map(|s| s.name.as_str())
    }

    /// The firewall zone of the LAN.
    pub fn lan_zone(&self) -> Result<&str> {
        let lan = self.find(0, "")?.unwrap_or(LAN);
        if self.zones.is_empty() {
            return Ok(LAN);
        }
        let zone = (self.zones.iter()).find(|z| values(z, "network").contains(&lan));
        zone.map(|z| scalar(z, "name"))
            .ok_or_else(|| format!("The firewall of this router has no zone with its LAN, {lan}"))
    }

    fn interfaces_in<'b>(&'b self, zone: &'b Section) -> impl Iterator<Item = &'b Section> {
        let names = values(zone, "network");
        self.interfaces().filter(move |s| names.contains(&&*s.name))
    }

    /// The firewall zone that leads to the internet: the one called wan, the only
    /// one with a way out, or the only one that hides what is behind it. Zones can
    /// be left over from the defaults, without a network that exists.
    pub fn way_out(&self) -> Result<&str> {
        const WAN: &str = "wan";
        // Whatever is left of a wan, an access point does not use it.
        if self.device.access_point && self.lan().is_some_and(has_way_out) {
            return self.lan_zone();
        }
        let used = self.zones.iter().filter(|zone| {
            !values(zone, "device").is_empty() || self.interfaces_in(zone).next().is_some()
        });
        let used: Vec<&Section> = used.collect();
        if self.zones.is_empty() || used.iter().any(|z| scalar(z, "name") == WAN) {
            return Ok(WAN);
        }
        let only = |matches: &dyn Fn(&Section) -> bool| {
            let mut zones = used.iter().filter(|z| matches(z));
            zones.next().filter(|_| zones.next().is_none())
        };
        let zone = only(&|zone| self.interfaces_in(zone).any(has_way_out))
            .or_else(|| only(&|zone| scalar(zone, "masq") == "1"))
            .ok_or(
                "Cannot tell which firewall zone of this router leads to the internet. Call it \
                 wan, under Firewall.",
            )?;
        Ok(scalar(zone, "name"))
    }

    /// Whether any of its networks leads further.
    pub fn has_way_out(&self) -> bool {
        self.interfaces().any(has_way_out)
    }

    /// The same for guests. Whoever may use the internet could reach everything on
    /// the LAN if that is on the way.
    pub fn internet_zone(&self) -> Result<&str> {
        let zone = self.way_out()?;
        if self.lan_zone() == Ok(zone) {
            return Err(BEHIND_LAN.into());
        }
        Ok(zone)
    }

    /// Only one router of a site can hand out addresses.
    pub fn second_gateway(&self) -> &'static str {
        if self.lan().is_some_and(has_way_out) {
            return BEHIND_LAN;
        }
        "This site has several gateways. Make all but one of them access points, under Network."
    }
}

/// Whether a network leads further, judging by its config.
fn has_way_out(interface: &Section) -> bool {
    const ASK: [&str; 10] = [
        "dhcp",
        "dhcpv6",
        "pppoe",
        "pppoa",
        "ppp",
        "3g",
        "qmi",
        "mbim",
        "ncm",
        "modemmanager",
    ];
    let has_gateway = !scalar(interface, "gateway").is_empty();
    let asks = ASK.contains(&scalar(interface, "proto"));
    has_gateway || asks && scalar(interface, "defaultroute") != "0"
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
        // Or the portal would offer to change them, which is refused.
        let portal = include_str!("../../../web/src/router/config.ts");
        let (_, letters) = portal.split_once("/^mg([").unwrap();
        let (letters, _) = letters.split_once(']').unwrap();
        for kind in KINDS {
            assert!(letters.contains(kind), "{kind}");
            assert_eq!(from_site(&format!("mg{kind}7")), Some((kind, 7)));
        }
        assert_eq!(from_site("mgv"), Some(("v", 0)));
        assert_eq!(from_site("mgvp12"), Some(("vp", 12)));
        assert_eq!(from_site("mgvpn"), None);
        assert_eq!(from_site("mgph7"), Some(("ph", 7)));
        assert_eq!(from_site("mgpx7"), None);
        assert_eq!(from_site("mgk7_2"), Some(("k", 7)));
        assert_eq!(from_site("mgy7_0"), Some(("y", 7)));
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
    fn finds_the_zone_of_the_internet() {
        let device = choice(0, "VLAN30");
        // Changes one option of a section, and finds the zone then.
        let zone = |changes: &[(&str, &str, &str, &str)]| {
            let mut router = gateway();
            for (package, section, option, value) in changes {
                let mut packages = router.config.iter_mut();
                let package = packages.find(|p| p.name == *package).unwrap();
                let called = |s: &&mut Section| s.name == *section || scalar(s, "name") == *section;
                let section = package.sections.iter_mut().find(called).unwrap();
                section.options.retain(|o| o.name != *option);
                let new = crate::samples::section("", "", &[(option, value)]);
                section.options.extend(new.options);
            }
            let own = Own::new(&device, &router);
            own.internet_zone().map(String::from)
        };
        // The one called wan has no network that exists.
        assert_eq!(zone(&[]), Ok("uplink".into()));
        assert_eq!(
            zone(&[("firewall", "wan", "network", "wan VLAN40")]),
            Ok("wan".into())
        );
        assert_eq!(
            zone(&[("firewall", "wan", "device", "wwan0")]),
            Ok("wan".into())
        );
        // Some hide everything behind the router's address.
        let fixed = ("network", "VLAN40", "proto", "static");
        let hides = ("firewall", "home", "masq", "1");
        let gateway = ("network", "VLAN40", "gateway", "192.0.2.1");
        assert_eq!(zone(&[fixed]), Ok("uplink".into()));
        assert_eq!(zone(&[fixed, hides, gateway]), Ok("uplink".into()));
        let error = zone(&[fixed, hides]).unwrap_err();
        assert!(error.contains("Call it wan"), "{error}");

        // Nothing may get into the LAN because it is on the way.
        let error = zone(&[fixed, ("network", "VLAN30", "gateway", "10.1.30.9")]).unwrap_err();
        assert!(error.contains("access point"), "{error}");
    }

    #[test]
    fn an_access_point_goes_out_through_its_lan() {
        let mut router = access_point();
        let zones = |router: &Report, access_point| {
            let device = DeviceSettings {
                access_point,
                ..Default::default()
            };
            let own = Own::new(&device, router);
            (
                own.way_out().map(String::from),
                own.internet_zone().map_err(|_| ()).map(String::from),
            )
        };
        assert_eq!(zones(&router, true), (Ok("lan".into()), Err(())));
        assert_eq!(zones(&router, false), (Ok("lan".into()), Err(())));

        // It used to be a gateway, and still has a wan without a cable.
        let wan = [("device", "eth1"), ("proto", "dhcp")];
        let wan = crate::samples::section("interface", "wan", &wan);
        router.config[0].sections.push(wan);
        assert_eq!(zones(&router, true), (Ok("lan".into()), Err(())));
        let wan = Ok("wan".to_string());
        assert_eq!(zones(&router, false), (wan, Ok("wan".into())));
    }

    #[test]
    fn knows_which_gateway_is_none() {
        let settings = DeviceSettings::default();
        let advice = |router| Own::new(&settings, &router).second_gateway();
        assert!(advice(access_point()).contains("through its LAN"));
        assert!(advice(gateway()).contains("several gateways"));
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
