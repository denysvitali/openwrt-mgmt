//! Keeps the agents on routers up to date.
//!
//! The agents of this server's own version fit it best, so that is the one all
//! should have. Without an admin asking for it, one router goes first. The
//! others of the org follow once any of its routers works with that version, and
//! none does after the update had to be undone on one of them. Orgs do not
//! affect each other, or a hostile router could hold up all of them.

use crate::App;
use openwrt_mgmt_proto::parse_version;
use openwrt_mgmt_proto::portal::{AgentUpdate, AgentUpdateStep};
use openwrt_mgmt_proto::v1::{Upgrade, UpgradeFailure, UpgradeStep, server_message::Body};
use std::collections::HashMap;

pub const LATEST: &str = env!("CARGO_PKG_VERSION");

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Older agents do not know how to replace themselves.
const MIN_PROTOCOL: i64 = 2;
/// Agents give up sooner.
const IN_PROGRESS: &str = "o.update_error = '' AND o.update_sent = $2 AND o.update_sent_at > now() - interval '20 minutes'";

pub fn is_outdated(version: &str) -> bool {
    parse_version(version).is_some_and(|v| Some(v) < parse_version(LATEST))
}

pub async fn store_failure(
    app: &App,
    device: i64,
    failure: Option<&UpgradeFailure>,
) -> Result<(), sqlx::Error> {
    let clean = |text: &str| crate::device::clean(text);
    let undone = failure.filter(|f| f.rolled_back);
    sqlx::query(
        "UPDATE device SET update_failed = $2, update_error = $3
         WHERE id = $1 AND (update_failed, update_error) IS DISTINCT FROM ($2, $3)",
    )
    .bind(device)
    .bind(undone.map(|f| clean(&f.version)).unwrap_or_default())
    .bind(failure.map(|f| clean(&f.reason)).unwrap_or_default())
    .execute(&app.0.db)
    .await?;
    Ok(())
}

/// Tells the router to update if it is its turn. Only for approved routers that
/// are not in the middle of something.
pub async fn next(app: &App, device: i64) -> Result<Option<Body>, Error> {
    let mut tx = app.0.db.begin().await?;
    // Or two routers could both go first.
    sqlx::query("SELECT pg_advisory_xact_lock(1)")
        .execute(&mut *tx)
        .await?;
    let version: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT agent_version FROM device JOIN site ON site.id = site_id
         WHERE device.id = $1 AND protocol_version >= $3
         AND NOT EXISTS (SELECT FROM revision WHERE device_id = $1 AND state = 'sent')
         AND (update_requested OR (auto_update
             AND (update_sent <> $2 OR update_sent_at < now() - interval '1 hour'
                 OR (update_error <> '' AND update_sent_at < now() - interval '10 minutes'))
             AND NOT EXISTS (SELECT FROM device o WHERE o.org_id = device.org_id AND o.approved AND o.update_failed = $2)
             AND (EXISTS (SELECT FROM device o WHERE o.org_id = device.org_id AND o.approved AND o.agent_version = $2)
                 OR NOT EXISTS (SELECT FROM device o WHERE o.org_id = device.org_id AND o.approved AND {IN_PROGRESS}))))"
    )))
    .bind(device)
    .bind(LATEST)
    .bind(MIN_PROTOCOL)
    .fetch_optional(&mut *tx)
    .await?;
    if !version.is_some_and(|v| is_outdated(&v)) {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE device SET update_requested = false, update_sent = $2, update_sent_at = now(),
         update_failed = '', update_error = '' WHERE id = $1",
    )
    .bind(device)
    .bind(LATEST)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(device, version = LATEST, "updating the agent");
    Ok(Some(Body::Upgrade(Upgrade {
        version: LATEST.into(),
    })))
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    agent_version: String,
    protocol_version: i64,
    update_requested: bool,
    updating: bool,
    update_error: String,
}

/// How far a running update is, as far as the router tells.
pub fn step(app: &App, device: i64) -> AgentUpdateStep {
    match app.0.online.upgrade_step(device) {
        None => AgentUpdateStep::Restarting,
        Some(UpgradeStep::Unspecified) => AgentUpdateStep::Unspecified,
        Some(UpgradeStep::SavingCurrent) => AgentUpdateStep::SavingCurrent,
        Some(UpgradeStep::Downloading) => AgentUpdateStep::Downloading,
        Some(UpgradeStep::Installing) => AgentUpdateStep::Installing,
    }
}

/// For the portal: where the update of each router stands.
pub async fn states(
    app: &App,
    org: i64,
) -> Result<HashMap<i64, (AgentUpdate, String)>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, agent_version, protocol_version, update_requested, update_error,
         coalesce({}, false) AS updating FROM device o WHERE approved AND org_id = $2",
        IN_PROGRESS.replace("$2", "$1")
    )))
    .bind(LATEST)
    .bind(org)
    .fetch_all(&app.0.db)
    .await?;
    Ok(rows.into_iter().map(|row| (row.id, state(row))).collect())
}

fn state(row: Row) -> (AgentUpdate, String) {
    let state = if !is_outdated(&row.agent_version) {
        AgentUpdate::Unspecified
    } else if row.protocol_version < MIN_PROTOCOL {
        AgentUpdate::Manual
    } else if row.update_requested {
        AgentUpdate::Requested
    } else if !row.update_error.is_empty() {
        return (AgentUpdate::Failed, row.update_error);
    } else if row.updating {
        AgentUpdate::Running
    } else {
        AgentUpdate::Available
    };
    (state, String::new())
}
