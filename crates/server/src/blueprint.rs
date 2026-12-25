//! Settings that several sites share.
//!
//! What a site gets from elsewhere becomes part of its own settings, so nothing
//! else has to know where they come from. Each item gets an id of the site,
//! because ids end up in the names of sections. An item that the site has
//! already, by its name, stays as it is: its devices know that password.
//!
//! Saving a blueprint changes its sites in the same transaction. Whatever is the
//! same in both follows it, and what a site has changed does not.

use crate::auth::{Access, BlueprintId, SiteId};
use crate::config::preview_of;
use crate::edits::addresses;
use crate::events::{self, About};
use crate::http::{Body, Proto, Result, missing, refuse};
use crate::orgs::check_name;
use crate::own::is_from_site;
use crate::render::{Subnet, check_site, hide_passwords};
use crate::{App, edits, fleet};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Extension, Router};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{
    AddBlueprintRequest, Blueprint, BlueprintDetail, BlueprintSite, CopySettingsRequest, EventKind,
    FollowRequest, Inherited, JoinBlueprintRequest, Preview, SaveSiteRequest, SiteDetail,
};
use openwrt_mgmt_proto::settings::{
    BlueprintLinks, Network, Security, SiteSettings, Wifi, WifiPassword,
};
use openwrt_mgmt_proto::v1::Report;
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/blueprints", post(add))
        .route("/api/blueprints/{id}", get(show).put(save).delete(remove))
        .route("/api/blueprints/{id}/preview", get(preview))
        .route(
            "/api/sites/{id}/blueprint",
            put(join).post(take_over).delete(leave),
        )
        .route("/api/sites/{id}/copy", post(copy))
}

/// Of one org.
const MAX_BLUEPRINTS: i64 = 100;
/// Each needs addresses of its own in each site.
const MAX_NETWORKS: usize = 32;

/// Which item of the site stands for an item from elsewhere. If the site has no
/// such item, it left it out.
type Links = HashMap<u32, u32>;

/// One function changes the fields that still are what they were, and the other
/// says which are different.
macro_rules! shared {
    ($kind:ident: $follow:ident, $changed:ident, [$($field:ident: $label:literal),*],
        except [$($own:ident),*]) => {
        fn $follow(mine: &mut $kind, was: &$kind, now: &$kind) {
            // Does not compile if a field is in neither list.
            let $kind { $($own: _,)* $($field: _),* } = now;
            $(if mine.$field == was.$field {
                mine.$field.clone_from(&now.$field);
            })*
        }

        fn $changed(mine: &$kind, now: &$kind) -> Vec<&'static str> {
            let mut changed = Vec::new();
            $(if mine.$field != now.$field {
                changed.push($label);
            })*
            changed
        }
    };
}

shared!(
    Network: follow_network, changed_network,
    [
        name: "name",
        vlan: "VLAN",
        without_internet: "internet access",
        reaches_lan: "access to the LAN",
        reached_from_lan: "access from the LAN",
        ipv6: "IPv6",
        dns: "DNS service",
        dns_for_all: "DNS service for all devices"
    ],
    // Sites may be connected, so each has addresses of its own.
    except [id, address]
);

shared!(
    Wifi: follow_wifi, changed_wifi,
    [
        ssid: "name",
        security: "security",
        password: "password",
        bands: "bands",
        network: "network",
        hidden: "hidden",
        isolate: "separate devices",
        disabled: "turned on or off",
        fast_roaming: "fast roaming",
        passwords: "other passwords"
    ],
    except [id]
);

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
        let passwords = site_passwords(now, |n| site_network(site, links, n));
        if let Some(id) = links.get(&now.id) {
            let mine = site.wifi.iter_mut().find(|w| w.id == *id);
            let was = old.wifi.iter().find(|w| w.id == now.id);
            if let (Some(mine), Some(was)) = (mine, was) {
                // Where the site had it then.
                let had = |n| match n {
                    0 => 0,
                    n => before.get(&n).copied().unwrap_or(u32::MAX),
                };
                let was = Wifi {
                    network: had(was.network),
                    passwords: site_passwords(was, |n| Some(had(n))).unwrap_or_default(),
                    ..was.clone()
                };
                if network.is_none() && mine.network == was.network {
                    return Err(format!(
                        "{} moves to a network that this site left out",
                        mine.ssid
                    ));
                }
                if passwords.is_none() && mine.passwords == was.passwords {
                    return Err(format!(
                        "A password of {} is for a network that this site left out",
                        mine.ssid
                    ));
                }
                let now = Wifi {
                    network: network.unwrap_or(mine.network),
                    passwords: passwords.unwrap_or_else(|| mine.passwords.clone()),
                    ..now.clone()
                };
                let password = mine.password.clone();
                follow_wifi(mine, &was, &now);
                // It is an open one now, but this site wants a password.
                if mine.password.is_empty() {
                    mine.password = password;
                }
            }
            continue;
        }
        let is_linked = |w: &&Wifi| links.values().any(|id| *id == w.id);
        let mut same = site.wifi.iter().filter(|w| w.ssid == now.ssid);
        let id = match same.find(|w| !is_linked(w)) {
            Some(same) => same.id,
            None => {
                let id = next_id(site);
                if let (Some(network), Some(passwords)) = (network, passwords)
                    && !own.contains(&now.ssid)
                {
                    site.wifi.push(Wifi {
                        id,
                        network,
                        passwords,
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

/// Makes items as they are in the blueprint, also those that the site left out.
fn take(
    site: &mut SiteSettings,
    links: &Links,
    blueprint: &SiteSettings,
    items: &[u32],
    taken: &mut Taken,
) -> std::result::Result<(), String> {
    let chosen = |id: &u32| Some(*links.get(id).filter(|_| items.contains(id))?);
    for now in &blueprint.networks {
        let Some(id) = chosen(&now.id) else { continue };
        match site.networks.iter_mut().find(|n| n.id == id) {
            Some(mine) => follow_network(mine, &mine.clone(), now),
            // As the same one as before, in case a router still has it.
            None => site.networks.push(Network {
                id,
                address: taken.free(now)?,
                ..now.clone()
            }),
        }
    }
    for now in &blueprint.wifi {
        let Some(id) = chosen(&now.id) else { continue };
        let left_out = || format!("{} needs a network that this site left out", now.ssid);
        let network = |n| site_network(site, links, n);
        let now = Wifi {
            id,
            network: network(now.network).ok_or_else(left_out)?,
            passwords: site_passwords(now, network).ok_or_else(left_out)?,
            ..now.clone()
        };
        match site.wifi.iter_mut().find(|w| w.id == id) {
            Some(mine) => *mine = now,
            None => site.wifi.push(now),
        }
    }
    recheck(site)
}

/// What a site made of each item of its blueprint.
fn compare(site: &SiteSettings, links: &Links, blueprint: &SiteSettings) -> Vec<Inherited> {
    let inherited = |item: u32, name: &String, changed: Option<(u32, Vec<&str>)>| {
        let (id, changed) = changed.unwrap_or_default();
        Inherited {
            item,
            name: name.clone(),
            id,
            changed: changed.into_iter().map(String::from).collect(),
        }
    };
    let networks = blueprint.networks.iter().map(|now| {
        let id = links.get(&now.id);
        let mine = site.networks.iter().find(|n| Some(&n.id) == id);
        let changed = mine.map(|mine| (mine.id, changed_network(mine, now)));
        inherited(now.id, &now.name, changed)
    });
    let wifi = blueprint.wifi.iter().map(|now| {
        let id = links.get(&now.id);
        let mine = site.wifi.iter().find(|w| Some(&w.id) == id);
        let changed = mine.map(|mine| {
            let network = |n| site_network(site, links, n).unwrap_or(u32::MAX);
            let now = Wifi {
                network: network(now.network),
                passwords: site_passwords(now, |n| Some(network(n))).unwrap_or_default(),
                ..now.clone()
            };
            let mut changed = changed_wifi(mine, &now);
            // It follows from the security.
            if mine.security() == Security::Open || now.security() == Security::Open {
                changed.retain(|c| *c != "password");
            }
            (mine.id, changed)
        });
        inherited(now.id, &now.ssid, changed)
    });
    networks.chain(wifi).collect()
}

/// What the site calls a network from elsewhere, unless it left it out.
fn site_network(site: &SiteSettings, links: &Links, network: u32) -> Option<u32> {
    if network == 0 {
        return Some(0);
    }
    let id = links.get(&network).copied();
    id.filter(|id| site.networks.iter().any(|n| n.id == *id))
}

/// The other passwords of a Wi-Fi from elsewhere, for the networks that the site has in place
/// of theirs. `None` if it left out one of them, as they must not lead to another one.
fn site_passwords(wifi: &Wifi, network: impl Fn(u32) -> Option<u32>) -> Option<Vec<WifiPassword>> {
    let own = |password: &WifiPassword| {
        Some(WifiPassword {
            network: match password.network {
                None => None,
                Some(id) => Some(network(id)?),
            },
            ..password.clone()
        })
    };
    wifi.passwords.iter().map(own).collect()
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

pub fn blueprint_place(id: i64) -> String {
    format!("blueprint {id}")
}

pub fn links_place(site: i64) -> String {
    format!("{} blueprint", fleet::site_place(site))
}

fn open_links(app: &App, site: i64, sealed: Option<&[u8]>) -> std::result::Result<Links, String> {
    let Some(sealed) = sealed else {
        return Ok(Links::new());
    };
    let vault = app.0.vault.as_ref().ok_or(fleet::NO_KEY)?;
    let links: BlueprintLinks = vault.open(&links_place(site), sealed)?;
    Ok(links.items)
}

struct Shared {
    name: String,
    settings: SiteSettings,
    version: i64,
}

async fn load(app: &App, db: impl sqlx::PgExecutor<'_>, org: i64, id: i64) -> Result<Shared> {
    let row: Option<(String, Option<Vec<u8>>, i64)> = sqlx::query_as(
        "SELECT name, settings, settings_version FROM blueprint WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(db)
    .await?;
    let (name, sealed, version) = row.ok_or_else(|| missing("blueprint"))?;
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let settings = sealed.map(|s| vault.open(&blueprint_place(id), &s));
    Ok(Shared {
        name,
        settings: settings.transpose().map_err(refuse)?.unwrap_or_default(),
        version,
    })
}

struct Site {
    id: i64,
    name: String,
    settings: SiteSettings,
    blueprint: Option<i64>,
    links: Links,
}

type SiteRow = (i64, String, Option<Vec<u8>>, Option<i64>, Option<Vec<u8>>);

/// All sites of an org. Nobody else changes them before the transaction ends.
async fn lock(app: &App, tx: &mut PgConnection, org: i64) -> Result<Vec<Site>> {
    let rows: Vec<SiteRow> = sqlx::query_as(
        "SELECT id, name, settings, blueprint_id, blueprint_links FROM site
         WHERE org_id = $1 ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(org)
    .fetch_all(tx)
    .await?;
    let sites = rows
        .into_iter()
        .map(|(id, name, sealed, blueprint, links)| {
            Ok(Site {
                id,
                name,
                settings: fleet::open_site(app, id, sealed.as_deref())?,
                blueprint,
                links: open_links(app, id, links.as_deref())?,
            })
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
        "UPDATE site SET settings = $2, settings_version = settings_version + 1,
         blueprint_id = $3, blueprint_links = $4 WHERE id = $1",
    )
    .bind(site.id)
    .bind(vault.seal(&fleet::site_place(site.id), &site.settings))
    .bind(site.blueprint)
    .bind(site.blueprint.map(|_| {
        let items = site.links.clone();
        vault.seal(&links_place(site.id), &BlueprintLinks { items })
    }))
    .execute(tx)
    .await?;
    Ok(())
}

/// What a site made of its blueprint, for the portal. Nothing without the key.
pub async fn inherited(app: &App, id: i64, settings: &SiteSettings) -> Result<Vec<Inherited>> {
    let row: Option<(i64, i64, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT org_id, blueprint_id, blueprint_links FROM site
         WHERE id = $1 AND blueprint_id IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(&app.0.db)
    .await?;
    let Some((org, blueprint, links)) = row.filter(|_| app.0.vault.is_some()) else {
        return Ok(Vec::new());
    };
    let Ok(links) = open_links(app, id, links.as_deref()) else {
        return Ok(Vec::new());
    };
    let shared = load(app, &app.0.db, org, blueprint).await?;
    Ok(compare(settings, &links, &shared.settings))
}

/// Checks what sites can share. The rest belongs to each site.
fn check(new: SiteSettings, old: &SiteSettings) -> std::result::Result<SiteSettings, String> {
    let devices = [&new.blocked, &new.paused];
    if !new.reservations.is_empty() || devices.iter().any(|d| !d.is_empty()) || new.without_https {
        return Err("Fixed addresses, single devices and HTTPS belong to each site".into());
    }
    if new.networks.len() > MAX_NETWORKS {
        return Err(format!("At most {MAX_NETWORKS} networks"));
    }
    check_site(new, old)
}

async fn add(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    Body(request): Body<AddBlueprintRequest>,
) -> Result<Proto<Blueprint>> {
    let name = check_name(&request.name)?;
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let mut tx = app.0.db.begin().await?;
    let mut sites = lock(&app, &mut tx, access.org).await?;
    let count = "SELECT count(*) FROM blueprint WHERE org_id = $1";
    let count: i64 = sqlx::query_scalar(count)
        .bind(access.org)
        .fetch_one(&mut *tx)
        .await?;
    if count >= MAX_BLUEPRINTS {
        return Err(refuse(format!("At most {MAX_BLUEPRINTS} blueprints")));
    }
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO blueprint (org_id, name) VALUES ($1, $2) ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(access.org)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    let id = id.ok_or_else(|| refuse("Another blueprint has this name"))?;
    if request.from_site != 0 {
        let site = sites.iter_mut().find(|s| s.id == request.from_site);
        let site = site.ok_or_else(|| missing("site"))?;
        if site.blueprint.is_some() {
            return Err(refuse("This site has a blueprint already"));
        }
        let settings = SiteSettings {
            reservations: Vec::new(),
            blocked: Vec::new(),
            paused: Vec::new(),
            without_https: false,
            ..site.settings.clone()
        };
        let settings = check(settings.clone(), &settings).map_err(refuse)?;
        let networks = settings.networks.iter().map(|n| n.id);
        let ids = networks.chain(settings.wifi.iter().map(|w| w.id));
        site.links = ids.map(|id| (id, id)).collect();
        site.blueprint = Some(id);
        store(&app, &mut tx, site).await?;
        sqlx::query("UPDATE blueprint SET settings = $2 WHERE id = $1")
            .bind(id)
            .bind(vault.seal(&blueprint_place(id), &settings))
            .execute(&mut *tx)
            .await?;
    }
    let kind = EventKind::BlueprintAdded;
    let detail = sites_text(usize::from(request.from_site != 0));
    let about = About::Blueprint(id);
    events::record(&mut tx, about, kind, &access.actor.name, &detail).await?;
    tx.commit().await?;
    Ok(Proto(Blueprint {
        id,
        name: name.into(),
    }))
}

fn sites_text(count: usize) -> String {
    match count {
        1 => "1 site".into(),
        _ => format!("{count} sites"),
    }
}

async fn show(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    BlueprintId(id): BlueprintId,
) -> Result<Proto<BlueprintDetail>> {
    let mut shared = load(&app, &app.0.db, access.org, id).await?;
    let rows: Vec<SiteRow> = sqlx::query_as(
        "SELECT id, name, settings, blueprint_id, blueprint_links FROM site
         WHERE blueprint_id = $1 ORDER BY name",
    )
    .bind(id)
    .fetch_all(&app.0.db)
    .await?;
    let mut sites = Vec::new();
    for (site, name, sealed, _, links) in rows {
        let settings = fleet::open_site(&app, site, sealed.as_deref()).map_err(refuse)?;
        let links = open_links(&app, site, links.as_deref()).map_err(refuse)?;
        let mut differences = Vec::new();
        let country = &shared.settings.country;
        if !country.is_empty() && settings.country != *country {
            differences.push("Country".to_string());
        }
        for item in compare(&settings, &links, &shared.settings) {
            if item.id == 0 {
                differences.push(format!("{} left out", item.name));
            } else if !item.changed.is_empty() {
                differences.push(format!("{}: {}", item.name, item.changed.join(", ")));
            }
        }
        sites.push(BlueprintSite {
            id: site,
            name,
            differences,
        });
    }
    hide_passwords(&mut shared.settings);
    Ok(Proto(BlueprintDetail {
        detail: Some(SiteDetail {
            name: shared.name,
            settings: Some(shared.settings),
            version: shared.version as u64,
            ..Default::default()
        }),
        sites,
    }))
}

async fn save(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    BlueprintId(id): BlueprintId,
    Body(request): Body<SaveSiteRequest>,
) -> Result<StatusCode> {
    let name = check_name(&request.name)?;
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let mut tx = app.0.db.begin().await?;
    let mut sites = lock(&app, &mut tx, access.org).await?;
    let old = load(&app, &mut *tx, access.org, id).await?;
    let new = check(request.settings.unwrap_or_default(), &old.settings).map_err(refuse)?;
    let taken_name = "SELECT EXISTS (SELECT FROM blueprint
        WHERE org_id = $1 AND name = $2 AND id <> $3)";
    let is_taken: bool = sqlx::query_scalar(taken_name)
        .bind(access.org)
        .bind(name)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if is_taken {
        return Err(refuse("Another blueprint has this name"));
    }
    let saved = sqlx::query(
        "UPDATE blueprint SET name = $2, settings = $3, settings_version = settings_version + 1
         WHERE id = $1 AND settings_version = $4",
    )
    .bind(id)
    .bind(name)
    .bind(vault.seal(&blueprint_place(id), &new))
    .bind(request.version as i64)
    .execute(&mut *tx)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(refuse(
            "Someone else changed these settings, reload the page",
        ));
    }
    let mut taken = taken(&mut tx, access.org, &sites).await?;
    let mut count = 0;
    for site in sites.iter_mut().filter(|s| s.blueprint == Some(id)) {
        count += 1;
        let before = (site.settings.clone(), site.links.clone());
        follow(
            &mut site.settings,
            &mut site.links,
            &old.settings,
            &new,
            &mut taken,
        )
        .map_err(|e| refuse(format!("In {}: {e}", site.name)))?;
        // Who edits a site that does not change need not start again.
        if before != (site.settings.clone(), site.links.clone()) {
            store(&app, &mut tx, site).await?;
        }
    }
    let (about, kind) = (About::Blueprint(id), EventKind::BlueprintSaved);
    let detail = sites_text(count);
    events::record(&mut tx, about, kind, &access.actor.name, &detail).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Its sites keep everything as their own.
async fn remove(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    BlueprintId(id): BlueprintId,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let left = sqlx::query(
        "UPDATE site SET blueprint_id = NULL, blueprint_links = NULL WHERE id IN
         (SELECT id FROM site WHERE org_id = $1 ORDER BY id FOR NO KEY UPDATE)
         AND blueprint_id = $2",
    )
    .bind(access.org)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let (about, kind) = (About::Blueprint(id), EventKind::BlueprintRemoved);
    let detail = sites_text(left.rows_affected() as usize);
    events::record(&mut tx, about, kind, &access.actor.name, &detail).await?;
    sqlx::query("DELETE FROM blueprint WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What applying would change on all routers of all its sites.
async fn preview(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    BlueprintId(id): BlueprintId,
) -> Result<Proto<Preview>> {
    let sites: Vec<i64> = sqlx::query_scalar("SELECT id FROM site WHERE blueprint_id = $1")
        .bind(id)
        .fetch_all(&app.0.db)
        .await?;
    preview_of(&app, &access, &sites).await
}

async fn join(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Body(request): Body<JoinBlueprintRequest>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let mut sites = lock(&app, &mut tx, access.org).await?;
    let shared = load(&app, &mut *tx, access.org, request.blueprint).await?;
    let mut taken = taken(&mut tx, access.org, &sites).await?;
    let site = sites.iter_mut().find(|s| s.id == id);
    let site = site.ok_or_else(|| missing("site"))?;
    if site.blueprint.is_some() {
        return Err(refuse("This site has a blueprint already"));
    }
    site.blueprint = Some(request.blueprint);
    follow(
        &mut site.settings,
        &mut site.links,
        &SiteSettings::default(),
        &shared.settings,
        &mut taken,
    )
    .map_err(refuse)?;
    store(&app, &mut tx, site).await?;
    let (about, kind) = (About::Site(id), EventKind::BlueprintJoined);
    events::record(&mut tx, about, kind, &access.actor.name, &shared.name).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The site keeps everything as its own.
async fn leave(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let name: Option<String> = sqlx::query_scalar(
        "SELECT blueprint.name FROM site JOIN blueprint ON blueprint.id = blueprint_id
         WHERE site.id = $1 FOR NO KEY UPDATE OF site",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let name = name.ok_or_else(|| refuse("This site has no blueprint"))?;
    sqlx::query("UPDATE site SET blueprint_id = NULL, blueprint_links = NULL WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let (about, kind) = (About::Site(id), EventKind::BlueprintLeft);
    events::record(&mut tx, about, kind, &access.actor.name, &name).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn take_over(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Body(request): Body<FollowRequest>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let mut sites = lock(&app, &mut tx, access.org).await?;
    let mut taken = taken(&mut tx, access.org, &sites).await?;
    let site = sites.iter_mut().find(|s| s.id == id);
    let site = site.ok_or_else(|| missing("site"))?;
    let blueprint = (site.blueprint).ok_or_else(|| refuse("This site has no blueprint"))?;
    let shared = load(&app, &mut *tx, access.org, blueprint).await?;
    let known = compare(&site.settings, &site.links, &shared.settings);
    let known = known.iter().filter(|i| request.items.contains(&i.item));
    if request.items.is_empty() || known.count() != request.items.len() {
        return Err(refuse("The blueprint changed, reload the page"));
    }
    take(
        &mut site.settings,
        &site.links,
        &shared.settings,
        &request.items,
        &mut taken,
    )
    .map_err(refuse)?;
    store(&app, &mut tx, site).await?;
    let (about, kind) = (About::Site(id), EventKind::BlueprintFollowed);
    events::record(&mut tx, about, kind, &access.actor.name, &shared.name).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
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
    fn a_site_follows_what_it_did_not_change() {
        let (none, mut taken) = (SiteSettings::default(), Taken::default());
        let (mut site, mut links) = (SiteSettings::default(), Links::new());
        site.last_id = 4;
        let old = shared();
        follow(&mut site, &mut links, &none, &old, &mut taken).unwrap();
        assert!(
            compare(&site, &links, &old)
                .iter()
                .all(|i| i.changed.is_empty())
        );
        site.networks[0].address = "10.9.0.1/24".into();
        site.wifi[1].bands = vec![Band::Band2g.into()];

        // Another password arrives, and the band of this site stays.
        let mut new = old.clone();
        new.country = "DE".into();
        new.networks[0].vlan = 30;
        new.networks[0].address = "10.0.99.1/24".into();
        new.wifi[1].password = "a new password".into();
        new.wifi[1].bands = vec![Band::Band5g.into(), Band::Band6g.into()];
        new.wifi[1].security = Security::Wpa3.into();
        follow(&mut site, &mut links, &old, &new, &mut taken).unwrap();
        assert_eq!(site.country, "DE");
        assert_eq!((site.networks[0].id, site.networks[0].vlan), (5, 30));
        assert_eq!(site.networks[0].address, "10.9.0.1/24");
        let visitors = &site.wifi[1];
        assert_eq!((visitors.id, visitors.network), (7, 5));
        assert_eq!(visitors.password, "a new password");
        assert_eq!(visitors.bands, [Band::Band2g as i32]);
        let differences = compare(&site, &links, &new);
        assert_eq!(differences[2].changed, ["bands"]);
        assert_eq!((differences[2].item, differences[2].id), (3, 7));

        // Left out here, so it does not come back by itself.
        let home = site.wifi.remove(0);
        let old = new.clone();
        new.wifi[0].hidden = true;
        new.networks.push(Network {
            address: "10.0.99.1/24".into(),
            ..network(4, "Cameras", 40)
        });
        follow(&mut site, &mut links, &old, &new, &mut taken).unwrap();
        assert_eq!(site.wifi.len(), 1);
        assert_eq!(site.networks[1].id, 8);
        assert_eq!(compare(&site, &links, &new)[2].id, 0);
        // Until someone wants it, as the same one.
        take(&mut site, &links, &new, &[2, 3], &mut taken).unwrap();
        assert_eq!((site.wifi[1].id, site.wifi[1].hidden), (home.id, true));
        assert_eq!(site.wifi[0].bands, new.wifi[1].bands);
        assert!(
            compare(&site, &links, &new)
                .iter()
                .all(|i| i.changed.is_empty())
        );

        // What the blueprint loses is gone, unless something else needs it.
        let old = new.clone();
        new.networks.pop();
        site.wifi.push(wifi(9, "Doorbell", 8));
        site.last_id = 9;
        let refused = follow(
            &mut site.clone(),
            &mut links.clone(),
            &old,
            &new,
            &mut taken,
        );
        assert_eq!(refused.unwrap_err(), "Doorbell: its network does not exist");
        site.wifi.pop();
        follow(&mut site, &mut links, &old, &new, &mut taken).unwrap();
        assert_eq!(site.networks.len(), 1);
        assert_eq!(site.last_id, 9);
    }

    #[test]
    fn a_site_can_leave_out_a_network() {
        let (none, mut taken) = (SiteSettings::default(), Taken::default());
        let (mut site, mut links) = (SiteSettings::default(), Links::new());
        let mut old = shared();
        old.wifi.pop();
        follow(&mut site, &mut links, &none, &old, &mut taken).unwrap();
        site.networks.clear();
        // Its Wi-Fi does not end up in the LAN.
        follow(&mut site, &mut links, &old, &shared(), &mut taken).unwrap();
        assert_eq!(site.wifi.len(), 1);
        let refused = take(&mut site.clone(), &links, &shared(), &[3], &mut taken);
        assert!(refused.unwrap_err().contains("left out"));
        take(&mut site, &links, &shared(), &[1, 3], &mut taken).unwrap();
        assert_eq!(site.wifi[1].network, site.networks[0].id);

        // Nor does one stay in the LAN that should leave it.
        site.wifi.pop();
        site.networks.clear();
        let mut new = shared();
        new.wifi[0].network = 1;
        let refused = follow(&mut site, &mut links, &shared(), &new, &mut taken);
        assert!(refused.unwrap_err().contains("Home moves to a network"));
    }

    #[test]
    fn passwords_lead_to_the_networks_of_the_site() {
        let (none, mut taken) = (SiteSettings::default(), Taken::default());
        let mut site = SiteSettings {
            last_id: 9,
            ..Default::default()
        };
        let mut links = Links::new();
        let mut old = shared();
        let password = |id, network| WifiPassword {
            id,
            name: format!("Person {id}"),
            password: format!("one of person {id}"),
            network,
            ..Default::default()
        };
        old.wifi[0].passwords = vec![
            password(4, None),
            password(5, Some(0)),
            password(6, Some(1)),
        ];
        follow(&mut site, &mut links, &none, &old, &mut taken).unwrap();
        let networks = |site: &SiteSettings| -> Vec<_> {
            site.wifi[0].passwords.iter().map(|p| p.network).collect()
        };
        assert_eq!(networks(&site), [None, Some(0), Some(10)]);
        let is_same = |site: &SiteSettings, links: &Links, blueprint: &SiteSettings| {
            let all = compare(site, links, blueprint);
            all.iter().all(|i| i.id != 0 && i.changed.is_empty())
        };
        assert!(is_same(&site, &links, &old));

        let mut new = old.clone();
        new.wifi[0].passwords[0].network = Some(1);
        follow(&mut site, &mut links, &old, &new, &mut taken).unwrap();
        assert_eq!(networks(&site), [Some(10), Some(0), Some(10)]);
        assert!(is_same(&site, &links, &new));

        // A site without that network does not get them for another one.
        site.networks.clear();
        site.wifi.truncate(1);
        site.wifi[0].passwords = vec![password(5, Some(0))];
        let kept = site.wifi[0].clone();
        let mut newer = new.clone();
        newer.wifi[0].passwords[1].network = None;
        follow(&mut site, &mut links, &new, &newer, &mut taken).unwrap();
        assert_eq!(site.wifi[0], kept);
        let refused = take(&mut site.clone(), &links, &newer, &[2], &mut taken);
        assert!(refused.unwrap_err().contains("left out"));
        let mut plain = newer.clone();
        plain.wifi[0].passwords = vec![password(5, Some(0))];
        let refused = follow(&mut site, &mut links, &plain, &newer, &mut taken);
        assert!(refused.unwrap_err().contains("A password of Home"));

        site.wifi.clear();
        follow(
            &mut site,
            &mut Links::from([(1, 10)]),
            &none,
            &newer,
            &mut taken,
        )
        .unwrap();
        assert!(site.wifi.is_empty());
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
