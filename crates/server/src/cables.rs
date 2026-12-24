//! Notices if the cable towards the internet is slower than before, as with a bent
//! pin or a bad plug: it still works, but only with 100 Mbit/s. Other ports are left
//! alone, because many devices slow down while they sleep.

use crate::render::scalar;
use openwrt_mgmt_proto::portal::SlowCable;
use openwrt_mgmt_proto::v1::{NetworkDevice, Report};
use sqlx::{Error, PgPool};
use std::collections::HashMap;

/// After that, it is how things are, for example with another modem.
const FORGET: &str = "interval '7 days'";

/// The port with the cable, if there is one that says how fast it is.
fn uplink(report: &Report) -> Option<&NetworkDevice> {
    let mut uplinks = report.interfaces.iter().filter(|i| !i.gateways.is_empty());
    let uplink = uplinks.find(|i| i.device == report.uplink_device)?;
    let mut name = uplink.device.as_str();
    if uplink.proto.starts_with("ppp") {
        // It has a device of its own on top of the real one.
        let network = report.config.iter().find(|p| p.name == "network")?;
        let mut sections = network.sections.iter();
        name = scalar(sections.find(|s| s.name == uplink.name)?, "device");
    }
    let find = |name: &str| {
        // A VLAN is on the same cable.
        let port = name.split('.').next().unwrap_or_default();
        report.devices.iter().find(|d| d.name == port)
    };
    let mut device = find(name)?;
    if !device.members.is_empty() {
        let mut neighbors = report.neighbors.iter();
        let gateway = neighbors.find(|n| uplink.gateways.contains(&n.ip) && !n.port.is_empty())?;
        device = find(&gateway.port)?;
    }
    (device.carrier && device.speed > 0).then_some(device)
}

/// Remembers how fast it can be.
pub async fn seen(db: &PgPool, device: i64, report: &Report) -> Result<(), Error> {
    let Some(port) = uplink(report) else {
        return Ok(());
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE device SET uplink_port = $2, uplink_speed = $3, uplink_speed_at = now()
         WHERE id = $1 AND (uplink_port <> $2 OR uplink_speed < $3
             OR uplink_speed = $3 AND uplink_speed_at < now() - interval '1 hour'
             OR uplink_speed_at < now() - {FORGET})"
    )))
    .bind(device)
    .bind(&port.name)
    .bind(i32::try_from(port.speed).unwrap_or(i32::MAX))
    .execute(db)
    .await?;
    Ok(())
}

/// The port and the highest speed of each router, of one org or all.
pub async fn best(db: &PgPool, org: Option<i64>) -> Result<HashMap<i64, (String, i32)>, Error> {
    let rows: Vec<(i64, String, i32)> = sqlx::query_as(
        "SELECT id, uplink_port, uplink_speed FROM device
         WHERE uplink_speed > 0 AND ($1::bigint IS NULL OR org_id = $1)",
    )
    .bind(org)
    .fetch_all(db)
    .await?;
    let best = rows
        .into_iter()
        .map(|(id, port, speed)| (id, (port, speed)));
    Ok(best.collect())
}

/// `None` if it is as fast as ever, or if nobody can tell.
pub fn slow(report: &Report, best: Option<&(String, i32)>) -> Option<SlowCable> {
    let (port, speed) = best?;
    let best = u32::try_from(*speed).ok()?;
    let now = uplink(report).filter(|d| d.name == *port && d.speed < best)?;
    Some(SlowCable {
        port: port.clone(),
        speed: now.speed,
        best,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{package, section};
    use openwrt_mgmt_proto::v1::{Interface, Neighbor};

    fn device(name: &str, speed: u32, members: &[&str]) -> NetworkDevice {
        NetworkDevice {
            name: name.into(),
            carrier: true,
            speed,
            members: members.iter().map(|m| m.to_string()).collect(),
            ..Default::default()
        }
    }

    fn router(proto: &str, uplink: &str, devices: Vec<NetworkDevice>) -> Report {
        Report {
            uplink_device: uplink.into(),
            interfaces: vec![Interface {
                name: "wan".into(),
                proto: proto.into(),
                device: uplink.into(),
                gateways: vec!["192.0.2.1".into()],
                ..Default::default()
            }],
            devices,
            ..Default::default()
        }
    }

    #[test]
    fn finds_the_port() {
        let find = |report: &Report| uplink(report).map(|d| (d.name.clone(), d.speed));
        let ports = || {
            vec![
                device("br-lan", 0, &["lan1", "lan2"]),
                device("lan2", 100, &[]),
            ]
        };
        let mut plain = router("dhcp", "eth1.7", vec![device("eth1", 1000, &[])]);
        assert_eq!(find(&plain), Some(("eth1".into(), 1000)));
        plain.devices[0].carrier = false;
        assert_eq!(find(&plain), None);

        let mut dsl = router("pppoe", "pppoe-wan", vec![device("eth1", 1000, &[])]);
        assert_eq!(find(&dsl), None);
        let wan = section("interface", "wan", &[("device", "eth1.7")]);
        dsl.config = vec![package("network", vec![wan])];
        assert_eq!(find(&dsl), Some(("eth1".into(), 1000)));

        // An access point.
        let mut behind = router("static", "br-lan", ports());
        assert_eq!(find(&behind), None);
        behind.neighbors = vec![Neighbor {
            ip: "192.0.2.1".into(),
            port: "lan2".into(),
            ..Default::default()
        }];
        assert_eq!(find(&behind), Some(("lan2".into(), 100)));
    }

    #[sqlx::test]
    async fn remembers_the_best_speed_for_a_while(db: PgPool) {
        let (_, id) = crate::samples::app_with_router(&db).await;
        let look = async |port: &str, speed| {
            let report = router("dhcp", port, vec![device(port, speed, &[])]);
            seen(&db, id, &report).await.unwrap();
            let slow = slow(&report, best(&db, None).await.unwrap().get(&id));
            slow.map(|s| (s.speed, s.best))
        };
        assert_eq!(look("wan", 100).await, None);
        assert_eq!(look("wan", 1000).await, None);
        assert_eq!(look("wan", 100).await, Some((100, 1000)));
        assert_eq!(look("wan", 1000).await, None);
        assert_eq!(look("lan4", 100).await, None);
        look("lan4", 1000).await;
        assert_eq!(look("lan4", 100).await, Some((100, 1000)));
        let later = "UPDATE device SET uplink_speed_at = now() - interval '8 days'";
        sqlx::query(later).execute(&db).await.unwrap();
        assert_eq!(look("lan4", 100).await, None);
    }
}
