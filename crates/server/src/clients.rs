//! The devices on the networks of a site. Every router knows only a part: the
//! gateway has their names and addresses, an access point who is on its Wi-Fi.

use crate::auth::{Access, DeviceId, SiteId};
use crate::config::{ANSWER_TIMEOUT, ask};
use crate::device::Event;
use crate::http::{Proto, Result, refuse};
use crate::own::{Own, from_site};
use crate::render::Subnet;
use crate::{App, awaited, fleet, render, switches, telemetry, wiring};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{Client, ClientTraffic, Clients, EventKind, Traffic, WifiLink};
use openwrt_mgmt_proto::settings::SiteSettings;
use openwrt_mgmt_proto::v1::{Interface, Neighbor, Report};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Since then, agents can take a device off the Wi-Fi.
const DISCONNECT_PROTOCOL: i64 = 8;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/clients", get(list))
        .route("/api/sites/{id}/traffic/{hours}", get(traffic))
        .route(
            "/api/devices/{id}/clients/{mac}/disconnect",
            post(disconnect),
        )
}

async fn traffic(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Path((_, hours)): Path<(i64, i64)>,
) -> Result<Proto<Traffic>> {
    let subject = telemetry::Subject::Client(id, "");
    let hours = hours.clamp(1, 24);
    let Some(hours) = telemetry::visible(&app, &access, subject, hours).await? else {
        return Ok(Proto(Traffic::default()));
    };
    let used = telemetry::traffic(&app, access.org, id, hours).await?;
    let clients = used.into_iter().map(|(mac, down, up)| ClientTraffic {
        mac,
        downloaded_bytes: down as u64,
        uploaded_bytes: up as u64,
    });
    Ok(Proto(Traffic {
        clients: clients.collect(),
    }))
}

/// Takes a device off the Wi-Fi of a router. It may be back at once.
async fn disconnect(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, mac)): Path<(i64, String)>,
) -> Result<StatusCode> {
    let mac = render::mac(&mac).ok_or_else(|| refuse("This is not a MAC address"))?;
    let report = app.0.online.report(id).unwrap_or_default();
    fleet::check_control(&report).map_err(refuse)?;
    let remember = Some((EventKind::ClientDisconnected, &*access.actor.name, &*mac));
    let event = |answer| Event::Disconnect(mac.clone(), answer);
    let problem: String = ask(
        &app,
        id,
        DISCONNECT_PROTOCOL,
        ANSWER_TIMEOUT,
        remember,
        event,
    )
    .await?;
    match problem.is_empty() {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(refuse(format!("The router could not do it: {problem}"))),
    }
}

async fn list(
    State(app): State<App>,
    Extension(access): Extension<Access>,
) -> Result<Proto<Clients>> {
    let sites: Vec<(i64, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT id, settings FROM site WHERE org_id = $1
            AND ($2::bigint[] IS NULL OR id = ANY ($2))",
    )
    .bind(access.org)
    .bind(access.sites())
    .fetch_all(&app.0.db)
    .await?;
    let known = fleet::known(&app, Some(access.org)).await?;
    let (mut clients, mut links, mut all_switches) = (Vec::new(), Vec::new(), Vec::new());
    for (site, sealed) in sites {
        // Without the key, only the names from there are missing.
        let settings = fleet::open_site(&app, site, sealed.as_deref()).unwrap_or_default();
        let mut routers: Vec<Seen> = (known.iter())
            .filter(|p| p.device.site_id == site && p.device.approved)
            .filter_map(|p| {
                Some(Seen {
                    id: p.device.id,
                    report: app.0.online.report(p.device.id)?,
                    own: Own::new(&p.settings, &p.report),
                    access_point: fleet::is_access_point(&p.settings, &p.report),
                })
            })
            .collect();
        // They know the names.
        routers.sort_by_key(|r| r.access_point);
        let missing = awaited::missing(&app.0.db, site).await?;
        let mut found = join(site, &settings, &routers, missing);
        let mut between = wiring::links(&routers);
        let ids: Vec<i64> = routers.iter().map(|r| r.id).collect();
        let switches = switches::of_routers(&app, &ids).await?;
        let (cabling, places) = wiring::Cabling::new(&routers, &switches, &mut between);
        found.iter_mut().for_each(|c| plug_in(c, &cabling));
        clients.extend(found);
        links.extend(between);
        all_switches.extend(places);
    }
    Ok(Proto(Clients {
        clients,
        links,
        switches: all_switches,
    }))
}

/// Adds what the switches know about a device.
fn plug_in(client: &mut Client, cabling: &wiring::Cabling) {
    if let Some(switch) = cabling.named(&client.mac)
        && client.name.is_empty()
    {
        client.name.clone_from(&switch.name);
    }
    if client.wifi.is_some() {
        return;
    }
    if let Some((switch, port)) = cabling.place_of(&client.mac) {
        client.switch_id = switch.id;
        client.switch_name = match switch.name.as_str() {
            "" => switch.address.clone(),
            name => name.into(),
        };
        client.switch_port = port;
        // A router forgets those that say nothing to it.
        (client.away, client.missing) = (false, false);
    }
}

/// A router and what it says.
pub struct Seen<'a> {
    pub id: i64,
    pub report: Report,
    pub own: Own<'a>,
    pub access_point: bool,
}

impl Seen<'_> {
    /// What the site calls a network of this router, and whether it is one of
    /// the site.
    fn label(&self, settings: &SiteSettings, name: &str) -> (bool, String) {
        let created = from_site(name).filter(|(kind, _)| kind.is_empty());
        let id = self.own.id(name).or(created.map(|(_, id)| id));
        let network = settings.networks.iter().find(|n| Some(n.id) == id);
        match (id, network) {
            (Some(0), _) => (true, "LAN".into()),
            (_, Some(network)) => (true, network.name.clone()),
            _ => (false, name.into()),
        }
    }

    /// The network an address belongs to.
    fn network_of(&self, settings: &SiteSettings, ip: &str) -> Option<(bool, String)> {
        let ip = Subnet::parse(&format!("{ip}/32"))?;
        let has = |a: &String| Subnet::parse(a).is_some_and(|s| s.prefix < 32 && s.overlaps(&ip));
        let mut interfaces = self.report.interfaces.iter();
        let interface = interfaces.find(|i| i.addresses.iter().any(has))?;
        Some(self.label(settings, &interface.name))
    }

    /// The network behind a port or a Wi-Fi, if there is only one.
    fn network_at(&self, settings: &SiteSettings, port: &str) -> Option<(bool, String)> {
        let mut devices = self.report.devices.iter();
        let bridge = devices.find(|d| d.members.iter().any(|m| m == port))?;
        let mut on_it = (self.report.interfaces.iter()).filter(|i| i.device == bridge.name);
        let interface = on_it.next().filter(|_| on_it.next().is_none())?;
        Some(self.label(settings, &interface.name))
    }

    /// Other devices, without those between a gateway and the internet.
    pub fn neighbors(&self) -> impl Iterator<Item = &Neighbor> {
        let uplinks = self.report.interfaces.iter();
        let uplinks: Vec<_> = uplinks.filter(|i| !i.gateways.is_empty()).collect();
        self.report.neighbors.iter().filter(move |n| {
            let upstream = |i: &&Interface| {
                i.gateways.contains(&n.ip) || !self.access_point && i.device == n.device
            };
            n.ip.is_empty() || !uplinks.iter().any(upstream)
        })
    }

    pub fn is_wifi(&self, port: &str) -> bool {
        // Those of passwords for another network come after a dash.
        (self.report.access_points.iter()).any(|a| {
            (port.strip_prefix(&a.interface)).is_some_and(|n| n.is_empty() || n.starts_with('-'))
        })
    }
}

#[derive(Default)]
struct Found<'a> {
    client: Client,
    network: Option<(bool, String)>,
    /// Which router heard it, on which port.
    heard: Vec<(&'a Seen<'a>, &'a str)>,
}

impl Found<'_> {
    /// A network of the site is a better answer than one of a router.
    fn is_in(&mut self, network: Option<(bool, String)>) {
        if self.network.as_ref().is_none_or(|(known, _)| !known) {
            self.network = network.or(self.network.take());
        }
    }

    fn has_address(&mut self, ip: &str) {
        if !ip.is_empty() && !self.client.addresses.iter().any(|a| a == ip) {
            self.client.addresses.push(ip.into());
        }
    }
}

/// Puts together what the routers of a site say. Gateways come first. `missing`
/// are those that did not come back to the Wi-Fi of a router.
fn join(
    site: i64,
    settings: &SiteSettings,
    routers: &[Seen],
    missing: Vec<(String, i64)>,
) -> Vec<Client> {
    let routers_own: HashMap<&str, i64> = (routers.iter())
        .flat_map(|r| r.report.devices.iter().map(|d| (d.mac.as_str(), r.id)))
        .collect();
    // Ports with another router behind them. Who is heard there may be closer to
    // that one.
    let links: HashSet<(i64, &str)> = (routers.iter())
        .flat_map(|r| r.report.neighbors.iter().map(move |n| (r.id, n)))
        .filter(|(id, n)| (routers_own.get(n.mac.as_str())).is_some_and(|other| other != id))
        .map(|(id, n)| (id, n.port.as_str()))
        .collect();

    let mut all: BTreeMap<String, Found> = BTreeMap::new();
    for (mac, router) in missing {
        let found = all.entry(mac).or_default();
        found.client.missing = true;
        found.client.device_id = router;
    }
    for router in routers {
        for ap in &router.report.access_points {
            for station in &ap.stations {
                let found = all.entry(station.mac.clone()).or_default();
                let known = found.client.wifi.as_ref();
                // A router takes a while to notice that a device has moved on.
                if known.is_some_and(|w| w.connected_secs <= station.connected_secs) {
                    continue;
                }
                found.client.device_id = router.id;
                found.client.wifi = Some(WifiLink {
                    ssid: ap.ssid.clone(),
                    frequency_mhz: ap.frequency_mhz,
                    signal_dbm: station.signal_dbm,
                    connected_secs: station.connected_secs,
                    downloaded_bytes: station.tx_bytes,
                    uploaded_bytes: station.rx_bytes,
                    download_bitrate: station.tx_bitrate,
                    upload_bitrate: station.rx_bitrate,
                });
                let interface = match station.interface.as_str() {
                    "" => &ap.interface,
                    interface => interface,
                };
                found.is_in(router.network_at(settings, interface));
            }
        }
        for lease in &router.report.leases {
            let found = all.entry(lease.mac.clone()).or_default();
            if found.client.name.is_empty() {
                found.client.name = lease.hostname.clone();
            }
            found.has_address(&lease.ip);
            found.is_in(router.network_of(settings, &lease.ip));
            if found.client.device_id == 0 {
                found.client.device_id = router.id;
            }
        }
        for neighbor in router.neighbors().filter(|n| !n.ip.is_empty()) {
            let found = all.entry(neighbor.mac.clone()).or_default();
            found.has_address(&neighbor.ip);
            found.is_in(router.network_of(settings, &neighbor.ip));
            if found.client.device_id == 0 {
                found.client.device_id = router.id;
            }
        }
    }
    for router in routers {
        for neighbor in router.neighbors().filter(|n| !n.silent) {
            // Who is still remembered on a Wi-Fi, but not connected, has left.
            if let Some(found) = all.get_mut(&neighbor.mac)
                && !router.is_wifi(&neighbor.port)
            {
                found.heard.push((router, &neighbor.port));
            }
        }
    }

    let reserved: HashMap<&str, &str> = (settings.reservations.iter())
        .map(|r| (r.mac.as_str(), r.name.as_str()))
        .collect();
    let ours = |mac: &str| routers_own.contains_key(mac) || mac == "00:00:00:00:00:00";
    (all.into_iter())
        .filter(|(mac, _)| !ours(mac))
        .map(|(mac, mut found)| {
            let is_link = |(router, port): &&(&Seen, &str)| links.contains(&(router.id, *port));
            let place = (found.heard.iter().find(|h| !is_link(h))).or(found.heard.first());
            if found.client.wifi.is_none() {
                found.client.away = place.is_none();
                if let Some((router, port)) = place {
                    found.client.device_id = router.id;
                    found.client.port = port.to_string();
                    found.is_in(router.network_at(settings, port));
                }
            }
            let mut client = found.client;
            if let Some(name) = reserved.get(mac.as_str()) {
                client.fixed = true;
                client.name = name.to_string();
            }
            client.network = found.network.map(|(_, name)| name).unwrap_or_default();
            client.site_id = site;
            client.missing &= client.away;
            client.blocked = settings.blocked.iter().any(|b| b.mac == mac);
            let pause = settings.paused.iter().find(|p| p.mac == mac);
            client.paused = pause.is_some_and(|p| p.hours.is_empty());
            client.paused_at_times = pause.is_some_and(|p| !p.hours.is_empty());
            client.mac = mac;
            client
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{access_point, gateway};
    use openwrt_mgmt_proto::settings::{DeviceSettings, OwnNetwork, Reservation};
    use openwrt_mgmt_proto::v1::{AccessPoint, Lease, NetworkDevice, Station};

    fn mac(last: u8) -> String {
        format!("02:00:00:00:00:{last:02x}")
    }

    fn neighbor(who: u8, ip: &str, device: &str, port: &str) -> Neighbor {
        Neighbor {
            ip: ip.into(),
            mac: mac(who),
            device: device.into(),
            port: port.into(),
            silent: !ip.is_empty() && port.is_empty(),
        }
    }

    fn interface(name: &str, device: &str, address: &str, gateway: &str) -> Interface {
        Interface {
            name: name.into(),
            device: device.into(),
            up: true,
            addresses: vec![address.into()],
            gateways: (!gateway.is_empty())
                .then(|| gateway.into())
                .into_iter()
                .collect(),
            ..Default::default()
        }
    }

    fn bridge(own: u8, members: &[&str]) -> NetworkDevice {
        NetworkDevice {
            name: "br-lan".into(),
            mac: mac(own),
            members: members.iter().map(|m| m.to_string()).collect(),
            ..Default::default()
        }
    }

    fn wifi(interface: &str, who: u8, connected_secs: u64) -> AccessPoint {
        let station = Station {
            mac: mac(who),
            connected_secs,
            tx_bytes: 9,
            ..Default::default()
        };
        AccessPoint {
            interface: interface.into(),
            ssid: "Home".into(),
            stations: vec![station],
            ..Default::default()
        }
    }

    #[test]
    fn a_password_for_another_network_counts() {
        let mut ap = wifi("phy1-ap0", 10, 30);
        ap.stations[0].interface = "phy1-ap0-mg1".into();
        let bridge = |name: &str, port| NetworkDevice {
            name: name.into(),
            ..bridge(2, &[port])
        };
        let report = Report {
            interfaces: vec![
                interface("lan", "br-lan", "10.1.30.2/24", "10.1.30.1"),
                interface("mg4", "br-mg4", "", ""),
            ],
            devices: vec![
                bridge("br-lan", "phy1-ap0"),
                bridge("br-mg4", "phy1-ap0-mg1"),
            ],
            access_points: vec![ap],
            ..access_point()
        };
        let plain = DeviceSettings::default();
        let router = Seen {
            id: 5,
            own: Own::new(&plain, &report),
            report: report.clone(),
            access_point: true,
        };
        let settings = SiteSettings {
            networks: vec![openwrt_mgmt_proto::settings::Network {
                id: 4,
                name: "Cameras".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let found = join(3, &settings, &[router], Vec::new());
        assert_eq!((found.len(), &*found[0].network), (1, "Cameras"));
    }

    #[test]
    fn puts_together_what_routers_know() {
        const GATEWAY: u8 = 1;
        const AP: u8 = 2;
        const PHONE: u8 = 10;
        const LAPTOP: u8 = 11;
        const TV: u8 = 12;
        const TABLET: u8 = 13;
        const WATCH: u8 = 14;
        const VISITOR: u8 = 15;
        let lease = |who, ip: &str, hostname: &str| Lease {
            mac: mac(who),
            ip: ip.into(),
            hostname: hostname.into(),
        };
        let first = Report {
            interfaces: vec![
                interface("VLAN20", "br-lan.20", "10.1.20.1/24", ""),
                interface("VLAN30", "br-lan.30", "10.1.30.1/24", ""),
                interface("VLAN40", "br-lan.40", "192.0.2.7/24", "192.0.2.1"),
            ],
            devices: vec![bridge(GATEWAY, &["lan1", "lan2", "phy0-ap0"])],
            // It did not notice yet that the phone has moved.
            access_points: vec![wifi("phy0-ap0", PHONE, 5000)],
            leases: vec![
                lease(PHONE, "10.1.30.50", "phone"),
                lease(LAPTOP, "10.1.30.51", ""),
                lease(TV, "10.1.20.60", "android-1234"),
                lease(TABLET, "10.1.30.52", "tablet"),
                lease(WATCH, "10.1.30.53", "watch"),
            ],
            neighbors: vec![
                neighbor(AP, "10.1.30.2", "br-lan.30", "lan1"),
                neighbor(PHONE, "10.1.30.50", "br-lan.30", "lan1"),
                neighbor(LAPTOP, "10.1.30.51", "br-lan.30", "lan1"),
                neighbor(TV, "10.1.20.60", "br-lan.20", "lan2"),
                neighbor(TABLET, "10.1.30.52", "br-lan.30", ""),
                neighbor(99, "192.0.2.1", "br-lan.40", "lan1"),
                neighbor(98, "192.0.2.9", "br-lan.40", "lan1"),
            ],
            ..gateway()
        };
        let second = Report {
            interfaces: vec![interface("lan", "br-lan", "10.1.30.2/24", "10.1.30.1")],
            devices: vec![bridge(AP, &["eth0", "eth1", "phy1-ap0"])],
            access_points: vec![wifi("phy1-ap0", PHONE, 30), wifi("phy1-ap0", VISITOR, 60)],
            neighbors: vec![
                neighbor(GATEWAY, "10.1.30.1", "br-lan", "eth0"),
                neighbor(LAPTOP, "", "", "eth1"),
                neighbor(TV, "", "", "eth0"),
                // It was on this Wi-Fi a minute ago.
                neighbor(TABLET, "", "", "phy1-ap0-mg1"),
                // Nobody knows anything else about this one.
                neighbor(97, "", "", "eth1"),
            ],
            ..access_point()
        };
        let chosen = DeviceSettings {
            own_networks: vec![OwnNetwork {
                network: 0,
                interface: "VLAN30".into(),
            }],
            ..Default::default()
        };
        let plain = DeviceSettings::default();
        let routers = [
            Seen {
                id: 7,
                own: Own::new(&chosen, &first),
                report: first.clone(),
                access_point: false,
            },
            Seen {
                id: 5,
                own: Own::new(&plain, &second),
                report: second.clone(),
                access_point: true,
            },
        ];
        let settings = SiteSettings {
            reservations: vec![Reservation {
                id: 1,
                name: "tv".into(),
                mac: mac(TV),
                ip: "10.1.20.60".into(),
            }],
            ..Default::default()
        };
        // One of them found another way in.
        let missing = [TABLET, LAPTOP, 96].map(|who| (mac(who), 5)).to_vec();
        let found = join(3, &settings, &routers, missing);
        let short: Vec<_> = (found.iter())
            .map(|c| {
                let on = match &c.wifi {
                    Some(wifi) => format!("{} for {}", wifi.ssid, wifi.connected_secs),
                    None if c.missing => "missing".into(),
                    None if c.away => "away".into(),
                    None => c.port.clone(),
                };
                let ip = c.addresses.join(" ");
                format!("{} {ip} {} {} {on}", c.name, c.network, c.device_id)
            })
            .collect();
        assert_eq!(
            short,
            [
                "phone 10.1.30.50 LAN 5 Home for 30",
                " 10.1.30.51 LAN 5 eth1",
                "tv 10.1.20.60 VLAN20 7 lan2",
                "tablet 10.1.30.52 LAN 5 missing",
                "watch 10.1.30.53 LAN 7 away",
                "  LAN 5 Home for 60",
                "   5 missing",
            ]
        );
        assert!(
            found
                .iter()
                .all(|c| c.site_id == 3 && c.fixed == (c.name == "tv"))
        );
        assert_eq!(found[0].wifi.as_ref().unwrap().downloaded_bytes, 9);

        // Also with the internet behind the same port, on another VLAN.
        let links = wiring::links(&routers);
        let links: Vec<_> = (links.iter())
            .map(|l| (l.device_id, l.parent_id, l.parent_port.as_str()))
            .collect();
        assert_eq!(links, [(7, 0, ""), (5, 7, "lan1")]);
    }
}
