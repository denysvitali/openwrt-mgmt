//! Puts a router in the place of another one, or into another site.
//!
//! Both only change what the server wants. The router changes when an admin has
//! reviewed that and applies it, like any other change. The router that was
//! replaced stays in the archive, with all that is known about it.

use crate::auth::{Access, DeviceId};
use crate::config::{LoadedDevice, load_device, open_site, store_device};
use crate::device::Event;
use crate::events::{self, About};
use crate::http::{Proto, Result, missing, refuse};
use crate::own::{Own, is_from_site};
use crate::render::scalar;
use crate::{App, edits, fleet, rollout};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{EventKind, NewPlace};
use openwrt_mgmt_proto::settings::{Action, DeviceSettings, Edit};
use openwrt_mgmt_proto::v1::{Report, Section, option::Value};
use std::collections::HashSet;

/// Of what the old router had itself.
const MAX_MISSING: usize = 50;
/// There is one of each on a router, so it is clear which one is meant even if
/// it is not the same.
const SINGLE: [&str; 3] = ["system", "dnsmasq", "defaults"];

pub fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/devices/{id}/replace/{old}",
            get(check_replace).post(replace),
        )
        .route("/api/devices/{id}/move/{site}", get(check_move).post(move_))
}

/// The settings of a router that takes the place of another one.
struct Takeover {
    new: LoadedDevice,
    old: LoadedDevice,
    settings: DeviceSettings,
    place: NewPlace,
}

async fn plan_replace(app: &App, org: i64, id: i64, old: i64) -> Result<Takeover> {
    let query = "SELECT id FROM device WHERE id = $1 AND org_id = $2 AND archived_at IS NULL";
    let known: Option<i64> = sqlx::query_scalar(query)
        .bind(old)
        .bind(org)
        .fetch_optional(&app.0.db)
        .await?;
    known.ok_or_else(|| missing("router"))?;
    if old == id {
        return Err(refuse("Choose another router"));
    }
    // Two routers with the same addresses would get in each other's way.
    if app.0.online.contains(old) {
        return Err(refuse(
            "The other router is still online. Unplug it first, and wait until it is shown as offline.",
        ));
    }
    if app.0.online.report(id).is_none() {
        return Err(refuse(
            "This router has to be online, to see what fits. Try again in a minute.",
        ));
    }
    let (new, old) = (load_device(app, id).await?, load_device(app, old).await?);
    if !new.full_control {
        return Err(refuse("Update the agent on this router first"));
    }
    if new.settings != DeviceSettings::default() {
        return Err(refuse(
            "This router has settings of its own already, which would get lost. Undo them first.",
        ));
    }
    let (settings, place) = take_over(&old, &new.report);
    Ok(Takeover {
        new,
        old,
        settings,
        place,
    })
}

async fn check_replace(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, old)): Path<(i64, i64)>,
) -> Result<Proto<NewPlace>> {
    access.check_device(&app, old, false).await?;
    let takeover = plan_replace(&app, access.org, id, old).await?;
    Ok(Proto(takeover.place))
}

async fn replace(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, old)): Path<(i64, i64)>,
) -> Result<StatusCode> {
    access.check_device(&app, old, true).await?;
    rollout::check_own(&app, &access, &[id, old]).await?;
    replace_by(&app, access.org, &access.actor.name, id, old).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn replace_by(app: &App, org: i64, actor: &str, id: i64, old: i64) -> Result<()> {
    let takeover = plan_replace(app, org, id, old).await?;
    // Not of the old one: if it broke before it could go back, it never will.
    rollout::check_decided(app, org, &[id]).await?;
    let mut tx = app.0.db.begin().await?;
    let moves = takeover.new.site != takeover.old.site;
    prepare(&mut tx, id, moves).await?;
    let name: Option<String> = sqlx::query_scalar(
        "UPDATE device SET approved = false, archived_at = now(), replaced_by = $2,
         update_requested = false
         WHERE id = $1 AND approved AND archived_at IS NULL RETURNING hostname",
    )
    .bind(old)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    // One that was never approved has no place.
    let name = name.ok_or_else(|| missing("router"))?;
    for query in [
        "UPDATE revision SET state = 'cancelled', reason = 'Another router took its place'
         WHERE device_id = $1 AND state IN ('planned', 'queued', 'sent')",
        "UPDATE outage SET ended_at = now() WHERE device_id = $1 AND ended_at IS NULL",
        "DELETE FROM awaited_client WHERE device_id = $1",
    ] {
        sqlx::query(query).bind(old).execute(&mut *tx).await?;
    }
    fleet::release(
        &mut tx,
        &[old],
        "Another router took the place of the first one",
    )
    .await?;
    fleet::drop_orphans(&mut *tx).await?;
    settle(app, &mut tx, id, takeover.old.site, &takeover.settings).await?;
    // It is where the old one was, so it can read the same switches.
    sqlx::query(
        "UPDATE switch SET device_id = $2 WHERE device_id = $1
         AND address NOT IN (SELECT address FROM switch WHERE device_id = $2)",
    )
    .bind(old)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let kind = EventKind::Replaced;
    events::record(&mut tx, About::Device(id), kind, actor, &name).await?;
    tx.commit().await?;
    app.0.online.disconnect(old);
    // Its new site may want another agent.
    app.0.online.send(id, Event::Update);
    app.0.online.send(id, Event::Switches);
    Ok(())
}

/// The settings a router has in another site, and the names of both.
async fn plan_move(
    app: &App,
    org: i64,
    id: i64,
    site: i64,
) -> Result<(DeviceSettings, NewPlace, String)> {
    let query = "SELECT name FROM site WHERE id = $1 AND org_id = $2";
    let to: Option<String> = sqlx::query_scalar(query)
        .bind(site)
        .bind(org)
        .fetch_optional(&app.0.db)
        .await?;
    let to = to.ok_or_else(|| missing("site"))?;
    let device = load_device(app, id).await?;
    if device.site == site {
        return Err(refuse("It is in this site already"));
    }
    let from: String = sqlx::query_scalar("SELECT name FROM site WHERE id = $1")
        .bind(device.site)
        .fetch_one(&app.0.db)
        .await?;
    let old = open_site(app, device.site).await?;
    let mut settings = device.settings;
    let mut place = NewPlace::default();
    // Their numbers mean something else there.
    settings.own_networks.retain(|own| {
        if own.network != 0 {
            let network = old.networks.iter().find(|n| n.id == own.network);
            let name = network.map_or("a network", |n| &n.name);
            let lost = format!("That its network {} is {name} of the site", own.interface);
            place.lost.push(lost);
        }
        own.network == 0
    });
    for port in settings.ports.iter_mut().filter(|p| p.network != 0) {
        let network = old.networks.iter().find(|n| n.id == port.network);
        let name = network.map_or("a network of the site", |n| &n.name);
        let lost = format!(
            "That port {} is for {name}. It goes back to the LAN",
            port.name
        );
        place.lost.push(lost);
        port.network = 0;
    }
    for id in std::mem::take(&mut settings.left_out_wifi) {
        if let Some(wifi) = old.wifi.iter().find(|w| w.id == id) {
            let lost = format!("That it does not have the Wi-Fi {}", wifi.ssid);
            place.lost.push(lost);
        }
    }
    Ok((settings, place, format!("{from} → {to}")))
}

async fn check_move(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, site)): Path<(i64, i64)>,
) -> Result<Proto<NewPlace>> {
    access.check(Some(site), false, "site")?;
    Ok(Proto(plan_move(&app, access.org, id, site).await?.1))
}

async fn move_(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, site)): Path<(i64, i64)>,
) -> Result<StatusCode> {
    access.check(Some(site), true, "site")?;
    rollout::check_own(&app, &access, &[id]).await?;
    move_to(&app, access.org, &access.actor.name, id, site).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn move_to(app: &App, org: i64, actor: &str, id: i64, site: i64) -> Result<()> {
    let (settings, _, what) = plan_move(app, org, id, site).await?;
    rollout::check_decided(app, org, &[id]).await?;
    let mut tx = app.0.db.begin().await?;
    prepare(&mut tx, id, true).await?;
    settle(app, &mut tx, id, site, &settings).await?;
    let kind = EventKind::Moved;
    events::record(&mut tx, About::Device(id), kind, actor, &what).await?;
    tx.commit().await?;
    app.0.online.send(id, Event::Update);
    Ok(())
}

/// Makes sure that nothing is on its way to a router, and that nothing waits for
/// it in a site that it leaves.
async fn prepare(db: &mut sqlx::PgConnection, id: i64, leaves: bool) -> Result<()> {
    let query = "SELECT approved FROM device WHERE id = $1 FOR UPDATE";
    let approved: Option<bool> = sqlx::query_scalar(query)
        .bind(id)
        .fetch_optional(&mut *db)
        .await?;
    if approved != Some(true) {
        return Err(refuse("Approve this router first"));
    }
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM revision WHERE device_id = $1
             AND state IN ('planned', 'queued', 'sent'))",
    )
    .bind(id)
    .fetch_one(&mut *db)
    .await?;
    if busy {
        return Err(refuse(
            "A change is on its way to this router. Wait until it is done, or cancel it.",
        ));
    }
    if leaves {
        fleet::release(db, &[id], "The first router is in another site now").await?;
        // Nobody there would notice that they are back.
        sqlx::query("DELETE FROM awaited_client WHERE device_id = $1")
            .bind(id)
            .execute(db)
            .await?;
    }
    Ok(())
}

async fn settle(
    app: &App,
    db: &mut sqlx::PgConnection,
    id: i64,
    site: i64,
    settings: &DeviceSettings,
) -> Result<()> {
    sqlx::query("UPDATE device SET site_id = $2 WHERE id = $1")
        .bind(id)
        .bind(site)
        .execute(&mut *db)
        .await?;
    match &app.0.vault {
        Some(vault) => store_device(vault, db, id, settings).await?,
        // Nobody could set up anything.
        None if *settings == DeviceSettings::default() => {}
        None => return Err(refuse(fleet::NO_KEY)),
    }
    Ok(())
}

/// What fits another router of what an admin decided about the old one.
fn take_over(old: &LoadedDevice, router: &Report) -> (DeviceSettings, NewPlace) {
    let mut place = NewPlace::default();
    // Whatever is not looked at below fits any router.
    let mut settings = old.settings.clone();
    settings.edits.clear();
    for edit in &old.settings.edits {
        match fit_edit(edit, &old.settings, router) {
            Some(edit) => settings.edits.push(edit),
            // What should be gone is not there.
            None if edit.action() == Action::Remove => {}
            // Its own Wi-Fi, which was turned off.
            None if edit.package == "wireless" => {}
            None => place.lost.push(format!(
                "The change to {} ({}, {})",
                label(edit),
                edit.package,
                edit.r#type
            )),
        }
    }

    settings.radios.clear();
    let band = |report: &Report, name: &str| {
        let radio = report.radios.iter().find(|r| r.name == name)?;
        Some(scalar(radio, "band").to_string()).filter(|b| !b.is_empty())
    };
    for radio in &old.settings.radios {
        let wanted = band(&old.report, &radio.name);
        let mut free = (router.radios.iter()).filter(|r| {
            Some(scalar(r, "band")) == wanted.as_deref()
                && !settings.radios.iter().any(|s| s.name == r.name)
        });
        match free.next() {
            Some(found) => {
                let mut radio = radio.clone();
                radio.name = found.name.clone();
                settings.radios.push(radio);
            }
            None => {
                let band = wanted.map(|b| format!(", {b}")).unwrap_or_default();
                let lost = format!("Channel and power of its radio {}{band}", radio.name);
                place.lost.push(lost);
            }
        }
    }

    let interfaces: HashSet<String> = {
        let own = Own::new(&settings, router);
        own.interfaces().map(|i| i.name.clone()).collect()
    };
    settings.own_networks.retain(|own| {
        let there = interfaces.contains(&own.interface);
        if !there {
            let lost = format!(
                "What its network {} is for, as there is none",
                own.interface
            );
            place.lost.push(lost);
        }
        there
    });

    // Those that are back in the LAN are there already.
    settings.ports.retain(|port| {
        let there = router.devices.iter().any(|d| d.name == port.name);
        if !there && port.network != 0 {
            let lost = format!("The network on its port {}, as there is none", port.name);
            place.lost.push(lost);
        }
        there && port.network != 0
    });

    place.missing = missing_config(old, &settings, router);
    let lan = |device: &DeviceSettings, report: &Report| {
        let own = Own::new(device, report);
        own.lan().map(edits::addresses).unwrap_or_default()
    };
    let (before, after) = (lan(&old.settings, &old.report), lan(&settings, router));
    if !before.is_empty() && before != after {
        place.notes.push(format!(
            "Its LAN has the address {} and not {}. Fixed addresses and other routers may count on that.",
            if after.is_empty() { "of its own".into() } else { after.join(", ") },
            before.join(", ")
        ));
    }
    if settings.tailscale.is_some() {
        place.notes.push(
            "It is a new machine for Tailscale: it needs a key that still works, or a login, \
             and its networks have to be approved again."
                .into(),
        );
    }
    if settings.wireguard.is_some() {
        place.notes.push(
            "It gets another key for WireGuard, which every device on the other side needs in its \
             config."
                .into(),
        );
    }
    (settings, place)
}

fn label(edit: &Edit) -> &str {
    match edit.label.as_str() {
        "" => &edit.name,
        label => label,
    }
}

/// The same change on another router, if there is something to change.
fn fit_edit(edit: &Edit, old: &DeviceSettings, router: &Report) -> Option<Edit> {
    let mut edit = edit.clone();
    let sections = || {
        let own = edits::sections(router, &edit.package);
        own.filter(|s| s.r#type == edit.r#type && !is_from_site(&s.name))
    };
    let named = sections().find(|s| s.name == edit.name);
    if edit.action() == Action::Add {
        if named.is_some() {
            return None;
        }
    } else if named.is_none() {
        let same = |s: &&Section| s.name.is_empty() && edits::reference(s) == edit.origin;
        if sections().find(same).is_none() {
            let mut all = sections();
            let only = all
                .next()
                .filter(|_| SINGLE.contains(&edit.r#type.as_str()))?;
            if all.next().is_some() {
                return None;
            }
            if only.name.is_empty() {
                edit.origin = edits::reference(only);
            } else {
                edit.name = only.name.clone();
                edit.origin.clear();
            }
        }
    }
    // Ports have other names on another model.
    let names: &[&str] = match &*edit.package {
        "network" => &["device", "ifname", "ports"],
        "sqm" => &["interface"],
        _ => &[],
    };
    let ports = (edit.options.iter()).filter(|o| names.contains(&&*o.name));
    let mut devices = ports.flat_map(|o| match &o.value {
        Some(Value::Scalar(value)) => value.split_whitespace().collect(),
        Some(Value::List(list)) => list.values.iter().map(String::as_str).collect(),
        None => Vec::new(),
    });
    devices
        .all(|name| has_device(name, old, router))
        .then_some(edit)
}

/// Whether a router has a network device, such as br-lan.30 or lan1:t.
fn has_device(name: &str, old: &DeviceSettings, router: &Report) -> bool {
    let name = name.split(':').next().unwrap_or_default();
    let below = name.split('.').next().unwrap_or_default();
    let added = old
        .edits
        .iter()
        .filter(|e| e.package == "network" && e.r#type == "device" && e.action() == Action::Add);
    let mut added = added.flat_map(|e| &e.options);
    name.starts_with('@')
        || router
            .devices
            .iter()
            .any(|d| d.name == below || d.name == name)
        || edits::sections(router, "network")
            .any(|s| s.r#type == "device" && scalar(s, "name") == below)
        || added.any(|o| o.name == "name" && o.value == Some(Value::Scalar(below.into())))
}

/// What someone set up on the old router itself, or what came with it, that the
/// new one does not have.
fn missing_config(old: &LoadedDevice, new: &DeviceSettings, router: &Report) -> Vec<String> {
    const WHAT: [(&str, &str, &str); 9] = [
        ("network", "interface", "Network"),
        ("network", "route", "Route to"),
        ("network", "route6", "Route to"),
        ("firewall", "zone", "Firewall zone"),
        ("firewall", "rule", "Firewall rule"),
        ("firewall", "redirect", "Port forward"),
        ("dhcp", "dhcp", "DHCP for"),
        ("dhcp", "host", "Fixed address"),
        ("dhcp", "domain", "DNS name"),
    ];
    let mut missing = Vec::new();
    for (package, kind, what) in WHAT {
        let there: Vec<Section> = edits::applied(new, router, package);
        for section in edits::sections(&old.report, package) {
            if section.r#type != kind
                || is_from_site(&section.name)
                // Said already if it does not fit.
                || edits::has(&old.settings, package, section)
            {
                continue;
            }
            let option = |name| scalar(section, name);
            let names = [
                option("name"),
                &section.name,
                option("target"),
                option("interface"),
                option("ip"),
                option("mac"),
            ];
            let name = (names.into_iter())
                .find(|name| !name.is_empty())
                .unwrap_or("without a name");
            let same = |s: &Section| {
                s.r#type == kind
                    && if section.name.is_empty() {
                        edits::reference(s) == edits::reference(section)
                            || kind == "zone" && scalar(s, "name") == scalar(section, "name")
                    } else {
                        s.name == section.name
                    }
            };
            if !there.iter().any(same) {
                missing.push(format!("{what} {name}"));
            }
        }
    }
    if missing.len() > MAX_MISSING {
        let more = missing.len() - MAX_MISSING;
        missing.truncate(MAX_MISSING);
        missing.push(format!("{more} more"));
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{app_with_router, defaults, gateway, package, section};
    use openwrt_mgmt_proto::settings::{OwnNetwork, Port, Radio};
    use openwrt_mgmt_proto::v1::{NetworkDevice, Option as UciOption, Tailscale};
    use sqlx::PgPool;

    fn edit(action: Action, kind: (&str, &str), name: &str, options: &[(&str, &str)]) -> Edit {
        Edit {
            action: action.into(),
            package: kind.0.into(),
            r#type: kind.1.into(),
            name: name.into(),
            options: section("", "", options).options,
            ..Default::default()
        }
    }

    fn loaded(settings: DeviceSettings, report: Report) -> LoadedDevice {
        LoadedDevice {
            applied_revision: 0,
            site: 1,
            settings,
            report,
            full_control: true,
            all_wifi_options: true,
            can_install: true,
            password_networks: true,
        }
    }

    #[test]
    fn takes_over_what_fits() {
        let mut old = defaults();
        let mut router = defaults();
        let device = |name: &str| NetworkDevice {
            name: name.into(),
            ..Default::default()
        };
        router.devices = vec![device("eth1"), device("br-lan")];
        old.config[0].sections.push(section(
            "interface",
            "vpn",
            &[("proto", "none"), ("device", "tun0")],
        ));
        old.config[1].sections.push(section(
            "redirect",
            "",
            &[("name", "Camera"), ("src", "wan")],
        ));
        let system = |name| package("system", vec![section("system", "", &[("hostname", name)])]);
        old.config.push(system("hall"));
        router.config.push(system("OpenWrt"));
        // Each router has a key of its own for these.
        for section in router.config.iter_mut().flat_map(|p| &mut p.sections) {
            section.fingerprint = vec![9; 32];
        }
        let radio = |name: &str, band| section("wifi-device", name, &[("band", band)]);
        old.radios = vec![radio("radio0", "5g"), radio("radio1", "6g")];
        router.radios = vec![radio("radio0", "2g"), radio("radio1", "5g")];

        const INTERFACE: (&str, &str) = ("network", "interface");
        let ping = edits::sections(&old, "firewall").find(|s| scalar(s, "name") == "Allow-Ping");
        let mut ping_edit = edit(
            Action::Change,
            ("firewall", "rule"),
            "mgx00000001",
            &[("enabled", "0")],
        );
        ping_edit.origin = edits::reference(ping.unwrap());
        let mut name = edit(
            Action::Change,
            ("system", "system"),
            "mgx00000002",
            &[("hostname", "gate")],
        );
        name.origin = vec![1; 32];
        let mut gone = edit(
            Action::Change,
            ("firewall", "rule"),
            "mgx00000003",
            &[("enabled", "0")],
        );
        gone.origin = vec![2; 32];
        gone.label = "Allow-Tuesday".into();
        let shaping = |name: &str, device| {
            let options = [("interface", device), ("download", "50000")];
            edit(Action::Add, ("sqm", "queue"), name, &options)
        };
        let settings = DeviceSettings {
            access_point: true,
            left_out_wifi: vec![4],
            edits: vec![
                ping_edit.clone(),
                name,
                gone,
                edit(
                    Action::Change,
                    INTERFACE,
                    "lan",
                    &[("ipaddr", "10.1.0.1/24")],
                ),
                edit(
                    Action::Add,
                    INTERFACE,
                    "cams",
                    &[("proto", "none"), ("device", "br-lan.7")],
                ),
                edit(
                    Action::Add,
                    INTERFACE,
                    "modem",
                    &[("proto", "none"), ("device", "eth4")],
                ),
                edit(Action::Remove, INTERFACE, "nothere", &[]),
                shaping("mgx00000004", "eth1"),
                shaping("mgx00000005", "eth4"),
            ],
            radios: ["radio0", "radio1"]
                .map(|name| Radio {
                    name: name.into(),
                    channel: "auto".into(),
                    ..Default::default()
                })
                .into(),
            own_networks: [(1, "cams"), (2, "modem")]
                .map(|(network, interface)| OwnNetwork {
                    network,
                    interface: interface.into(),
                })
                .into(),
            ports: [("lan9", 1), ("lan8", 0)]
                .map(|(name, network)| Port {
                    name: name.into(),
                    network,
                })
                .into(),
            tailscale: Some(Tailscale::default()),
            ..Default::default()
        };
        let (new, place) = take_over(&loaded(settings, old), &router);
        assert!(new.access_point && new.left_out_wifi == [4]);
        let kept: Vec<&str> = new.edits.iter().map(|e| e.name.as_str()).collect();
        let all = ["mgx00000001", "mgx00000002", "lan", "cams", "mgx00000004"];
        assert_eq!(kept, all);
        assert_eq!(new.edits[0], ping_edit);
        // The one there is, although it had another name.
        let system = edits::sections(&router, "system").next().unwrap();
        assert_eq!(new.edits[1].origin, edits::reference(system));
        // By what it is good for, not by its name.
        let radios: Vec<&str> = new.radios.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(radios, ["radio1"]);
        assert_eq!(new.own_networks.len(), 1);
        assert_eq!(
            place.lost,
            [
                "The change to Allow-Tuesday (firewall, rule)",
                "The change to modem (network, interface)",
                "The change to mgx00000005 (sqm, queue)",
                "Channel and power of its radio radio1, 6g",
                "What its network modem is for, as there is none",
                "The network on its port lan9, as there is none",
            ]
        );
        assert_eq!(place.missing, ["Network vpn", "Port forward Camera"]);
        // Its address comes along.
        assert_eq!(place.notes.len(), 1, "{:?}", place.notes);

        // The same model with nothing special needs no words.
        let same = take_over(&loaded(Default::default(), defaults()), &defaults());
        assert_eq!(same, Default::default());
        let other = take_over(&loaded(Default::default(), gateway()), &defaults());
        assert!(other.1.missing.contains(&"Network VLAN30".to_string()));
        // What was set in LuCI does not.
        let mut old = defaults();
        let address = UciOption {
            name: "ipaddr".into(),
            value: Some(Value::Scalar("10.2.0.1/24".into())),
            ..Default::default()
        };
        let lan = old.config[0].sections.iter_mut().find(|s| s.name == "lan");
        let options = &mut lan.unwrap().options;
        options.retain(|o| o.name != "ipaddr");
        options.push(address);
        let moved = take_over(&loaded(Default::default(), old), &defaults());
        assert!(moved.1.notes[0].contains("192.168.1.1/24 and not 10.2.0.1/24"));
    }

    fn why<T>(result: Result<T>) -> String {
        match result {
            Err(crate::http::Error::Refused(_, text)) => text.into(),
            Err(_) => "internal".into(),
            Ok(_) => String::new(),
        }
    }

    #[sqlx::test]
    async fn the_old_router_goes_to_the_archive(db: PgPool) {
        let (_, old) = app_with_router(&db).await;
        let config = crate::Config {
            public_url: "https://portal.example".into(),
            admin_password: Some("correct horse battery".into()),
            encryption_key: Some("5a".repeat(32)),
            ..Default::default()
        };
        let app = App::new(db.clone(), config).unwrap();
        let setup = "INSERT INTO org (name) VALUES ('Other');
            INSERT INTO site (org_id, name) SELECT max(id), 'Theirs' FROM org;
            INSERT INTO site (org_id, name) SELECT min(id), 'Second' FROM org;
            INSERT INTO device (org_id, site_id, public_key, approved, hostname, protocol_version)
                SELECT org_id, id, name::bytea, true, 'new', 6 FROM site WHERE name <> 'Home';
            INSERT INTO outage (org_id, device_id, started_at) SELECT org_id, id, now() FROM device;";
        sqlx::raw_sql(setup).execute(&db).await.unwrap();
        let find = async |query: &'static str| -> i64 {
            sqlx::query_scalar(query).fetch_one(&db).await.unwrap()
        };
        let org = find("SELECT min(id) FROM org").await;
        let new =
            "SELECT device.id FROM device JOIN site ON site.id = site_id WHERE name = 'Second'";
        let new = find(new).await;
        let foreign =
            "SELECT device.id FROM device JOIN site ON site.id = site_id WHERE name = 'Theirs'";
        let foreign = find(foreign).await;
        let foreign_site = find("SELECT id FROM site WHERE name = 'Theirs'").await;
        let second = find("SELECT id FROM site WHERE name = 'Second'").await;
        let home = find("SELECT id FROM site WHERE name = 'Home'").await;
        let settings = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        let vault = app.0.vault.as_ref().unwrap();
        store_device(vault, &db, old, &settings).await.unwrap();
        let replace_with = async |old| replace_by(&app, org, "ann", new, old).await;

        assert!(why(replace_with(old).await).starts_with("This router has to be online"));
        app.0.online.pretend(new, defaults());
        app.0.online.pretend(old, defaults());
        assert!(why(replace_with(old).await).starts_with("The other router is still online"));
        app.0.online.disconnect(old);
        assert_eq!(why(replace_with(new).await), "Choose another router");
        assert_eq!(
            why(replace_with(foreign).await),
            "This router does not exist"
        );
        let go = async |site| move_to(&app, org, "ann", new, site).await;
        assert_eq!(why(go(foreign_site).await), "This site does not exist");
        let count = "SELECT count(*) FROM event";
        assert_eq!(find(count).await, 0);

        // It broke while its last change was about to go back.
        let undone = "INSERT INTO rollout (id, org_id, held, works_since, undone_by)
            SELECT 7, org_id, false, now(), 'ann' FROM device WHERE id = $1";
        sqlx::query(undone).bind(old).execute(&db).await.unwrap();
        let applied = "INSERT INTO revision (org_id, device_id, number, rollout, first, state, overwrite, config)
            SELECT org_id, id, 1, 7, true, 'applied', false, '' FROM device WHERE id = $1";
        sqlx::query(applied).bind(old).execute(&db).await.unwrap();
        assert!(!why(rollout::check_decided(&app, org, &[old]).await).is_empty());
        assert_eq!(why(replace_with(old).await), "");
        assert_eq!(
            load_device(&app, new).await.map(|d| d.site).ok(),
            Some(home)
        );
        let now = load_device(&app, new).await.ok().unwrap();
        assert_eq!(now.settings, settings);
        let archived = "SELECT count(*) FROM device WHERE NOT approved AND archived_at IS NOT NULL
             AND replaced_by IS NOT NULL";
        assert_eq!(find(archived).await, 1);
        let open = "SELECT count(*) FROM outage WHERE ended_at IS NULL";
        assert_eq!(find(open).await, 2);
        let event = "SELECT kind || ' ' || detail FROM event";
        let event: String = sqlx::query_scalar(event).fetch_one(&db).await.unwrap();
        assert_eq!(event, "EVENT_KIND_REPLACED router");
        // Its place is taken.
        assert_eq!(why(replace_with(old).await), "This router does not exist");

        // Not in the middle of a change.
        let busy = "INSERT INTO revision (org_id, device_id, number, rollout, first, state, overwrite, config)
            SELECT org_id, id, 1, 1, true, 'queued', false, '' FROM device WHERE site_id = $1 AND approved";
        sqlx::query(busy).bind(home).execute(&db).await.unwrap();
        assert!(why(go(second).await).starts_with("A change is on its way"));
        let done = "UPDATE revision SET state = 'applied'";
        sqlx::query(done).execute(&db).await.unwrap();
        assert_eq!(why(go(second).await), "");
        let now = load_device(&app, new).await.ok().unwrap();
        assert_eq!((now.site, now.settings), (second, settings));
        assert_eq!(why(go(second).await), "It is in this site already");
    }
}
