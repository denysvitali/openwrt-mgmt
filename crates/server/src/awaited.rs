//! Who was at a router before it got a new config, and whether they are back. A
//! router only notices by itself if the server is gone, not if a config locks
//! out everyone on its Wi-Fi.

use crate::own::is_from_site;
use crate::render::values;
use openwrt_mgmt_proto::portal::ReturnedClients;
use openwrt_mgmt_proto::v1::{Apply, Report};
use sqlx::{Error, PgConnection, PgPool};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

/// When a device that lost its Wi-Fi should be back. After a day, nobody cares
/// anymore.
pub const BACK_AFTER: Duration = Duration::from_secs(5 * 60);

fn stations(report: &Report) -> impl Iterator<Item = &str> {
    let stations = report.access_points.iter().flat_map(|a| &a.stations);
    stations.map(|s| s.mac.as_str())
}

pub fn has_wifi_clients(report: &Report) -> bool {
    stations(report).next().is_some()
}

/// Nobody waits for devices that this config keeps off the Wi-Fi.
pub fn forget_blocked(report: &mut Report, config: &Apply) {
    let wireless = config.packages.iter().filter(|p| p.name == "wireless");
    let sections = wireless.flat_map(|p| &p.sections);
    let blocked: HashSet<&str> = sections
        .filter(|s| is_from_site(&s.name))
        .flat_map(|s| values(s, "maclist"))
        .collect();
    for ap in &mut report.access_points {
        ap.stations.retain(|s| !blocked.contains(&*s.mac));
    }
}

/// The MAC addresses of all devices at a router, and whether they are on its
/// Wi-Fi. Without what is behind the port that leads to its gateway.
fn clients(report: &Report) -> BTreeMap<&str, bool> {
    let gateways: HashSet<&String> = report.interfaces.iter().flat_map(|i| &i.gateways).collect();
    let uplinks = report.neighbors.iter().filter(|n| gateways.contains(&n.ip));
    let wifi = report.access_points.iter().map(|a| &a.interface);
    let others: HashSet<&String> = uplinks.map(|n| &n.port).chain(wifi).collect();
    let cable = (report.neighbors.iter())
        .filter(|n| !n.silent && !n.port.is_empty() && !others.contains(&n.port))
        .map(|n| (n.mac.as_str(), false));
    // Later ones replace earlier ones.
    cable.chain(stations(report).map(|s| (s, true))).collect()
}

/// Remembers who is there right before the config changes. `again` if it was sent
/// before, but the router did not say that it got it.
pub async fn remember(
    db: &mut PgConnection,
    device: i64,
    report: &Report,
    again: bool,
) -> Result<(), Error> {
    // Those that are missing since an earlier config still are, unless that one
    // never worked, as they could come back any time then.
    sqlx::query(
        "DELETE FROM awaited_client USING device WHERE device_id = $1 AND device.id = $1
         AND (back OR awaited_since < now() - interval '1 day' OR awaited_since IS NULL AND NOT $2)",
    )
    .bind(device)
    .bind(again)
    .execute(&mut *db)
    .await?;
    let (macs, wifi): (Vec<&str>, Vec<bool>) = clients(report).into_iter().unzip();
    sqlx::query(
        "INSERT INTO awaited_client (device_id, mac, wifi)
         SELECT $1, * FROM unnest($2::text[], $3::boolean[])
         ON CONFLICT (device_id, mac) DO UPDATE SET wifi = excluded.wifi",
    )
    .bind(device)
    .bind(macs)
    .bind(wifi)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE device SET awaited_since = NULL WHERE id = $1")
        .bind(device)
        .execute(db)
        .await?;
    Ok(())
}

/// From here on, they should come back.
pub async fn config_works(db: &mut PgConnection, device: i64) -> Result<(), Error> {
    sqlx::query("UPDATE device SET awaited_since = now() WHERE id = $1")
        .bind(device)
        .execute(db)
        .await?;
    Ok(())
}

/// The router went back to what it had.
pub async fn config_failed(db: &mut PgConnection, device: i64) -> Result<(), Error> {
    sqlx::query("DELETE FROM awaited_client WHERE device_id = $1")
        .bind(device)
        .execute(db)
        .await?;
    Ok(())
}

/// Notes who is back, anywhere at the site. Leaves out what is being changed
/// right now, as another report comes in a minute.
pub async fn seen(db: &PgPool, device: i64, report: &Report) -> Result<(), Error> {
    let macs: Vec<&str> = clients(report).into_keys().collect();
    sqlx::query(
        "UPDATE awaited_client a SET back = true, here = a.here OR a.device_id = $1
         FROM (SELECT device_id, mac FROM awaited_client c JOIN device ON device.id = device_id
             WHERE site_id = (SELECT site_id FROM device WHERE id = $1)
             AND awaited_since IS NOT NULL AND mac = ANY($2)
             AND NOT here AND (NOT back OR device_id = $1) FOR UPDATE OF c SKIP LOCKED) found
         WHERE a.device_id = found.device_id AND a.mac = found.mac",
    )
    .bind(device)
    .bind(macs)
    .execute(db)
    .await?;
    Ok(())
}

/// Of the routers of an org, or of all, that got a config within the last day.
pub async fn returned(
    db: &PgPool,
    org: Option<i64>,
) -> Result<HashMap<i64, ReturnedClients>, Error> {
    let rows: Vec<(i64, i64, [i64; 5])> = sqlx::query_as(
        "SELECT device_id, extract(epoch FROM now() - awaited_since)::bigint,
         ARRAY[count(*) FILTER (WHERE wifi), count(*) FILTER (WHERE wifi AND back),
             count(*) FILTER (WHERE wifi AND here),
             count(*) FILTER (WHERE NOT wifi), count(*) FILTER (WHERE NOT wifi AND back)]
         FROM awaited_client JOIN device ON device.id = device_id
         WHERE awaited_since > now() - interval '1 day' AND ($1::bigint IS NULL OR org_id = $1)
         GROUP BY device_id, awaited_since",
    )
    .bind(org)
    .fetch_all(db)
    .await?;
    let clients = |(device, seconds, counts): (i64, i64, [i64; 5])| {
        let [before, back, here, cable_before, cable_back] = counts.map(|c| c as u32);
        let clients = ReturnedClients {
            before,
            back,
            seconds: seconds as u32,
            here,
            cable_before,
            cable_back,
        };
        (device, clients)
    };
    Ok(rows.into_iter().map(clients).collect())
}

/// How many are gone, once they should be back and none is.
pub fn gone(clients: Option<&ReturnedClients>) -> u32 {
    let late = |c: &&ReturnedClients| u64::from(c.seconds) > BACK_AFTER.as_secs();
    let gone = clients.filter(|c| c.back == 0).filter(late);
    gone.map_or(0, |c| c.before)
}

/// The MAC addresses that should be back on the Wi-Fi of a site by now, and the
/// router each was on.
pub async fn missing(db: &PgPool, site: i64) -> Result<Vec<(String, i64)>, Error> {
    sqlx::query_as(
        "SELECT mac, device_id FROM awaited_client JOIN device ON device.id = device_id
         WHERE site_id = $1 AND wifi AND NOT back AND awaited_since > now() - interval '1 day'
         AND awaited_since < now() - make_interval(secs => $2) ORDER BY mac",
    )
    .bind(site)
    .bind(BACK_AFTER.as_secs_f64())
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{package, section};
    use openwrt_mgmt_proto::v1::{
        AccessPoint, Interface, Neighbor, Option as UciOption, Station, StringList, option::Value,
    };

    fn report(macs: &[&str]) -> Report {
        let station = |mac: &&str| Station {
            mac: mac.to_string(),
            ..Default::default()
        };
        let ap = AccessPoint {
            interface: "ap0".into(),
            stations: macs.iter().map(station).collect(),
            ..Default::default()
        };
        Report {
            access_points: vec![ap],
            ..Default::default()
        }
    }

    #[test]
    fn does_not_wait_for_blocked_devices() {
        let mut report = report(&["a", "b"]);
        let mut wifi = section("wifi-iface", "mgw1_radio0", &[]);
        wifi.options.push(UciOption {
            name: "maclist".into(),
            value: Some(Value::List(StringList {
                values: vec!["a".into()],
            })),
            ..Default::default()
        });
        let config = Apply {
            packages: vec![package("wireless", vec![wifi])],
            ..Default::default()
        };
        forget_blocked(&mut report, &config);
        assert_eq!(stations(&report).collect::<Vec<_>>(), ["b"]);
    }

    #[sqlx::test]
    async fn waits_for_devices_to_come_back(pool: PgPool) {
        sqlx::raw_sql(
            "INSERT INTO site (id, org_id, name) OVERRIDING SYSTEM VALUE
                 SELECT s, min(id), s::text FROM org, generate_series(7, 8) s GROUP BY s;
             INSERT INTO device (id, org_id, site_id, public_key) OVERRIDING SYSTEM VALUE
                 SELECT d, org_id, site.id, d::text::bytea FROM site, generate_series(1, 3) d
                 WHERE site.id = CASE WHEN d = 3 THEN 8 ELSE 7 END;",
        )
        .execute(&pool)
        .await
        .unwrap();
        let minutes = async |n: i32| {
            sqlx::query(
                "UPDATE device SET awaited_since = awaited_since - make_interval(mins => $1)",
            )
            .bind(n)
            .execute(&pool)
            .await
            .unwrap();
        };
        let count = async |device| {
            let clients = returned(&pool, None).await.unwrap().remove(&device)?;
            Some((clients.here, clients.back, clients.before))
        };
        let missing = async |site| missing(&pool, site).await.unwrap();
        let send = async |macs: &[&str], again| {
            let mut db = pool.acquire().await.unwrap();
            let report = report(macs);
            remember(&mut db, 1, &report, again).await.unwrap();
        };
        let sending = async |macs: &[&str]| send(macs, false).await;
        let works = async || {
            let mut db = pool.acquire().await.unwrap();
            config_works(&mut db, 1).await.unwrap();
        };
        let sees = async |device, macs: &[&str]| {
            seen(&pool, device, &report(macs)).await.unwrap();
        };

        sending(&["a", "b"]).await;
        assert_eq!(count(1).await, None, "it may not even work");
        works().await;
        assert_eq!(count(1).await, Some((0, 0, 2)));
        assert!(missing(7).await.is_empty(), "that takes a moment");
        minutes(6).await;
        assert_eq!(missing(7).await.len(), 2);
        assert!(missing(8).await.is_empty());
        // One moves to another router of the site. What others say does not count.
        sees(3, &["a", "b"]).await;
        sees(2, &["b", "c"]).await;
        assert_eq!(count(1).await, Some((0, 1, 2)));
        assert_eq!(missing(7).await, [("a".into(), 1)]);
        // Then it comes back.
        sees(1, &["b"]).await;
        assert_eq!(count(1).await, Some((1, 1, 2)));

        // The next config does not make up for it.
        sending(&["d"]).await;
        works().await;
        sees(1, &["d"]).await;
        assert_eq!(count(1).await, Some((1, 1, 2)));
        minutes(24 * 60).await;
        assert_eq!(count(1).await, None);
        assert!(missing(7).await.is_empty());
        sending(&["e"]).await;
        works().await;
        assert_eq!(count(1).await, Some((0, 0, 1)), "the others are forgotten");

        // One was cancelled, and the router never said what became of it.
        sending(&["long gone"]).await;
        sending(&["f"]).await;
        // The next one was lost on its way.
        send(&[], true).await;
        works().await;
        assert_eq!(count(1).await, Some((0, 0, 1)));

        // The router went back to what it had.
        sending(&["a"]).await;
        let mut db = pool.acquire().await.unwrap();
        config_failed(&mut db, 1).await.unwrap();
        works().await;
        assert_eq!(count(1).await, None);
    }

    #[test]
    fn knows_who_is_on_a_cable() {
        let neighbor = |mac: &str, ip: &str, port: &str| Neighbor {
            ip: ip.into(),
            mac: mac.into(),
            port: port.into(),
            ..Default::default()
        };
        let interface = Interface {
            gateways: vec!["10.0.0.1".into()],
            ..Default::default()
        };
        let mut asleep = neighbor("asleep", "", "lan2");
        asleep.silent = true;
        let report = Report {
            interfaces: vec![interface],
            neighbors: vec![
                neighbor("gateway", "10.0.0.1", "lan1"),
                neighbor("behind it", "", "lan1"),
                neighbor("tv", "", "lan2"),
                neighbor("phone", "", "ap0"),
                neighbor("unknown", "10.0.0.7", ""),
                asleep,
            ],
            ..report(&["phone"])
        };
        let clients: Vec<_> = clients(&report).into_iter().collect();
        assert_eq!(clients, [("phone", true), ("tv", false)]);
    }
}
