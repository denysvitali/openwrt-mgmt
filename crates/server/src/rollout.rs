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
use crate::http::{Error, Result, refuse};
use crate::{App, fleet, history};
use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use openwrt_mgmt_proto::portal::{EventKind, Rollout, RolloutState};
use sqlx::PgConnection;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::time::Duration;

/// Someone has to look and press a button before that.
pub const UNDO_MINUTES: RangeInclusive<u32> = 5..=24 * 60;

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
    reason: String,
    first: i64,
    undone: bool,
    held: bool,
    late: bool,
    seconds_left: Option<i64>,
}

/// What is open about the last change of each router, of one org or of all.
pub async fn open(app: &App, org: Option<i64>) -> sqlx::Result<HashMap<i64, Rollout>> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT r.device_id, r.number, r.state = 'applied' AS applied, r.reason,
         coalesce(f.device_id, 0) AS first, undone_by IS NOT NULL AS undone,
         held AND EXISTS (SELECT FROM revision WHERE rollout = o.id AND state = 'queued') AS held,
         works_since < now() - make_interval(secs => $2) AS late,
         extract(epoch FROM undo_at - now())::bigint AS seconds_left
         FROM rollout o JOIN revision r ON r.rollout = o.id
         LEFT JOIN revision f ON f.rollout = o.id AND f.first
         WHERE works_since IS NOT NULL AND ($1::bigint IS NULL OR o.org_id = $1)
         AND (held OR undo_at IS NOT NULL OR undone_by IS NOT NULL)
         AND r.state IN ('queued', 'sent', 'applied')
         AND r.number = (SELECT max(number) FROM revision WHERE device_id = r.device_id)",
    )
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
        };
        Some((row.device_id, rollout))
    };
    Ok(rows.into_iter().filter_map(rollout).collect())
}

/// Whether an admin has to decide about the last change of a router.
pub fn needs_decision(open: Option<&Rollout>, device: i64) -> bool {
    open.is_some_and(|r| match r.state() {
        RolloutState::Paused => r.first == device,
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

/// The others get it too, and the time to keep it starts again.
pub async fn go_on(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, number)): Place,
) -> Result<StatusCode> {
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
         WHERE rollout = ANY($1) AND state IN ('queued', 'sent')",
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

async fn check(app: &App) -> sqlx::Result<()> {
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
    let change = history::change_to(app, device, before, false).await?;
    fleet::roll_out(app, vec![change], author, None)
        .await
        .map_err(Error::Internal)
}
