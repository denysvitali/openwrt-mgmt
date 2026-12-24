//! Settings that several sites share.
//!
//! What a site gets from elsewhere becomes part of its own settings, so nothing
//! else has to know where they come from. Each item gets an id of the site,
//! because ids end up in the names of sections. An item that the site has
//! already, by its name, stays as it is: its devices know that password.

use crate::auth::{Access, SiteId};
use crate::edits::addresses;
use crate::events::{self, About};
use crate::http::{Body, Result, missing, refuse};
use crate::own::is_from_site;
use crate::render::{Subnet, check_site};
use crate::{App, edits, fleet};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Router};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{CopySettingsRequest, EventKind};
use openwrt_mgmt_proto::settings::{Network, SiteSettings, Wifi};
use openwrt_mgmt_proto::v1::Report;
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};

pub fn routes() -> Router<App> {
    Router::new().route("/api/sites/{id}/copy", post(copy))
}

/// Which item of the site stands for an item from elsewhere. If the site has no
/// such item, it left it out.
type Links = HashMap<u32, u32>;

/// Changes the fields that still are what they were.
macro_rules! follow {
    ($mine:expr, $was:expr, $now:expr, $kind:ident { $($field:ident),* }, except $($own:ident),*) => {
        // Does not compile if a field is in neither list.
        let $kind { $($own: _,)* $($field: _),* } = $now;
        $(if $mine.$field == $was.$field {
            $mine.$field.clone_from(&$now.$field);
        })*
    };
}

fn follow_network(mine: &mut Network, was: &Network, now: &Network) {
    follow!(
        mine, was, now,
        Network { name, vlan, reaches_lan, without_internet, reached_from_lan },
        // Sites may be connected, so each has addresses of its own.
        except id, address
    );
}

fn follow_wifi(mine: &mut Wifi, was: &Wifi, now: &Wifi) {
    let password = mine.password.clone();
    follow!(
        mine, was, now,
        Wifi { ssid, security, password, bands, network, hidden, isolate, disabled, fast_roaming },
        except id
    );
    // It became an open one elsewhere, but the site wants a password.
    if mine.password.is_empty() {
        mine.password = password;
    }
}

/// Brings a change of shared settings to a site, field by field. What the site
/// changed stays, and so does what it left out.
fn follow(
    site: &mut SiteSettings,
    links: &mut Links,
    old: &SiteSettings,
    new: &SiteSettings,
    taken: &mut Taken,
) -> std::result::Result<(), String> {
    if site.country == old.country && !new.country.is_empty() {
        site.country.clone_from(&new.country);
    }
    let before = links.clone();
    let ids = |s: &SiteSettings| -> BTreeSet<u32> {
        let networks = s.networks.iter().map(|n| n.id);
        networks.chain(s.wifi.iter().map(|w| w.id)).collect()
    };
    for gone in ids(old).difference(&ids(new)) {
        if let Some(id) = links.remove(gone) {
            site.networks.retain(|n| n.id != id);
            site.wifi.retain(|w| w.id != id);
        }
    }

    for now in &new.networks {
        if let Some(id) = links.get(&now.id) {
            let mine = site.networks.iter_mut().find(|n| n.id == *id);
            let was = old.networks.iter().find(|n| n.id == now.id);
            if let (Some(mine), Some(was)) = (mine, was) {
                follow_network(mine, was, now);
            }
            continue;
        }
        let is_linked = |n: &&Network| links.values().any(|id| *id == n.id);
        let mut same = site.networks.iter().filter(|n| n.name == now.name);
        let id = match same.find(|n| !is_linked(n)) {
            Some(same) => same.id,
            None => {
                let address = taken.free(now)?;
                let id = next_id(site);
                site.networks.push(Network {
                    id,
                    address,
                    ..now.clone()
                });
                id
            }
        };
        links.insert(now.id, id);
    }

    // One of the site may stand for several from elsewhere, one for each band.
    let own: BTreeSet<String> = (site.wifi.iter())
        .filter(|w| !links.values().any(|id| *id == w.id))
        .map(|w| w.ssid.clone())
        .collect();
    for now in &new.wifi {
        let network = site_network(site, links, now.network);
        if let Some(id) = links.get(&now.id) {
            let mine = site.wifi.iter_mut().find(|w| w.id == *id);
            let was = old.wifi.iter().find(|w| w.id == now.id);
            if let (Some(mine), Some(was)) = (mine, was) {
                let was = Wifi {
                    // Where the site had it then.
                    network: match was.network {
                        0 => 0,
                        n => before.get(&n).copied().unwrap_or(u32::MAX),
                    },
                    ..was.clone()
                };
                if network.is_none() && mine.network == was.network {
                    return Err(format!(
                        "{} moves to a network that this site left out",
                        mine.ssid
                    ));
                }
                let network = network.unwrap_or(mine.network);
                follow_wifi(
                    mine,
                    &was,
                    &Wifi {
                        network,
                        ..now.clone()
                    },
                );
            }
            continue;
        }
        let is_linked = |w: &&Wifi| links.values().any(|id| *id == w.id);
        let mut same = site.wifi.iter().filter(|w| w.ssid == now.ssid);
        let id = match same.find(|w| !is_linked(w)) {
            Some(same) => same.id,
            None => {
                let id = next_id(site);
                if let Some(network) = network.filter(|_| !own.contains(&now.ssid)) {
                    site.wifi.push(Wifi {
                        id,
                        network,
                        ..now.clone()
                    });
                }
                id
            }
        };
        links.insert(now.id, id);
    }
    recheck(site)
}

/// What the site calls a network from elsewhere, unless it left it out.
fn site_network(site: &SiteSettings, links: &Links, network: u32) -> Option<u32> {
    if network == 0 {
        return Some(0);
    }
    let id = links.get(&network).copied();
    id.filter(|id| site.networks.iter().any(|n| n.id == *id))
}

/// Everything has its id already, so there is nothing newer to compare with.
fn recheck(site: &mut SiteSettings) -> std::result::Result<(), String> {
    *site = check_site(site.clone(), site)?;
    Ok(())
}

fn next_id(site: &mut SiteSettings) -> u32 {
    site.last_id += 1;
    site.last_id
}

/// The first and last address of all networks of an org, in order.
#[derive(Default)]
struct Taken(Vec<(u64, u64)>);

impl Taken {
    fn add(&mut self, subnet: Subnet) {
        let size = 1u64 << (32 - subnet.prefix);
        let first = u64::from(subnet.address.to_bits()) & !(size - 1);
        let range = (first, first + size - 1);
        let place = self.0.partition_point(|r| *r < range);
        self.0.insert(place, range);
    }

    /// The address of the network, or else the next one that no site has.
    fn free(&mut self, network: &Network) -> std::result::Result<String, String> {
        let wanted = Subnet::parse(&network.address).ok_or("A network has no valid address")?;
        let size = 1u64 << (32 - wanted.prefix);
        let host = u64::from(wanted.address.to_bits()) & (size - 1);
        let mut first = u64::from(wanted.address.to_bits()) - host;
        for (start, end) in &self.0 {
            if *start > first + size - 1 {
                break;
            }
            if *end >= first {
                first = (end + 1).next_multiple_of(size);
            }
        }
        let found = u32::try_from(first + host).ok().map(|bits| Subnet {
            address: bits.into(),
            prefix: wanted.prefix,
        });
        let found = found.filter(|s| s.address.is_private()).ok_or_else(|| {
            format!(
                "There is no free address for {} after {}",
                network.name, network.address
            )
        })?;
        self.add(found);
        Ok(format!("{}/{}", found.address, found.prefix))
    }
}

struct Site {
    id: i64,
    name: String,
    settings: SiteSettings,
}

type SiteRow = (i64, String, Option<Vec<u8>>);

/// All sites of an org. Nobody else changes them before the transaction ends.
async fn lock(app: &App, tx: &mut PgConnection, org: i64) -> Result<Vec<Site>> {
    let rows: Vec<SiteRow> = sqlx::query_as(
        "SELECT id, name, settings FROM site WHERE org_id = $1 ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(org)
    .fetch_all(tx)
    .await?;
    let sites = rows.into_iter().map(|(id, name, sealed)| {
        let settings = fleet::open_site(app, id, sealed.as_deref())?;
        Ok(Site { id, name, settings })
    });
    let sites: std::result::Result<_, String> = sites.collect();
    sites.map_err(refuse)
}

/// Also what the routers have besides the networks of their sites.
async fn taken(tx: &mut PgConnection, org: i64, sites: &[Site]) -> Result<Taken> {
    let mut taken = Taken::default();
    let networks = sites.iter().flat_map(|s| &s.settings.networks);
    for subnet in networks.filter_map(|n| Subnet::parse(&n.address)) {
        taken.add(subnet);
    }
    let query = "SELECT inventory FROM device WHERE org_id = $1 AND inventory IS NOT NULL";
    let inventories: Vec<Vec<u8>> = sqlx::query_scalar(query).bind(org).fetch_all(tx).await?;
    for report in inventories.iter().filter_map(|i| Report::decode(&**i).ok()) {
        let own = edits::sections(&report, "network")
            .filter(|s| s.r#type == "interface" && !is_from_site(&s.name))
            .flat_map(addresses);
        let all = own.chain([report.lan_address.clone()]);
        let all = all.filter_map(|a| Subnet::parse(&a));
        // One like 10.0.0.0/8 of a VPN would leave nothing.
        for subnet in all.filter(|s| s.prefix >= 16) {
            taken.add(subnet);
        }
    }
    Ok(taken)
}

async fn store(app: &App, tx: &mut PgConnection, site: &Site) -> Result<()> {
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    sqlx::query(
        "UPDATE site SET settings = $2, settings_version = settings_version + 1 WHERE id = $1",
    )
    .bind(site.id)
    .bind(vault.seal(&fleet::site_place(site.id), &site.settings))
    .execute(tx)
    .await?;
    Ok(())
}

/// Adds the Wi-Fi and networks of another site, once.
async fn copy(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Body(request): Body<CopySettingsRequest>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let mut sites = lock(&app, &mut tx, access.org).await?;
    let mut taken = taken(&mut tx, access.org, &sites).await?;
    let from = sites.iter().find(|s| s.id == request.from && s.id != id);
    let from = from.ok_or_else(|| missing("other site"))?;
    let (name, settings) = (from.name.clone(), from.settings.clone());
    let site = sites.iter_mut().find(|s| s.id == id);
    let site = site.ok_or_else(|| missing("site"))?;
    let (mut links, nothing) = (Links::new(), SiteSettings::default());
    follow(
        &mut site.settings,
        &mut links,
        &nothing,
        &settings,
        &mut taken,
    )
    .map_err(refuse)?;
    store(&app, &mut tx, site).await?;
    let kind = EventKind::SettingsCopied;
    events::record(&mut tx, About::Site(id), kind, &access.actor.name, &name).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::settings::{Band, Security};

    fn network(id: u32, name: &str, vlan: u32) -> Network {
        Network {
            id,
            name: name.into(),
            vlan,
            address: format!("10.0.{vlan}.1/24"),
            ..Default::default()
        }
    }

    fn wifi(id: u32, ssid: &str, network: u32) -> Wifi {
        Wifi {
            id,
            ssid: ssid.into(),
            password: format!("password of {ssid}"),
            security: Security::Wpa2.into(),
            bands: vec![Band::Band5g.into()],
            network,
            ..Default::default()
        }
    }

    /// Guests with their Wi-Fi, and Home.
    fn shared() -> SiteSettings {
        SiteSettings {
            country: "CH".into(),
            networks: vec![network(1, "Guests", 20)],
            wifi: vec![wifi(2, "Home", 0), wifi(3, "Visitors", 1)],
            last_id: 3,
            ..Default::default()
        }
    }

    #[test]
    fn adds_what_a_site_lacks_and_keeps_what_it_has() {
        let mut home = wifi(7, "Home", 0);
        home.password = "another password".into();
        let mut site = SiteSettings {
            wifi: vec![home.clone()],
            last_id: 9,
            ..Default::default()
        };
        let (mut links, mut taken) = (Links::new(), Taken::default());
        // Of another site and of a router.
        for address in ["10.0.20.1/24", "10.0.21.200/25", "10.0.0.1/8"] {
            taken.add(Subnet::parse(address).unwrap());
        }
        let none = SiteSettings::default();
        let full = follow(&mut site.clone(), &mut links, &none, &shared(), &mut taken);
        assert!(full.unwrap_err().contains("no free address"));

        taken.0.retain(|(first, last)| last - first < 1 << 10);
        let mut links = Links::new();
        follow(&mut site, &mut links, &none, &shared(), &mut taken).unwrap();
        assert_eq!(site.country, "CH");
        assert_eq!(site.wifi[0], home);
        // Everything new has an id that the site never had.
        assert_eq!(site.networks[0].id, 10);
        assert_eq!(site.networks[0].address, "10.0.22.1/24");
        let visitors = Wifi {
            id: 11,
            network: 10,
            ..wifi(3, "Visitors", 1)
        };
        assert_eq!(site.wifi[1..], [visitors]);
        assert_eq!(site.last_id, 11);
        assert_eq!(links, Links::from([(1, 10), (2, 7), (3, 11)]));

        // Nothing is added twice.
        let before = site.clone();
        follow(&mut site, &mut Links::new(), &none, &shared(), &mut taken).unwrap();
        assert_eq!(site, before);
        let mut twice = shared();
        twice.wifi.push(wifi(4, "Home", 0));
        let mut again = Links::new();
        follow(&mut site, &mut again, &none, &twice, &mut taken).unwrap();
        assert_eq!(site.wifi, before.wifi);
    }

    #[test]
    fn a_vlan_in_use_is_refused() {
        let mut site = SiteSettings {
            networks: vec![network(1, "Cameras", 20)],
            last_id: 1,
            ..Default::default()
        };
        let none = SiteSettings::default();
        let mut taken = Taken::default();
        let result = follow(&mut site, &mut Links::new(), &none, &shared(), &mut taken);
        assert_eq!(result.unwrap_err(), "Guests: VLAN 20 is used twice");
    }
}
