//! What is still open about a change after the first router got it.
//!
//! The other routers wait until enough clients of the first one are back on its
//! Wi-Fi, or an admin goes on without them. If the admin who applied it asked
//! for that, all routers go back unless someone keeps the change in time.
//!
//! All of it is in the database, and `watch` does what is due, so a restart of
//! the server at any moment loses nothing.

use crate::auth::{Access, DeviceId};
use crate::awaited::BACK_AFTER;
use crate::device::Event;
use crate::events::{self, About};
use crate::fleet::Start;
use crate::http::{Error, Result, forbid, refuse};
use crate::window::OPENS;
use crate::{App, fleet, history};
use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use openwrt_mgmt_proto::portal::{EventKind, Rollout, RolloutState};
use sqlx::{AssertSqlSafe, PgConnection};
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::time::Duration;

/// The config of a change is made when it is applied, and a router can be another one by then.
const MAX_DAYS_AHEAD: i64 = 30;

/// Someone has to look and press a button before that.
pub const UNDO_MINUTES: RangeInclusive<u32> = 5..=24 * 60;

const NOT_THEIRS: &str = "Someone with access to the whole organization applied the last change \
    of this router, and has to decide about it";

/// In place of a name, if a change goes back by itself.
pub const NOBODY: &str = "Nobody kept it";

/// Goes on once the first router has it. The others only wait if there is anyone
/// to wait for.
pub async fn first_works(db: &mut PgConnection, id: i64, device: i64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE rollout SET works_since = now(),
         undo_at = now() + make_interval(mins => undo_minutes),
         held = held AND EXISTS (SELECT FROM awaited_client WHERE device_id = $2 AND wifi)
         WHERE id = $1 AND undone_by IS NULL",
    )
    .bind(id)
    .bind(device)
    .execute(db)
    .await?;
    Ok(())
}

/// For a change that starts later.
pub fn check_time(at: i64) -> Result<()> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let now = now.as_secs() as i64;
    match (now..=now + MAX_DAYS_AHEAD * 24 * 60 * 60).contains(&at) {
        true => Ok(()),
        false => Err(refuse("Choose a time within the next 30 days")),
    }
}

/// The routers that waited for the first one can have it now.
pub async fn wake(app: &App, id: i64) -> sqlx::Result<()> {
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT device_id FROM revision WHERE rollout = $1 AND state = 'queued'",
    )
    .bind(id)
    .fetch_all(&app.0.db)
    .await?;
    for device in waiting {
        app.0.online.send(device, Event::Config);
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Row {
    device_id: i64,
    number: i64,
    applied: bool,
    waits: bool,
    reason: String,
    first: i64,
    undone: bool,
    held: bool,
    late: bool,
    seconds_left: Option<i64>,
    starts_at: Option<i64>,
    in_window: bool,
    planned: bool,
}

/// What is open about the last change of each router, of one org or of all.
pub async fn open(app: &App, org: Option<i64>) -> sqlx::Result<HashMap<i64, Rollout>> {
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT r.device_id, r.number, r.state = 'applied' AS applied,
         r.state = 'planned' AS waits, r.reason,
         coalesce(f.device_id, 0) AS first, undone_by IS NOT NULL AS undone,
         works_since IS NOT NULL AND held AND EXISTS (SELECT FROM revision
             WHERE rollout = o.id AND state IN ('planned', 'queued')) AS held,
         coalesce(works_since < now() - make_interval(secs => $2), false) AS late,
         extract(epoch FROM undo_at - now())::bigint AS seconds_left,
         extract(epoch FROM CASE WHEN in_window THEN {OPENS} ELSE starts_at END)::bigint AS starts_at,
         in_window, in_window OR starts_at IS NOT NULL AS planned
         FROM rollout o JOIN revision r ON r.rollout = o.id
         JOIN device ON device.id = r.device_id JOIN site ON site.id = site_id
         LEFT JOIN revision f ON f.rollout = o.id AND f.first
         WHERE ($1::bigint IS NULL OR o.org_id = $1) AND (r.state = 'planned'
             OR works_since IS NOT NULL AND r.state IN ('queued', 'sent', 'applied')
             AND (held OR undo_at IS NOT NULL OR undone_by IS NOT NULL))
         AND r.number = (SELECT max(number) FROM revision WHERE device_id = r.device_id)"
    )))
    .bind(org)
    .bind(BACK_AFTER.as_secs_f64())
    .fetch_all(&app.0.db)
    .await?;
    let rollout = |row: Row| {
        let state = if row.undone {
            match row.reason.is_empty() {
                true => RolloutState::Undoing,
                false => RolloutState::Stuck,
            }
        } else if row.held {
            match row.late {
                true => RolloutState::Paused,
                false => RolloutState::Waiting,
            }
        } else if row.waits {
            RolloutState::Planned
        } else if row.applied && row.seconds_left.is_some() {
            RolloutState::Trial
        } else {
            return None;
        };
        let rollout = Rollout {
            state: state.into(),
            revision: row.number,
            first: row.first,
            seconds_left: row.seconds_left.map(|s| s.max(0) as u32),
            problem: row.reason,
            starts_at: row.starts_at.filter(|_| row.waits),
            in_window: row.in_window,
            planned: row.planned,
        };
        Some((row.device_id, rollout))
    };
    Ok(rows.into_iter().filter_map(rollout).collect())
}

/// Whether an admin has to decide about the last change of a router.
pub fn needs_decision(open: Option<&Rollout>, device: i64) -> bool {
    open.is_some_and(|r| match r.state() {
        RolloutState::Paused => r.first == device,
        // Whoever applied it for the night does not see that it is there.
        RolloutState::Trial => r.planned && r.first == device,
        state => state == RolloutState::Stuck,
    })
}

/// Refuses another change for routers that may still go back. What they would go
/// back to is not clear anymore after that.
pub async fn check_decided(app: &App, org: i64, devices: &[i64]) -> Result<()> {
    let open = open(app, Some(org)).await?;
    // Those that do not have it yet just get the new one instead.
    let may_go_back = |id: &i64| {
        open.get(id).is_some_and(|r| match r.state() {
            RolloutState::Trial | RolloutState::Undoing => true,
            _ => r.first == *id && r.seconds_left.is_some(),
        })
    };
    if devices.iter().any(may_go_back) {
        return Err(refuse(
            "The last change may still go back. Keep it or go back first.",
        ));
    }
    Ok(())
}

/// Whether a change goes to routers that someone may not touch. Then it is not theirs to
/// decide about.
async fn check_reach(app: &App, access: &Access, device: i64, number: i64) -> Result<()> {
    let wider: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM revision mine JOIN revision other USING (rollout)
             JOIN device ON device.id = other.device_id
             WHERE mine.device_id = $1 AND mine.number = $2 AND site_id <> ALL ($3))",
    )
    .bind(device)
    .bind(number)
    .bind(editable(access))
    .fetch_one(&app.0.db)
    .await?;
    if wider && access.sites().is_some() {
        return Err(forbid(NOT_THEIRS));
    }
    Ok(())
}

/// Refuses to stop what routers elsewhere wait for: if the first router of a change gets
/// another one, or none, the others do not get theirs.
pub async fn check_own(app: &App, access: &Access, devices: &[i64]) -> Result<()> {
    if access.sites().is_none() {
        return Ok(());
    }
    let awaited: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM revision mine JOIN revision other USING (rollout)
             JOIN device ON device.id = other.device_id
             WHERE mine.device_id = ANY ($1) AND mine.first AND site_id <> ALL ($2)
             AND other.state IN ('planned', 'queued'))",
    )
    .bind(devices)
    .bind(editable(access))
    .fetch_one(&app.0.db)
    .await?;
    match awaited {
        true => Err(forbid(NOT_THEIRS)),
        false => Ok(()),
    }
}

fn editable(access: &Access) -> Vec<i64> {
    let mut sites = access.sites().unwrap_or_default();
    sites.retain(|site| access.may_edit(*site));
    sites
}

async fn remember(
    db: &mut PgConnection,
    device: i64,
    number: i64,
    kind: EventKind,
    actor: &str,
) -> sqlx::Result<()> {
    let what = format!("Revision {number}");
    events::record(db, About::Device(device), kind, actor, &what).await
}

type Place = Path<(i64, i64)>;

fn decided(rollout: Option<i64>) -> Result<i64> {
    rollout.ok_or_else(|| refuse("This was decided already. To go back, use the history."))
}

/// Does not wait for the time or the window that it was applied for.
pub async fn start(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, number)): Place,
) -> Result<StatusCode> {
    check_reach(&app, &access, device, number).await?;
    let mut tx = app.0.db.begin().await?;
    let rollout: Option<i64> = sqlx::query_scalar(
        "SELECT rollout FROM revision WHERE device_id = $1 AND number = $2 AND state = 'planned'",
    )
    .bind(device)
    .bind(number)
    .fetch_optional(&mut *tx)
    .await?;
    let rollout = rollout.ok_or_else(|| refuse("It started already, or was cancelled"))?;
    do_not_wait(&mut tx, rollout).await?;
    remember(
        &mut tx,
        device,
        number,
        EventKind::ConfigStarted,
        &access.actor.name,
    )
    .await?;
    tx.commit().await?;
    wake(&app, rollout).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// From now on, someone is there.
async fn do_not_wait(db: &mut PgConnection, rollout: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE rollout SET starts_at = NULL, in_window = false WHERE id = $1")
        .bind(rollout)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE revision SET state = 'queued' WHERE rollout = $1 AND state = 'planned'")
        .bind(rollout)
        .execute(db)
        .await?;
    Ok(())
}

/// The others get it too, also outside of their windows, and the time to keep it
/// starts again.
pub async fn go_on(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, number)): Place,
) -> Result<StatusCode> {
    check_reach(&app, &access, device, number).await?;
    let mut tx = app.0.db.begin().await?;
    let rollout = sqlx::query_scalar(
        "UPDATE rollout SET held = false,
         undo_at = CASE WHEN held THEN now() + make_interval(mins => undo_minutes) ELSE undo_at END
         WHERE id = (SELECT rollout FROM revision WHERE device_id = $1 AND number = $2)
         AND works_since IS NOT NULL AND undone_by IS NULL RETURNING id",
    )
    .bind(device)
    .bind(number)
    .fetch_optional(&mut *tx)
    .await?;
    let rollout = decided(rollout)?;
    do_not_wait(&mut tx, rollout).await?;
    remember(
        &mut tx,
        device,
        number,
        EventKind::ConfigContinued,
        &access.actor.name,
    )
    .await?;
    tx.commit().await?;
    wake(&app, rollout).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// It stays, on the others too.
pub async fn keep(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, number)): Place,
) -> Result<StatusCode> {
    check_reach(&app, &access, device, number).await?;
    let mut tx = app.0.db.begin().await?;
    let rollout = sqlx::query_scalar(
        "UPDATE rollout SET held = false, undo_minutes = NULL, undo_at = NULL
         WHERE id = (SELECT rollout FROM revision WHERE device_id = $1 AND number = $2)
         AND works_since IS NOT NULL AND undone_by IS NULL RETURNING id",
    )
    .bind(device)
    .bind(number)
    .fetch_optional(&mut *tx)
    .await?;
    let rollout = decided(rollout)?;
    remember(
        &mut tx,
        device,
        number,
        EventKind::ConfigKept,
        &access.actor.name,
    )
    .await?;
    tx.commit().await?;
    wake(&app, rollout).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Every router that has it goes back, which `watch` does in a moment, or once
/// it is online.
pub async fn undo(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, number)): Place,
) -> Result<StatusCode> {
    check_reach(&app, &access, device, number).await?;
    let mut tx = app.0.db.begin().await?;
    let rollout = sqlx::query_scalar(
        "UPDATE rollout SET undone_by = coalesce(undone_by, $3)
         WHERE id = (SELECT rollout FROM revision WHERE device_id = $1 AND number = $2)
         AND works_since IS NOT NULL
         AND (held OR undo_at IS NOT NULL OR undone_by IS NOT NULL) RETURNING id",
    )
    .bind(device)
    .bind(number)
    .bind(&access.actor.name)
    .fetch_optional(&mut *tx)
    .await?;
    stop(&mut tx, &[decided(rollout)?]).await?;
    remember(
        &mut tx,
        device,
        number,
        EventKind::ConfigUndone,
        &access.actor.name,
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Nobody else gets what is taken back. Those sent may not have arrived. A
/// router that has it live already gets no confirmation and goes back.
async fn stop(db: &mut PgConnection, ids: &[i64]) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE rollout SET held = false, undo_minutes = NULL, undo_at = NULL WHERE id = ANY($1)",
    )
    .bind(ids)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE revision SET state = 'cancelled', reason = 'The change was taken back'
         WHERE rollout = ANY($1) AND state IN ('planned', 'queued', 'sent')",
    )
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

/// Goes on or back when it is time to.
pub async fn watch(app: App, every: Duration) {
    let mut interval = tokio::time::interval(every);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Nobody could keep anything while the server was away.
    let grace = "UPDATE rollout SET undo_at = greatest(undo_at, now() + make_interval(secs => $1))
         WHERE undo_at IS NOT NULL";
    loop {
        interval.tick().await;
        // Before routers are back, as a window may have closed meanwhile.
        if let Err(e) = plan(&app).await {
            tracing::error!("cannot look after rollouts: {e}");
        }
        let grace = sqlx::query(grace).bind(BACK_AFTER.as_secs_f64());
        match grace.execute(&app.0.db).await {
            Ok(_) => break,
            Err(e) => tracing::error!("cannot look after rollouts: {e}"),
        }
    }
    loop {
        interval.tick().await;
        if let Err(e) = check(&app).await {
            tracing::error!("cannot look after rollouts: {e}");
        }
    }
}

/// Queues what was applied for now. Those that did not get it while the window of
/// their site was open wait for the next time.
async fn plan(app: &App) -> sqlx::Result<()> {
    let mut tx = app.0.db.begin().await?;
    let due: Vec<(i64, String)> = sqlx::query_as(AssertSqlSafe(format!(
        "UPDATE revision r SET state = CASE
             -- The server before this one does not know about plans.
             WHEN number < (SELECT max(number) FROM revision WHERE device_id = r.device_id)
                 THEN 'superseded'
             WHEN r.state = 'planned' THEN 'queued' ELSE 'planned' END
         FROM rollout o, device JOIN site ON site.id = site_id
         WHERE o.id = r.rollout AND device.id = r.device_id AND (in_window OR r.state = 'planned')
         AND r.state = CASE WHEN CASE WHEN in_window THEN coalesce({OPENS} <= now(), false)
             ELSE coalesce(starts_at <= now(), true) END THEN 'planned' ELSE 'queued' END
         RETURNING r.device_id, r.state"
    )))
    .fetch_all(&mut *tx)
    .await?;
    if due.iter().any(|(_, state)| state == "superseded") {
        fleet::drop_orphans(&mut *tx).await?;
    }
    tx.commit().await?;
    for (device, _) in due.iter().filter(|(_, state)| state == "queued") {
        tracing::info!(device, "a planned change starts");
        app.0.online.send(*device, Event::Config);
    }
    Ok(())
}

async fn check(app: &App) -> sqlx::Result<()> {
    plan(app).await?;

    // Those on another router say nothing about this one. It takes at least one,
    // as they are forgotten after a day.
    let ready: Vec<i64> = sqlx::query_scalar(
        "UPDATE rollout SET held = false, undo_at = now() + make_interval(mins => undo_minutes)
         WHERE held AND works_since IS NOT NULL AND id IN (
             SELECT o.id FROM rollout o JOIN revision f ON f.rollout = o.id AND f.first
             JOIN awaited_client a USING (device_id)
             WHERE o.held AND o.works_since IS NOT NULL AND wifi GROUP BY o.id
             HAVING count(*) FILTER (WHERE here) >= greatest(1, count(*) FILTER (WHERE NOT back)))
         RETURNING id",
    )
    .fetch_all(&app.0.db)
    .await?;
    for id in ready {
        wake(app, id).await?;
    }

    let mut tx = app.0.db.begin().await?;
    let expired: Vec<i64> = sqlx::query_scalar(
        "UPDATE rollout SET undone_by = $1 WHERE undo_at < now()
         AND undone_by IS NULL RETURNING id",
    )
    .bind(NOBODY)
    .fetch_all(&mut *tx)
    .await?;
    if !expired.is_empty() {
        stop(&mut tx, &expired).await?;
        let first: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT device_id, number FROM revision WHERE first AND rollout = ANY($1)",
        )
        .bind(&expired)
        .fetch_all(&mut *tx)
        .await?;
        for (device, number) in first {
            remember(&mut tx, device, number, EventKind::ConfigUndone, "").await?;
        }
    }
    tx.commit().await?;

    // Also one that was confirmed just before its rollout was stopped. Each is
    // tried only once: whatever became of it has a higher number, or a reason.
    let undone: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT device_id, number, undone_by FROM rollout o JOIN revision r ON r.rollout = o.id
         WHERE undone_by IS NOT NULL AND state = 'applied' AND reason = ''
         AND number = (SELECT max(number) FROM revision WHERE device_id = r.device_id)",
    )
    .fetch_all(&app.0.db)
    .await?;
    for (device, number, author) in undone {
        // What it says now has to match what it gets.
        if app.0.online.report(device).is_none() {
            continue;
        }
        match go_back(app, device, number, &author).await {
            Ok(()) => tracing::info!(device, revision = number, "going back"),
            // It is tried again.
            Err(Error::Internal(e)) => tracing::error!(device, "cannot go back: {e}"),
            Err(Error::Refused(_, reason)) => {
                tracing::warn!(device, revision = number, "cannot go back: {reason}");
                sqlx::query("UPDATE revision SET reason = $3 WHERE device_id = $1 AND number = $2")
                    .bind(device)
                    .bind(number)
                    .bind(format!("Cannot go back: {reason}"))
                    .execute(&app.0.db)
                    .await?;
            }
        }
    }
    Ok(())
}

/// To what the router had before this revision. Keeps what was edited on it
/// since, and then fails, as someone is there and works on it.
async fn go_back(app: &App, device: i64, number: i64, author: &str) -> Result<()> {
    let before: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(number), 0) FROM revision
         WHERE device_id = $1 AND number < $2 AND state = 'applied'",
    )
    .bind(device)
    .bind(number)
    .fetch_one(&app.0.db)
    .await?;
    // Such as after someone put an old copy of the database in place.
    let applied: i64 = sqlx::query_scalar("SELECT applied_revision FROM device WHERE id = $1")
        .bind(device)
        .fetch_one(&app.0.db)
        .await?;
    if applied != number {
        return Err(refuse("The router has another config by now"));
    }
    let (change, _) = history::change_to(app, device, before, false).await?;
    fleet::roll_out(app, vec![change], author, None, Start::Now)
        .await
        .map_err(Error::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::Change;
    use crate::samples::app_with_router;
    use openwrt_mgmt_proto::v1::{Apply, Report, Status, server_message::Body};
    use sqlx::PgPool;

    /// Two approved routers of one site, which are online.
    async fn two(db: &PgPool) -> (App, [i64; 2]) {
        let (_, first) = app_with_router(db).await;
        let second = "INSERT INTO device (org_id, site_id, public_key, approved, hostname)
             SELECT org_id, site_id, 'x', true, 'second' FROM device RETURNING id";
        let second = sqlx::query_scalar(second).fetch_one(db).await.unwrap();
        let config = crate::Config {
            public_url: "https://portal.example".into(),
            admin_password: Some("correct horse battery".into()),
            encryption_key: Some("07".repeat(32)),
            ..Default::default()
        };
        let app = App::new(db.clone(), config).unwrap();
        for device in [first, second] {
            app.0.online.pretend(device, Report::default());
        }
        (app, [first, second])
    }

    async fn apply(app: &App, devices: &[i64], undo_minutes: Option<i32>, start: Start) {
        let change = |device: &i64| Change {
            device: *device,
            config: Apply::default(),
            replaced: Apply::default(),
            overwrite: false,
        };
        let changes = devices.iter().map(change).collect();
        let done = fleet::roll_out(app, changes, "ann", undo_minutes, start);
        done.await.unwrap();
    }

    /// The router connects, or says that it has a revision. Returns the one it gets.
    async fn says(app: &App, device: i64, applied_revision: u64) -> Option<u64> {
        let status = Status {
            applied_revision,
            protocol_version: 8,
            ..Default::default()
        };
        let applied = "UPDATE device SET applied_revision = $2 WHERE id = $1";
        let applied = sqlx::query(applied)
            .bind(device)
            .bind(applied_revision as i64);
        applied.execute(&app.0.db).await.unwrap();
        match fleet::react(app, device, &status).await.unwrap() {
            Some(Body::Apply(apply)) => Some(apply.revision),
            _ => None,
        }
    }

    async fn state(app: &App, device: i64) -> Option<RolloutState> {
        open(app, None)
            .await
            .unwrap()
            .get(&device)
            .map(|r| r.state())
    }

    async fn run(db: &PgPool, sql: &'static str) {
        sqlx::raw_sql(sql).execute(db).await.unwrap();
    }

    const OPEN: &str = "UPDATE site SET window_days = 127, window_start = 0,
        window_minutes = 1440, window_zone = 'UTC'";
    /// Until in two hours.
    const CLOSED: &str =
        "UPDATE site SET window_days = 127, window_minutes = 30, window_zone = 'UTC',
        window_start = (extract(epoch FROM now() AT TIME ZONE 'UTC')::bigint / 60 + 120) % 1440";

    #[sqlx::test]
    async fn a_change_for_later_starts_on_time(db: PgPool) {
        let (app, [first, second]) = two(&db).await;
        let soon = "SELECT extract(epoch FROM now())::bigint + 3600";
        let soon: i64 = sqlx::query_scalar(soon).fetch_one(&db).await.unwrap();
        apply(&app, &[first, second], Some(60), Start::At(soon)).await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 0).await, None);
        let waits = open(&app, None).await.unwrap()[&first].clone();
        assert_eq!(waits.state(), RolloutState::Planned);
        assert_eq!((waits.starts_at, waits.seconds_left), (Some(soon), None));

        // After a restart of the server, too.
        run(&db, "UPDATE rollout SET starts_at = now()").await;
        plan(&app).await.unwrap();
        assert_eq!(
            says(&app, second, 0).await,
            None,
            "the first one goes first"
        );
        assert_eq!(says(&app, first, 0).await, Some(1));
        says(&app, first, 1).await;
        assert_eq!(says(&app, second, 0).await, Some(1));
        says(&app, second, 1).await;
        // Nobody looks at the portal at this time.
        let open = open(&app, None).await.unwrap();
        assert_eq!(open[&first].state(), RolloutState::Trial);
        assert!(needs_decision(open.get(&first), first));
        assert!(!needs_decision(open.get(&second), second));

        // It also goes back outside of any time or window.
        run(&db, CLOSED).await;
        run(
            &db,
            "UPDATE rollout SET undo_at = now() - interval '1 second'",
        )
        .await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 1).await, Some(2));

        // The database is an old copy, and the router got something else since.
        run(
            &db,
            "UPDATE revision SET reason = ''; DELETE FROM revision WHERE number = 2",
        )
        .await;
        assert_eq!(says(&app, first, 3).await, None);
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 3).await, None);
        assert_eq!(state(&app, first).await, Some(RolloutState::Stuck));
    }

    #[sqlx::test]
    async fn a_window_closes_before_everyone_has_the_change(db: PgPool) {
        let (app, [first, second]) = two(&db).await;
        run(&db, CLOSED).await;
        apply(&app, &[first, second], None, Start::InWindow).await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 0).await, None);
        run(&db, OPEN).await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 0).await, Some(1));
        // It gets through although the window closes.
        run(&db, CLOSED).await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 0).await, Some(1));
        says(&app, first, 1).await;
        assert_eq!(says(&app, second, 0).await, None);
        assert_eq!(state(&app, second).await, Some(RolloutState::Planned));
        run(&db, OPEN).await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, second, 0).await, Some(1));
        says(&app, second, 1).await;
        assert_eq!(state(&app, second).await, None);
    }

    #[sqlx::test]
    async fn a_paused_change_waits_for_the_next_window(db: PgPool) {
        let (app, [first, second]) = two(&db).await;
        run(&db, OPEN).await;
        apply(&app, &[first, second], None, Start::InWindow).await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 0).await, Some(1));
        run(
            &db,
            "INSERT INTO awaited_client (device_id, mac, wifi) SELECT min(id), 'x', true FROM device",
        )
        .await;
        says(&app, first, 1).await;
        run(
            &db,
            "UPDATE rollout SET works_since = now() - interval '1 hour'",
        )
        .await;
        run(&db, CLOSED).await;
        check(&app).await.unwrap();
        assert_eq!(state(&app, first).await, Some(RolloutState::Paused));
        // They come back in the morning.
        run(&db, "UPDATE awaited_client SET here = true, back = true").await;
        check(&app).await.unwrap();
        assert_eq!(state(&app, second).await, Some(RolloutState::Planned));
        assert_eq!(says(&app, second, 0).await, None);

        // Whoever does not want to wait for it anymore.
        let mut db = db.begin().await.unwrap();
        let rollout = "SELECT max(id) FROM rollout";
        let rollout = sqlx::query_scalar(rollout).fetch_one(&mut *db).await;
        do_not_wait(&mut db, rollout.unwrap()).await.unwrap();
        db.commit().await.unwrap();
        check(&app).await.unwrap();
        assert_eq!(says(&app, second, 0).await, Some(1));
    }

    #[sqlx::test]
    async fn an_offline_router_does_not_hold_up_a_window(db: PgPool) {
        let (app, [first, second]) = two(&db).await;
        // This one is online, and has a site of its own.
        let elsewhere = "INSERT INTO site (org_id, name) SELECT org_id, 'Elsewhere' FROM site";
        run(&db, elsewhere).await;
        let moved = "UPDATE device SET site_id = (SELECT max(id) FROM site) WHERE id = $1";
        let moved = sqlx::query(moved).bind(second);
        moved.execute(&db).await.unwrap();
        app.0.online.disconnect(first);
        for later in [
            "UPDATE site SET window_start = 0",
            // The window of the offline one opened before.
            "UPDATE site SET window_start = 0, window_minutes = 1440;
             UPDATE site SET window_start = 1 WHERE name = 'Elsewhere'",
        ] {
            run(&db, CLOSED).await;
            run(&db, later).await;
            apply(&app, &[first, second], None, Start::InWindow).await;
            let ahead = "SELECT device_id FROM revision WHERE first ORDER BY number DESC, rollout DESC LIMIT 1";
            let ahead: i64 = sqlx::query_scalar(ahead).fetch_one(&db).await.unwrap();
            assert_eq!(ahead, second);
        }
    }

    #[sqlx::test]
    async fn another_change_replaces_a_planned_one(db: PgPool) {
        let (app, [first, second]) = two(&db).await;
        run(&db, CLOSED).await;
        apply(&app, &[first, second], None, Start::InWindow).await;
        apply(&app, &[first], None, Start::Now).await;
        run(&db, OPEN).await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, first, 0).await, Some(2));
        assert_eq!(
            says(&app, second, 0).await,
            None,
            "what it waited for is gone"
        );

        // By the server before this one, which does not know the state.
        apply(&app, &[second], None, Start::InWindow).await;
        run(
            &db,
            "INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config, state)
             SELECT org_id, max(device_id), 9, 99, true, false, '', 'applied' FROM revision
             GROUP BY org_id",
        )
        .await;
        check(&app).await.unwrap();
        assert_eq!(says(&app, second, 9).await, None);
        let planned = "SELECT count(*) FROM revision WHERE state IN ('planned', 'queued')";
        let planned: i64 = sqlx::query_scalar(planned).fetch_one(&db).await.unwrap();
        assert_eq!(planned, 0);
    }
}
