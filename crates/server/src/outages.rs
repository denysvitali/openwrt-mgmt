//! When routers were away, and the likely cause.
//!
//! An outage starts when a router was heard last, and is open until it is back:
//! `ended_at` is NULL. What the router says then tells the cause: it lost power
//! if it started since, and otherwise its line did not work, unless this server
//! was not there itself.

use crate::App;
use crate::auth::{Access, DeviceId, SiteId};
use crate::http::{Proto, Result};
use crate::telemetry::KEEP_DAYS;
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{Availability, Outage, OutageCause, Outages};
use std::time::Duration;

/// Shorter ones are normal: a changed config, or a new agent. More than the 90
/// seconds until a dead connection is noticed, plus the minute between updates
/// of `last_seen`.
const MIN_SECS: f64 = 180.0;
/// Of a single list, the newest.
const MAX_LISTED: i64 = 500;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/outages/{hours}", get(of_org))
        .route("/api/sites/{id}/outages/{hours}", get(of_site))
        .route("/api/devices/{id}/outages/{hours}", get(of_device))
}

/// Notices routers that are gone, every minute.
pub async fn watch(app: App) {
    let mut minutely = tokio::time::interval(Duration::from_secs(60));
    let mut run = 0;
    loop {
        minutely.tick().await;
        if let Err(e) = check(&app, &mut run).await {
            tracing::error!("cannot look for outages: {e}");
        }
    }
}

/// `run` is the row that says since when this server is running, 0 at first.
async fn check(app: &App, run: &mut i64) -> std::result::Result<(), sqlx::Error> {
    let db = &app.0.db;
    // Without its database for a while, it was as good as gone.
    let alive = sqlx::query(
        "UPDATE server_run SET alive_at = now()
         WHERE id = $1 AND alive_at > now() - make_interval(secs => $2)",
    )
    .bind(*run)
    .bind(MIN_SECS)
    .execute(db)
    .await?;
    if alive.rows_affected() == 0 {
        *run = sqlx::query_scalar("INSERT INTO server_run DEFAULT VALUES RETURNING id")
            .fetch_one(db)
            .await?;
    }
    // A server from before there were outages leaves them open.
    sqlx::query(
        "UPDATE outage SET ended_at = last_seen FROM device
         WHERE device.id = device_id AND ended_at IS NULL AND last_seen > started_at",
    )
    .execute(db)
    .await?;
    // After a start of the server, routers need up to two minutes to come back.
    sqlx::query(
        "INSERT INTO outage (org_id, device_id, started_at)
         SELECT org_id, id, last_seen FROM device
         WHERE approved AND last_seen < now() - make_interval(secs => $2)
         AND EXISTS (SELECT FROM server_run
             WHERE id = $1 AND started_at < now() - interval '5 minutes')
         AND NOT EXISTS (SELECT FROM outage WHERE device_id = device.id AND ended_at IS NULL)
         ON CONFLICT DO NOTHING",
    )
    .bind(*run)
    .bind(MIN_SECS)
    .execute(db)
    .await?;
    Ok(())
}

/// A router is back after so many seconds.
pub async fn end(
    db: &mut sqlx::PgConnection,
    device: i64,
    away: f64,
) -> std::result::Result<(), sqlx::Error> {
    if away < MIN_SECS {
        return Ok(());
    }
    // There is none yet if the server was away too.
    sqlx::query(
        "WITH open AS (
             UPDATE outage SET ended_at = now() WHERE device_id = $1 AND ended_at IS NULL
             RETURNING id)
         INSERT INTO outage (org_id, device_id, started_at, ended_at)
         SELECT org_id, id, now() - make_interval(secs => $2), now() FROM device
         WHERE id = $1 AND approved AND NOT EXISTS (SELECT FROM open)",
    )
    .bind(device)
    .bind(away)
    .execute(db)
    .await?;
    Ok(())
}

/// Finds the cause of the outage that just ended, now that the router says since
/// when it is running.
pub async fn explain(
    app: &App,
    device: i64,
    uptime_secs: f64,
) -> std::result::Result<(), sqlx::Error> {
    // It was the server if that was away for most of the time.
    sqlx::query(
        "UPDATE outage o SET cause = CASE
             WHEN now() - make_interval(secs => $2) > started_at THEN 'power'
             WHEN (SELECT coalesce(sum(least(o.ended_at, r.alive_at)
                     - greatest(o.started_at, r.started_at)), interval '0')
                 FROM server_run r
                 WHERE r.alive_at > o.started_at AND r.started_at < o.ended_at)
                 < (ended_at - started_at) / 2 THEN 'server'
             ELSE 'line' END
         WHERE device_id = $1 AND cause = '' AND ended_at > now() - interval '10 minutes'",
    )
    .bind(device)
    // Routers are not trusted: more is not a time anymore.
    .bind(uptime_secs.min(1e9))
    .execute(&app.0.db)
    .await?;
    Ok(())
}

async fn of_org(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    Path(hours): Path<i64>,
) -> Result<Proto<Outages>> {
    list(&app, &access, access.sites(), None, hours).await
}

async fn of_site(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
    Path((_, hours)): Path<(i64, i64)>,
) -> Result<Proto<Outages>> {
    list(&app, &access, Some(vec![id]), None, hours).await
}

async fn of_device(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, hours)): Path<(i64, i64)>,
) -> Result<Proto<Outages>> {
    list(&app, &access, None, Some(id), hours).await
}

async fn list(
    app: &App,
    access: &Access,
    sites: Option<Vec<i64>>,
    device: Option<i64>,
    hours: i64,
) -> Result<Proto<Outages>> {
    let hours = hours.clamp(1, i64::from(KEEP_DAYS) * 24);
    // What was before a router came from another site is about that one.
    let limited = access.sites().is_some();
    let rows: Vec<(i64, i64, Option<i64>, String)> = sqlx::query_as(
        "SELECT device_id,
             extract(epoch FROM greatest(started_at, CASE WHEN $6 THEN came_at END))::bigint,
             extract(epoch FROM ended_at)::bigint, cause
         FROM outage JOIN device ON device.id = device_id
         WHERE outage.org_id = $1 AND ($2::bigint[] IS NULL OR site_id = ANY ($2))
         AND ($3::bigint IS NULL OR device_id = $3)
         AND coalesce(ended_at, now()) > greatest(now() - make_interval(hours => $4::int),
             CASE WHEN $6 THEN came_at END)
         ORDER BY started_at DESC, outage.id DESC LIMIT $5",
    )
    .bind(access.org)
    .bind(&sites)
    .bind(device)
    .bind(hours)
    .bind(MAX_LISTED)
    .bind(limited)
    .fetch_all(&app.0.db)
    .await?;
    // Since the router is there, and since outages are noticed at all.
    let availability: Vec<(i64, f64)> = sqlx::query_as(
        "SELECT device.id, 1 - coalesce(sum(extract(epoch FROM
                 coalesce(ended_at, now()) - greatest(started_at, since)))
                 FILTER (WHERE outage.id IS NOT NULL), 0)::float8
             / greatest(extract(epoch FROM now() - since), 1)::float8
         FROM device
         CROSS JOIN LATERAL (SELECT greatest(enrolled_at, now() - make_interval(hours => $4::int),
             (SELECT min(started_at) FROM server_run), CASE WHEN $5 THEN came_at END) AS since) start
         LEFT JOIN outage ON device_id = device.id AND cause <> 'server'
             AND coalesce(ended_at, now()) > since
         WHERE approved AND device.org_id = $1 AND ($2::bigint[] IS NULL OR site_id = ANY ($2))
         AND ($3::bigint IS NULL OR device.id = $3)
         GROUP BY device.id, since ORDER BY device.id",
    )
    .bind(access.org)
    .bind(&sites)
    .bind(device)
    .bind(hours)
    .bind(limited)
    .fetch_all(&app.0.db)
    .await?;
    let outage = |(device_id, started_at, ended_at, cause): (i64, i64, Option<i64>, String)| {
        let cause = match cause.as_str() {
            "power" => OutageCause::Power,
            "line" => OutageCause::Line,
            "server" => OutageCause::Server,
            _ => OutageCause::Unspecified,
        };
        Outage {
            device_id,
            started_at,
            ended_at,
            cause: cause.into(),
        }
    };
    Ok(Proto(Outages {
        outages: rows.into_iter().map(outage).collect(),
        availability: (availability.into_iter())
            .map(|(device_id, share)| Availability {
                device_id,
                share: share.clamp(0.0, 1.0),
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::app_with_router;
    use sqlx::PgPool;

    /// Moves everything into the past.
    async fn pass(db: &PgPool, minutes: i32) {
        let ago = format!("interval '{minutes} minutes'");
        for query in [
            format!(
                "UPDATE device SET last_seen = last_seen - {ago}, enrolled_at = enrolled_at - {ago}"
            ),
            format!(
                "UPDATE server_run SET started_at = started_at - {ago}, alive_at = alive_at - {ago}"
            ),
            format!(
                "UPDATE outage SET started_at = started_at - {ago}, ended_at = ended_at - {ago}"
            ),
        ] {
            let query = sqlx::AssertSqlSafe(query);
            sqlx::query(query).execute(db).await.unwrap();
        }
    }

    async fn seen(db: &PgPool) {
        let query = "UPDATE device SET last_seen = now()";
        sqlx::query(query).execute(db).await.unwrap();
    }

    /// The router says hello, and then since when it is running.
    async fn back(app: &App, device: i64, away: f64, uptime: f64) {
        let mut db = app.0.db.acquire().await.unwrap();
        end(&mut db, device, away * 60.0).await.unwrap();
        seen(&app.0.db).await;
        explain(app, device, uptime * 60.0).await.unwrap();
    }

    async fn all(app: &App, device: i64) -> Outages {
        let org = "SELECT org_id FROM device";
        let org = sqlx::query_scalar(org).fetch_one(&app.0.db).await.unwrap();
        let access = Access::for_tests(org);
        let list = list(app, &access, None, Some(device), 24).await;
        list.unwrap_or_else(|_| panic!("no list")).0
    }

    #[sqlx::test]
    async fn without_outages_a_router_was_always_there(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let run = "INSERT INTO server_run DEFAULT VALUES";
        sqlx::query(run).execute(&db).await.unwrap();
        pass(&db, 60).await;
        assert_eq!(all(&app, device).await.availability[0].share, 1.0);
    }

    #[sqlx::test]
    async fn outages_have_a_likely_cause(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let mut run = 0;
        check(&app, &mut run).await.unwrap();
        // The server keeps running for all of this.
        let minutes = async |minutes: i32, seen_too: bool, run: &mut i64| {
            for _ in 0..minutes {
                pass(&db, 1).await;
                if seen_too {
                    seen(&db).await;
                }
                check(&app, run).await.unwrap();
            }
        };
        minutes(20, true, &mut run).await;
        minutes(2, false, &mut run).await;
        assert!(all(&app, device).await.outages.is_empty(), "may be normal");
        minutes(8, false, &mut run).await;
        let open = all(&app, device).await;
        assert_eq!(open.outages.len(), 1);
        assert_eq!(open.outages[0].ended_at, None);
        let share = open.availability[0].share;
        assert!((share - 2.0 / 3.0).abs() < 0.01, "{share}");

        // It was running all the time.
        back(&app, device, 10.0, 500.0).await;
        minutes(10, true, &mut run).await;
        minutes(10, false, &mut run).await;
        back(&app, device, 10.0, 1.0).await;
        let first_run = run;

        // The server is away, and the router comes back soon after it.
        pass(&db, 30).await;
        check(&app, &mut run).await.unwrap();
        assert_ne!(run, first_run);
        let found = all(&app, device).await;
        assert_eq!(found.outages.len(), 2, "it needs time to come back");
        back(&app, device, 30.0, 500.0).await;

        let found = all(&app, device).await;
        let causes: Vec<_> = found.outages.iter().map(|o| o.cause()).collect();
        let expected = [OutageCause::Server, OutageCause::Power, OutageCause::Line];
        assert_eq!(causes, expected);
        assert!(found.outages.iter().all(|o| o.ended_at.is_some()));
        // The router did nothing wrong while the server was away.
        let share = found.availability[0].share;
        assert!((share - 60.0 / 80.0).abs() < 0.01, "{share}");
    }

    #[sqlx::test]
    async fn outages_end_without_this_server(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let mut run = 0;
        check(&app, &mut run).await.unwrap();
        pass(&db, 2).await;
        check(&app, &mut run).await.unwrap();
        pass(&db, 2).await;
        check(&app, &mut run).await.unwrap();
        assert!(all(&app, device).await.outages.is_empty(), "just started");
        pass(&db, 2).await;
        check(&app, &mut run).await.unwrap();
        assert_eq!(all(&app, device).await.outages.len(), 1);
        // Seen by the version before, which knows nothing of outages.
        seen(&db).await;
        pass(&db, 60).await;
        check(&app, &mut run).await.unwrap();
        assert!(all(&app, device).await.outages[0].ended_at.is_some());
        // Not approved yet: nobody counts on it.
        let query = "DELETE FROM outage; UPDATE device SET approved = false";
        sqlx::raw_sql(query).execute(&db).await.unwrap();
        for _ in 0..10 {
            pass(&db, 1).await;
            check(&app, &mut run).await.unwrap();
        }
        back(&app, device, 70.0, 1.0).await;
        assert!(all(&app, device).await.outages.is_empty());
    }
}
