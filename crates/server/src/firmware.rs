//! Upgrades of OpenWrt itself. An admin starts each one by hand, for one router at a
//! time, because most routers cannot go back.
//!
//! The router does the work and gets the image from OpenWrt's build service. This
//! server only passes on what an admin wants, never what an image is or where it
//! comes from, and notices who does not come back.

use crate::App;
use crate::auth::{Access, DeviceId};
use crate::device::Event;
use crate::events::{self, About};
use crate::http::{Body, Result, refuse};
use crate::{fleet, rollout, updates};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{EventKind, InstallOpenwrtRequest};
use openwrt_mgmt_proto::v1::{
    FindFirmware, FirmwareStatus, FirmwareStep, InstallFirmware, Report, server_message,
};
use sqlx::PgConnection;
use std::collections::HashMap;

/// Older agents cannot do it.
const MIN_PROTOCOL: i64 = 7;
/// Agents give up sooner, except for writing the image.
const RUNNING: &str =
    "(approved AND openwrt_sent <> '' AND openwrt_sent_at > now() - interval '30 minutes')";
/// Writing the image and the first start take a few minutes.
const SILENT: &str = "(openwrt_sent <> ''
    AND greatest(openwrt_sent_at, last_seen) < now() - interval '15 minutes')";

const ON_A_DISK: &str = "This router keeps its programs on a disk (extroot). Such a router did not come \
     back from an upgrade that was started here, so this is turned off until the cause is known and \
     fixed. Upgrade it by hand, and only with a way to reach it.";
const MAYBE_ON_A_DISK: &str = "This router may keep its programs on a disk (extroot), as it has the \
     package block-mount or does not say what it has. A router with such a disk did not come back \
     from an upgrade that was started here, so this is turned off until the cause is known and fixed. \
     If it has no such disk, remove block-mount, and look again after a minute.";

/// Why this router must not be upgraded from here. OpenWrt cannot start from a disk
/// without `block-mount`, and agents do not say more than that before they looked for a
/// version.
pub fn problem(report: &Report) -> Option<&'static str> {
    let firmware = report.firmware.as_ref();
    if firmware.is_some_and(|f| !f.later.is_empty()) {
        return Some(ON_A_DISK);
    }
    let packages = &report.packages;
    // Left out if there are too many.
    let maybe = packages.is_empty() || packages.iter().any(|p| p.name == "block-mount");
    maybe.then_some(MAYBE_ON_A_DISK)
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/devices/{id}/openwrt", post(find))
        .route("/api/devices/{id}/openwrt/install", post(install))
}

async fn check_agent(app: &App, id: i64) -> Result<()> {
    let ready: Option<(bool, i64)> =
        sqlx::query_as("SELECT approved, protocol_version FROM device WHERE id = $1")
            .bind(id)
            .fetch_optional(&app.0.db)
            .await?;
    let (approved, protocol) = ready.unwrap_or_default();
    if !approved || !app.0.online.contains(id) {
        return Err(refuse("The router is offline"));
    }
    if protocol < MIN_PROTOCOL {
        return Err(refuse("Update the agent on this router first"));
    }
    let report = app.0.online.report(id).unwrap_or_default();
    fleet::check_control(&report).map_err(refuse)?;
    problem(&report).map_or(Ok(()), |why| Err(refuse(why)))
}

/// Has the router look for a newer version. What it finds is in its reports.
async fn find(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<StatusCode> {
    check_agent(&app, id).await?;
    // OpenWrt's build service learns about the router.
    let mut tx = app.0.db.begin().await?;
    let kind = EventKind::OpenwrtChecked;
    events::record(&mut tx, About::Device(id), kind, &access.actor.name, "").await?;
    tx.commit().await?;
    let body = server_message::Body::FindFirmware(FindFirmware {});
    app.0.online.send(id, Event::Firmware(body));
    Ok(StatusCode::NO_CONTENT)
}

async fn install(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Body(request): Body<InstallOpenwrtRequest>,
) -> Result<StatusCode> {
    check_agent(&app, id).await?;
    let report = app.0.online.report(id).unwrap_or_default();
    let found = report.firmware.unwrap_or_default();
    let InstallOpenwrtRequest { version, image } = request;
    if found.step() != FirmwareStep::Ready || found.version != version || found.image != image {
        return Err(refuse(
            "The router has found something else since, look again",
        ));
    }
    let rollouts = rollout::open(&app, Some(access.org)).await?;
    if rollouts.contains_key(&id) {
        return Err(refuse(
            "Something is still open about the last change of this router, decide about it first",
        ));
    }
    if updates::is_running(&app, id).await? {
        return Err(refuse(
            "The router is updating its agent, wait until it is done",
        ));
    }
    let mut tx = app.0.db.begin().await?;
    // Also those of others, or two could start at once.
    sqlx::query("SELECT FROM device WHERE org_id = $1 ORDER BY id FOR UPDATE")
        .bind(access.org)
        .execute(&mut *tx)
        .await?;
    let testing: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM revision WHERE device_id = $1 AND state = 'sent')",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if testing {
        return Err(refuse(
            "The router is testing a config, wait until it is done",
        ));
    }
    // At other sites, for those who may know them.
    let query = format!(
        "SELECT hostname FROM device WHERE org_id = $1 AND {RUNNING}
         AND ($2::bigint[] IS NULL OR site_id = ANY ($2)) LIMIT 1"
    );
    let other: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(access.org)
        .bind(access.sites())
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(other) = other {
        return Err(refuse(format!(
            "One router at a time: wait until {other} is back"
        )));
    }
    sqlx::query("UPDATE device SET openwrt_sent = $2, openwrt_sent_at = now() WHERE id = $1")
        .bind(id)
        .bind(&version)
        .execute(&mut *tx)
        .await?;
    let kind = EventKind::OpenwrtRequested;
    let actor = &access.actor.name;
    events::record(&mut tx, About::Device(id), kind, actor, &version).await?;
    tx.commit().await?;
    tracing::info!(device = id, version, "upgrading OpenWrt");
    let body = server_message::Body::InstallFirmware(InstallFirmware { version, image });
    app.0.online.send(id, Event::Firmware(body));
    Ok(StatusCode::NO_CONTENT)
}

/// Whether the router may be about to go away for an upgrade. Ends by itself, no
/// matter what the router says.
pub async fn is_running(app: &App, device: i64) -> std::result::Result<bool, sqlx::Error> {
    let query = format!("SELECT {RUNNING} FROM device WHERE id = $1");
    let running = sqlx::query_scalar(sqlx::AssertSqlSafe(query)).bind(device);
    let running: Option<Option<bool>> = running.fetch_optional(&app.0.db).await?;
    Ok(running.flatten().unwrap_or_default())
}

/// The router has said how far it is.
pub async fn store(
    app: &App,
    device: i64,
    status: &FirmwareStatus,
) -> std::result::Result<(), sqlx::Error> {
    let mut tx = app.0.db.begin().await?;
    match status.step() {
        FirmwareStep::Downloading | FirmwareStep::Checking | FirmwareStep::Restoring => {}
        FirmwareStep::Installing => {
            // From here on, it is away for as long as this takes.
            let query = "UPDATE device SET openwrt_sent_at = now()
                 WHERE id = $1 AND openwrt_sent <> ''";
            sqlx::query(query).bind(device).execute(&mut *tx).await?;
        }
        _ => {
            // Right after the click, it may not have heard of it yet.
            let given_up = sqlx::query(
                "UPDATE device SET openwrt_sent = '' WHERE id = $1 AND openwrt_sent <> ''
                 AND ($2 OR openwrt_sent_at < now() - interval '2 minutes')",
            )
            .bind(device)
            .bind(!status.failure.is_empty())
            .execute(&mut *tx)
            .await?;
            if given_up.rows_affected() > 0 {
                let why = match status.failure.as_str() {
                    "" => "It restarted and still has the old version",
                    failure => failure,
                };
                let kind = EventKind::OpenwrtFailed;
                events::record(&mut tx, About::Device(device), kind, "", why).await?;
            }
        }
    }
    tx.commit().await
}

/// The router runs another version, no matter who installed it.
pub async fn changed(
    db: &mut PgConnection,
    device: i64,
    old: &str,
    new: &str,
) -> std::result::Result<(), sqlx::Error> {
    sqlx::query("UPDATE device SET openwrt_sent = '' WHERE id = $1")
        .bind(device)
        .execute(&mut *db)
        .await?;
    let what = format!("{old} → {new}");
    let kind = EventKind::OpenwrtUpgraded;
    events::record(db, About::Device(device), kind, "", &what).await
}

/// An upgrade that is not over.
#[derive(Default)]
pub struct Upgrade {
    pub version: String,
    /// The router should be back by now.
    pub silent: bool,
}

/// Of all routers, or those of one org.
pub async fn open(
    app: &App,
    org: Option<i64>,
) -> std::result::Result<HashMap<i64, Upgrade>, sqlx::Error> {
    let query = format!(
        "SELECT id, openwrt_sent, coalesce({SILENT}, false) FROM device
         WHERE openwrt_sent <> '' AND ($1::bigint IS NULL OR org_id = $1)"
    );
    let query = sqlx::query_as(sqlx::AssertSqlSafe(query)).bind(org);
    let found: Vec<(i64, String, bool)> = query.fetch_all(&app.0.db).await?;
    let upgrade = |(id, version, late)| {
        let silent = late && !app.0.online.contains(id);
        (id, Upgrade { version, silent })
    };
    Ok(found.into_iter().map(upgrade).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::v1::InstalledPackage;

    #[test]
    fn a_disk_stops_an_upgrade_also_if_it_is_only_likely() {
        let report = |packages: &[&str], later: &[&str]| Report {
            packages: (packages.iter())
                .map(|name| InstalledPackage {
                    name: name.to_string(),
                    ..Default::default()
                })
                .collect(),
            firmware: Some(FirmwareStatus {
                later: later.iter().map(|name| name.to_string()).collect(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(problem(&report(&["busybox"], &[])), None);
        let maybe = Some(MAYBE_ON_A_DISK);
        assert_eq!(problem(&report(&["block-mount", "busybox"], &[])), maybe);
        assert_eq!(problem(&report(&[], &[])), maybe);
        assert_eq!(problem(&Report::default()), maybe);
        assert_eq!(problem(&report(&["busybox"], &["vim"])), Some(ON_A_DISK));
    }
}
