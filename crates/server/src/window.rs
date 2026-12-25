//! When a site may change by itself: agents update only then, and changes can be
//! applied for it. The database knows the time zones, see its `window_opens`.

use crate::App;
use crate::auth::{Access, SiteId};
use crate::device::Event;
use crate::events::{self, About};
use crate::fleet::Change;
use crate::http::{Body, Result, refuse};
use crate::rollout;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::put;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{EventKind, Window};
use sqlx::{AssertSqlSafe, PgExecutor, PgPool};
use std::collections::HashMap;
use std::ops::RangeInclusive;

/// An update of the agent may take as long as the shortest.
const MINUTES: RangeInclusive<u32> = 30..=12 * 60;

/// When the window of a `site` opened, or opens next. NULL without one.
pub const OPENS: &str =
    "window_opens(window_days, window_start, window_minutes, window_zone, now())";

/// Whether a `site` may change by itself right now.
pub const IN_WINDOW: &str = "(window_days IS NULL OR coalesce(window_opens(window_days,
    window_start, window_minutes, window_zone, now()) <= now(), false))";

pub fn routes() -> Router<App> {
    Router::new().route("/api/sites/{id}/window", put(save).delete(remove))
}

type Row = (i64, i32, i32, i32, String, Option<i64>);

/// The windows of the sites of an org, and when each opened or opens next.
pub async fn of_org(db: &PgPool, org: i64) -> sqlx::Result<HashMap<i64, (Window, Option<i64>)>> {
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT id, window_days, window_start, window_minutes, window_zone,
         extract(epoch FROM {OPENS})::bigint
         FROM site WHERE org_id = $1 AND window_days IS NOT NULL"
    )))
    .bind(org)
    .fetch_all(db)
    .await?;
    let window = |(id, days, start, minutes, zone, opens): Row| {
        let window = Window {
            days: (1..=7).filter(|day| days >> (day - 1) & 1 == 1).collect(),
            start: start as u32,
            minutes: minutes as u32,
            zone,
        };
        (id, (window, opens))
    };
    Ok(rows.into_iter().map(window).collect())
}

/// When the window of each of these routers opens, in Unix time. If it is open, that is now.
pub async fn next(db: &PgPool, changes: &[Change]) -> sqlx::Result<HashMap<i64, i64>> {
    let devices: Vec<i64> = changes.iter().map(|c| c.device).collect();
    let rows: Vec<(i64, i64)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT device.id, extract(epoch FROM greatest({OPENS}, now()))::bigint
         FROM device JOIN site ON site.id = site_id
         WHERE device.id = ANY($1) AND {OPENS} IS NOT NULL"
    )))
    .bind(devices)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Whether a change for these routers can wait for the windows of their sites.
pub async fn check(app: &App, devices: &[i64]) -> Result<()> {
    let without: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT site.name FROM device JOIN site ON site.id = site_id
         WHERE device.id = ANY($1) AND {OPENS} IS NULL ORDER BY site.name LIMIT 1"
    )))
    .bind(devices)
    .fetch_optional(&app.0.db)
    .await?;
    match without {
        Some(site) => Err(refuse(format!("{site} has no window for changes"))),
        None => Ok(()),
    }
}

/// The routers of a site with a change that starts in its window.
async fn waiting(db: impl PgExecutor<'_>, site: i64) -> sqlx::Result<Vec<i64>> {
    sqlx::query_scalar(
        "SELECT device_id FROM revision r JOIN rollout o ON o.id = r.rollout AND in_window
         JOIN device ON device.id = r.device_id
         WHERE site_id = $1 AND r.state IN ('planned', 'queued')",
    )
    .bind(site)
    .fetch_all(db)
    .await
}

async fn save(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Body(window): Body<Window>,
) -> Result<StatusCode> {
    if window.days.is_empty() || window.days.iter().any(|d| !(1..=7).contains(d)) {
        return Err(refuse("Choose at least one day, from 1 to 7"));
    }
    if window.start >= 24 * 60 {
        return Err(refuse("The start is a time of the day"));
    }
    if !MINUTES.contains(&window.minutes) {
        return Err(refuse("A window is open for half an hour to 12 hours"));
    }
    // The database also takes others, such as offsets with their sign turned around.
    let known: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_timezone_names WHERE name = $1)")
            .bind(&window.zone)
            .fetch_one(&app.0.db)
            .await?;
    if !known {
        return Err(refuse("The server does not know this time zone"));
    }
    // Those of other sites would wait until it opens.
    let waiting = waiting(&app.0.db, id).await?;
    rollout::check_own(&app, &access, &waiting).await?;
    let days = window.days.iter().fold(0, |all, day| all | 1 << (day - 1));
    let mut tx = app.0.db.begin().await?;
    sqlx::query(
        "UPDATE site SET window_days = $2, window_start = $3, window_minutes = $4,
         window_zone = $5 WHERE id = $1",
    )
    .bind(id)
    .bind(days)
    .bind(window.start as i32)
    .bind(window.minutes as i32)
    .bind(&window.zone)
    .execute(&mut *tx)
    .await?;
    let kind = EventKind::WindowSaved;
    events::record(&mut tx, About::Site(id), kind, &access.actor.name, "").await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    if !waiting(&mut *tx, id).await?.is_empty() {
        return Err(refuse(
            "Changes wait for this window. Start or cancel them first.",
        ));
    }
    sqlx::query(
        "UPDATE site SET window_days = NULL, window_start = NULL, window_minutes = NULL,
         window_zone = NULL WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let kind = EventKind::WindowRemoved;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test]
    async fn windows_follow_the_clock_of_the_place(db: PgPool) {
        // Monday is 1, Sunday is 64.
        for (days, start, minutes, zone, now, opens) in [
            // Winter and summer.
            (
                127,
                120,
                60,
                "Europe/Zurich",
                "2026-01-15 12:00",
                "2026-01-16 01:00",
            ),
            (
                127,
                120,
                60,
                "Europe/Zurich",
                "2026-07-15 12:00",
                "2026-07-16 00:00",
            ),
            // Open until its last moment, and only then the next one counts.
            (
                127,
                120,
                60,
                "Europe/Zurich",
                "2026-01-15 01:59",
                "2026-01-15 01:00",
            ),
            (
                127,
                120,
                60,
                "Europe/Zurich",
                "2026-01-15 02:00",
                "2026-01-16 01:00",
            ),
            // Past midnight, it belongs to the Friday it started on.
            (16, 1380, 240, "UTC", "2026-01-17 02:00", "2026-01-16 23:00"),
            (16, 1380, 240, "UTC", "2026-01-17 03:00", "2026-01-23 23:00"),
            // A week later on the same day, and a day ahead of UTC.
            (8, 0, 30, "UTC", "2026-01-15 00:30", "2026-01-22 00:00"),
            (
                1,
                60,
                60,
                "Pacific/Auckland",
                "2026-06-14 12:00",
                "2026-06-14 13:00",
            ),
            // 2:30 is skipped, and is 3:30 then.
            (
                64,
                150,
                60,
                "Europe/Zurich",
                "2026-03-28 12:00",
                "2026-03-29 01:30",
            ),
            (
                64,
                150,
                60,
                "Europe/Zurich",
                "2026-03-29 02:29",
                "2026-03-29 01:30",
            ),
            // 2:30 comes twice, but it only opens once.
            (
                64,
                150,
                60,
                "Europe/Zurich",
                "2026-10-25 00:45",
                "2026-10-25 01:30",
            ),
            (
                64,
                150,
                60,
                "Europe/Zurich",
                "2026-10-25 02:30",
                "2026-11-01 01:30",
            ),
        ] {
            let query = "SELECT window_opens($1, $2, $3, $4, ($5 || '+00')::timestamptz)
                = ($6 || '+00')::timestamptz";
            let right: Option<bool> = sqlx::query_scalar(query)
                .bind(days)
                .bind(start)
                .bind(minutes)
                .bind(zone)
                .bind(now)
                .bind(opens)
                .fetch_one(&db)
                .await
                .unwrap();
            assert_eq!(right, Some(true), "{zone} at {now}");
        }
        // Must not fail, or it would stop the changes of everyone.
        let unknown = "SELECT window_opens(127, 0, 60, 'Mars/Olympus', now()) IS NULL
            AND window_opens(NULL, NULL, NULL, NULL, now()) IS NULL";
        let unknown: bool = sqlx::query_scalar(unknown).fetch_one(&db).await.unwrap();
        assert!(unknown);
    }
}
