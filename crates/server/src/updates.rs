//! Keeps the agents on routers up to date.
//!
//! The agents of this server's own version fit it best, so that is the one all
//! should have. A server built from `main` also knows the agent of its commit,
//! for sites that do not wait for releases.
//!
//! Without an admin asking for it, one router goes first. The others of the org
//! follow once any of its routers has sent a report with that version, and none
//! does after the update had to be undone on one of them, or while one that was
//! told to update has not been seen since. Orgs do not affect each other, or a hostile
//! router could hold up all of them. If a site has a window, its routers only start
//! while that is open.

use crate::App;
use crate::events::{self, About};
use crate::window::IN_WINDOW;
use openwrt_mgmt_proto::parse_version;
use openwrt_mgmt_proto::portal::{AgentUpdate, AgentUpdateStep, EventKind};
use openwrt_mgmt_proto::v1::{Upgrade, UpgradeFailure, UpgradeStep, server_message::Body};
use std::collections::HashMap;

pub const RELEASE: &str = env!("CARGO_PKG_VERSION");

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Older agents do not know how to replace themselves.
const MIN_PROTOCOL: i64 = 2;
/// Older agents only understand the versions of releases, so they get one first.
const ROLLING_PROTOCOL: i64 = 3;
/// Agents give up sooner, even if each download takes as long as it may.
const RECENT: &str = "coalesce(o.update_sent_at > now() - interval '30 minutes', false)";
/// Has the version it was told to install, and that one gets as far as a report.
const DONE: &str = "(o.agent_version = o.update_sent AND o.reported_version = o.update_sent)";
/// Should be done, but has not been there since. It is still seen for a while
/// after it was told, as it stays connected until the new version is installed.
/// This counts for all versions, as the next one may have the same problem.
const SILENT: &str = "(o.update_sent <> '' AND o.update_error = ''
    AND (o.agent_version <> o.update_sent OR o.reported_version <> o.update_sent)
    AND coalesce(o.update_sent_at <= now() - interval '30 minutes'
        AND o.last_seen < o.update_sent_at + interval '30 minutes', false))";

/// After a failure. As long as it has been failing already, as each time may be a download
/// and wear the flash.
const PAUSE: &str = "greatest(interval '10 minutes', least(interval '1 day',
    coalesce(update_sent_at - update_failing_since, interval '0')))";
/// Agents from here on need less flash for an update, and say themselves what is missing.
const FRUGAL: &str = "0.6.0.39";
/// What the ones before take: a copy of the old package, and the new program next to the old
/// one. Measured on JFFS2: 2.40 MB was too little for 0.6.0, and 2.49 MB was enough.
const GREEDY_STORAGE: u64 = 2_500_000;

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    agent_version: String,
    protocol_version: i64,
    rolling_updates: bool,
    update_requested: bool,
    update_sent: String,
    recent: bool,
    silent: bool,
    update_error: String,
    failing_secs: f64,
}

impl Row {
    /// The version it should have, if it has an older one.
    fn newer<'a>(&self, app: &'a App) -> Option<&'a str> {
        let rolling = self.rolling_updates && self.protocol_version >= ROLLING_PROTOCOL;
        let rolling = app.0.rolling_agent.as_deref().filter(|_| rolling);
        let wanted = rolling.unwrap_or(RELEASE);
        let current = parse_version(&self.agent_version)?;
        (Some(current) < parse_version(wanted)).then_some(wanted)
    }

    /// Why an old agent would fail again and again, for the admin.
    fn lacks_flash(&self, app: &App) -> Option<String> {
        let system = app
            .0
            .online
            .system(self.id)
            .filter(|s| s.storage_total > 0)?;
        let free = system.storage_available;
        let is_greedy = parse_version(&self.agent_version) < parse_version(FRUGAL);
        (is_greedy && free < GREEDY_STORAGE).then(|| {
            format!(
                "not enough flash is free. It has {:.2} MB, and this version needs {:.1} MB to \
                 update itself. Later ones need less. Remove packages that the router does not \
                 need, turn off Tailscale until it is done, or update it by hand once, as the \
                 README says.",
                (free / 10_000) as f64 / 100.0,
                GREEDY_STORAGE as f64 / 1e6,
            )
        })
    }
}

/// The approved routers of an org, or only one of them.
async fn rows(app: &App, org: Option<i64>, device: Option<i64>) -> Result<Vec<Row>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT o.id, agent_version, protocol_version, rolling_updates, update_requested,
         update_sent, {RECENT} AS recent, {SILENT} AS silent, update_error,
         coalesce(extract(epoch FROM now() - update_failing_since), 0)::float8 AS failing_secs
         FROM device o JOIN site ON site.id = site_id
         WHERE approved AND ($1::bigint IS NULL OR o.org_id = $1) AND ($2::bigint IS NULL OR o.id = $2)"
    )))
    .bind(org)
    .bind(device)
    .fetch_all(&app.0.db)
    .await
}

pub async fn store_failure(
    app: &App,
    device: i64,
    failure: Option<&UpgradeFailure>,
) -> Result<(), sqlx::Error> {
    let clean = |text: &str| crate::device::clean(text);
    let shorten = |text: &str| crate::device::shorten(text, 400);
    let undone = failure.filter(|f| f.rolled_back);
    let rows = rows(app, None, Some(device)).await?;
    // Another version may be next already.
    let works = (rows.iter()).all(|r| r.agent_version == r.update_sent || r.newer(app).is_none());
    let reason = failure.map(|f| shorten(&f.reason)).unwrap_or_default();
    // It tries again and again, which is not worth an event each time.
    let begins = !works && !reason.is_empty() && rows.iter().all(|r| r.failing_secs == 0.0);
    let mut tx = app.0.db.begin().await?;
    sqlx::query(
        "UPDATE device SET update_failed = $2, update_error = $3,
         update_failing_since = CASE WHEN $4 THEN NULL
             WHEN $3 <> '' THEN coalesce(update_failing_since, now())
             ELSE update_failing_since END
         WHERE id = $1 AND ((update_failed, update_error) IS DISTINCT FROM ($2, $3)
             OR CASE WHEN update_failing_since IS NULL THEN $3 <> '' AND NOT $4 ELSE $4 END)",
    )
    .bind(device)
    .bind(undone.map(|f| clean(&f.version)).unwrap_or_default())
    .bind(&reason)
    .bind(works)
    .execute(&mut *tx)
    .await?;
    if begins {
        let kind = EventKind::UpdateFailed;
        events::record(&mut tx, About::Device(device), kind, "", &reason).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// An admin wants the router to update without waiting for its turn.
pub async fn request(app: &App, device: i64, actor: &str) -> Result<(), sqlx::Error> {
    let rows = rows(app, None, Some(device)).await?;
    if rows.iter().any(|row| row.newer(app).is_some()) {
        let mut tx = app.0.db.begin().await?;
        sqlx::query("UPDATE device SET update_requested = true WHERE id = $1")
            .bind(device)
            .execute(&mut *tx)
            .await?;
        let kind = EventKind::UpdateRequested;
        events::record(&mut tx, About::Device(device), kind, actor, "").await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Tells the router to update if it is its turn. Only for approved routers that
/// are not in the middle of something.
pub async fn next(app: &App, device: i64) -> Result<Option<Body>, Error> {
    let rows = rows(app, None, Some(device)).await?;
    let Some(row) = rows.first().filter(|r| r.protocol_version >= MIN_PROTOCOL) else {
        return Ok(None);
    };
    let Some(version) = row.newer(app) else {
        return Ok(None);
    };
    if !row.update_requested && row.lacks_flash(app).is_some() {
        return Ok(None);
    }
    let mut tx = app.0.db.begin().await?;
    // Or two routers could both go first.
    sqlx::query("SELECT pg_advisory_xact_lock(1)")
        .execute(&mut *tx)
        .await?;
    let told = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE device SET update_requested = false, update_sent = $2, update_sent_at = now(),
         update_failed = '', update_error = '' FROM site
         WHERE device.id = $1 AND site.id = site_id
         AND NOT EXISTS (SELECT FROM revision WHERE device_id = $1 AND state = 'sent')
         AND (update_requested OR (auto_update AND {IN_WINDOW}
             AND (update_sent <> $2 OR CASE WHEN update_error = ''
                 THEN update_sent_at < now() - interval '1 hour'
                 ELSE update_sent_at < now() - {PAUSE} END)
             AND NOT EXISTS (SELECT FROM device o WHERE o.org_id = device.org_id AND o.approved AND o.update_failed = $2)
             AND NOT EXISTS (SELECT FROM device o WHERE o.org_id = device.org_id AND o.approved AND {SILENT})
             AND (EXISTS (SELECT FROM device o WHERE o.org_id = device.org_id AND o.approved
                     AND o.agent_version = $2 AND o.reported_version = $2)
                 OR NOT EXISTS (SELECT FROM device o WHERE o.org_id = device.org_id AND o.approved AND o.update_error = '' AND {RECENT}
                     AND o.update_sent <> '' AND (o.update_sent = $2 OR NOT {DONE})))))"
    )))
    .bind(device)
    .bind(version)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if told.rows_affected() == 0 {
        return Ok(None);
    }
    tracing::info!(device, version, "updating the agent");
    Ok(Some(Body::Upgrade(Upgrade {
        version: version.into(),
    })))
}

/// Whether a router may be in the middle of an update, where the restart of its
/// agent would undo a config that is being tested. Ends by itself, no matter
/// what the router says.
pub async fn is_running(app: &App, device: i64) -> Result<bool, sqlx::Error> {
    // It takes a moment until a router tells how far it is, and old ones never do.
    let (recent, undecided): (bool, bool) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RECENT}, coalesce(update_sent_at > now() - interval '5 minutes', false)
             AND update_error = '' AND agent_version <> update_sent
         FROM device o WHERE id = $1"
    )))
    .bind(device)
    .fetch_one(&app.0.db)
    .await?;
    let online = &app.0.online;
    // A new agent may still be on trial. It says so before its first report.
    let unheard = online.report(device).is_none();
    let working = online.upgrade_step(device) != Some(UpgradeStep::Unspecified);
    Ok(recent && (undecided || unheard || working))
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

/// Where the update of a router stands.
#[derive(Default)]
pub struct Update {
    pub state: AgentUpdate,
    /// Why it failed.
    pub error: String,
    /// Since it failed first, also while it is tried again.
    pub failing_secs: f64,
    /// Empty if there is nothing newer.
    pub version: String,
}

/// Of all approved routers, or those of one org.
pub async fn states(app: &App, org: Option<i64>) -> Result<HashMap<i64, Update>, sqlx::Error> {
    let rows = rows(app, org, None).await?;
    let update = |row: Row| {
        // Even if it should have another version by now, as the others wait for it.
        // One that is back is noted as seen within a minute.
        if row.silent && !app.0.online.contains(row.id) {
            let update = Update {
                state: AgentUpdate::Silent,
                version: row.update_sent,
                ..Default::default()
            };
            return (row.id, update);
        }
        let Some(version) = row.newer(app) else {
            return (row.id, Update::default());
        };
        let is_running = row.recent && row.update_sent == version && row.update_error.is_empty();
        let lacks_flash = row.lacks_flash(app).filter(|_| !is_running);
        let state = if row.protocol_version < MIN_PROTOCOL {
            AgentUpdate::Manual
        } else if row.update_requested {
            AgentUpdate::Requested
        } else if !row.update_error.is_empty() || lacks_flash.is_some() {
            AgentUpdate::Failed
        } else if is_running {
            AgentUpdate::Running
        } else {
            AgentUpdate::Available
        };
        let failed = state == AgentUpdate::Failed;
        let update = Update {
            state,
            error: match failed {
                true => lacks_flash.unwrap_or(row.update_error),
                false => String::new(),
            },
            failing_secs: row.failing_secs,
            version: version.into(),
        };
        (row.id, update)
    };
    Ok(rows.into_iter().map(update).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::app_with_router;

    #[sqlx::test]
    async fn agents_only_update_in_the_window_of_their_site(db: sqlx::PgPool) {
        let (app, device) = app_with_router(&db).await;
        let run = async |sql: &'static str| {
            sqlx::raw_sql(sql).execute(&db).await.unwrap();
        };
        let told = async || next(&app, device).await.unwrap().is_some();
        run("UPDATE device SET agent_version = '0.1.0', protocol_version = 8").await;
        run("UPDATE site SET window_days = 127, window_minutes = 30, window_zone = 'UTC',
            window_start = (extract(epoch FROM now() AT TIME ZONE 'UTC')::bigint / 60 + 120) % 1440")
            .await;
        assert!(!told().await);
        // An admin decides otherwise.
        request(&app, device, "ann").await.unwrap();
        assert!(told().await);
        run("UPDATE device SET update_sent = ''").await;
        assert!(!told().await);
        run("UPDATE site SET window_start = 0, window_minutes = 1440").await;
        assert!(told().await);
    }

    #[sqlx::test]
    async fn waits_longer_the_longer_it_fails(db: sqlx::PgPool) {
        let (app, device) = app_with_router(&db).await;
        // Since when it fails, when it was told last, and whether it is told again.
        for (failing, sent, again) in [
            (11, 11, true),
            (9, 9, false),
            (60, 25, false),
            (60, 31, true),
            (600, 90, false),
            (6000, 1430, false),
            (6000, 1450, true),
        ] {
            let sql = format!(
                "UPDATE device SET agent_version = '0.1.0', protocol_version = 8,
                 update_sent = '{RELEASE}', update_error = 'no space',
                 update_failing_since = now() - interval '{failing} minutes',
                 update_sent_at = now() - interval '{sent} minutes'"
            );
            let sql = sqlx::AssertSqlSafe(sql);
            sqlx::raw_sql(sql).execute(&db).await.unwrap();
            let told = next(&app, device).await.unwrap().is_some();
            assert_eq!(told, again, "{failing} {sent}");
        }
    }
}
