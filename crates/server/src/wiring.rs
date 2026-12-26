//! Which router is behind which port of another one, from the addresses their
//! bridges heard in the last minutes. A switch in between only shows up if a router can read it.

use crate::clients::Seen;
use crate::switches::{Ends, ends};
use openwrt_mgmt_proto::portal::{RouterLink, Switch, SwitchLink, SwitchPort};
use openwrt_mgmt_proto::v1::{Neighbor, Report};
use std::collections::HashMap;

/// Where it heard this one, if it did.
fn place(neighbor: &Neighbor) -> Option<&str> {
    let known = |name: &&str| !name.is_empty() && !neighbor.silent;
    // Only bridges have ports.
    let place = Some(neighbor.port.as_str()).filter(known);
    place.or(Some(neighbor.device.as_str()).filter(known))
}

/// Where the way to the internet starts.
fn uplink(report: &Report) -> Option<&str> {
    let gateways = || report.interfaces.iter().flat_map(|i| &i.gateways);
    let mut neighbors = report.neighbors.iter();
    neighbors
        .find(|n| gateways().any(|g| *g == n.ip))
        .and_then(place)
}

/// The cable or Wi-Fi below a VLAN such as `eth0.20`.
fn line(port: &str) -> &str {
    let vlan = port.rsplit_once('.');
    vlan.filter(|(_, id)| id.parse::<u16>().is_ok())
        .map_or(port, |(below, _)| below)
}

/// How the routers of a site hang together. Those without an upstream router
/// are at the top, or nobody knows where they are.
pub fn links(routers: &[Seen]) -> Vec<RouterLink> {
    let owners: HashMap<&str, i64> = (routers.iter())
        .flat_map(|r| r.report.devices.iter().map(|d| (d.mac.as_str(), r.id)))
        // Tunnels have no address, or only zeros.
        .filter(|(mac, _)| !["", "00:00:00:00:00:00"].contains(mac))
        .collect();
    // Everyone behind a router, however far away, and on which port.
    let behind: HashMap<(i64, i64), &str> = (routers.iter())
        .flat_map(|r| {
            let up = uplink(&r.report).filter(|_| r.access_point).map(line);
            // Without it, an access point cannot tell up from down.
            let can_tell = !r.access_point || up.is_some();
            let below = r.neighbors().filter(move |_| can_tell);
            below.filter_map(move |n| Some((r.id, n, place(n).filter(|p| Some(line(p)) != up)?)))
        })
        .filter_map(|(id, n, port)| {
            let other = *owners.get(n.mac.as_str())?;
            (other != id).then_some(((id, other), port))
        })
        .collect();
    let is_behind = |upper, lower| {
        behind.contains_key(&(upper, lower)) && !behind.contains_key(&(lower, upper))
    };
    let depth: HashMap<i64, usize> = (routers.iter())
        .map(|router| {
            let above = routers.iter().filter(|r| is_behind(r.id, router.id));
            (router.id, above.count())
        })
        .collect();
    // The closest one is itself behind all others.
    let parents: HashMap<i64, &Seen> = (routers.iter())
        .filter_map(|router| {
            let above = routers.iter().filter(|r| is_behind(r.id, router.id));
            Some((router.id, above.max_by_key(|r| depth[&r.id])?))
        })
        .collect();
    // Old addresses can contradict each other.
    let in_circle = |id: i64| {
        let up = std::iter::successors(parents.get(&id), |p| parents.get(&p.id));
        up.take(routers.len()).any(|p| p.id == id)
    };
    (routers.iter())
        .map(|router| {
            let parent = parents.get(&router.id).filter(|_| !in_circle(router.id));
            let port = parent.map_or("", |p| behind[&(p.id, router.id)]);
            let mut devices = parent.iter().flat_map(|p| &p.report.devices);
            RouterLink {
                device_id: router.id,
                parent_id: parent.map_or(0, |p| p.id),
                parent_port: port.into(),
                speed: devices.find(|d| d.name == port).map_or(0, |d| d.speed),
                wifi: parent.is_some_and(|p| p.is_wifi(port)),
                uplink: uplink(&router.report).unwrap_or_default().into(),
                ..Default::default()
            }
        })
        .collect()
}

/// The switches between the routers of a site.
pub struct Cabling<'a> {
    switches: Vec<&'a Switch>,
    ends: Ends,
    /// Which port of each leads to the router at the top.
    up: Vec<Option<usize>>,
    /// The addresses of all routers.
    routers: HashMap<&'a str, i64>,
}

fn hears(port: &SwitchPort, mut is_it: impl FnMut(&str) -> bool) -> bool {
    port.clients.iter().any(|c| is_it(&c.mac))
}

impl<'a> Cabling<'a> {
    /// Also adds the switches to the links of the routers. Each comes with the router that
    /// reads it.
    pub fn new(
        routers: &'a [Seen],
        switches: &'a [(i64, Switch)],
        links: &mut [RouterLink],
    ) -> (Self, Vec<SwitchLink>) {
        let parents: HashMap<i64, i64> = links.iter().map(|l| (l.device_id, l.parent_id)).collect();
        let top = |id: i64| {
            let up =
                std::iter::successors(Some(id), |id| parents.get(id).filter(|p| **p != 0).copied());
            up.take(routers.len()).last().unwrap_or(id)
        };
        let tops: Vec<i64> = switches.iter().map(|(reader, _)| top(*reader)).collect();
        let owners: HashMap<&str, i64> = (routers.iter())
            .flat_map(|r| r.report.devices.iter().map(|d| (d.mac.as_str(), r.id)))
            .filter(|(mac, _)| !["", "00:00:00:00:00:00"].contains(mac))
            .collect();
        let list: Vec<&Switch> = switches.iter().map(|(_, s)| s).collect();
        let hears_router =
            |port: &SwitchPort, id: i64| hears(port, |mac| owners.get(mac) == Some(&id));
        let up: Vec<Option<usize>> = (list.iter().zip(&tops))
            .map(|(s, top)| s.ports.iter().position(|p| hears_router(p, *top)))
            .collect();
        let ends = ends(&list);
        let is_above = |upper: usize, lower: usize| {
            let down = ends.get(&(upper, lower));
            tops[upper] == tops[lower]
                && up[lower].is_some()
                && ends.get(&(lower, upper)).copied() == up[lower]
                && down.is_some()
                && down.copied() != up[upper]
        };
        let depth = |i: usize| (0..list.len()).filter(|o| is_above(*o, i)).count();
        let places = (0..list.len()).map(|i| {
            let mut link = SwitchLink {
                id: list[i].id,
                name: list[i].name.clone(),
                address: list[i].address.clone(),
                device_id: switches[i].0,
                ..Default::default()
            };
            let Some(port) = up[i] else {
                return link;
            };
            link.parent_id = tops[i];
            link.speed = list[i].ports[port].speed;
            let above = (0..list.len()).filter(|o| is_above(*o, i));
            if let Some(parent) = above.max_by_key(|o| depth(*o)) {
                link.parent_switch_id = list[parent].id;
                link.parent_port = list[parent].ports[ends[&(parent, i)]].number.to_string();
            } else if let Some(router) = routers.iter().find(|r| r.id == tops[i]) {
                let mut heard = router.report.neighbors.iter();
                let heard = heard.find(|n| n.mac == list[i].mac).and_then(place);
                link.parent_port = heard.map(line).unwrap_or_default().into();
            }
            link
        });
        let places = places.collect();
        for link in links.iter_mut().filter(|l| l.parent_id != 0 && !l.wifi) {
            // Behind yet another router, the switch only knows that one's port.
            if link.parent_id != top(link.device_id) {
                continue;
            }
            let below = (0..list.len()).filter_map(|i| {
                let mut ports = list[i].ports.iter().enumerate();
                let is_down = |p: usize| up[i].is_some_and(|up| up != p);
                let (_, port) =
                    ports.find(|(p, port)| is_down(*p) && hears_router(port, link.device_id))?;
                (tops[i] == link.parent_id).then_some((i, port))
            });
            if let Some((i, port)) = below.max_by_key(|(i, _)| depth(*i)) {
                (link.switch_id, link.switch_port) = (list[i].id, port.number);
                link.speed = port.speed;
            }
        }
        let cabling = Self {
            switches: list,
            ends,
            up,
            routers: owners,
        };
        (cabling, places)
    }

    /// Where a device is plugged in, if that is clear. Not behind another switch or router.
    pub fn place_of(&self, mac: &str) -> Option<(&'a Switch, u32)> {
        let mut places = (self.switches.iter().enumerate()).flat_map(|(i, switch)| {
            let ports = switch.ports.iter().enumerate();
            let leads = move |p: usize| {
                let mut others = self.ends.iter().filter(move |((from, _), _)| *from == i);
                self.up[i] == Some(p) || others.any(|(_, port)| *port == p)
            };
            let good = move |(p, port): &(usize, &SwitchPort)| {
                hears(port, |m| m == mac)
                    && !leads(*p)
                    && !hears(port, |m| self.routers.contains_key(m))
            };
            ports
                .filter(good)
                .map(move |(_, port)| (*switch, port.number))
        });
        places.next().filter(|_| places.next().is_none())
    }

    /// The switch with this address.
    pub fn named(&self, mac: &str) -> Option<&'a Switch> {
        self.switches.iter().find(|s| s.mac == mac).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::own::Own;
    use openwrt_mgmt_proto::settings::DeviceSettings;
    use openwrt_mgmt_proto::v1::{Interface, NetworkDevice};

    /// Heard as `(who, port)`, and the port the internet is behind.
    fn report(id: u8, heard: &[(u8, &str)], gateway: (u8, &str)) -> Report {
        let mac = |id| format!("02:00:00:00:00:{id:02x}");
        let mut neighbors: Vec<_> = (heard.iter())
            .map(|(who, port)| Neighbor {
                mac: mac(*who),
                port: port.to_string(),
                ..Default::default()
            })
            .collect();
        neighbors.push(Neighbor {
            ip: "10.0.0.1".into(),
            mac: mac(gateway.0),
            device: "br-lan".into(),
            port: gateway.1.into(),
            silent: false,
        });
        Report {
            interfaces: vec![Interface {
                device: "br-lan".into(),
                gateways: vec!["10.0.0.1".into()],
                ..Default::default()
            }],
            devices: vec![
                NetworkDevice {
                    name: "br-lan".into(),
                    mac: mac(id),
                    ..Default::default()
                },
                NetworkDevice {
                    name: "lan1".into(),
                    speed: 1000,
                    ..Default::default()
                },
            ],
            neighbors,
            ..Default::default()
        }
    }

    fn tree(routers: &[(i64, bool, Report)]) -> Vec<String> {
        let plain = DeviceSettings::default();
        let seen: Vec<_> = (routers.iter())
            .map(|(id, access_point, report)| Seen {
                id: *id,
                own: Own::new(&plain, report),
                report: report.clone(),
                access_point: *access_point,
            })
            .collect();
        (links(&seen).iter())
            .map(|l| {
                format!(
                    "{} {} {} {}",
                    l.device_id, l.parent_id, l.parent_port, l.speed
                )
            })
            .collect()
    }

    #[test]
    fn finds_the_closest_router() {
        // 1 has 2 and 3 behind a switch at lan1, and 4 is behind 2.
        let routers = [
            (
                1,
                false,
                report(1, &[(2, "lan1"), (3, "lan1"), (4, "lan1")], (99, "wan")),
            ),
            (2, true, report(2, &[(3, "eth0"), (4, "lan3")], (1, "eth0"))),
            (3, true, report(3, &[(2, "eth0"), (4, "eth0")], (1, "eth0"))),
            (4, true, report(4, &[(2, "eth0"), (3, "eth0")], (1, "eth0"))),
        ];
        assert_eq!(
            tree(&routers),
            ["1 0  0", "2 1 lan1 1000", "3 1 lan1 1000", "4 2 lan3 0"]
        );
    }

    #[test]
    fn needs_no_complete_tables() {
        // 2 has not heard 4 for a while.
        let routers = [
            (
                1,
                false,
                report(1, &[(2, "lan1"), (3, "lan1"), (4, "lan1")], (99, "wan")),
            ),
            (2, true, report(2, &[(3, "lan1")], (1, "eth0"))),
            (3, true, report(3, &[(4, "lan2")], (1, "eth0"))),
            (4, true, report(4, &[], (1, "eth0"))),
        ];
        assert_eq!(
            tree(&routers),
            ["1 0  0", "2 1 lan1 1000", "3 2 lan1 1000", "4 3 lan2 0"]
        );
    }

    #[test]
    fn does_not_guess() {
        // An access point that does not know where the internet is, one that
        // nobody heard, and two gateways that hear each other.
        let mut lost = report(2, &[(3, "lan1")], (1, "eth0"));
        lost.neighbors.pop();
        let routers = [
            (2, true, lost),
            (3, true, report(3, &[], (1, "eth0"))),
            (4, false, report(4, &[(5, "lan1")], (99, "wan"))),
            (5, false, report(5, &[(4, "lan1")], (99, "wan"))),
        ];
        assert_eq!(tree(&routers), ["2 0  0", "3 0  0", "4 0  0", "5 0  0"]);
    }

    #[test]
    fn takes_no_tunnel_for_a_router() {
        let mut upper = report(1, &[(0, "lan1")], (99, "wan"));
        upper.neighbors[0].mac = "00:00:00:00:00:00".into();
        let mut other = report(2, &[], (1, "eth0"));
        other.devices.push(NetworkDevice {
            name: "tunnel".into(),
            mac: "00:00:00:00:00:00".into(),
            ..Default::default()
        });
        let routers = [(1, false, upper), (2, true, other)];
        assert_eq!(tree(&routers), ["1 0  0", "2 0  0"]);
    }

    #[test]
    fn a_vlan_does_not_lead_elsewhere() {
        // The LAN of 2 is no bridge, but that of the guests is.
        let guests = report(2, &[(1, "eth0.20"), (3, "eth0.20")], (1, "eth0"));
        let routers = [
            (
                1,
                false,
                report(1, &[(2, "lan1"), (3, "lan1")], (99, "wan")),
            ),
            (2, true, guests),
            (3, true, report(3, &[], (1, "eth0"))),
        ];
        assert_eq!(tree(&routers), ["1 0  0", "2 1 lan1 1000", "3 1 lan1 1000"]);
    }

    #[test]
    fn never_makes_a_circle() {
        let routers = [
            (1, false, report(1, &[(2, "lan1")], (99, "wan"))),
            (2, false, report(2, &[(3, "lan1")], (99, "wan"))),
            (3, false, report(3, &[(1, "lan1")], (99, "wan"))),
        ];
        assert_eq!(tree(&routers), ["1 0  0", "2 0  0", "3 0  0"]);
    }

    /// A gateway, two switches in a row, and an access point on the second one. The second
    /// switch never hears the first.
    #[test]
    fn puts_switches_in_between() {
        use openwrt_mgmt_proto::portal::SwitchClient;
        let mac = |id: u8| format!("02:00:00:00:00:{id:02x}");
        const GATEWAY: u8 = 1;
        const AP: u8 = 2;
        const FIRST: u8 = 11;
        const SECOND: u8 = 12;
        const PRINTER: u8 = 21;
        const CAMERA: u8 = 22;
        const PHONE: u8 = 23;
        let settings = DeviceSettings::default();
        let seen = |id, access_point, report: Report| Seen {
            id,
            own: Own::new(&settings, Box::leak(Box::new(report.clone()))),
            report,
            access_point,
        };
        let heard = [(AP, "lan1"), (FIRST, "lan1"), (PRINTER, "lan1")];
        let routers = [
            seen(1, false, report(GATEWAY, &heard, (99, "wan"))),
            seen(2, true, report(AP, &[], (GATEWAY, "eth0"))),
        ];
        let port = |number, speed, macs: &[u8]| SwitchPort {
            number,
            speed,
            clients: (macs.iter())
                .map(|id| SwitchClient {
                    mac: mac(*id),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let switch = |id: i64, own, ports| {
            let switch = Switch {
                id,
                mac: mac(own),
                name: format!("sw{id}"),
                ports,
                ..Default::default()
            };
            (1, switch)
        };
        let switches = [
            switch(
                7,
                FIRST,
                vec![
                    port(1, 1000, &[GATEWAY, PHONE]),
                    port(2, 10000, &[SECOND, AP, PRINTER]),
                    port(3, 100, &[CAMERA]),
                ],
            ),
            switch(
                8,
                SECOND,
                vec![
                    port(1, 10000, &[GATEWAY, PHONE, CAMERA]),
                    port(4, 1000, &[AP]),
                    port(5, 100, &[PRINTER]),
                ],
            ),
        ];
        // Whichever comes first.
        let turned = [switches[1].clone(), switches[0].clone()];
        for switches in [&switches, &turned] {
            let mut between = links(&routers);
            let (cabling, mut places) = Cabling::new(&routers, switches, &mut between);
            places.sort_by_key(|p| p.id);
            let place = |p: &SwitchLink| {
                (
                    p.parent_id,
                    p.parent_switch_id,
                    p.parent_port.clone(),
                    p.speed,
                )
            };
            assert_eq!(place(&places[0]), (1, 0, "lan1".into(), 1000));
            assert_eq!(place(&places[1]), (1, 7, "2".into(), 10000));
            let ap = between.iter().find(|l| l.device_id == 2).unwrap();
            assert_eq!((ap.parent_id, ap.switch_id, ap.switch_port), (1, 8, 4));
            assert_eq!(ap.speed, 1000);
            let gateway = between.iter().find(|l| l.device_id == 1).unwrap();
            assert_eq!((gateway.parent_id, gateway.switch_id), (0, 0));

            let of = |id| cabling.place_of(&mac(id)).map(|(s, port)| (s.id, port));
            assert_eq!(of(PRINTER), Some((8, 5)));
            assert_eq!(of(CAMERA), Some((7, 3)));
            // Behind the gateway, a router, or nowhere.
            assert_eq!(of(PHONE), None);
            assert_eq!(of(AP), None);
            assert_eq!(of(77), None);
            assert_eq!(cabling.named(&mac(SECOND)).unwrap().name, "sw8");
        }
        // Without the gateway in sight, they are just there.
        let mut between = links(&routers[1..]);
        let (_, places) = Cabling::new(&routers[1..], &switches, &mut between);
        assert!(
            places
                .iter()
                .all(|p| p.parent_id == 0 && p.parent_port.is_empty())
        );
        assert!(between.iter().all(|l| l.switch_id == 0));
    }
}
