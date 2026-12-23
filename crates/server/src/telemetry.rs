//! Stores the OpenTelemetry metrics of routers and answers questions about them.

use crate::App;
use crate::device::clean;
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::otel::{
    AggregationTemporality, MetricsData, NumberDataPoint, any_value, metric, number_data_point,
};
use openwrt_mgmt_proto::portal::{Metrics, Series, Summary};
use sqlx::{AssertSqlSafe, Postgres, Transaction};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub const KEEP_DAYS: i32 = 30;
/// Of one message. A router with many interfaces has about 200, and the agent
/// sends six for each of up to 64 clients.
const MAX_VALUES: usize = 700;
/// Of one router over time, and of its clients. Phones make up addresses, so
/// the clients must not take the space of the rest.
const MAX_SERIES: i64 = 500;
const MAX_CLIENT_SERIES: i64 = 6000;
/// What the names of measurements about a single client start with.
const CLIENT: &str = "wifi.client.";
/// Routers send every minute. Protects the database from those that do not.
const MIN_INTERVAL: Duration = Duration::from_secs(20);
const MAX_POINTS: i64 = 240;
/// For measurements of the router, and of its clients.
const TABLES: [&str; 2] = ["sample", "client_sample"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    name: String,
    attributes: String,
    counter: bool,
}

impl Key {
    fn attribute(&self, name: &str) -> &str {
        let mut lines = self.attributes.lines();
        lines
            .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
            .unwrap_or_default()
    }

    fn is_client(&self) -> bool {
        self.name.starts_with(CLIENT)
    }
}

/// What one connection remembers between messages.
#[derive(Default)]
pub struct Recorder {
    /// Known ids. Looked up again every day, which marks them as used.
    ids: HashMap<Key, i32>,
    looked_up: Option<Instant>,
    last: Option<(Instant, Vec<(Key, f64)>)>,
}

impl Recorder {
    /// Returns the current state in a few numbers, or `None` if it is too early
    /// for another one.
    pub async fn record(
        &mut self,
        app: &App,
        device: i64,
        uplink: &str,
        encoded: &[u8],
    ) -> Result<Option<Summary>, Error> {
        let now = Instant::now();
        if matches!(&self.last, Some((at, _)) if now - *at < MIN_INTERVAL) {
            return Ok(None);
        }
        let values = flatten(MetricsData::decode(encoded)?);
        if values.is_empty() {
            return Ok(None);
        }
        let day = Duration::from_secs(24 * 60 * 60);
        if self.looked_up.is_none_or(|t| now - t > day) {
            self.ids.clear();
            self.looked_up = Some(now);
        }
        // Of the router, and of its clients.
        let mut rows = [(Vec::new(), Vec::new()), (Vec::new(), Vec::new())];
        for (key, value) in &values {
            let id = match self.ids.get(key) {
                Some(id) => *id,
                None => {
                    let Some(id) = look_up(app, device, key).await? else {
                        continue;
                    };
                    self.ids.insert(key.clone(), id);
                    id
                }
            };
            let (series, numbers) = &mut rows[usize::from(key.is_client())];
            series.push(id);
            numbers.push(*value);
        }
        let mut tx = begin_unhurried(app).await?;
        // The time is ours: routers without a clock battery start in the past.
        for (table, (series, numbers)) in TABLES.into_iter().zip(rows) {
            if series.is_empty() {
                continue;
            }
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (device_id, series, value) SELECT id, $2, $3::float8[]
                 FROM device WHERE id = $1 AND NOT EXISTS (SELECT FROM {table}
                     WHERE device_id = $1 AND at > now() - interval '20 seconds')
                 ON CONFLICT DO NOTHING"
            )))
            .bind(device)
            .bind(series)
            .bind(numbers)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let summary = summarize(
            &values,
            uplink,
            self.last.as_ref().map(|(t, v)| (now - *t, v)),
        );
        self.last = Some((now, values));
        Ok(Some(summary))
    }
}

/// For what comes every minute anyway: does not wait until the disk of the
/// database has it, so a crash can lose the last second.
pub async fn begin_unhurried(app: &App) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = app.0.db.begin().await?;
    sqlx::query("SET LOCAL synchronous_commit = off")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn look_up(app: &App, device: i64, key: &Key) -> Result<Option<i32>, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO series (device_id, name, attributes, counter)
         SELECT id, $2, $3, $4 FROM device WHERE id = $1
         AND ((SELECT count(*) FROM series
                  WHERE device_id = $1 AND starts_with(name, $6) = starts_with($2, $6)) < $5
              OR EXISTS (SELECT FROM series
                  WHERE device_id = $1 AND name = $2 AND attributes = $3))
         ON CONFLICT (device_id, name, attributes)
         DO UPDATE SET last_used = current_date, counter = $4
         RETURNING id",
    )
    .bind(device)
    .bind(&key.name)
    .bind(&key.attributes)
    .bind(key.counter)
    .bind(match key.is_client() {
        true => MAX_CLIENT_SERIES,
        false => MAX_SERIES,
    })
    .bind(CLIENT)
    .fetch_optional(&app.0.db)
    .await
}

/// Gauges and cumulative counters with their attributes. Anything else is not
/// sent by the agent and gets dropped.
fn flatten(data: MetricsData) -> Vec<(Key, f64)> {
    let resources = data.resource_metrics.into_iter();
    let metrics = resources
        .flat_map(|r| r.scope_metrics)
        .flat_map(|s| s.metrics);
    let mut found = Vec::new();
    for metric in metrics {
        let known = |b: u8| b.is_ascii_alphanumeric() || b == b'.' || b == b'_';
        if !(1..=64).contains(&metric.name.len()) || !metric.name.bytes().all(known) {
            continue;
        }
        let (points, counter) = match metric.data {
            Some(metric::Data::Gauge(gauge)) => (gauge.data_points, false),
            Some(metric::Data::Sum(sum))
                if sum.aggregation_temporality() == AggregationTemporality::Cumulative =>
            {
                let counter = sum.is_monotonic;
                (sum.data_points, counter)
            }
            _ => continue,
        };
        for point in points {
            let Some(value) = number(&point) else {
                continue;
            };
            let key = Key {
                name: metric.name.clone(),
                attributes: attributes(point),
                counter,
            };
            found.push((key, value));
            if found.len() == MAX_VALUES {
                return found;
            }
        }
    }
    found
}

fn number(point: &NumberDataPoint) -> Option<f64> {
    let value = match point.value? {
        number_data_point::Value::AsDouble(value) => value,
        number_data_point::Value::AsInt(value) => value as f64,
    };
    value.is_finite().then_some(value)
}

fn attributes(point: NumberDataPoint) -> String {
    let mut lines: Vec<String> = (point.attributes.into_iter().take(4))
        .filter_map(|a| match a.value?.value? {
            any_value::Value::StringValue(v) => Some(format!("{}={}", clean(&a.key), clean(&v))),
            _ => None,
        })
        .collect();
    lines.sort();
    lines.join("\n")
}

fn summarize(
    values: &[(Key, f64)],
    uplink: &str,
    before: Option<(Duration, &Vec<(Key, f64)>)>,
) -> Summary {
    let all = |name: &'static str| values.iter().filter(move |(k, _)| k.name == name);
    let one = |name| all(name).map(|(_, v)| *v).next();
    let rate = |interface: &str, direction: &str| {
        let (key, now) = all("system.network.io").find(|(k, _)| {
            k.attribute("network.interface.name") == interface
                && k.attribute("network.io.direction") == direction
        })?;
        let (elapsed, before) = before?;
        let (_, then) = before.iter().find(|(k, _)| k == key)?;
        // It starts over when the interface or the router does.
        (now >= then).then(|| (now - then) / elapsed.as_secs_f64())
    };
    let wifi = |direction| {
        let interfaces = all("wifi.clients").map(|(k, _)| k.attribute("network.interface.name"));
        let rates = interfaces.filter_map(|i| rate(i, direction));
        rates.reduce(|a, b| a + b)
    };
    Summary {
        uptime_secs: one("system.uptime").unwrap_or_default(),
        load: one("system.cpu.load_average.1m").unwrap_or_default(),
        cpu: one("system.cpu.utilization"),
        memory_used: one("system.memory.usage").unwrap_or_default(),
        memory_total: one("system.memory.limit").unwrap_or_default(),
        temperature: all("hw.temperature").map(|(_, v)| *v).reduce(f64::max),
        wifi_clients: all("wifi.clients").map(|(_, v)| *v).sum::<f64>() as u32,
        received_per_sec: rate(uplink, "receive"),
        sent_per_sec: rate(uplink, "transmit"),
        // What the router sends is what its clients receive.
        wifi_download_per_sec: wifi("transmit"),
        wifi_upload_per_sec: wifi("receive"),
        packet_loss: packet_loss(values),
        channel_use: channel_use(values, before.map(|(_, v)| v.as_slice())),
    }
}

/// On the way to the internet. A single machine may be the one with the problem,
/// so the one that is reached best counts.
fn packet_loss(values: &[(Key, f64)]) -> Option<f64> {
    let to = |gateway: bool| {
        let all = values.iter().filter(|(k, _)| k.name == "ping.loss");
        let wanted = all.filter(move |(k, _)| (k.attribute("ping.target") == "gateway") == gateway);
        wanted.map(|(_, v)| *v).reduce(f64::min)
    };
    to(false).or(to(true))
}

/// Of the radio with the busiest channel, since the last time.
fn channel_use(values: &[(Key, f64)], before: Option<&[(Key, f64)]>) -> Option<f64> {
    let before: HashMap<&Key, f64> = before?.iter().map(|(k, v)| (k, *v)).collect();
    let spent = |state: &'static str| {
        let is_state = move |k: &Key| {
            k.name == "wifi.channel.time" && k.attribute("wifi.channel.state") == state
        };
        let times = values.iter().filter(move |(k, _)| is_state(k));
        times.filter_map(|(k, v)| {
            let radio = (k.attribute("wifi.radio"), k.attribute("wifi.band"));
            Some((radio, v - before.get(k)?))
        })
    };
    let active: HashMap<_, _> = spent("active").collect();
    let shares = spent("busy").filter_map(|(radio, busy)| {
        // They start over when the radio does.
        let active = active.get(&radio).filter(|a| **a > 0.0 && busy >= 0.0)?;
        Some((busy / active).min(1.0))
    });
    shares.reduce(f64::max)
}

/// Charts over a month are much work for the database. Everyone shares its
/// connections, so only a few are drawn at once, and one per org.
pub struct Limits {
    all: Semaphore,
    orgs: Mutex<HashMap<i64, Arc<Semaphore>>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            all: Semaphore::new(3),
            orgs: Default::default(),
        }
    }
}

impl Limits {
    fn of(&self, org: i64) -> Arc<Semaphore> {
        let mut orgs = self.orgs.lock().unwrap();
        // Those nobody waits for.
        orgs.retain(|_, s| Arc::strong_count(s) > 1);
        orgs.entry(org)
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone()
    }
}

#[derive(sqlx::FromRow)]
struct Point {
    id: i32,
    device_id: i64,
    name: String,
    attributes: String,
    counter: bool,
    at: i64,
    value: f64,
}

/// What to show.
pub enum Subject<'a> {
    Router(i64),
    /// The address of a Wi-Fi client, on all routers of a site.
    Client(i64, &'a str),
}

/// The last hours in at most a few hundred steps. Counters become rates per
/// second.
pub async fn query(
    app: &App,
    org: i64,
    subject: Subject<'_>,
    hours: i64,
) -> Result<Metrics, Error> {
    // Both need all parameters, so that the types of these are known.
    let (id, mac, table, wanted) = match subject {
        Subject::Router(id) => (
            id,
            "",
            TABLES[0],
            "device_id = $1 AND NOT starts_with(name, $2) AND $3 = ''",
        ),
        Subject::Client(site, mac) => (
            site,
            mac,
            TABLES[1],
            "device_id IN (SELECT id FROM device WHERE site_id = $1) AND starts_with(name, $2)
             AND 'wifi.client.mac=' || $3 = ANY (string_to_array(attributes, E'\\n'))",
        ),
    };
    // First in line within the org, then among all.
    let own = app.0.charts.of(org);
    let _own = own.acquire().await?;
    let _any = app.0.charts.all.acquire().await?;
    let mut tx = app.0.db.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '15s'")
        .execute(&mut *tx)
        .await?;
    let hours = hours.clamp(1, i64::from(KEEP_DAYS) * 24);
    let step = (hours * 3600 / MAX_POINTS / 60).max(1) * 60;
    let points: Vec<Point> = sqlx::query_as(AssertSqlSafe(format!(
        "WITH wanted AS MATERIALIZED (
             SELECT id, device_id, name, attributes, counter FROM series WHERE {wanted}),
         point AS (
             SELECT u.id, floor(extract(epoch FROM at) / $5)::bigint * $5 AS at,
                 avg(u.value)::float8 AS average, max(u.value)::float8 AS highest
             FROM {table}, unnest(series, value) AS u (id, value)
             WHERE device_id = ANY (ARRAY(SELECT DISTINCT device_id FROM wanted))
                 AND at > now() - make_interval(hours => $4::int)
                 AND u.id = ANY (ARRAY(SELECT id FROM wanted))
             GROUP BY 1, 2)
         SELECT wanted.*, at, CASE WHEN counter THEN highest ELSE average END AS value
         FROM point JOIN wanted ON wanted.id = point.id
         ORDER BY name, attributes, wanted.id, at"
    )))
    .bind(id)
    .bind(CLIENT)
    .bind(mac)
    .bind(hours)
    .bind(step)
    .fetch_all(&mut *tx)
    .await?;
    Ok(Metrics {
        step: step as u32,
        series: into_series(points, step),
    })
}

fn into_series(points: Vec<Point>, step: i64) -> Vec<Series> {
    let mut all: Vec<Series> = Vec::new();
    for same in points.chunk_by(|a, b| a.id == b.id) {
        let first = &same[0];
        let attributes: BTreeMap<_, _> = (first.attributes.lines())
            .filter_map(|l| l.split_once('='))
            .collect();
        let mut series = Series {
            name: first.name.clone(),
            device_id: first.device_id,
            attributes: (attributes.into_iter())
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            ..Default::default()
        };
        if first.counter {
            for pair in same.windows(2) {
                let elapsed = pair[1].at - pair[0].at;
                let more = pair[1].value - pair[0].value;
                // After a gap or a restart, nobody knows when it happened.
                if more >= 0.0 && elapsed <= 3 * step {
                    series.at.push(pair[1].at);
                    series.value.push(more / elapsed as f64);
                }
            }
        } else {
            series.at = same.iter().map(|p| p.at).collect();
            series.value = same.iter().map(|p| p.value).collect();
        }
        all.push(series);
    }
    all
}

/// Deletes what is too old, now and then every hour.
pub async fn clean_up(app: App) {
    let mut hourly = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        hourly.tick().await;
        for query in [
            "DELETE FROM sample WHERE at < now() - make_interval(days => $1)",
            "DELETE FROM client_sample WHERE at < now() - make_interval(days => $1)",
            "DELETE FROM series WHERE last_used < current_date - $1 - 1",
        ] {
            let result = sqlx::query(query).bind(KEEP_DAYS).execute(&app.0.db).await;
            if let Err(e) = result {
                tracing::error!("cannot delete old metrics: {e}");
            }
        }
        let query = "DELETE FROM session WHERE expires_at < now()";
        if let Err(e) = sqlx::query(query).execute(&app.0.db).await {
            tracing::error!("cannot delete old sessions: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(at: i64, value: f64, counter: bool) -> Point {
        Point {
            id: 1,
            device_id: 1,
            name: "x".into(),
            attributes: "a=b\nc=d=e".into(),
            counter,
            at,
            value,
        }
    }

    #[test]
    fn sums_up_the_network() {
        let value = |name: &str, attributes: &str, value: f64| {
            let key = Key {
                name: name.into(),
                attributes: attributes.into(),
                counter: false,
            };
            (key, value)
        };
        let loss = |target: &str, v| value("ping.loss", &format!("ping.target={target}"), v);
        let all = [loss("gateway", 0.0), loss("dns", 1.0), loss("server", 0.2)];
        assert_eq!(packet_loss(&all), Some(0.2));
        assert_eq!(packet_loss(&all[..1]), Some(0.0));
        assert_eq!(packet_loss(&[]), None);

        let air = |radio: &str, active, busy| {
            [("active", active), ("busy", busy)].map(|(state, v)| {
                let attributes = format!("wifi.channel.state={state}\nwifi.radio={radio}");
                value("wifi.channel.time", &attributes, v)
            })
        };
        let before = [air("phy0", 100.0, 50.0), air("phy1", 900.0, 800.0)].concat();
        // The second one has started over.
        let now = [air("phy0", 160.0, 65.0), air("phy1", 10.0, 9.0)].concat();
        assert_eq!(channel_use(&now, Some(&before)), Some(0.25));
        assert_eq!(channel_use(&now, None), None);
    }

    #[test]
    fn counters_become_rates() {
        let counts = [
            (0, 100.0),
            (60, 700.0),
            (120, 40.0),
            (180, 640.0),
            (900, 9e9),
        ];
        let points = counts.map(|(at, v)| point(at, v, true)).into();
        let series = into_series(points, 60);
        // Without the restart at 120 and the gap before 900.
        assert_eq!(
            (&*series[0].at, &*series[0].value),
            (&[60, 180][..], &[10.0, 10.0][..])
        );
        assert_eq!(series[0].attributes["c"], "d=e");
        let series = into_series(vec![point(0, 5.0, false), point(60, 4.0, false)], 60);
        assert_eq!(series[0].value, [5.0, 4.0]);
    }
}
