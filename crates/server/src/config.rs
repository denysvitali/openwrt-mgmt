//! The part of the portal API that edits settings and applies them.

use crate::auth::{Access, DeviceId, SiteId};
use crate::device::Event;
use crate::events::{self, About};
use crate::fleet::{self, Change, Plan, Start};
use crate::http::{Body, Error, Proto, Result, missing, refuse};
use crate::orgs::check_name;
use crate::own::Own;
use crate::review::{about_software, review, room_for_tailscale};
use crate::telemetry::Subject;
use crate::vault::Vault;
use crate::{
    App, blueprint, channel_plan, channels, connections, edits, firmware, history, import, orgs,
    ports, render, rollout, telemetry, updates, window,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{
    ApplyRequest, ConfigState, DeviceDetail, DiffLine, EventKind, Metrics, Neighborhood,
    PlannedChange, Preview, Revision, RevisionState, SaveSiteRequest, SiteDetail, SiteNetwork,
    SiteWifi,
};
use openwrt_mgmt_proto::settings::{DeviceSettings, Network, SiteSettings};
use openwrt_mgmt_proto::v1::{Apply, Report, SystemLog};
use openwrt_mgmt_proto::{Message, policy};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::oneshot;

/// Since then, agents can look for other networks.
pub const SCAN_PROTOCOL: i64 = 4;
/// Since then, they can restart the router and read its log.
const RESTART_PROTOCOL: i64 = 6;
/// For what a router does at once, unless it is busy with a report.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
/// The router takes up to 42 seconds, the portal waits for 50, and many reverse
/// proxies for 60.
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(45);

pub fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/sites/{id}",
            get(site).put(save_site).delete(remove_site),
        )
        .route("/api/sites/{id}/preview", get(preview))
        .route("/api/apply", post(apply))
        .route("/api/devices/{id}", get(device))
        .route("/api/devices/{id}/settings", put(save_device))
        .route(
            "/api/devices/{id}/import",
            get(import::list).post(import::import),
        )
        .route("/api/devices/{id}/cancel", post(cancel))
        .route("/api/devices/{id}/update", post(update_agent))
        .route("/api/devices/{id}/restart", post(restart))
        .route("/api/devices/{id}/log", post(read_log))
        .route("/api/devices/{id}/scan", post(scan))
        .route("/api/devices/{id}/metrics/{hours}", get(metrics))
        .route(
            "/api/sites/{id}/clients/{mac}/metrics/{hours}",
            get(client_metrics),
        )
        .route(
            "/api/sites/{id}/auto-update",
            put(auto_update_on).delete(auto_update_off),
        )
        .route(
            "/api/sites/{id}/rolling-updates",
            put(rolling_updates_on).delete(rolling_updates_off),
        )
        .route("/api/devices/{id}/revisions/{number}", get(history::show))
        .route(
            "/api/devices/{id}/revisions/{number}/restore",
            post(history::restore),
        )
        .route(
            "/api/devices/{id}/revisions/{number}/start",
            post(rollout::start),
        )
        .route(
            "/api/devices/{id}/revisions/{number}/continue",
            post(rollout::go_on),
        )
        .route(
            "/api/devices/{id}/revisions/{number}/keep",
            post(rollout::keep),
        )
        .route(
            "/api/devices/{id}/revisions/{number}/undo",
            post(rollout::undo),
        )
}

type SiteRow = (String, Option<Vec<u8>>, i64);

pub async fn load_site(app: &App, id: i64) -> Result<SiteRow> {
    sqlx::query_as("SELECT name, settings, settings_version FROM site WHERE id = $1")
        .bind(id)
        .fetch_optional(&app.0.db)
        .await?
        .ok_or_else(|| missing("site"))
}

pub async fn open_site(app: &App, id: i64) -> Result<SiteSettings> {
    let (_, sealed, _) = load_site(app, id).await?;
    fleet::open_site(app, id, sealed.as_deref()).map_err(refuse)
}

async fn site(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<Proto<SiteDetail>> {
    let (name, sealed, version) = load_site(&app, id).await?;
    let (mut settings, mut unavailable) = match fleet::open_site(&app, id, sealed.as_deref()) {
        Ok(settings) => (settings, String::new()),
        Err(reason) => (Default::default(), reason),
    };
    if app.0.vault.is_none() {
        unavailable = fleet::NO_KEY.into();
    }
    let suggested_country = match settings.country.is_empty() {
        true => common_country(&app, id).await?,
        false => String::new(),
    };
    // A blueprint is about several sites.
    let inherited = match access.sites() {
        None => blueprint::inherited(&app, id, &settings).await?,
        Some(_) => Vec::new(),
    };
    render::hide_passwords(&mut settings);
    Ok(Proto(SiteDetail {
        name,
        inherited,
        settings: Some(settings),
        version: version as u64,
        unavailable,
        suggested_country,
    }))
}

/// The country that all radios of a site have, if they agree on one.
async fn common_country(app: &App, site: i64) -> Result<String> {
    let inventories: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT inventory FROM device WHERE site_id = $1 AND approved AND inventory IS NOT NULL",
    )
    .bind(site)
    .fetch_all(&app.0.db)
    .await?;
    let reports = inventories.iter().filter_map(|i| Report::decode(&**i).ok());
    let mut countries: Vec<String> = (reports.flat_map(|r| r.radios))
        .map(|radio| render::scalar(&radio, "country").to_string())
        // 00 stands for the whole world.
        .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()))
        .collect();
    countries.dedup();
    let common = countries.pop().filter(|_| countries.is_empty());
    Ok(common.unwrap_or_default())
}

async fn save_site(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Body(request): Body<SaveSiteRequest>,
) -> Result<StatusCode> {
    let name = check_name(&request.name)?;
    let (old_name, sealed, version) = load_site(&app, id).await?;
    // Whether a name is taken would tell them about other sites.
    if access.sites().is_some() && name != old_name {
        return Err(refuse(
            "Only people with access to the whole organization can rename a site",
        ));
    }
    let old = fleet::open_site(&app, id, sealed.as_deref()).map_err(refuse)?;
    let new = render::check_site(request.settings.unwrap_or_default(), &old).map_err(refuse)?;
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let conflict = || refuse("Someone else changed these settings, reload the page");
    if request.version != version as u64 {
        return Err(conflict());
    }
    let mut tx = app.0.db.begin().await?;
    let saved = sqlx::query(
        "UPDATE site SET name = $2, settings = $3, settings_version = settings_version + 1
         WHERE id = $1 AND settings_version = $4 AND NOT EXISTS
         (SELECT FROM site other WHERE other.org_id = site.org_id AND other.name = $2
          AND other.id <> $1)",
    )
    .bind(id)
    .bind(name)
    .bind(vault.seal(&fleet::site_place(id), &new))
    .bind(version)
    .execute(&mut *tx)
    .await?;
    if saved.rows_affected() == 1 {
        let kind = EventKind::SiteSaved;
        events::record(&mut tx, About::Site(id), kind, &access.actor.name, "").await?;
        tx.commit().await?;
        return Ok(StatusCode::NO_CONTENT);
    }
    tx.rollback().await?;
    let now = load_site(&app, id).await?.2;
    Err(if now == version {
        refuse("Another site has this name")
    } else {
        conflict()
    })
}

async fn remove_site(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let kind = EventKind::SiteRemoved;
    events::record(&mut tx, About::Site(id), kind, &access.actor.name, "").await?;
    orgs::leave_site(&app, &mut tx, id, &access.actor.name).await?;
    // Nobody can see them without their site.
    sqlx::query("DELETE FROM device WHERE site_id = $1 AND archived_at IS NOT NULL")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let removed = sqlx::query(
        "DELETE FROM site WHERE id = $1
         AND NOT EXISTS (SELECT FROM device WHERE site_id = site.id)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if removed.rows_affected() == 0 {
        tx.rollback().await?;
        load_site(&app, id).await?;
        return Err(refuse("Remove the routers of this site first"));
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// How the portal shows the config of a router, and why.
pub fn state(plan: &Plan) -> (ConfigState, String) {
    let reason = plan.device.last_reason.clone().unwrap_or_default();
    match (plan.device.last_state.as_deref(), &plan.wanted) {
        _ if !plan.device.approved => Default::default(),
        // That takes days, and someone may have saved something else meanwhile.
        (Some("planned"), _) if !plan.changed => (ConfigState::Planned, String::new()),
        (Some("queued"), _) => (ConfigState::Queued, String::new()),
        (Some("sent"), _) => (ConfigState::Sent, String::new()),
        _ if let Some(why) = plan.only_monitored() => (ConfigState::OnlyMonitored, why),
        (_, Err(problem)) => (ConfigState::Blocked, problem.clone()),
        (Some("failed"), _) if plan.changed => (ConfigState::Failed, reason),
        _ if plan.changed => (ConfigState::Changed, String::new()),
        _ => Default::default(),
    }
}

/// What changes from one config to another, line by line.
pub fn diff(old: &Apply, new: &Apply, device: &DeviceSettings) -> Vec<DiffLine> {
    let labels = edits::labels(device);
    let lines = render::diff(old, new).into_iter();
    lines
        .map(|(added, text)| {
            let mut parts = text.splitn(3, ['.', '=']);
            let mut part = || parts.next().unwrap_or_default();
            let path = format!("{}.{}", part(), part());
            // Says which section is meant where its name does not.
            let text = match labels.get(&path) {
                Some(label) => format!("{path} ({label}){}", &text[path.len()..]),
                None => text,
            };
            DiffLine { added, text }
        })
        .collect()
}

async fn preview(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<Proto<Preview>> {
    preview_of(&app, &access, &[id]).await
}

/// What applying would change on the routers of these sites.
pub async fn preview_of(app: &App, access: &Access, ids: &[i64]) -> Result<Proto<Preview>> {
    let mut plans = fleet::plans(app, None, Some(ids)).await?;
    plans.sort_by(|a, b| a.device.site.cmp(&b.device.site));
    let mut sites = HashMap::new();
    for id in ids {
        sites.insert(*id, open_site(app, *id).await.unwrap_or_default());
    }
    let shares = |plan: &Plan| plan.settings.tailscale.is_some();
    let overlaps = match plans.iter().any(shares) {
        true => connections::overlaps(app, access).await?,
        false => HashMap::new(),
    };
    let changes = (plans.iter())
        .filter(|plan| plan.device.approved)
        .filter_map(|plan| {
            let mut now = app.0.online.report(plan.device.id).unwrap_or_default();
            let local_changes = std::mem::take(&mut now.local_changes);
            let mut change = PlannedChange {
                device_id: plan.device.id,
                name: plan.device.hostname.clone(),
                site: plan.device.site.clone(),
                fingerprint: plan.device.fingerprint.clone(),
                online: app.0.online.contains(plan.device.id),
                ..Default::default()
            };
            match &plan.wanted {
                Err(problem) => {
                    change.problem = problem.clone();
                    change.only_monitored = plan.only_monitored().is_some();
                }
                Ok(_) if !plan.changed && local_changes.is_empty() => return None,
                Ok(wanted) => {
                    let before = render::before(&plan.current, wanted, &plan.report);
                    let site = &sites[&plan.device.site_id];
                    let review = review(site, &plan.settings, &plan.report, &before, wanted);
                    change.summary = review.summary;
                    change.warnings = review.warnings;
                    if plan.unknown {
                        let note = "This router has a config that the server does not know, maybe because \
                                    a backup was restored. More may change than what is shown here.";
                        change.warnings.push(note.into());
                    }
                    if plan.device.last_state.as_deref() == Some("planned") {
                        let note = "Another change is planned for this router, and this replaces it.";
                        change.warnings.push(note.into());
                    }
                    if wanted.tailscale.is_some() {
                        let note = room_for_tailscale(&now);
                        change
                            .warnings
                            .extend(note.map(|n| n.unwrap_or_else(|e| e)));
                    }
                    change.warnings.extend(about_software(&now, wanted));
                    if !site.blocked.is_empty() && plan.cannot_block() {
                        let note = "Blocked devices can still join here, until the agent of this \
                                    router is updated.";
                        change.warnings.push(note.into());
                    }
                    let overlaps = overlaps.get(&plan.device.id).into_iter().flatten();
                    change.warnings.extend(overlaps.cloned());
                    let others = plans.iter().filter(|p| p.device.id != plan.device.id);
                    let others: Vec<_> = others
                        .filter_map(|p| {
                            let report = app.0.online.report(p.device.id)?;
                            Some((p.device.hostname.as_str(), report))
                        })
                        .collect();
                    let ports = ports::warnings(&plan.settings, site, &now, &others);
                    change.warnings.extend(ports);
                    if plan.full_control() {
                        change.duplicates = review.duplicates;
                    }
                    let replaced = render::replaced(&plan.current, wanted, &plan.report);
                    let old = plan.current.clone();
                    change.lost = history::with_own(old, vec![replaced], &plan.report).1;
                    change.diff = diff(&before, wanted, &plan.settings);
                    change.digest = plan.digest(app);
                    change.local_changes = local_changes;
                }
            }
            Some(change)
        });
    Ok(Proto(Preview {
        changes: changes.collect(),
    }))
}

async fn apply(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    Body(request): Body<ApplyRequest>,
) -> Result<StatusCode> {
    let undo_minutes = Some(request.undo_minutes).filter(|m| *m > 0);
    if undo_minutes.is_some_and(|m| !rollout::UNDO_MINUTES.contains(&m)) {
        return Err(refuse("Changes can go back after 5 minutes to a day"));
    }
    let start = match (request.starts_at, request.in_window) {
        (None, false) => Start::Now,
        (Some(at), false) => {
            rollout::check_time(at)?;
            Start::At(at)
        }
        (None, true) => Start::InWindow,
        (Some(_), true) => return Err(refuse("Choose either a time or the window")),
    };
    let sites = access.sites();
    let mut plans: HashMap<i64, Plan> = (fleet::plans(&app, Some(access.org), sites.as_deref())
        .await?
        .into_iter())
    .map(|plan| (plan.device.id, plan))
    .collect();
    let mut changes = Vec::new();
    for item in request.items {
        // Taken out, so that a router listed twice is refused too.
        let plan = (plans.remove(&item.device_id))
            .filter(|plan| plan.device.approved && plan.digest(&app) == item.digest)
            .ok_or_else(|| refuse("The settings changed in the meantime, look at them again"))?;
        access.check(Some(plan.device.site_id), true, "router")?;
        if undo_minutes.is_some() && plan.unknown {
            return Err(refuse(format!(
                "{} has a config that the server does not know, so it cannot go back to it",
                plan.device.hostname
            )));
        }
        let config = plan.wanted.map_err(refuse)?;
        changes.push(Change {
            device: item.device_id,
            replaced: render::replaced(&plan.current, &config, &plan.report),
            config,
            overwrite: item.overwrite,
        });
    }
    if changes.is_empty() {
        return Err(refuse("Choose at least one router"));
    }
    let devices: Vec<i64> = changes.iter().map(|c| c.device).collect();
    rollout::check_decided(&app, access.org, &devices).await?;
    rollout::check_own(&app, &access, &devices).await?;
    if start == Start::InWindow {
        window::check(&app, &devices).await?;
    }
    let undo_minutes = undo_minutes.map(|m| m as i32);
    fleet::roll_out(&app, changes, &access.actor.name, undo_minutes, start)
        .await
        .map_err(Error::Internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(sqlx::FromRow)]
struct RevisionRow {
    number: i64,
    state: String,
    reason: String,
    author: String,
    created_at: i64,
}

pub struct LoadedDevice {
    pub site: i64,
    pub applied_revision: i64,
    pub settings: DeviceSettings,
    /// The last one that is known.
    pub report: Report,
    pub full_control: bool,
    pub all_wifi_options: bool,
    pub can_install: bool,
    pub password_networks: bool,
}

type DeviceRow = (i64, i64, i64, Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>);

pub async fn load_device(app: &App, id: i64) -> Result<LoadedDevice> {
    let row: Option<DeviceRow> = sqlx::query_as(
        "SELECT site_id, applied_revision, protocol_version, settings, sealed_settings, inventory
         FROM device WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&app.0.db)
    .await?;
    let (site, applied_revision, protocol, plain, sealed, inventory) =
        row.ok_or_else(|| missing("router"))?;
    let vault = app.0.vault.as_ref();
    let settings = fleet::open_device(vault, id, &plain, sealed.as_deref()).map_err(refuse)?;
    let stored = || Report::decode(&*inventory.unwrap_or_default()).ok();
    Ok(LoadedDevice {
        site,
        applied_revision,
        settings,
        report: app.0.online.report(id).or_else(stored).unwrap_or_default(),
        full_control: protocol >= fleet::FULL_CONTROL,
        all_wifi_options: protocol >= fleet::ALL_WIFI_OPTIONS,
        can_install: protocol >= i64::from(policy::FEATURES),
        password_networks: protocol >= i64::from(policy::PASSWORD_NETWORKS),
    })
}

pub async fn store_device(
    vault: &Vault,
    db: impl sqlx::PgExecutor<'_>,
    id: i64,
    settings: &DeviceSettings,
) -> std::result::Result<(), sqlx::Error> {
    sqlx::query("UPDATE device SET sealed_settings = $2, settings = '' WHERE id = $1")
        .bind(id)
        .bind(vault.seal(&fleet::device_place(id), settings))
        .execute(db)
        .await?;
    Ok(())
}

async fn device(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<Proto<DeviceDetail>> {
    let device = load_device(&app, id).await?;
    // Without the key, there are none.
    let site = open_site(&app, device.site).await.unwrap_or_default();
    let radio_channels = channels::all_known(&device.report, &site);
    let own = Own::new(&device.settings, &device.report);
    let networks = networks(&site, &own);
    let (ports, ports_problem) = match ports::list(&own) {
        Ok(ports) => (ports, String::new()),
        Err(problem) => (Vec::new(), problem),
    };
    let lan_zone = own.lan_zone().unwrap_or_default().into();
    let internet_zone = own.internet_zone().unwrap_or_default().into();
    let tailscale_problem = room_for_tailscale(&device.report).and_then(|r| r.err());
    let openwrt_problem = firmware::problem(&device.report).unwrap_or_default().into();
    let mut settings = device.settings;
    edits::hide_secrets(&mut settings);
    let revisions: Vec<RevisionRow> = sqlx::query_as(
        "SELECT number, state, reason, author, extract(epoch FROM created_at)::bigint AS created_at
         FROM revision WHERE device_id = $1 AND number >= $2 ORDER BY number DESC",
    )
    .bind(id)
    .bind(history::first_known(&app, &access, id).await?)
    .fetch_all(&app.0.db)
    .await?;
    let revision = |row: RevisionRow| Revision {
        number: row.number,
        state: match row.state.as_str() {
            "planned" => RevisionState::Planned,
            "queued" => RevisionState::Queued,
            "sent" => RevisionState::Sent,
            "applied" => RevisionState::Applied,
            "failed" => RevisionState::Failed,
            "cancelled" => RevisionState::Cancelled,
            _ => RevisionState::Superseded,
        }
        .into(),
        reason: row.reason,
        author: row.author,
        created_at: row.created_at,
    };
    let mut report = device.report;
    let config = report.config.iter_mut().flat_map(|p| &mut p.sections);
    let wifi = report.radios.iter_mut().chain(&mut report.other_wifi);
    // Theirs include passwords, and would allow to guess them.
    for section in config.chain(wifi) {
        section.fingerprint = edits::reference(section);
    }
    // Whoever opens it decides which tailnet the router joins.
    if let Some(tailscale) = &mut report.tailscale {
        if !access.may_edit(device.site) {
            tailscale.auth_url.clear();
        }
        // Mostly the routers of other sites.
        if access.sites().is_some() {
            tailscale.peers.clear();
        }
    }
    Ok(Proto(DeviceDetail {
        settings: Some(settings),
        report: Some(report),
        full_control: device.full_control,
        can_install: device.can_install,
        openwrt_problem,
        revisions: revisions.into_iter().map(revision).collect(),
        networks,
        lan_zone,
        internet_zone,
        tailscale_problem: tailscale_problem.unwrap_or_default(),
        radio_channels,
        ports,
        ports_problem,
        wifi: (site.wifi.into_iter())
            .map(|w| SiteWifi {
                id: w.id,
                ssid: w.ssid,
            })
            .collect(),
    }))
}

/// What a router has for each network of its site.
fn networks(site: &SiteSettings, own: &Own) -> Vec<SiteNetwork> {
    let lan = Network {
        name: "LAN".into(),
        ..Default::default()
    };
    let networks = std::iter::once(&lan).chain(&site.networks);
    networks
        .map(|n| SiteNetwork {
            id: n.id,
            name: n.name.clone(),
            vlan: n.vlan,
            interface: own.name(n.id).unwrap_or_default().into(),
            problem: own.problem(n).unwrap_or_default(),
        })
        .collect()
}

async fn save_device(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Body(mut settings): Body<DeviceSettings>,
) -> Result<StatusCode> {
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let device = load_device(&app, id).await?;
    let site = open_site(&app, device.site).await?;
    render::check_device(&mut settings, &device.settings, &site).map_err(refuse)?;
    let [old, new] = [&device.settings, &settings].map(|s| s.tailscale.as_ref());
    connections::check_own(&access, old, new)?;
    let old = &device.settings.radios;
    channels::check(&device.report, &site, old, &settings.radios).map_err(refuse)?;
    ports::check(&mut settings, &device.settings.ports, &site, &device.report).map_err(refuse)?;
    let mut tx = app.0.db.begin().await?;
    store_device(vault, &mut *tx, id, &settings).await?;
    let kind = EventKind::SettingsSaved;
    events::record(&mut tx, About::Device(id), kind, &access.actor.name, "").await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<StatusCode> {
    rollout::check_own(&app, &access, &[id]).await?;
    let mut tx = app.0.db.begin().await?;
    // Without a confirmation, a router that has it live already goes back.
    let cancelled = sqlx::query(
        "UPDATE revision SET state = 'cancelled'
         WHERE device_id = $1 AND state IN ('planned', 'queued', 'sent')",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if cancelled.rows_affected() > 0 {
        let kind = EventKind::ConfigCancelled;
        events::record(&mut tx, About::Device(id), kind, &access.actor.name, "").await?;
    }
    fleet::drop_orphans(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn update_agent(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<StatusCode> {
    updates::request(&app, id, &access.actor.name).await?;
    app.0.online.send(id, Event::Update);
    Ok(StatusCode::NO_CONTENT)
}

/// Has a router do something and waits for its answer.
pub async fn ask<T>(
    app: &App,
    id: i64,
    since_protocol: i64,
    timeout: Duration,
    // What to remember about it, who wants it, and the detail.
    remember: Option<(EventKind, &str, &str)>,
    event: impl FnOnce(oneshot::Sender<T>) -> Event,
) -> Result<T> {
    let protocol: i64 = sqlx::query_scalar("SELECT protocol_version FROM device WHERE id = $1")
        .bind(id)
        .fetch_one(&app.0.db)
        .await?;
    if !app.0.online.contains(id) {
        return Err(refuse("The router is offline"));
    }
    if protocol < since_protocol {
        return Err(refuse("Update the agent on this router first"));
    }
    if let Some((kind, actor, detail)) = remember {
        let mut tx = app.0.db.begin().await?;
        events::record(&mut tx, About::Device(id), kind, actor, detail).await?;
        tx.commit().await?;
    }
    let (sender, answer) = oneshot::channel();
    app.0.online.send(id, event(sender));
    let answer = tokio::time::timeout(timeout, answer).await;
    (answer.ok().and_then(|a| a.ok()))
        .ok_or_else(|| refuse("The router did not answer in time, try again"))
}

/// Not a GET, as viewers must not see it.
async fn read_log(State(app): State<App>, DeviceId(id): DeviceId) -> Result<Proto<SystemLog>> {
    let log = ask(
        &app,
        id,
        RESTART_PROTOCOL,
        ANSWER_TIMEOUT,
        None,
        Event::ReadLog,
    )
    .await?;
    Ok(Proto(log))
}

async fn restart(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<StatusCode> {
    let report = app.0.online.report(id).unwrap_or_default();
    fleet::check_control(&report).map_err(refuse)?;
    // The router would go back to its old config, or to its old agent.
    let testing: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM revision WHERE device_id = $1 AND state = 'sent')",
    )
    .bind(id)
    .fetch_one(&app.0.db)
    .await?;
    if testing {
        return Err(refuse(
            "The router is testing a config, wait until it is done",
        ));
    }
    if updates::is_running(&app, id).await? {
        return Err(refuse(
            "The router is updating its agent, wait until it is done",
        ));
    }
    if firmware::is_running(&app, id).await? {
        return Err(refuse("OpenWrt is being upgraded on the router"));
    }
    let remember = Some((EventKind::RestartRequested, &*access.actor.name, ""));
    let problem = ask(
        &app,
        id,
        RESTART_PROTOCOL,
        ANSWER_TIMEOUT,
        remember,
        Event::Restart,
    )
    .await?;
    if !problem.is_empty() {
        return Err(refuse(format!(
            "The router does not restart now: {problem}"
        )));
    }
    tracing::info!(device = id, "restarting");
    Ok(StatusCode::NO_CONTENT)
}

async fn scan(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<Proto<Neighborhood>> {
    let site: i64 = sqlx::query_scalar("SELECT site_id FROM device WHERE id = $1")
        .bind(id)
        .fetch_one(&app.0.db)
        .await?;
    let turn = channel_plan::take_turn(&app, site)?;
    let asking = app.clone();
    // Goes on if whoever asked is gone, as the router does too.
    let scan = tokio::spawn(async move {
        let _turn = turn;
        // It interrupts the Wi-Fi.
        let remember = Some((EventKind::Scanned, &*access.actor.name, ""));
        ask(
            &asking,
            id,
            SCAN_PROTOCOL,
            SCAN_TIMEOUT,
            remember,
            Event::ScanWifi,
        )
        .await
    });
    let scan = scan.await??;
    let routers: Vec<i64> = sqlx::query_scalar("SELECT id FROM device WHERE site_id = $1")
        .bind(site)
        .fetch_all(&app.0.db)
        .await?;
    let mut own = HashMap::new();
    for router in routers {
        let report = app.0.online.report(router).unwrap_or_default();
        let macs = report.devices.into_iter().map(|d| (d.mac, router));
        own.extend(macs.filter(|(mac, _)| scan.networks.iter().any(|n| n.bssid == *mac)));
    }
    Ok(Proto(Neighborhood {
        scan: Some(scan),
        routers: own,
    }))
}

async fn auto_update_on(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    set_updates(
        &app,
        access,
        id,
        "auto_update = true",
        EventKind::AutoUpdateOn,
    )
    .await
}

async fn auto_update_off(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    set_updates(
        &app,
        access,
        id,
        "auto_update = false",
        EventKind::AutoUpdateOff,
    )
    .await
}

async fn rolling_updates_on(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    set_updates(
        &app,
        access,
        id,
        "rolling_updates = true",
        EventKind::RollingUpdatesOn,
    )
    .await
}

async fn rolling_updates_off(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    set_updates(
        &app,
        access,
        id,
        "rolling_updates = false",
        EventKind::RollingUpdatesOff,
    )
    .await
}

async fn set_updates(
    app: &App,
    access: Access,
    id: i64,
    change: &'static str,
    kind: EventKind,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let query = format!("UPDATE site SET {change} WHERE id = $1");
    sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(id)
        .execute(&mut *tx)
        .await?;
    events::record(&mut tx, About::Site(id), kind, &access.actor.name, "").await?;
    tx.commit().await?;
    let devices: Vec<i64> = sqlx::query_scalar("SELECT id FROM device WHERE site_id = $1")
        .bind(id)
        .fetch_all(&app.0.db)
        .await?;
    for device in devices {
        app.0.online.send(device, Event::Update);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn metrics(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, hours)): Path<(i64, i64)>,
) -> Result<Proto<Metrics>> {
    let Some(hours) = telemetry::visible(&app, &access, Subject::Router(id), hours).await? else {
        return Ok(Proto(Metrics::default()));
    };
    let metrics = telemetry::query(&app, access.org, Subject::Router(id), hours).await;
    Ok(Proto(metrics.map_err(Error::Internal)?))
}

async fn client_metrics(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Path((_, mac, hours)): Path<(i64, String, i64)>,
) -> Result<Proto<Metrics>> {
    let subject = Subject::Client(id, &mac);
    let Some(hours) = telemetry::visible(&app, &access, subject, hours).await? else {
        return Ok(Proto(Metrics::default()));
    };
    let metrics = telemetry::query(&app, access.org, subject, hours).await;
    Ok(Proto(metrics.map_err(Error::Internal)?))
}
