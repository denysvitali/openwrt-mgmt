//! Stores the OpenTelemetry metrics of routers and answers questions about them.

use crate::auth::Access;
use crate::device::clean;
use crate::swos::Counters;
use crate::{App, daily, events};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::otel::{
    AggregationTemporality, MetricsData, NumberDataPoint, any_value, metric, number_data_point,
};
use openwrt_mgmt_proto::portal::{Metrics, Series, Summary};
use sqlx::{AssertSqlSafe, Postgres, Transaction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub const KEEP_DAYS: i32 = 30;
/// Of one message. A router with many interfaces has about 200, and the agent
/// sends eight for each of up to 64 clients.
const MAX_VALUES: usize = 850;
/// Of one router over time, and of its clients. Phones make up addresses, so
/// the clients must not take the space of the rest.
const MAX_SERIES: i64 = 500;
const MAX_CLIENT_SERIES: i64 = 8000;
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
    line: Option<daily::Line>,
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
        let keys = values.iter().map(|(key, _)| key);
        let unknown: Vec<&Key> = keys.filter(|k| !self.ids.contains_key(*k)).collect();
        if !unknown.is_empty() {
            self.ids.extend(look_up(app, device, unknown).await?);
        }
        // Of the router, and of its clients.
        let mut rows = [(Vec::new(), Vec::new()), (Vec::new(), Vec::new())];
        for (key, value) in &values {
            // Without one if there are too many already.
            let Some(&id) = self.ids.get(key) else {
                continue;
            };
            let (series, numbers) = &mut rows[usize::from(key.is_client())];
            series.push(id);
            numbers.push(*value);
        }
        let mut tx = begin_unhurried(app).await?;
        let line = self.line(&values, uplink);
        let before = match (&line, &self.line) {
            (Some(now), Some(old)) if now.uplink == old.uplink => Some(old.bytes),
            (Some(now), _) => daily::last(&mut tx, device, now.series).await?,
            _ => None,
        };
        // The time is ours: routers without a clock battery start in the past.
        let mut counted = false;
        for (table, (series, numbers)) in TABLES.into_iter().zip(rows) {
            if series.is_empty() {
                continue;
            }
            let added = sqlx::query(AssertSqlSafe(format!(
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
            // Otherwise, the next one counts from the same sample.
            if table == TABLES[0]
                && added.rows_affected() > 0
                && let Some(line) = &line
            {
                if let Some(before) = before {
                    daily::count(&mut tx, device, before, line.bytes).await?;
                }
                counted = true;
            }
        }
        tx.commit().await?;
        if counted {
            self.line = line;
        }
        let summary = summarize(
            &values,
            uplink,
            self.last.as_ref().map(|(t, v)| (now - *t, v)),
        );
        self.last = Some((now, values));
        Ok(Some(summary))
    }

    /// The counters of the interface towards the internet.
    fn line(&self, values: &[(Key, f64)], uplink: &str) -> Option<daily::Line> {
        let counter = |direction: &str| {
            let (key, bytes) = values.iter().find(|(k, _)| {
                k.counter
                    && k.name == "system.network.io"
                    && k.attribute("network.interface.name") == uplink
                    && k.attribute("network.io.direction") == direction
            })?;
            Some((*self.ids.get(key)?, *bytes))
        };
        let (received, sent) = (counter("receive")?, counter("transmit")?);
        Some(daily::Line {
            uplink: uplink.into(),
            series: [received.0, sent.0],
            bytes: [received.1, sent.1],
        })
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

/// The ids of series, which are added as long as there is room. All in one query:
/// after a restart of the server, every router asks for hundreds.
async fn look_up(
    app: &App,
    device: i64,
    mut keys: Vec<&Key>,
) -> Result<HashMap<Key, i32>, sqlx::Error> {
    let mut seen = HashSet::new();
    keys.retain(|k| seen.insert((&k.name, &k.attributes)));
    // In the same order as other connections, or two could wait for each other.
    let found: Vec<(i64, i32)> = sqlx::query_as(
        "WITH used AS MATERIALIZED (
             SELECT id, name, attributes, starts_with(name, $5) AS client
             FROM series WHERE device_id = $1),
         wanted AS (
             SELECT key.*, starts_with(key.name, $5) AS client, used.id IS NOT NULL AS known
             FROM unnest($2::text[], $3::text[], $4::boolean[])
                 WITH ORDINALITY AS key (name, attributes, counter, position)
             LEFT JOIN used USING (name, attributes)),
         numbered AS (
             SELECT *, count(*) FILTER (WHERE NOT known)
                 OVER (PARTITION BY client ORDER BY position) AS added
             FROM wanted),
         stored AS (
             INSERT INTO series (device_id, name, attributes, counter)
             SELECT device.id, name, attributes, counter FROM numbered, device
             WHERE device.id = $1 AND (known
                 OR added + (SELECT count(*) FROM used WHERE NOT client) <= $6 AND NOT client
                 OR added + (SELECT count(*) FROM used WHERE client) <= $7 AND client)
             ORDER BY name, attributes
             ON CONFLICT (device_id, name, attributes)
             DO UPDATE SET last_used = current_date, counter = excluded.counter
             RETURNING id, name, attributes)
         SELECT position, stored.id FROM stored JOIN wanted USING (name, attributes)",
    )
    .bind(device)
    .bind(keys.iter().map(|k| &*k.name).collect::<Vec<_>>())
    .bind(keys.iter().map(|k| &*k.attributes).collect::<Vec<_>>())
    .bind(keys.iter().map(|k| k.counter).collect::<Vec<_>>())
    .bind(CLIENT)
    .bind(MAX_SERIES)
    .bind(MAX_CLIENT_SERIES)
    .fetch_all(&app.0.db)
    .await?;
    let ids = found.into_iter();
    Ok(ids
        .map(|(position, id)| (keys[position as usize - 1].clone(), id))
        .collect())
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
    /// Of a counter, where it was at the end.
    value: f64,
    highest: f64,
}

/// What to show.
#[derive(Clone, Copy)]
pub enum Subject<'a> {
    Router(i64),
    /// The address of a Wi-Fi client, on all routers of a site.
    Client(i64, &'a str),
}

/// How many of the last hours someone may see. A router that came from another site brings
/// what it measured there, which is not for people who only see this one: for them,
/// everything starts with the last router that came.
pub async fn visible(
    app: &App,
    access: &Access,
    subject: Subject<'_>,
    hours: i64,
) -> Result<Option<i64>, sqlx::Error> {
    if access.sites().is_none() {
        return Ok(Some(hours));
    }
    let (site, device) = match subject {
        Subject::Router(id) => (None, Some(id)),
        Subject::Client(id, _) => (Some(id), None),
    };
    let since: Option<i64> = sqlx::query_scalar(
        "SELECT floor(extract(epoch FROM now() - max(came_at)) / 3600)::bigint
         FROM device WHERE site_id = $1 OR id = $2",
    )
    .bind(site)
    .bind(device)
    .fetch_one(&app.0.db)
    .await?;
    let visible = since.map_or(hours, |since| hours.min(since));
    Ok((visible > 0).then_some(visible))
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
    let step = step_of(hours);
    let points: Vec<Point> = sqlx::query_as(AssertSqlSafe(format!(
        "WITH wanted AS MATERIALIZED (
             SELECT id, device_id, name, attributes, counter FROM series WHERE {wanted}),
         point AS (
             SELECT u.id, at, avg(u.value)::float8 AS average, max(u.value)::float8 AS highest
             -- A month has millions of values. The offset keeps Postgres from working out
             -- the step for each of them, and looking for each in a list would take longer
             -- than all the rest.
             FROM (SELECT floor(extract(epoch FROM at) / $5)::bigint * $5 AS at, series, value
                 FROM {table}
                 WHERE device_id = ANY (ARRAY(SELECT DISTINCT device_id FROM wanted))
                     AND at > now() - make_interval(hours => $4::int) OFFSET 0) sample
             CROSS JOIN unnest(series, value) AS u (id, value)
             JOIN wanted ON wanted.id = u.id
             GROUP BY 1, 2)
         SELECT wanted.*, at, highest, CASE WHEN counter THEN highest ELSE average END AS value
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

/// Remembers what a switch counts, unless it is too early for another one. Not along with
/// those of the router that reads it, as they come at another time.
pub async fn store_switch(
    app: &App,
    switch: i64,
    counters: &Counters,
    errors: Vec<Option<f64>>,
    temperature: Option<i32>,
) -> Result<(), sqlx::Error> {
    let (received, sent) = counters.bytes();
    let mut tx = begin_unhurried(app).await?;
    sqlx::query(
        "INSERT INTO switch_sample (switch_id, received, sent, errors, temperature)
         SELECT id, $2, $3, $4, $5 FROM switch WHERE id = $1 AND NOT EXISTS (
             SELECT FROM switch_sample WHERE switch_id = $1 AND at > now() - interval '20 seconds')
         ON CONFLICT DO NOTHING",
    )
    .bind(switch)
    .bind(received)
    .bind(sent)
    .bind(errors)
    .bind(temperature.map(|t| t as f32))
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// The same for a switch as [`query`] for a router. Ports are interfaces, called by their
/// number. Those that never had anything on them are left out.
pub async fn of_switch(app: &App, org: i64, switch: i64, hours: i64) -> Result<Metrics, Error> {
    let own = app.0.charts.of(org);
    let _own = own.acquire().await?;
    let _any = app.0.charts.all.acquire().await?;
    let mut tx = app.0.db.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '15s'")
        .execute(&mut *tx)
        .await?;
    let hours = hours.clamp(1, i64::from(KEEP_DAYS) * 24);
    let step = step_of(hours);
    let ports: Vec<(i64, i64, f64, f64, f64)> = sqlx::query_as(
        "SELECT port, floor(extract(epoch FROM at) / $3)::bigint * $3 AS step,
             max(r), max(s), coalesce(max(e), 0)
         FROM switch_sample
         CROSS JOIN unnest(received, sent, errors) WITH ORDINALITY AS u (r, s, e, port)
         WHERE switch_id = $1 AND at > now() - make_interval(hours => $2::int)
             AND r IS NOT NULL AND s IS NOT NULL AND r + s > 0
         GROUP BY 1, 2 ORDER BY 1, 2",
    )
    .bind(switch)
    .bind(hours)
    .bind(step)
    .fetch_all(&mut *tx)
    .await?;
    let heat: Vec<(i64, f64, f64)> = sqlx::query_as(
        "SELECT floor(extract(epoch FROM at) / $3)::bigint * $3 AS step,
             avg(temperature)::float8, max(temperature)::float8
         FROM switch_sample WHERE switch_id = $1 AND temperature IS NOT NULL
             AND at > now() - make_interval(hours => $2::int)
         GROUP BY 1 ORDER BY 1",
    )
    .bind(switch)
    .bind(hours)
    .bind(step)
    .fetch_all(&mut *tx)
    .await?;
    let point = |id: i64, name: &str, attributes: String, at, value, highest| Point {
        id: id as i32,
        device_id: 0,
        name: name.into(),
        attributes,
        counter: name != HEAT,
        at,
        value,
        highest,
    };
    const HEAT: &str = "hw.temperature";
    let mut points = Vec::new();
    for port in ports.chunk_by(|a, b| a.0 == b.0) {
        let number = port[0].0;
        let own = format!("network.interface.name={number}");
        let way = |way| format!("{own}\nnetwork.io.direction={way}");
        let io = "system.network.io";
        let bytes = port.iter();
        points.extend(bytes.map(|p| point(number * 3, io, way("receive"), p.1, p.2, p.2)));
        let bytes = port.iter();
        points.extend(bytes.map(|p| point(number * 3 + 1, io, way("transmit"), p.1, p.3, p.3)));
        let broken = "system.network.errors";
        let errors = port.iter();
        points.extend(errors.map(|p| point(number * 3 + 2, broken, way("receive"), p.1, p.4, p.4)));
    }
    let heat = heat.into_iter();
    points.extend(heat.map(|(at, average, most)| point(0, HEAT, String::new(), at, average, most)));
    Ok(Metrics {
        step: step as u32,
        series: into_series(points, step),
    })
}

/// How many seconds there are between two values of a chart.
fn step_of(hours: i64) -> i64 {
    (hours * 3600 / MAX_POINTS / 60).max(1) * 60
}

/// How many clients to list by what they use.
const MAX_USERS: i64 = 50;

/// What each Wi-Fi client of a site has downloaded and uploaded in the last hours, at most
/// a day, the largest first.
pub async fn traffic(
    app: &App,
    org: i64,
    site: i64,
    hours: i64,
) -> Result<Vec<(String, f64, f64)>, sqlx::Error> {
    let own = app.0.charts.of(org);
    // They are never closed.
    let _own = own.acquire().await;
    let _any = app.0.charts.all.acquire().await;
    let mut tx = app.0.db.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '15s'")
        .execute(&mut *tx)
        .await?;
    // Counters start over when a client connects again. Nobody knows about the time before
    // the first value.
    sqlx::query_as(
        "WITH router AS MATERIALIZED (SELECT id FROM device WHERE site_id = $1),
         wanted AS MATERIALIZED (
             SELECT id, name = 'wifi.client.transmit' AS down,
                 substring(attributes FROM 'wifi\\.client\\.mac=([^\\n]*)') AS mac
             FROM series WHERE device_id IN (SELECT id FROM router)
                 AND name IN ('wifi.client.transmit', 'wifi.client.receive')),
         point AS (
             SELECT u.id, u.value::float8, lag(u.value::float8) OVER (PARTITION BY u.id ORDER BY at) AS before
             FROM client_sample CROSS JOIN unnest(series, value) AS u (id, value)
             -- Looking for each in a list would take three times as long.
             JOIN wanted ON wanted.id = u.id
             WHERE device_id = ANY (ARRAY(SELECT id FROM router))
                 AND at > now() - make_interval(hours => $2::int)),
         used AS (
             SELECT id, sum(CASE WHEN value >= before THEN value - before ELSE value END) AS bytes
             FROM point WHERE before IS NOT NULL GROUP BY id)
         SELECT mac, coalesce(sum(bytes) FILTER (WHERE down), 0)::float8,
             coalesce(sum(bytes) FILTER (WHERE NOT down), 0)::float8
         FROM used JOIN wanted USING (id) WHERE mac IS NOT NULL
         GROUP BY mac HAVING sum(bytes) > 0 ORDER BY sum(bytes) DESC, mac LIMIT $3",
    )
    .bind(site)
    .bind(hours.clamp(1, 24))
    .bind(MAX_USERS)
    .fetch_all(&mut *tx)
    .await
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
            if same.iter().any(|p| p.highest > p.value) {
                series.highest = same.iter().map(|p| p.highest).collect();
            }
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
            "DELETE FROM switch_sample WHERE at < now() - make_interval(days => $1)",
            "DELETE FROM series WHERE last_used < current_date - $1 - 1",
            // One longer than needed, so that it is clear since when it is known.
            "DELETE FROM server_run WHERE alive_at < now() - make_interval(days => $1 + 1)",
        ] {
            let result = sqlx::query(query).bind(KEEP_DAYS).execute(&app.0.db).await;
            if let Err(e) = result {
                tracing::error!("cannot delete old metrics: {e}");
            }
        }
        for query in [
            "DELETE FROM session WHERE expires_at < now()",
            "DELETE FROM awaited_client USING device
             WHERE device.id = device_id AND awaited_since < now() - interval '1 day'",
            // An unstable line has many, and a year of them says nothing new.
            "DELETE FROM outage WHERE ended_at < now() - interval '1 year' OR id IN (
                 SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY device_id ORDER BY id DESC)
                     FROM outage) o WHERE row_number > 500)",
            "DELETE FROM rollout WHERE NOT EXISTS (SELECT FROM revision WHERE rollout = rollout.id)",
        ] {
            if let Err(e) = sqlx::query(query).execute(&app.0.db).await {
                tracing::error!("cannot clean up: {e}");
            }
        }
        if let Err(e) = daily::settle(&app).await {
            tracing::error!("cannot sum up the day: {e}");
        }
        if let Err(e) = events::clean_up(&app).await {
            tracing::error!("cannot delete old events: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::otel::{Gauge, Metric, ResourceMetrics, ScopeMetrics};

    fn point(at: i64, value: f64, counter: bool) -> Point {
        Point {
            id: 1,
            device_id: 1,
            name: "x".into(),
            attributes: "a=b\nc=d=e".into(),
            counter,
            at,
            value,
            highest: value,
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

    #[sqlx::test]
    async fn series_are_looked_up_at_once(db: sqlx::PgPool) {
        let (app, device) = crate::samples::app_with_router(&db).await;
        let record = async |names: &[String]| {
            let metrics = names.iter().map(|name| Metric {
                name: name.clone(),
                data: Some(metric::Data::Gauge(Gauge {
                    data_points: vec![NumberDataPoint {
                        value: Some(number_data_point::Value::AsDouble(1.0)),
                        ..Default::default()
                    }],
                })),
                ..Default::default()
            });
            let scope = ScopeMetrics {
                metrics: metrics.collect(),
                ..Default::default()
            };
            let resource = ResourceMetrics {
                scope_metrics: vec![scope],
                ..Default::default()
            };
            let data = MetricsData {
                resource_metrics: vec![resource],
            }
            .encode_to_vec();
            let mut recorder = Recorder::default();
            let summary = recorder.record(&app, device, "", &data);
            assert!(summary.await.unwrap().is_some());
            recorder.ids.len()
        };
        let names = |what: &str, count: i64| -> Vec<String> {
            (0..count).map(|i| format!("{what}.{i}")).collect()
        };
        let router = names("router", MAX_SERIES - 1);
        let twice = [&router[..], &router[..1]].concat();
        assert_eq!(record(&twice).await, router.len());
        let transactions = "SELECT count(DISTINCT xmin::text) FROM series";
        let transactions = sqlx::query_scalar::<_, i64>(transactions).fetch_one(&db);
        assert_eq!(transactions.await.unwrap(), 1);

        // There is room for one more of the router. Clients have their own.
        let more = [
            names("new", 3),
            names("wifi.client", 3),
            router[..9].to_vec(),
        ]
        .concat();
        assert_eq!(record(&more).await, 1 + 3 + 9);
        let left_out = "SELECT count(*) FROM series WHERE name IN ('new.1', 'new.2')";
        let left_out = sqlx::query_scalar::<_, i64>(left_out).fetch_one(&db);
        assert_eq!(left_out.await.unwrap(), 0);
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
        assert!(series[0].highest.is_empty());
    }

    #[test]
    fn short_problems_stay_visible() {
        let outage = Point {
            highest: 1.0,
            ..point(180, 0.006, false)
        };
        let series = into_series(vec![point(0, 0.0, false), outage], 180);
        assert_eq!(series[0].value, [0.0, 0.006]);
        assert_eq!(series[0].highest, [0.0, 1.0]);
    }
}
