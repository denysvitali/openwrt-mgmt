//! Totals per day, for longer than the samples they are from are kept: what
//! went over the line of a router, and how long it was away. Days are in UTC, so
//! that all of them are as long, and nobody has to choose a time zone first.

use crate::App;
use crate::auth::{Access, DeviceId, SiteId};
use crate::fleet::{self, is_access_point};
use crate::http::{Proto, Result};
use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{Daily, DailyTotal};
use sqlx::PgConnection;

/// So that the same month of last year is complete.
const KEEP_TOTALS: i32 = 400;
/// The cause of an outage is only known once it is over, which can change these.
const UNSETTLED_DAYS: i32 = 3;
/// In bytes within a minute or an outage. Routers are not trusted, and sums must
/// stay numbers.
const MAX_AT_ONCE: f64 = 1e15;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/sites/{id}/daily", get(of_site))
        .route("/api/devices/{id}/daily", get(of_device))
}

/// Where the counters of a line were in the last sample.
pub struct Line {
    pub uplink: String,
    /// The series of what it received and sent.
    pub series: [i32; 2],
    pub bytes: [f64; 2],
}

/// The bytes of a line in the last sample that is stored. After a restart of the
/// server or an outage, they say what went over it meanwhile.
pub async fn last(
    db: &mut PgConnection,
    device: i64,
    [received, sent]: [i32; 2],
) -> sqlx::Result<Option<[f64; 2]>> {
    let found: Option<(Option<f64>, Option<f64>)> = sqlx::query_as(
        "SELECT value[array_position(series, $2)]::float8, value[array_position(series, $3)]::float8
         FROM sample WHERE device_id = $1 ORDER BY at DESC LIMIT 1",
    )
    .bind(device)
    .bind(received)
    .bind(sent)
    .fetch_optional(db)
    .await?;
    Ok(found.and_then(|(received, sent)| Some([received?, sent?])))
}

/// Adds what went over the line since then.
pub async fn count(
    db: &mut PgConnection,
    device: i64,
    before: [f64; 2],
    now: [f64; 2],
) -> sqlx::Result<()> {
    let more = |i: usize| {
        // It started over, with the router or the interface.
        let since = if now[i] >= before[i] { before[i] } else { 0.0 };
        (now[i] - since).clamp(0.0, MAX_AT_ONCE)
    };
    sqlx::query(
        "INSERT INTO daily (device_id, day, received, sent)
         SELECT id, (now() AT TIME ZONE 'UTC')::date, $2, $3 FROM device WHERE id = $1
         ON CONFLICT (device_id, day) DO UPDATE
         SET received = daily.received + excluded.received, sent = daily.sent + excluded.sent",
    )
    .bind(device)
    .bind(more(0))
    .bind(more(1))
    .execute(db)
    .await?;
    Ok(())
}

/// Notes how long routers were away in the last days, and deletes what is too
/// old. Every hour, as outages and runs of the server are not kept as long.
pub async fn settle(app: &App) -> sqlx::Result<()> {
    // Counts like the availability in `outages.rs`.
    sqlx::query(
        "INSERT INTO daily (device_id, day, known_secs, away_secs)
         SELECT device.id, day, extract(epoch FROM until - since)::integer,
             (SELECT coalesce(sum(extract(epoch FROM least(coalesce(ended_at, now()), until)
                     - greatest(started_at, since))), 0)::integer
                 FROM outage WHERE device_id = device.id AND cause <> 'server'
                 AND started_at < until AND coalesce(ended_at, now()) > since)
         FROM device
         CROSS JOIN LATERAL (SELECT (now() AT TIME ZONE 'UTC')::date - n AS day
             FROM generate_series(0, $1) n) d
         CROSS JOIN LATERAL (SELECT
             greatest(enrolled_at, day::timestamp AT TIME ZONE 'UTC',
                 (SELECT min(started_at) FROM server_run)) AS since,
             least(now(), (day + 1)::timestamp AT TIME ZONE 'UTC') AS until) t
         WHERE approved AND since < until
         ON CONFLICT (device_id, day) DO UPDATE
         SET known_secs = excluded.known_secs, away_secs = excluded.away_secs",
    )
    .bind(UNSETTLED_DAYS)
    .execute(&app.0.db)
    .await?;
    sqlx::query("DELETE FROM daily WHERE day < current_date - $1")
        .bind(KEEP_TOTALS)
        .execute(&app.0.db)
        .await?;
    Ok(())
}

async fn of_site(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<Proto<Daily>> {
    list(&app, &access, |device| device.site_id == id).await
}

async fn of_device(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<Proto<Daily>> {
    list(&app, &access, |device| device.id == id).await
}

async fn list(
    app: &App,
    access: &Access,
    wanted: impl Fn(&fleet::Row) -> bool,
) -> Result<Proto<Daily>> {
    let mut routers = fleet::known(app, Some(access.org)).await?;
    routers.retain(|r| wanted(&r.device));
    let all: Vec<i64> = routers.iter().map(|r| r.device.id).collect();
    // What goes over the line of the others is counted by these already.
    routers.retain(|r| !is_access_point(&r.settings, &r.report));
    let gateways: Vec<i64> = routers.iter().map(|r| r.device.id).collect();
    let rows: Vec<(String, f64, f64, i64, i64)> = sqlx::query_as(
        "SELECT day::text, coalesce(sum(received) FILTER (WHERE device_id = ANY($2)), 0),
             coalesce(sum(sent) FILTER (WHERE device_id = ANY($2)), 0),
             sum(known_secs), sum(away_secs)
         FROM daily JOIN device ON device.id = device_id WHERE device_id = ANY($1)
         -- Until the end of the day it came, a router was also in another site.
         AND NOT ($3 AND coalesce(day <= (came_at AT TIME ZONE 'UTC')::date, false))
         GROUP BY day ORDER BY day",
    )
    .bind(all)
    .bind(&gateways)
    .bind(access.sites().is_some())
    .fetch_all(&app.0.db)
    .await?;
    let day = |(day, received, sent, known_secs, away_secs): (String, f64, f64, i64, i64)| {
        let has_line = !gateways.is_empty();
        DailyTotal {
            day,
            received_bytes: has_line.then_some(received as u64),
            sent_bytes: has_line.then_some(sent as u64),
            known_secs: known_secs as u64,
            away_secs: away_secs as u64,
        }
    };
    Ok(Proto(Daily {
        days: rows.into_iter().map(day).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::app_with_router;
    use crate::telemetry::Recorder;
    use openwrt_mgmt_proto::Message;
    use openwrt_mgmt_proto::otel::{
        AggregationTemporality, AnyValue, KeyValue, Metric, MetricsData, NumberDataPoint,
        ResourceMetrics, ScopeMetrics, Sum, any_value, metric, number_data_point,
    };
    use sqlx::PgPool;

    /// What a router sends if these are the counters of its line.
    fn metrics(received: f64, sent: f64) -> Vec<u8> {
        let attribute = |key: &str, value: &str| KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(value.into())),
            }),
            ..Default::default()
        };
        let point = |direction: &str, value| NumberDataPoint {
            attributes: vec![
                attribute("network.interface.name", "wan"),
                attribute("network.io.direction", direction),
            ],
            value: Some(number_data_point::Value::AsDouble(value)),
            ..Default::default()
        };
        let sum = Sum {
            data_points: vec![point("receive", received), point("transmit", sent)],
            aggregation_temporality: AggregationTemporality::Cumulative.into(),
            is_monotonic: true,
        };
        let metric = Metric {
            name: "system.network.io".into(),
            data: Some(metric::Data::Sum(sum)),
            ..Default::default()
        };
        let scope = ScopeMetrics {
            metrics: vec![metric],
            ..Default::default()
        };
        let resource = ResourceMetrics {
            scope_metrics: vec![scope],
            ..Default::default()
        };
        let data = MetricsData {
            resource_metrics: vec![resource],
        };
        data.encode_to_vec()
    }

    #[sqlx::test]
    async fn counts_each_byte_once(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let org: i64 = sqlx::query_scalar("SELECT org_id FROM device")
            .fetch_one(&db)
            .await
            .unwrap();
        // A new connection each time, as after a restart of the server.
        let send = async |received: f64, sent: f64, minutes: i32| {
            let earlier = "UPDATE sample SET at = at - make_interval(mins => $1)";
            let earlier = sqlx::query(earlier).bind(minutes);
            earlier.execute(&db).await.unwrap();
            let recorded = Recorder::default()
                .record(&app, device, "wan", &metrics(received, sent))
                .await;
            recorded.unwrap();
        };
        let totals = async || {
            let list = list(&app, &Access::for_tests(org), |_| true).await;
            let days = list.unwrap_or_else(|_| panic!("no list")).0.days;
            let sum = |of: fn(&DailyTotal) -> Option<u64>| days.iter().filter_map(of).sum::<u64>();
            (sum(|d| d.received_bytes), sum(|d| d.sent_bytes))
        };
        // Nobody knows since when.
        send(5000.0, 500.0, 0).await;
        assert_eq!(totals().await, (0, 0));
        send(6000.0, 700.0, 1).await;
        assert_eq!(totals().await, (1000, 200));
        // Too early to be stored, so the next one has it.
        send(6500.0, 800.0, 0).await;
        assert_eq!(totals().await, (1000, 200));
        // Away for hours, but the line worked.
        send(9000.0, 1700.0, 300).await;
        assert_eq!(totals().await, (4000, 1200));
        // The router started again.
        send(300.0, 20.0, 5).await;
        assert_eq!(totals().await, (4300, 1220));
        // Nonsense must not break anything.
        for _ in 0..3 {
            send(1e300, -1e300, 1).await;
            send(-1e300, 1e300, 1).await;
        }
        assert!(totals().await.0 > 4300);
    }

    #[sqlx::test]
    async fn remembers_how_long_routers_were_away(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        sqlx::raw_sql(
            "UPDATE device SET enrolled_at = now() - interval '9 days';
             INSERT INTO server_run (started_at) VALUES (now() - interval '20 days');
             -- From the middle of one day to that of the next, and one that was not its fault.
             INSERT INTO outage (org_id, device_id, started_at, ended_at, cause)
             SELECT org_id, id, noon - interval '2 days', noon - interval '1 day', cause
             FROM device, unnest(ARRAY['line', 'server']) cause,
                 (SELECT (current_date + interval '12 hours') AT TIME ZONE 'UTC' AS noon) n",
        )
        .execute(&db)
        .await
        .unwrap();
        settle(&app).await.unwrap();
        settle(&app).await.unwrap();
        let days: Vec<(i32, i32)> = sqlx::query_as(
            "SELECT known_secs, away_secs FROM daily
             WHERE device_id = $1 AND day < (now() AT TIME ZONE 'UTC')::date ORDER BY day",
        )
        .bind(device)
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(days, [(86400, 0), (86400, 43200), (86400, 43200)]);

        let old = "UPDATE daily SET day = day - 500";
        sqlx::query(old).execute(&db).await.unwrap();
        settle(&app).await.unwrap();
        let old = "SELECT count(*) FROM daily WHERE day < current_date - 10";
        let old: i64 = sqlx::query_scalar(old).fetch_one(&db).await.unwrap();
        assert_eq!(old, 0);
    }
}
