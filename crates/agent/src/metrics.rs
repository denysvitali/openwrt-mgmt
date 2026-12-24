//! Measurements as OpenTelemetry metrics, named after its conventions.

use crate::ping::Pings;
use crate::radio::Radios;
use crate::report::{first_number, read};
use openwrt_mgmt_proto::otel::{
    AggregationTemporality, AnyValue, Gauge, KeyValue, Metric, MetricsData, NumberDataPoint,
    ResourceMetrics, ScopeMetrics, Sum, any_value, metric, number_data_point,
};
use openwrt_mgmt_proto::v1::Report;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_INTERFACES: usize = 24;

pub struct Collector {
    /// Busy and total time of the processor so far.
    cpu: Option<(f64, f64)>,
    radios: Radios,
    pings: Pings,
}

impl Collector {
    pub fn new(server: &str) -> Self {
        Self {
            cpu: None,
            radios: Radios::default(),
            pings: Pings::new(server),
        }
    }

    pub fn collect(&mut self, report: &Report) -> MetricsData {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |t| t.as_nanos() as u64);
        let uptime = first_number(&read("/proc/uptime"));
        let mut out = Output {
            now,
            booted: now.saturating_sub((uptime * 1e9) as u64),
            metrics: Vec::new(),
        };
        out.gauge("system.uptime", "s", [(vec![], uptime)]);
        let load = first_number(&read("/proc/loadavg"));
        out.gauge("system.cpu.load_average.1m", "{thread}", [(vec![], load)]);

        if let Some(cpu) = cpu_time(&read("/proc/stat"))
            && let Some(before) = self.cpu.replace(cpu)
            && cpu.1 > before.1
        {
            let used = (cpu.0 - before.0) / (cpu.1 - before.1);
            let used = used.clamp(0.0, 1.0);
            out.gauge("system.cpu.utilization", "1", [(vec![], used)]);
        }
        if let Some((total, available)) = memory(&read("/proc/meminfo")) {
            out.gauge("system.memory.limit", "By", [(vec![], total)]);
            let state = vec![("system.memory.state", "used".to_string())];
            out.gauge("system.memory.usage", "By", [(state, total - available)]);
        }
        let system = report.system.clone().unwrap_or_default();
        if system.max_connections > 0 {
            let points = |value: u32| [(vec![], f64::from(value))];
            let (used, limit) = (system.connections, system.max_connections);
            out.gauge(
                "system.network.connection.count",
                "{connection}",
                points(used),
            );
            out.gauge(
                "system.network.connection.limit",
                "{connection}",
                points(limit),
            );
        }
        if system.storage_total > 0 {
            let used = (system.storage_total).saturating_sub(system.storage_available);
            let points = |value: u64| [(vec![], value as f64)];
            out.gauge("system.filesystem.usage", "By", points(used));
            out.gauge(
                "system.filesystem.limit",
                "By",
                points(system.storage_total),
            );
        }
        // Without a cable, there is nothing. That is a gap in the chart.
        let cables = report.devices.iter().filter(|d| d.carrier && d.speed > 0);
        let cables = cables.take(MAX_INTERFACES).map(|d| {
            let port = vec![("network.interface.name", d.name.clone())];
            (port, f64::from(d.speed) * 1e6 / 8.0)
        });
        out.gauge("hw.network.bandwidth.limit", "By/s", cables);
        let sensors = temperatures(Path::new("/sys/class")).into_iter();
        out.gauge(
            "hw.temperature",
            "Cel",
            sensors.map(|(name, value)| (vec![("hw.name", name)], value)),
        );
        let clients = report.access_points.iter().map(|ap| {
            let attributes = vec![
                ("network.interface.name", ap.interface.clone()),
                ("wifi.ssid", ap.ssid.clone()),
            ];
            (attributes, ap.stations.len() as f64)
        });
        out.gauge("wifi.clients", "{client}", clients);

        let interfaces = interfaces(&read("/proc/net/dev"));
        let both = |pick: fn(&Traffic) -> [f64; 2]| {
            let points = interfaces.iter().flat_map(move |i| {
                let [receive, transmit] = pick(i);
                [("receive", receive), ("transmit", transmit)].map(|(direction, value)| {
                    let attributes = vec![
                        ("network.interface.name", i.name.clone()),
                        ("network.io.direction", direction.to_string()),
                    ];
                    (attributes, value)
                })
            });
            points.collect::<Vec<_>>()
        };
        out.sum("system.network.io", "By", both(|i| i.bytes));
        out.sum("system.network.errors", "{error}", both(|i| i.errors));
        out.sum(
            "system.network.packet.dropped",
            "{packet}",
            both(|i| i.dropped),
        );
        self.pings.measure(report, &mut out);
        // Comes last, because the server only takes so many values.
        self.radios.measure(report, &mut out);

        let scope = ScopeMetrics {
            metrics: out.metrics,
            ..Default::default()
        };
        MetricsData {
            resource_metrics: vec![ResourceMetrics {
                scope_metrics: vec![scope],
                ..Default::default()
            }],
        }
    }
}

pub type Point = (Vec<(&'static str, String)>, f64);

pub struct Output {
    now: u64,
    booted: u64,
    metrics: Vec<Metric>,
}

impl Output {
    pub fn gauge(&mut self, name: &str, unit: &str, points: impl IntoIterator<Item = Point>) {
        let data_points = self.points(0, points);
        self.add(name, unit, metric::Data::Gauge(Gauge { data_points }));
    }

    pub fn sum(&mut self, name: &str, unit: &str, points: impl IntoIterator<Item = Point>) {
        let sum = Sum {
            data_points: self.points(self.booted, points),
            aggregation_temporality: AggregationTemporality::Cumulative.into(),
            is_monotonic: true,
        };
        self.add(name, unit, metric::Data::Sum(sum));
    }

    fn points(&self, start: u64, points: impl IntoIterator<Item = Point>) -> Vec<NumberDataPoint> {
        let attribute = |(key, value): (&str, String)| KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(value)),
            }),
            ..Default::default()
        };
        let points = points
            .into_iter()
            .map(|(attributes, value)| NumberDataPoint {
                attributes: attributes.into_iter().map(attribute).collect(),
                start_time_unix_nano: start,
                time_unix_nano: self.now,
                value: Some(number_data_point::Value::AsDouble(value)),
                ..Default::default()
            });
        points.collect()
    }

    fn add(&mut self, name: &str, unit: &str, data: metric::Data) {
        self.metrics.push(Metric {
            name: name.into(),
            unit: unit.into(),
            data: Some(data),
            ..Default::default()
        });
    }
}

/// Busy and total time, from `cpu user nice system idle iowait irq ...`.
fn cpu_time(stat: &str) -> Option<(f64, f64)> {
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    // What comes after the first 8 is included in them.
    let times = line.split_whitespace().take(8).map(|t| t.parse().ok());
    let times: Vec<f64> = times.collect::<Option<_>>()?;
    let total = times.iter().sum::<f64>();
    let idle = times.get(3)? + times.get(4)?;
    Some((total - idle, total))
}

/// Total and available, in bytes.
fn memory(meminfo: &str) -> Option<(f64, f64)> {
    let value = |key: &str| {
        let line = meminfo.lines().find_map(|l| l.strip_prefix(key))?;
        Some(first_number(line) * 1024.0)
    };
    Some((value("MemTotal:")?, value("MemAvailable:")?))
}

/// Sensors by name. Many boards only have one in the Wi-Fi chip, or none.
fn temperatures(class: &Path) -> BTreeMap<String, f64> {
    let mut found = BTreeMap::new();
    let mut add = |name: &Path, value: &Path| {
        let text = |path: &Path| fs::read_to_string(path).ok();
        // Fails while a Wi-Fi chip is off.
        let Some(value) = text(value).and_then(|v| v.trim().parse::<f64>().ok()) else {
            return;
        };
        let celsius = value / 1000.0;
        // The kernel shows many thermal zones as hwmon devices too, where names
        // cannot have dashes.
        let name = text(name).unwrap_or_default().trim().replace('-', "_");
        if (-40.0..=150.0).contains(&celsius) && found.len() < 16 {
            let known = found.entry(name).or_insert(celsius);
            *known = known.max(celsius);
        }
    };
    let entries = |dir: &str| {
        let entries = fs::read_dir(class.join(dir)).into_iter().flatten();
        entries.flatten().map(|e| e.path())
    };
    for zone in entries("thermal") {
        add(&zone.join("type"), &zone.join("temp"));
    }
    for device in entries("hwmon") {
        for n in 1..=4 {
            add(&device.join("name"), &device.join(format!("temp{n}_input")));
        }
    }
    found
}

struct Traffic {
    name: String,
    bytes: [f64; 2],
    errors: [f64; 2],
    dropped: [f64; 2],
}

/// Received and sent: `name: bytes packets errs drop fifo frame compressed multicast`, twice.
fn interfaces(dev: &str) -> Vec<Traffic> {
    let parse = |line: &str| {
        let (name, numbers) = line.split_once(':')?;
        let numbers: Vec<f64> = (numbers.split_whitespace())
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        Some(Traffic {
            name: name.trim().into(),
            bytes: [*numbers.first()?, *numbers.get(8)?],
            errors: [*numbers.get(2)?, *numbers.get(10)?],
            dropped: [*numbers.get(3)?, *numbers.get(11)?],
        })
    };
    let all = dev.lines().filter_map(parse);
    all.filter(|i| i.name != "lo")
        .take(MAX_INTERFACES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_proc() {
        let stat = "cpu  100 0 50 800 50 0 0 0 7 0\ncpu0 1 1 1 1\n";
        assert_eq!(cpu_time(stat), Some((150.0, 1000.0)));
        let meminfo = "MemTotal:  2048 kB\nMemFree: 1 kB\nMemAvailable:   1024 kB\n";
        assert_eq!(memory(meminfo), Some((2097152.0, 1048576.0)));
        let dev = "Inter-|   Receive\n face |bytes\n    lo: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0\n  eth0:100 1 2 5 0 0 0 0 300 1 4 6 0 0 0 0\n";
        let found = interfaces(dev);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].bytes, found[0].errors, found[0].dropped),
            ([100.0, 300.0], [2.0, 4.0], [5.0, 6.0])
        );
    }

    #[test]
    fn finds_sensors() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("thermal/thermal_zone0/type", "cpu-thermal\n");
        write("thermal/thermal_zone0/temp", "51000\n");
        write("hwmon/hwmon0/name", "ath10k_hwmon\n");
        write("hwmon/hwmon0/temp1_input", "62000\n");
        write("hwmon/hwmon1/name", "off\n");
        write("hwmon/hwmon2/name", "cpu_thermal\n");
        write("hwmon/hwmon2/temp1_input", "50000\n");
        let found: Vec<_> = temperatures(dir.path()).into_iter().collect();
        assert_eq!(
            found,
            [("ath10k_hwmon".into(), 62.0), ("cpu_thermal".into(), 51.0)]
        );
    }
}
