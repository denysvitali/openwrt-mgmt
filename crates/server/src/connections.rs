//! Sites that reach each other over Tailscale.
//!
//! Nothing here is stored: a site is connected if one of its routers offers networks to
//! the tailnet and uses those that others offer. Connecting it changes the settings of
//! that router, which an admin then reviews and applies like any others.
//!
//! The routes of Tailscale go before a router's own. So devices in a network that
//! another place has as well would lose their router, which is why that is refused.

use crate::auth::Access;
use crate::config::{preview_of, store_device};
use crate::edits::{addresses, check_tailscale};
use crate::events::{self, About};
use crate::fleet::{self, Known, is_access_point, open_device};
use crate::http::{Body, Proto, Result, forbid, missing, refuse};
use crate::own::{Own, is_from_site};
use crate::render::{Subnet, scalar, values};
use crate::review::room_for_tailscale;
use crate::{App, edits};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Router as Routes};
use openwrt_mgmt_proto::policy;
use openwrt_mgmt_proto::portal::connected_site::{Offer, Reach};
use openwrt_mgmt_proto::portal::{
    ConnectSitesRequest, ConnectedSite, Connections, EventKind, Preview,
};
use openwrt_mgmt_proto::settings::SiteSettings;
use openwrt_mgmt_proto::v1::{Report, Tailscale, TailscaleStatus};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::Ipv4Addr;

/// Since then, agents report which networks the tailnet lets through.
const ROUTES_PROTOCOL: i64 = 10;
/// About a network that a router offers, but should not anymore.
const LEAVING: &str = ", which it offers until its change is applied,";
/// How many reasons a refusal names.
const MAX_REASONS: usize = 5;

pub fn routes() -> Routes<App> {
    Routes::new()
        .route("/api/connections", get(show).put(connect))
        .route("/api/connections/preview", get(preview))
}

type Text<T> = std::result::Result<T, String>;

struct Site {
    id: i64,
    name: String,
}

struct Router {
    known: Known,
    /// What it says now, or said last.
    report: Report,
    online: bool,
    /// All networks it knows a way to, by name.
    taken: Vec<(String, Subnet)>,
}

impl Router {
    fn new(app: &App, known: Known, site: &SiteSettings) -> Self {
        let now = app.0.online.report(known.device.id);
        let report = now.unwrap_or_else(|| known.report.clone());
        Self {
            taken: taken(&known, &report, site),
            online: app.0.online.contains(known.device.id),
            report,
            known,
        }
    }

    fn id(&self) -> i64 {
        self.known.device.id
    }

    /// Not only its name, as many are called OpenWrt.
    fn name(&self) -> String {
        format!(
            "{} at {}",
            self.known.device.hostname, self.known.device.site
        )
    }

    fn wanted(&self) -> Option<&Tailscale> {
        self.known.settings.tailscale.as_ref()
    }

    fn offers(&self) -> &[String] {
        self.wanted().map_or(&[], |t| &t.advertise_routes)
    }

    /// What others still get from it until a change is applied.
    fn still_offers(&self) -> Vec<String> {
        let mut routes = match self.wanted() {
            Some(_) => self.status().routes,
            // It counts as a machine that the server does not manage.
            None => Vec::new(),
        };
        routes.retain(|r| !self.offers().contains(r));
        routes
    }

    fn is_connected(&self) -> bool {
        self.wanted().is_some_and(|t| t.accept_routes) && !self.offers().is_empty()
    }

    fn status(&self) -> TailscaleStatus {
        self.report.tailscale.clone().unwrap_or_default()
    }

    fn reports_routes(&self) -> bool {
        self.known.device.protocol_version >= ROUTES_PROTOCOL
    }

    /// Why it is no use to look at its routes yet.
    fn not_ready(&self, applied: bool) -> Option<String> {
        if !applied {
            return Some("Review and apply the changes".into());
        }
        if !self.online {
            return Some("The router is offline".into());
        }
        let status = self.status();
        if !status.progress.is_empty() {
            return Some(status.progress);
        }
        if !status.failure.is_empty() {
            return Some(status.failure);
        }
        let text = match status.state.as_str() {
            "Running" => return None,
            "NeedsLogin" => "Log in to add the router to the tailnet",
            "NeedsMachineAuth" => "Approve the router in the admin console of Tailscale",
            _ => "Tailscale does not run yet",
        };
        Some(text.into())
    }
}

/// The networks in the zone of the LAN, with the LAN first. The firewall keeps the tailnet
/// out of the others, such as one for guests.
fn lan_networks(own: &Own) -> Text<Vec<(String, String)>> {
    let lan = own.find(0, "")?.unwrap_or_default();
    let zone = own.lan_zone()?;
    let zone = own.zones.iter().find(|z| scalar(z, "name") == zone);
    let members = zone.map(|z| values(z, "network")).unwrap_or_default();
    let mut interfaces: Vec<_> = own
        .interfaces()
        .filter(|s| s.name == lan || members.contains(&s.name.as_str()))
        .collect();
    interfaces.sort_by_key(|s| s.name != lan);
    let mut found = Vec::new();
    for interface in interfaces {
        for subnet in addresses(interface).iter().filter_map(|a| Subnet::parse(a)) {
            let mask = u32::MAX << (32 - subnet.prefix);
            let first = Ipv4Addr::from(subnet.address.to_bits() & mask);
            let network = format!("{first}/{}", subnet.prefix);
            if policy::is_private_network(&network) {
                found.push((network, interface.name.clone()));
            }
        }
    }
    if found.is_empty() {
        return Err("The LAN of its router has no private IPv4 network to offer".into());
    }
    Ok(found)
}

fn taken(known: &Known, report: &Report, site: &SiteSettings) -> Vec<(String, Subnet)> {
    let own = Own::new(&known.settings, report);
    let mut taken = Vec::new();
    let mut add = |name: &str, network: &str| {
        taken.extend(Subnet::parse(network).map(|s| (name.to_string(), s)));
    };
    let mut fixed = HashSet::new();
    for interface in own.interfaces() {
        for address in addresses(interface) {
            fixed.insert(interface.name.as_str());
            add(&interface.name, &address);
        }
    }
    // Such as what a line gave it. What the server created may be gone after the next change.
    for interface in &report.interfaces {
        if !fixed.contains(interface.name.as_str()) && !is_from_site(&interface.name) {
            for address in &interface.addresses {
                add(&interface.name, address);
            }
        }
    }
    for route in edits::applied(&known.settings, report, "network") {
        if route.r#type == "route" {
            let target = scalar(&route, "target");
            let mask: Option<Ipv4Addr> = scalar(&route, "netmask").parse().ok();
            match mask.filter(|_| !target.contains('/')) {
                Some(mask) => {
                    let prefix = mask.to_bits().count_ones();
                    add("a route", &format!("{target}/{prefix}"));
                }
                None => add("a route", target),
            }
        }
    }
    if !known.settings.access_point {
        for network in &site.networks {
            if own.name(network.id).is_none() {
                add(&network.name, &network.address);
            }
        }
    }
    if let Some(tunnel) = &known.settings.wireguard {
        add("WireGuard", &tunnel.address);
        for network in tunnel.peers.iter().flat_map(|p| &p.networks) {
            add("WireGuard", network);
        }
    }
    taken
}

struct Fleet {
    sites: Vec<Site>,
    routers: Vec<Router>,
}

impl Fleet {
    async fn load(app: &App, org: i64) -> Result<Self> {
        let rows: Vec<(i64, String, Option<Vec<u8>>)> =
            sqlx::query_as("SELECT id, name, settings FROM site WHERE org_id = $1 ORDER BY name")
                .bind(org)
                .fetch_all(&app.0.db)
                .await?;
        let settings: HashMap<i64, SiteSettings> = (rows.iter())
            .map(|(id, _, sealed)| {
                let settings = fleet::open_site(app, *id, sealed.as_deref());
                (*id, settings.unwrap_or_default())
            })
            .collect();
        let routers = fleet::known(app, Some(org)).await?.into_iter();
        let routers = routers.filter(|k| k.device.approved).map(|known| {
            let nothing = SiteSettings::default();
            let site = settings.get(&known.device.site_id).unwrap_or(&nothing);
            Router::new(app, known, site)
        });
        Ok(Self {
            routers: routers.collect(),
            sites: (rows.into_iter())
                .map(|(id, name, _)| Site { id, name })
                .collect(),
        })
    }

    fn at(&self, site: i64) -> impl Iterator<Item = &Router> {
        (self.routers.iter()).filter(move |r| r.known.device.site_id == site)
    }

    /// The router that connects a site, or would.
    fn gateway(&self, site: i64) -> Text<&Router> {
        if let Some(connected) = self.at(site).find(|r| r.is_connected()) {
            return Ok(connected);
        }
        if self.at(site).next().is_none() {
            return Err("It has no router yet".into());
        }
        let routes = |r: &&Router| !is_access_point(&r.known.settings, &r.report);
        let mut gateways = self.at(site).filter(routes);
        match (gateways.next(), gateways.next()) {
            (Some(gateway), None) => Ok(gateway),
            (None, _) => Err(
                "It only has access points. Another router leads its devices to \
                              the internet, so they would not find the way to other sites."
                    .into(),
            ),
            _ => Err(
                "It has several gateways. Make all but one of them access points, under \
                      Network."
                    .into(),
            ),
        }
    }

    /// Networks that are in two places, by the two routers. A router only gets the networks
    /// of others if it asks for them.
    fn overlaps(&self) -> Vec<(i64, i64, String)> {
        let mut found = Vec::new();
        let mut pairs = BTreeSet::new();
        for taker in &self.routers {
            if !taker.wanted().is_some_and(|t| t.accept_routes) {
                continue;
            }
            let clash = |route: &str| {
                let route = Subnet::parse(route)?;
                (taker.taken.iter()).find(|(_, network)| network.overlaps(&route))
            };
            for other in &self.routers {
                if other.id() == taker.id() || !may_meet(taker, other) {
                    continue;
                }
                let pair = (taker.id().min(other.id()), taker.id().max(other.id()));
                let leaving = other.still_offers();
                let offers = other.offers().iter().map(|r| (r, ""));
                let offers = offers.chain(leaving.iter().map(|r| (r, LEAVING)));
                let mut clashes = offers.filter_map(|(r, note)| Some((r, note, clash(r)?)));
                if let Some((route, note, (name, network))) = clashes.next()
                    && pairs.insert(pair)
                {
                    let text = format!(
                        "{route} of {}{note} overlaps with {name} ({}/{}) of {}.",
                        other.name(),
                        network.address,
                        network.prefix,
                        taker.name()
                    );
                    found.push((taker.id(), other.id(), text));
                }
            }
            // Those that the server does not manage, such as a server at home.
            for peer in taker.status().peers {
                let is_ours = |r: &Router| {
                    r.wanted().is_some() && r.status().addresses.contains(&peer.address)
                };
                if self.routers.iter().any(is_ours) {
                    continue;
                }
                let clash = peer.routes.iter().find_map(|r| Some((r, clash(r)?)));
                if let Some((route, (name, _))) = clash {
                    let text = format!(
                        "{route}, which {} offers in the tailnet, overlaps with {name} of {}.",
                        peer.name,
                        taker.name()
                    );
                    found.push((taker.id(), taker.id(), text));
                }
            }
        }
        found
    }

    /// Why these cannot reach each other, whatever their networks are.
    fn apart(&self, new: &HashSet<i64>) -> Option<String> {
        let connected: Vec<&Router> = self.routers.iter().filter(|r| r.is_connected()).collect();
        for one in connected.iter().filter(|r| new.contains(&r.id())) {
            let other = connected.iter().find(|other| !may_meet(one, other));
            if let Some(other) = other {
                return Some(format!(
                    "{} and {} are in different tailnets",
                    one.name(),
                    other.name()
                ));
            }
        }
        None
    }
}

/// Whether two routers may be in the same tailnet, as far as anyone knows.
fn may_meet(a: &Router, b: &Router) -> bool {
    let server = |r: &Router| r.wanted().map(|t| t.login_server.clone());
    if let (Some(a), Some(b)) = (server(a), server(b))
        && a != b
    {
        return false;
    }
    let tailnet = |r: &Router| {
        let status = r.status();
        (status.state == "Running").then_some(status.tailnet)
    };
    match (tailnet(a), tailnet(b)) {
        (Some(a), Some(b)) => a.is_empty() || b.is_empty() || a == b,
        _ => true,
    }
}

/// What a router can offer, or why it cannot connect its site.
fn check(router: &Router) -> Text<Vec<(String, String)>> {
    let name = &router.known.device.hostname;
    if router.known.device.protocol_version < fleet::FULL_CONTROL {
        return Err(format!("Update the agent of {name} first"));
    }
    fleet::check_control(&router.report)?;
    if router.report.limits.is_some_and(|l| l.no_tailscale) {
        return Err(format!("{name} does not allow Tailscale"));
    }
    if router.wanted().is_none() {
        if let Some(Err(problem)) = room_for_tailscale(&router.report) {
            return Err(problem);
        }
        // Its networks and its tailnet would be replaced, and nobody here knows them.
        if !["", "Stopped"].contains(&&*router.status().state) {
            return Err(format!(
                "Tailscale runs on {name} without settings from here. Set it up there first, \
                 under Tailscale."
            ));
        }
    }
    lan_networks(&Own::new(&router.known.settings, &router.report))
}

/// Which networks the tailnet gets from a router, and whether it uses those of others, is
/// about several sites. The rest of these settings is about the router.
pub fn check_own(access: &Access, old: Option<&Tailscale>, new: Option<&Tailscale>) -> Result<()> {
    let shared = |t: Option<&Tailscale>| -> (BTreeSet<String>, bool) {
        let shared = t.map(|t| {
            (
                t.advertise_routes.iter().cloned().collect(),
                t.accept_routes,
            )
        });
        shared.unwrap_or_default()
    };
    if access.sites().is_some() && shared(old) != shared(new) {
        return Err(forbid(
            "Only people with access to the whole organization can change which networks this \
             router shares with the tailnet",
        ));
    }
    Ok(())
}

/// What the review says about overlaps that came later, by router.
pub async fn overlaps(app: &App, access: &Access) -> Result<HashMap<i64, Vec<String>>> {
    let mut found: HashMap<i64, Vec<String>> = HashMap::new();
    let fleet = Fleet::load(app, access.org).await?;
    // Machines that the server does not know may be anywhere, so they are not named either.
    let sees = |id: i64| {
        let router = fleet.routers.iter().find(|r| r.id() == id);
        router.is_some_and(|r| access.sees(r.known.device.site_id))
    };
    for (a, b, text) in fleet.overlaps() {
        let text = match access.sites().is_none() || a != b && sees(a) && sees(b) {
            true => format!("{text} Devices there may lose their router."),
            false => "A network of this router overlaps with another one in the tailnet. Its \
                      devices may lose their router. Ask an admin of the organization."
                .into(),
        };
        for id in BTreeSet::from([a, b]) {
            found.entry(id).or_default().push(text.clone());
        }
    }
    Ok(found)
}

async fn show(
    State(app): State<App>,
    Extension(access): Extension<Access>,
) -> Result<Proto<Connections>> {
    of_org(&app, access.org).await.map(Proto)
}

async fn of_org(app: &App, org: i64) -> Result<Connections> {
    let fleet = Fleet::load(app, org).await?;
    let overlaps = fleet.overlaps();
    // Plans are much work, so only of sites where it matters.
    let used: BTreeSet<i64> = (fleet.routers.iter())
        .filter(|r| r.wanted().is_some())
        .map(|r| r.known.device.site_id)
        .collect();
    let used: Vec<i64> = used.into_iter().collect();
    let mut live = HashMap::new();
    if !used.is_empty() {
        for plan in fleet::plans(app, Some(org), Some(&used)).await? {
            live.insert(plan.device.id, plan.current.tailscale);
        }
    }
    let is_applied = |r: &Router| live.get(&r.id()).is_some_and(|t| t.as_ref() == r.wanted());

    let gateways: Vec<_> = (fleet.sites.iter())
        .map(|site| (site, fleet.gateway(site.id)))
        .collect();
    let connected: Vec<(&Site, &Router)> = (gateways.iter())
        .filter_map(|(site, gateway)| Some((*site, *gateway.as_ref().ok()?)))
        .filter(|(_, router)| router.is_connected())
        .collect();
    let sites = gateways.iter().map(|(site, gateway)| {
        let mut shown = ConnectedSite {
            id: site.id,
            name: site.name.clone(),
            ..Default::default()
        };
        let router = match gateway {
            Ok(router) => *router,
            Err(problem) => {
                shown.problem.clone_from(problem);
                return shown;
            }
        };
        shown.device_id = router.id();
        shown.is_new = router.wanted().is_none();
        shown.connected = router.is_connected();
        let networks = check(router);
        if let Err(problem) = &networks {
            shown.problem.clone_from(problem);
        }
        let networks = networks.unwrap_or_default();
        shown.offers = (networks.iter())
            .map(|(network, name)| Offer {
                network: network.clone(),
                name: name.clone(),
                offered: router.offers().contains(network),
            })
            .collect();
        for route in router.offers() {
            if !networks.iter().any(|(network, _)| network == route) {
                shown.offers.push(Offer {
                    network: route.clone(),
                    offered: true,
                    ..Default::default()
                });
            }
        }
        if !shown.connected {
            // It was, until this is applied.
            let was = live.get(&router.id()).and_then(Option::as_ref);
            if was.is_some_and(|t| t.accept_routes) && !is_applied(router) {
                shown.waits_for = "Review and apply the changes".into();
            }
            return shown;
        }
        let about: Vec<&str> = (overlaps.iter())
            .filter(|(a, b, _)| [a, b].contains(&&router.id()))
            .map(|(_, _, text)| text.as_str())
            .collect();
        if !about.is_empty() {
            shown.problem = about.join(" ");
        }
        shown.waits_for = waits_for(router, is_applied(router));
        shown.reaches = (connected.iter())
            .filter(|(other, _)| other.id != site.id)
            .map(|(other, to)| {
                let both = [router.id(), to.id()];
                let overlap = (overlaps.iter())
                    .any(|(a, b, _)| a != b && both.contains(a) && both.contains(b));
                let ready = |r: &Router| r.not_ready(is_applied(r)).is_none();
                Reach {
                    site: other.id,
                    problem: match (overlap, ready(router) && ready(to)) {
                        (true, _) => "Their networks overlap".into(),
                        (_, false) => "Not connected yet".into(),
                        _ => reach(router, to).err().unwrap_or_default(),
                    },
                }
            })
            .collect();
        shown
    });
    Ok(Connections {
        sites: sites.collect(),
    })
}

/// What someone still has to do for a site, or wait for.
fn waits_for(router: &Router, applied: bool) -> String {
    if let Some(reason) = router.not_ready(applied) {
        return reason;
    }
    if !router.reports_routes() {
        return "Its networks may have to be approved in the admin console of Tailscale. The agent \
                has to be updated to see that here."
            .into();
    }
    let open = lacks(router.offers(), &router.status().routes);
    if open.is_empty() {
        return String::new();
    }
    format!("Approve {open} in the admin console of Tailscale")
}

fn lacks(wanted: &[String], routes: &[String]) -> String {
    let missing = wanted.iter().filter(|r| !routes.contains(r));
    missing
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Whether a router gets to the networks of another one, going by what it says itself.
fn reach(from: &Router, to: &Router) -> Text<()> {
    if !may_meet(from, to) {
        return Err("In another tailnet".into());
    }
    let (from, there) = (from, to.status());
    let peers = from.status().peers;
    let peer = peers.iter().find(|p| there.addresses.contains(&p.address));
    let peer = peer.ok_or("Not visible, maybe because of the access rules of the tailnet")?;
    if !peer.online {
        return Err("Offline in the tailnet".into());
    }
    if !from.reports_routes() {
        return Err("Unknown until the agent is updated".into());
    }
    let missing = lacks(to.offers(), &peer.routes);
    if missing.is_empty() {
        return Ok(());
    }
    Err(
        match to.reports_routes() && lacks(to.offers(), &there.routes).is_empty() {
            true => {
                format!("Does not get {missing}, maybe because of the access rules of the tailnet")
            }
            false => format!("{missing} waits for approval in the tailnet"),
        },
    )
}

/// The settings that connect a router, or no longer do without networks.
fn change(router: &Router, networks: &[String], request: &ConnectSitesRequest) -> Text<Tailscale> {
    let old = router.wanted();
    if networks.is_empty() {
        let old = old.cloned().unwrap_or_default();
        return Ok(Tailscale {
            advertise_routes: Vec::new(),
            accept_routes: false,
            ..old
        });
    }
    let possible = check(router)?;
    let known = |n: &String| {
        possible.iter().any(|(network, _)| network == n) || router.offers().contains(n)
    };
    if let Some(network) = networks.iter().find(|n| !known(n)) {
        return Err(format!("{} does not have {network}", router.name()));
    }
    let mut new = old.cloned().unwrap_or_else(|| Tailscale {
        auth_key: request.auth_key.clone(),
        login_server: request.login_server.clone(),
        ..Default::default()
    });
    new.advertise_routes = networks.to_vec();
    new.accept_routes = true;
    check_tailscale(&mut new, old)?;
    Ok(new)
}

async fn connect(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    Body(request): Body<ConnectSitesRequest>,
) -> Result<StatusCode> {
    save(&app, access.org, &access.actor.name, &request).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn save(app: &App, org: i64, actor: &str, request: &ConnectSitesRequest) -> Result<()> {
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let mut fleet = Fleet::load(app, org).await?;
    let mut seen = HashSet::new();
    let mut changed = HashMap::new();
    for item in &request.sites {
        let site = fleet.sites.iter().find(|s| s.id == item.id);
        let site = site.ok_or_else(|| missing("site"))?;
        if !seen.insert(site.id) {
            return Err(refuse("A site is listed twice"));
        }
        if item.networks.is_empty() && !fleet.at(site.id).any(|r| r.is_connected()) {
            continue;
        }
        let about = |problem: String| refuse(format!("{}: {problem}", site.name));
        let router = fleet.gateway(site.id).map_err(about)?;
        let device = &router.known.device;
        // `known` goes on without settings that it cannot open.
        let sealed = device.sealed_settings.as_deref();
        open_device(Some(vault), device.id, &device.settings, sealed).map_err(refuse)?;
        let new = change(router, &item.networks, request).map_err(about)?;
        if Some(&new) != router.wanted() {
            changed.insert(device.id, new);
        }
    }
    let mut new = HashSet::new();
    for router in &mut fleet.routers {
        if let Some(tailscale) = changed.remove(&router.id()) {
            router.known.settings.tailscale = Some(tailscale);
            new.insert(router.id());
        }
    }
    // Those that were there before are no reason to refuse something else.
    let overlaps = (fleet.overlaps().into_iter())
        .filter(|(a, b, _)| [a, b].iter().any(|id| new.contains(id)))
        .map(|(_, _, text)| text);
    // Who only leaves makes nothing worse.
    let joins = |r: &Router| new.contains(&r.id()) && r.is_connected();
    if fleet.routers.iter().any(joins) {
        let overlaps: Vec<String> = overlaps.take(MAX_REASONS).collect();
        if !overlaps.is_empty() {
            return Err(refuse(format!(
                "{} Networks of connected sites have to be different, so change one of them \
                 first. Nothing was changed.",
                overlaps.join(" ")
            )));
        }
        if let Some(reason) = fleet.apart(&new) {
            return Err(refuse(reason));
        }
    }

    let mut tx = app.0.db.begin().await?;
    for router in fleet.routers.iter().filter(|r| new.contains(&r.id())) {
        let device = &router.known.device;
        let same: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM device WHERE id = $1 AND site_id = $2 AND approved
             AND settings = $3 AND sealed_settings IS NOT DISTINCT FROM $4 FOR NO KEY UPDATE",
        )
        .bind(device.id)
        .bind(device.site_id)
        .bind(&device.settings)
        .bind(&device.sealed_settings)
        .fetch_optional(&mut *tx)
        .await?;
        if same.is_none() {
            return Err(refuse(
                "Someone else changed these settings, reload the page",
            ));
        }
        store_device(vault, &mut *tx, device.id, &router.known.settings).await?;
        let (about, kind) = (About::Device(device.id), EventKind::SettingsSaved);
        let detail = match router.is_connected() {
            true => "connects its site",
            false => "disconnects its site",
        };
        events::record(&mut tx, about, kind, actor, detail).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Of the sites where applying would change Tailscale.
async fn preview(
    State(app): State<App>,
    Extension(access): Extension<Access>,
) -> Result<Proto<Preview>> {
    let plans = fleet::plans(&app, Some(access.org), None).await?;
    let sites: BTreeSet<i64> = (plans.iter())
        .filter(|p| p.device.approved && p.settings.tailscale != p.current.tailscale)
        .map(|p| p.device.site_id)
        .collect();
    preview_of(&app, &access, &sites.into_iter().collect::<Vec<_>>()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Error;
    use crate::samples::{app_with_router, defaults, section};
    use openwrt_mgmt_proto::Message;
    use openwrt_mgmt_proto::portal::connect_sites_request;
    use openwrt_mgmt_proto::settings::DeviceSettings;
    use openwrt_mgmt_proto::v1::{Interface, TailscalePeer};
    use sqlx::PgPool;

    /// A router with this LAN, in the tailnet as the machine with this number.
    fn report(lan: &str, number: u32, peers: Vec<TailscalePeer>, routes: &[&str]) -> Report {
        let mut report = defaults();
        for package in &mut report.config {
            for section in package.sections.iter_mut().filter(|s| s.name == "lan") {
                *section = self::section(
                    "interface",
                    "lan",
                    &[("device", "br-lan"), ("proto", "static"), ("ipaddr", lan)],
                );
            }
        }
        report.tailscale = (number > 0).then(|| TailscaleStatus {
            version: "1.106.8".into(),
            state: "Running".into(),
            tailnet: "example.com".into(),
            addresses: vec![format!("100.64.0.{number}")],
            routes: routes.iter().map(|r| r.to_string()).collect(),
            peers,
            ..Default::default()
        });
        report
    }

    fn peer(number: u32, routes: &[&str]) -> TailscalePeer {
        TailscalePeer {
            name: format!("machine{number}"),
            address: format!("100.64.0.{number}"),
            online: true,
            routes: routes.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        }
    }

    struct Org {
        app: App,
        id: i64,
        /// The site and router of each place.
        places: Vec<(i64, i64)>,
    }

    impl Org {
        async fn new(db: &PgPool, places: usize) -> Self {
            app_with_router(db).await;
            let id = sqlx::query_scalar("SELECT id FROM org");
            let id: i64 = id.fetch_one(db).await.unwrap();
            for number in 1..places {
                let query = "WITH added AS (INSERT INTO site (org_id, name) VALUES ($1, $2)
                         RETURNING id, org_id)
                     INSERT INTO device (org_id, site_id, public_key, approved, hostname)
                     SELECT org_id, id, sha256(id::text::bytea), true, 'router' FROM added";
                let name = format!("Shop {number}");
                let query = sqlx::query(query).bind(id).bind(name);
                query.execute(db).await.unwrap();
            }
            let query = "UPDATE device SET protocol_version = 10";
            sqlx::query(query).execute(db).await.unwrap();
            let query = "SELECT site_id, id FROM device ORDER BY id";
            let places = sqlx::query_as(query).fetch_all(db).await.unwrap();
            let config = crate::Config {
                public_url: "https://portal.example".into(),
                admin_password: Some("correct horse battery".into()),
                encryption_key: Some("5a".repeat(32)),
                ..Default::default()
            };
            let app = App::new(db.clone(), config).unwrap();
            Self { app, id, places }
        }

        async fn says(&self, place: usize, report: Report) {
            let device = self.places[place].1;
            sqlx::query("UPDATE device SET inventory = $2 WHERE id = $1")
                .bind(device)
                .bind(report.encode_to_vec())
                .execute(&self.app.0.db)
                .await
                .unwrap();
            self.app.0.online.pretend(device, report);
        }

        async fn connect(&self, places: &[(usize, &[&str])]) -> Text<()> {
            let site = |(place, networks): &(usize, &[&str])| connect_sites_request::Site {
                id: self.places[*place].0,
                networks: networks.iter().map(|n| n.to_string()).collect(),
            };
            let request = ConnectSitesRequest {
                sites: places.iter().map(site).collect(),
                auth_key: "tskey-auth-x".into(),
                ..Default::default()
            };
            match save(&self.app, self.id, "ann", &request).await {
                Ok(()) => Ok(()),
                Err(Error::Refused(_, reason)) => Err(reason.into()),
                Err(_) => panic!(),
            }
        }

        /// As if the routers had what their settings ask for.
        async fn apply(&self) {
            let db = &self.app.0.db;
            let vault = self.app.0.vault.as_ref().unwrap();
            for plan in fleet::plans(&self.app, None, None).await.unwrap() {
                let place = fleet::revision_place(plan.device.id, 1);
                let query = "INSERT INTO revision (org_id, device_id, number, rollout, first,
                         overwrite, state, config)
                     SELECT org_id, id, 1, 1, true, false, 'applied', $2 FROM device WHERE id = $1";
                sqlx::query(query)
                    .bind(plan.device.id)
                    .bind(vault.seal(&place, &plan.wanted.unwrap()))
                    .execute(db)
                    .await
                    .unwrap();
            }
            let query = "UPDATE device SET applied_revision = 1";
            sqlx::query(query).execute(db).await.unwrap();
        }

        async fn settings(&self, place: usize) -> DeviceSettings {
            let id = self.places[place].1;
            let device = crate::config::load_device(&self.app, id).await;
            device.ok().unwrap().settings
        }

        async fn sites(&self) -> Vec<ConnectedSite> {
            of_org(&self.app, self.id).await.ok().unwrap().sites
        }
    }

    const A: &str = "10.1.0.0/24";
    const B: &str = "10.2.0.0/24";

    #[sqlx::test]
    async fn connects_sites_and_says_what_is_left_to_do(db: PgPool) {
        let org = Org::new(&db, 2).await;
        org.says(0, report("10.1.0.1/24", 0, vec![], &[])).await;
        org.says(1, report("10.2.0.1/24", 0, vec![], &[])).await;
        let sites = org.sites().await;
        assert!(sites.iter().all(|s| s.is_new && !s.connected), "{sites:?}");
        assert_eq!(sites[0].offers[0].network, A);
        assert!(
            org.connect(&[(0, &["10.9.0.0/24"]), (1, &[B])])
                .await
                .is_err()
        );

        org.connect(&[(0, &[A]), (1, &[B])]).await.unwrap();
        let tailscale = org.settings(0).await.tailscale.unwrap();
        assert!(tailscale.accept_routes && tailscale.auth_key == "tskey-auth-x");
        assert_eq!(tailscale.advertise_routes, [A]);
        let sites = org.sites().await;
        assert!(sites.iter().all(|s| s.connected && s.problem.is_empty()));
        assert!(sites[0].waits_for.contains("apply"), "{sites:?}");
        let events = sqlx::query_scalar("SELECT count(*) FROM event");
        let events: i64 = events.fetch_one(&db).await.unwrap();
        assert_eq!(events, 2);

        // Nobody has approved the network of the second one.
        org.apply().await;
        org.says(0, report("10.1.0.1/24", 1, vec![peer(2, &[])], &[A]))
            .await;
        org.says(1, report("10.2.0.1/24", 2, vec![peer(1, &[A])], &[]))
            .await;
        let sites = org.sites().await;
        assert_eq!(sites[0].waits_for, "");
        assert!(sites[0].reaches[0].problem.contains("waits for approval"));
        assert!(sites[1].waits_for.contains("Approve 10.2.0.0/24"));
        assert_eq!(sites[1].reaches[0].problem, "");
        org.says(0, report("10.1.0.1/24", 1, vec![peer(2, &[B])], &[A]))
            .await;
        assert_eq!(org.sites().await[0].reaches[0].problem, "");
        // Older agents do not say so.
        let query = "UPDATE device SET protocol_version = 9";
        sqlx::query(query).execute(&db).await.unwrap();
        let sites = org.sites().await;
        assert!(sites[0].waits_for.contains("updated"));
        assert!(sites[0].reaches[0].problem.contains("Unknown"));

        // Disconnecting leaves the router in the tailnet.
        org.connect(&[(1, &[])]).await.unwrap();
        let tailscale = org.settings(1).await.tailscale.unwrap();
        assert!(!tailscale.accept_routes && tailscale.advertise_routes.is_empty());
        let sites = org.sites().await;
        assert!(!sites[1].connected && sites[1].waits_for.contains("apply"));
        assert!(sites[0].reaches.is_empty());
    }

    #[sqlx::test]
    async fn refuses_overlaps_before_anything_changes(db: PgPool) {
        let org = Org::new(&db, 3).await;
        org.says(0, report("192.168.1.1/24", 0, vec![], &[])).await;
        org.says(1, report("192.168.1.1/24", 0, vec![], &[])).await;
        org.says(2, report("10.3.0.1/24", 0, vec![], &[])).await;
        let lan: &[&str] = &["192.168.1.0/24"];
        let all = [(0, lan), (1, lan), (2, &["10.3.0.0/24"] as &[&str])];
        let reason = org.connect(&all).await.unwrap_err();
        assert!(reason.contains("192.168.1.0/24 of router at Shop 1 overlaps with lan"));
        for place in 0..3 {
            assert_eq!(org.settings(place).await, DeviceSettings::default());
        }

        // The router in front of a site is on the way to the server.
        let mut behind = report("10.3.0.1/24", 0, vec![], &[]);
        behind.interfaces.push(Interface {
            name: "wan".into(),
            addresses: vec!["192.168.1.20/24".into()],
            ..Default::default()
        });
        org.says(2, behind).await;
        let reason = org.connect(&[(0, lan), (2, &["10.3.0.0/24"])]).await;
        assert!(reason.unwrap_err().contains("wan"));

        // So does what a machine offers that is not from here.
        let foreign = peer(9, &["10.3.0.0/16"]);
        let mut there = report("10.3.0.1/24", 3, vec![foreign], &[]);
        org.says(2, there.clone()).await;
        let reason = org.connect(&[(2, &["10.3.0.0/24"])]).await.unwrap_err();
        assert!(reason.contains("without settings from here"), "{reason}");
        there.tailscale.as_mut().unwrap().state = "Stopped".into();
        org.says(2, there).await;
        let reason = org.connect(&[(2, &["10.3.0.0/24"])]).await.unwrap_err();
        assert!(reason.contains("machine9"), "{reason}");

        // An overlap that comes later is shown, and part of the review.
        org.says(2, report("10.3.0.1/24", 0, vec![], &[])).await;
        org.connect(&[(0, lan), (2, &["10.3.0.0/24"])])
            .await
            .unwrap();
        org.says(2, report("192.168.1.1/24", 0, vec![], &[])).await;
        assert!(org.sites().await[0].problem.contains("overlaps"));
        let sites: Vec<i64> = org.places.iter().map(|p| p.0).collect();
        let preview = preview_of(&org.app, &Access::for_tests(org.id), &sites)
            .await
            .ok()
            .unwrap()
            .0;
        let warned = |p: &&openwrt_mgmt_proto::portal::PlannedChange| {
            p.warnings.iter().any(|w| w.contains("overlaps"))
        };
        assert_eq!(preview.changes.iter().filter(warned).count(), 2);
        // Someone who only knows one of them learns that much, but not where.
        let limited = Access::for_tests_at(org.id, sites[0]);
        let preview = preview_of(&org.app, &limited, &sites[..1]).await;
        let preview = preview.ok().unwrap().0;
        assert_eq!(preview.changes.iter().filter(warned).count(), 1);
        assert!(!format!("{preview:?}").contains("Shop"));
        // It must still be possible to get out of it.
        org.connect(&[(0, &[])]).await.unwrap();
    }

    #[sqlx::test]
    async fn a_network_is_free_once_the_router_stopped_offering_it(db: PgPool) {
        let org = Org::new(&db, 2).await;
        org.says(0, report("10.1.0.1/24", 0, vec![], &[])).await;
        org.says(1, report("10.1.0.1/24", 0, vec![], &[])).await;
        org.connect(&[(0, &[A])]).await.unwrap();
        org.says(0, report("10.1.0.1/24", 1, vec![], &[A])).await;
        // Whichever router gets its config first, the other one must not lose its LAN.
        let swap: &[(usize, &[&str])] = &[(0, &[]), (1, &[A])];
        assert!(org.connect(swap).await.is_err());
        org.connect(&[(0, &[])]).await.unwrap();
        let reason = org.connect(&[(1, &[A])]).await.unwrap_err();
        assert!(reason.contains("until its change is applied"), "{reason}");
        org.says(0, report("10.1.0.1/24", 1, vec![], &[])).await;
        org.connect(&[(1, &[A])]).await.unwrap();
    }

    #[sqlx::test]
    async fn needs_one_gateway_in_the_same_tailnet(db: PgPool) {
        let org = Org::new(&db, 2).await;
        assert!(org.connect(&[(0, &[A])]).await.is_err());
        org.says(0, report("10.1.0.1/24", 0, vec![], &[])).await;
        org.says(1, report("10.2.0.1/24", 0, vec![], &[])).await;
        org.connect(&[(0, &[A])]).await.unwrap();
        org.says(0, report("10.1.0.1/24", 1, vec![], &[A])).await;
        let vault = org.app.0.vault.as_ref().unwrap();
        let elsewhere = DeviceSettings {
            tailscale: Some(Tailscale::default()),
            ..Default::default()
        };
        store_device(vault, &db, org.places[1].1, &elsewhere)
            .await
            .unwrap();
        let mut other = report("10.2.0.1/24", 2, vec![], &[]);
        other.tailscale.as_mut().unwrap().tailnet = "other.example".into();
        org.says(1, other).await;
        let reason = org.connect(&[(1, &[B])]).await.unwrap_err();
        assert!(reason.contains("different tailnets"), "{reason}");

        // Two gateways, and none.
        let query = "UPDATE device SET site_id = $1";
        let site = org.places[0].0;
        sqlx::query(query).bind(site).execute(&db).await.unwrap();
        let empty = org.connect(&[(1, &[B])]).await.unwrap_err();
        assert!(empty.contains("no router"), "{empty}");
        let query = "UPDATE device SET sealed_settings = NULL";
        sqlx::query(query).execute(&db).await.unwrap();
        let two = org.connect(&[(0, &[A])]).await.unwrap_err();
        assert!(two.contains("several gateways"), "{two}");
    }
}
