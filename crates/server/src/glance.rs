//! What the list of routers shows of their plans.
//!
//! Every open portal asks for it every few seconds, but it seldom changes. So a
//! site is only planned again if the database has something else than last time.
//! Reviewing and applying never use this.

use crate::exposure::{Firewall, Found};
use crate::fleet::{is_access_point, plans, select};
use crate::{App, config, silent};
use openwrt_mgmt_proto::portal::ConfigState;
use sqlx::AssertSqlSafe;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct Glance {
    pub device: i64,
    pub state: (ConfigState, String),
    pub access_point: bool,
    pub only_monitored: bool,
    pub openings: Vec<Found>,
    pub wifi: silent::Applied,
}

/// The Wi-Fi of each router of some orgs that is not on the air, and whether the router only
/// allows monitoring.
pub async fn by_router(
    app: &App,
    orgs: impl IntoIterator<Item = i64>,
) -> Result<HashMap<i64, (Vec<String>, bool)>, sqlx::Error> {
    let mut found = HashMap::new();
    for org in orgs {
        for site in of_org(app, org).await? {
            found.extend((site.iter()).map(|g| {
                let silent = silent::names(app, g.device, &g.wifi);
                (g.device, (silent, g.only_monitored))
            }));
        }
    }
    Ok(found)
}

/// The routers of a site, and the hash of what they were planned from.
type Sight = (Vec<u8>, Arc<Vec<Glance>>);

/// The sites of each org.
#[derive(Default)]
pub struct Glances(Mutex<HashMap<i64, HashMap<i64, Sight>>>);

/// The routers of each site of an org.
pub async fn of_org(app: &App, org: i64) -> Result<Vec<Arc<Vec<Glance>>>, sqlx::Error> {
    // Comes before the plans, so that a change in between is noticed next time.
    let hashes: Vec<(i64, Vec<u8>)> = sqlx::query_as(AssertSqlSafe(format!(
        "WITH router AS ({})
         SELECT site.id, sha256(convert_to(concat(settings,
             (SELECT string_agg(router::text, ' ' ORDER BY id) FROM router WHERE site_id = site.id)
         ), 'UTF8'))
         FROM site WHERE org_id = $2",
        select(true)
    )))
    .bind(None::<Vec<i64>>)
    .bind(org)
    .fetch_all(&app.0.db)
    .await?;
    let mut known = {
        let glances = app.0.glances.0.lock().unwrap();
        glances.get(&org).cloned().unwrap_or_default()
    };
    let is_same = |id: &i64, hash: &Vec<u8>| known.get(id).is_some_and(|(h, _)| h == hash);
    let changed: Vec<i64> = (hashes.iter())
        .filter(|(id, hash)| !is_same(id, hash))
        .map(|(id, _)| *id)
        .collect();
    let mut planned: HashMap<i64, Vec<Glance>> = HashMap::new();
    if !changed.is_empty() {
        for plan in plans(app, Some(org), Some(&changed)).await? {
            let glance = Glance {
                device: plan.device.id,
                state: config::state(&plan),
                access_point: is_access_point(&plan.settings, &plan.report),
                only_monitored: plan.only_monitored().is_some(),
                openings: Firewall::reported(&plan.settings, &plan.report).openings(),
                wifi: silent::applied(&plan),
            };
            planned.entry(plan.device.site_id).or_default().push(glance);
        }
    }
    // Without the sites that are gone.
    let sites: HashMap<i64, Sight> = (hashes.into_iter())
        .map(|(id, hash)| {
            let old = known.remove(&id).filter(|(h, _)| *h == hash);
            let new = || (hash, Arc::new(planned.remove(&id).unwrap_or_default()));
            (id, old.unwrap_or_else(new))
        })
        .collect();
    let routers = sites.values().map(|(_, routers)| routers.clone()).collect();
    app.0.glances.0.lock().unwrap().insert(org, sites);
    Ok(routers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::app_with_router;
    use openwrt_mgmt_proto::Message;
    use openwrt_mgmt_proto::settings::DeviceSettings;
    use sqlx::PgPool;

    #[sqlx::test]
    async fn plans_a_site_again_if_something_changed(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let org: i64 = sqlx::query_scalar("SELECT id FROM org")
            .fetch_one(&db)
            .await
            .unwrap();
        let other = "INSERT INTO site (org_id, name) VALUES ($1, 'Empty')";
        sqlx::query(other).bind(org).execute(&db).await.unwrap();
        let look = async || {
            let mut sites = of_org(&app, org).await.unwrap();
            sites.retain(|s| !s.is_empty());
            assert_eq!((sites.len(), sites[0].len()), (1, 1));
            assert_eq!(sites[0][0].device, device);
            // What applying would see.
            let plan = &plans(&app, Some(org), None).await.unwrap()[0];
            assert_eq!(sites[0][0].state, config::state(plan));
            sites.remove(0)
        };
        let mut last = look().await;
        let settings = DeviceSettings {
            access_point: true,
            ..Default::default()
        };
        let settings = settings.encode_to_vec();
        let mut states = Vec::new();
        for change in [
            "UPDATE device SET protocol_version = 5",
            "UPDATE device SET settings = $1",
            "UPDATE device SET inventory = ''",
            "INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config)
             SELECT org_id, id, 1, 1, true, false, '' FROM device",
            "UPDATE revision SET state = 'planned'",
            "UPDATE revision SET state = 'sent'",
            "UPDATE revision SET state = 'failed', reason = 'x'",
            "UPDATE device SET applied_revision = 7",
            "UPDATE site SET settings = 'x' WHERE name = 'Home'",
            "UPDATE device SET approved = false",
        ] {
            let mut query = sqlx::query(change);
            if change.contains("$1") {
                query = query.bind(&settings);
            }
            query.execute(&db).await.unwrap();
            let now = look().await;
            assert!(!Arc::ptr_eq(&now, &last), "{change}");
            // Someone else did something, or nothing happened.
            let seen = "UPDATE device SET last_seen = now(); UPDATE site SET settings = 'y'
                WHERE name = 'Empty'";
            sqlx::raw_sql(seen).execute(&db).await.unwrap();
            assert!(Arc::ptr_eq(&look().await, &now), "{change}");
            states.push(now[0].state.0);
            last = now;
        }
        assert!(last[0].access_point);
        assert!(states.contains(&ConfigState::Sent) && states.contains(&ConfigState::Blocked));
    }
}
