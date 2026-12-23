//! The part of the portal API that edits settings and applies them.

use crate::auth::{Access, DeviceId, SiteId};
use crate::device::Event;
use crate::fleet::{self, Change, Plan};
use crate::http::{Body, Error, Proto, Result, missing, refuse};
use crate::orgs::check_name;
use crate::vault::Vault;
use crate::{App, edits, import, render, telemetry};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Extension, Router};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{
    ApplyRequest, ConfigState, DeviceDetail, DiffLine, Metrics, PlannedChange, Preview, Revision,
    RevisionDetail, RevisionState, Role, SaveSiteRequest, SiteDetail,
};
use openwrt_mgmt_proto::settings::DeviceSettings;
use openwrt_mgmt_proto::v1::{Apply, Report};
use std::collections::HashMap;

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
        .route("/api/devices/{id}/metrics/{hours}", get(metrics))
        .route(
            "/api/sites/{id}/auto-update",
            put(auto_update_on).delete(auto_update_off),
        )
        .route("/api/devices/{id}/revisions/{number}", get(revision))
        .route(
            "/api/devices/{id}/revisions/{number}/restore",
            post(restore),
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

async fn site(State(app): State<App>, SiteId(id): SiteId) -> Result<Proto<SiteDetail>> {
    let (name, sealed, version) = load_site(&app, id).await?;
    let (mut settings, mut unavailable) = match fleet::open_site(&app, id, sealed.as_deref()) {
        Ok(settings) => (settings, String::new()),
        Err(reason) => (Default::default(), reason),
    };
    if app.0.vault.is_none() {
        unavailable = fleet::NO_KEY.into();
    }
    for wifi in &mut settings.wifi {
        wifi.password.clear();
    }
    Ok(Proto(SiteDetail {
        name,
        settings: Some(settings),
        version: version as u64,
        unavailable,
    }))
}

async fn save_site(
    State(app): State<App>,
    SiteId(id): SiteId,
    Body(request): Body<SaveSiteRequest>,
) -> Result<StatusCode> {
    let name = check_name(&request.name)?;
    let (_, sealed, version) = load_site(&app, id).await?;
    let old = fleet::open_site(&app, id, sealed.as_deref()).map_err(refuse)?;
    let new = render::check_site(request.settings.unwrap_or_default(), &old).map_err(refuse)?;
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let conflict = || refuse("Someone else changed these settings, reload the page");
    if request.version != version as u64 {
        return Err(conflict());
    }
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
    .execute(&app.0.db)
    .await?;
    if saved.rows_affected() == 1 {
        return Ok(StatusCode::NO_CONTENT);
    }
    let now = load_site(&app, id).await?.2;
    Err(if now == version {
        refuse("Another site has this name")
    } else {
        conflict()
    })
}

async fn remove_site(State(app): State<App>, SiteId(id): SiteId) -> Result<StatusCode> {
    let removed = sqlx::query(
        "DELETE FROM site WHERE id = $1
         AND NOT EXISTS (SELECT FROM device WHERE site_id = site.id)",
    )
    .bind(id)
    .execute(&app.0.db)
    .await?;
    if removed.rows_affected() == 0 {
        load_site(&app, id).await?;
        return Err(refuse("Remove the routers of this site first"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// How the portal shows the config of a router, and why.
pub fn state(plan: &Plan) -> (ConfigState, String) {
    let reason = plan.device.last_reason.clone().unwrap_or_default();
    match (plan.device.last_state.as_deref(), &plan.wanted) {
        _ if !plan.device.approved => Default::default(),
        (Some("queued"), _) => (ConfigState::Queued, String::new()),
        (Some("sent"), _) => (ConfigState::Sent, String::new()),
        (_, Err(problem)) => (ConfigState::Blocked, problem.clone()),
        (Some("failed"), _) if plan.changed => (ConfigState::Failed, reason),
        _ if plan.changed => (ConfigState::Changed, String::new()),
        _ => Default::default(),
    }
}

fn diff(old: &Apply, new: &Apply) -> Vec<DiffLine> {
    let lines = render::diff(old, new).into_iter();
    lines
        .map(|(added, text)| DiffLine { added, text })
        .collect()
}

/// Says which section is meant where the name does not.
fn with_labels(mut diff: Vec<DiffLine>, labels: &HashMap<String, String>) -> Vec<DiffLine> {
    for line in &mut diff {
        let mut parts = line.text.splitn(3, ['.', '=']);
        let path = format!(
            "{}.{}",
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default()
        );
        if let Some(label) = labels.get(&path) {
            let rest = &line.text[path.len()..];
            line.text = format!("{path} ({label}){rest}");
        }
    }
    diff
}

async fn preview(State(app): State<App>, SiteId(id): SiteId) -> Result<Proto<Preview>> {
    let plans = fleet::plans(&app, None, Some(id)).await?;
    let changes = (plans.iter())
        .filter(|plan| plan.device.approved)
        .filter_map(|plan| {
            let local_changes = app.0.online.report(plan.device.id).unwrap_or_default();
            let local_changes = local_changes.local_changes;
            let mut change = PlannedChange {
                device_id: plan.device.id,
                name: plan.device.hostname.clone(),
                fingerprint: plan.device.fingerprint.clone(),
                online: app.0.online.contains(plan.device.id),
                ..Default::default()
            };
            match &plan.wanted {
                Err(problem) => change.problem = problem.clone(),
                Ok(_) if !plan.changed && local_changes.is_empty() => return None,
                Ok(wanted) => {
                    let before = render::before(&plan.current, wanted, &plan.report);
                    change.diff = with_labels(diff(&before, wanted), &plan.labels);
                    change.digest = plan.digest(&app);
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
    let mut plans: HashMap<i64, Plan> = (fleet::plans(&app, Some(access.org), None)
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
        changes.push(Change {
            device: item.device_id,
            config: plan.wanted.map_err(refuse)?,
            overwrite: item.overwrite,
        });
    }
    if changes.is_empty() {
        return Err(refuse("Choose at least one router"));
    }
    fleet::roll_out(&app, changes, &access.actor.name)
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
    pub settings: DeviceSettings,
    /// The last one that is known.
    pub report: Report,
    pub full_control: bool,
}

type DeviceRow = (i64, i64, Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>);

pub async fn load_device(app: &App, id: i64) -> Result<LoadedDevice> {
    let row: Option<DeviceRow> = sqlx::query_as(
        "SELECT site_id, protocol_version, settings, sealed_settings, inventory
         FROM device WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&app.0.db)
    .await?;
    let (site, protocol, plain, sealed, inventory) = row.ok_or_else(|| missing("router"))?;
    let vault = app.0.vault.as_ref();
    let settings = fleet::open_device(vault, id, &plain, sealed.as_deref()).map_err(refuse)?;
    let stored = || Report::decode(&*inventory.unwrap_or_default()).ok();
    Ok(LoadedDevice {
        site,
        settings,
        report: app.0.online.report(id).or_else(stored).unwrap_or_default(),
        full_control: protocol >= fleet::FULL_CONTROL,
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
    let mut settings = device.settings;
    edits::hide_secrets(&mut settings);
    let revisions: Vec<RevisionRow> = sqlx::query_as(
        "SELECT number, state, reason, author, extract(epoch FROM created_at)::bigint AS created_at
         FROM revision WHERE device_id = $1 ORDER BY number DESC",
    )
    .bind(id)
    .fetch_all(&app.0.db)
    .await?;
    let revision = |row: RevisionRow| Revision {
        number: row.number,
        state: match row.state.as_str() {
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
    if let Some(tailscale) = &mut report.tailscale
        && access.role == Role::Viewer
    {
        tailscale.auth_url.clear();
    }
    Ok(Proto(DeviceDetail {
        settings: Some(settings),
        report: Some(report),
        full_control: device.full_control,
        revisions: revisions.into_iter().map(revision).collect(),
    }))
}

async fn save_device(
    State(app): State<App>,
    DeviceId(id): DeviceId,
    Body(mut settings): Body<DeviceSettings>,
) -> Result<StatusCode> {
    let vault = app.0.vault.as_ref().ok_or(refuse(fleet::NO_KEY))?;
    let old = load_device(&app, id).await?.settings;
    render::check_device(&mut settings, &old).map_err(refuse)?;
    store_device(vault, &app.0.db, id, &settings).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(State(app): State<App>, DeviceId(id): DeviceId) -> Result<StatusCode> {
    // Without a confirmation, a router that has it live already goes back.
    sqlx::query(
        "UPDATE revision SET state = 'cancelled'
         WHERE device_id = $1 AND state IN ('queued', 'sent')",
    )
    .bind(id)
    .execute(&app.0.db)
    .await?;
    fleet::drop_orphans(&app.0.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The config of a revision, and of the one the router has.
async fn load_revision(app: &App, id: i64, number: i64) -> Result<(Apply, Apply)> {
    let rows: Vec<(i64, bool, Vec<u8>)> = sqlx::query_as(
        "SELECT * FROM (SELECT number, number IS NOT DISTINCT FROM
             (SELECT max(number) FROM revision WHERE device_id = $1 AND state = 'applied')
             AS current, config FROM revision WHERE device_id = $1) all_of_it
         WHERE current OR number = $2",
    )
    .bind(id)
    .bind(number)
    .fetch_all(&app.0.db)
    .await?;
    let (mut this, mut current) = (None, Apply::default());
    for (n, is_current, config) in rows {
        let config = fleet::open_revision(app, id, n, &config).map_err(refuse)?;
        if n == number {
            this = Some(config.clone());
        }
        if is_current {
            current = config;
        }
    }
    let this = this.ok_or_else(|| missing("revision"))?;
    Ok((this, current))
}

async fn revision(
    State(app): State<App>,
    DeviceId(id): DeviceId,
    Path((_, number)): Path<(i64, i64)>,
) -> Result<Proto<RevisionDetail>> {
    let (this, current) = load_revision(&app, id, number).await?;
    Ok(Proto(RevisionDetail {
        diff: diff(&current, &this),
    }))
}

async fn restore(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, number)): Path<(i64, i64)>,
) -> Result<StatusCode> {
    let (config, _) = load_revision(&app, id, number).await?;
    let change = Change {
        device: id,
        config,
        overwrite: false,
    };
    fleet::roll_out(&app, vec![change], &access.actor.name)
        .await
        .map_err(Error::Internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn update_agent(State(app): State<App>, DeviceId(id): DeviceId) -> Result<StatusCode> {
    sqlx::query("UPDATE device SET update_requested = true WHERE id = $1 AND approved AND agent_version <> $2")
        .bind(id)
        .bind(crate::updates::LATEST)
        .execute(&app.0.db)
        .await?;
    app.0.online.send(id, Event::Update);
    Ok(StatusCode::NO_CONTENT)
}

async fn auto_update_on(app: State<App>, id: SiteId) -> Result<StatusCode> {
    set_auto_update(app, id, true).await
}

async fn auto_update_off(app: State<App>, id: SiteId) -> Result<StatusCode> {
    set_auto_update(app, id, false).await
}

async fn set_auto_update(
    State(app): State<App>,
    SiteId(id): SiteId,
    on: bool,
) -> Result<StatusCode> {
    sqlx::query("UPDATE site SET auto_update = $2 WHERE id = $1")
        .bind(id)
        .bind(on)
        .execute(&app.0.db)
        .await?;
    if on {
        let devices: Vec<i64> = sqlx::query_scalar("SELECT id FROM device WHERE site_id = $1")
            .bind(id)
            .fetch_all(&app.0.db)
            .await?;
        for device in devices {
            app.0.online.send(device, Event::Update);
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn metrics(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, hours)): Path<(i64, i64)>,
) -> Result<Proto<Metrics>> {
    let metrics = telemetry::query(&app, access.org, id, hours).await;
    Ok(Proto(metrics.map_err(Error::Internal)?))
}
