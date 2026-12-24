//! Which router is behind which port of another one, from the addresses their
//! bridges heard in the last minutes. A switch in between does not show up.

use crate::clients::Seen;
use openwrt_mgmt_proto::portal::RouterLink;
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
            }
        })
        .collect()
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
}
