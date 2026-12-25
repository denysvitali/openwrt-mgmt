//! Changing `ENCRYPTION_KEY`: encrypts everything again that still has the old
//! one. The server runs meanwhile, as the vault opens both.

use crate::vault::Vault;
use crate::{App, blueprint, fleet, switches, webhook};
use sqlx::{AssertSqlSafe, PgPool};
use std::time::Duration;

/// An encrypted column, the one or two numbers its rows are known by, and what
/// the vault calls its place.
pub type Sealed = (
    &'static str,
    &'static str,
    [&'static str; 2],
    fn(i64, i64) -> String,
);

pub const SEALED: [Sealed; 8] = [
    ("site", "settings", ["id", "0"], |id, _| {
        fleet::site_place(id)
    }),
    ("site", "blueprint_links", ["id", "0"], |id, _| {
        blueprint::links_place(id)
    }),
    ("blueprint", "settings", ["id", "0"], |id, _| {
        blueprint::blueprint_place(id)
    }),
    ("device", "sealed_settings", ["id", "0"], |id, _| {
        fleet::device_place(id)
    }),
    ("webhook", "sealed", ["org_id", "0"], |org, _| {
        webhook::place(org)
    }),
    ("switch", "password", ["id", "0"], |id, _| {
        switches::place(id)
    }),
    (
        "revision",
        "config",
        ["device_id", "number"],
        fleet::revision_place,
    ),
    (
        "revision",
        "replaced",
        ["device_id", "number"],
        fleet::replaced_place,
    ),
];

/// Runs until all is done, so that nothing needs the old key anymore.
pub async fn change_key(app: App) {
    let Some(vault) = &app.0.vault else { return };
    loop {
        match renew_all(&app.0.db, vault).await {
            Ok((renewed, 0)) => {
                return tracing::info!(
                    renewed,
                    "everything is encrypted with ENCRYPTION_KEY, remove ENCRYPTION_KEY_OLD now"
                );
            }
            Ok((renewed, lost)) => {
                return tracing::error!(
                    renewed,
                    lost,
                    "some settings fit neither ENCRYPTION_KEY nor ENCRYPTION_KEY_OLD"
                );
            }
            Err(e) => tracing::error!("cannot encrypt with the new key yet: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// Returns how many had the old key, and how many have neither.
async fn renew_all(db: &PgPool, vault: &Vault) -> Result<(u64, u64), sqlx::Error> {
    let (mut renewed, mut lost) = (0, 0);
    for (table, column, [a, b], place) in SEALED {
        // One after the other, as all of them may not fit into the memory.
        let all = format!("SELECT {a}, {b}::bigint FROM {table} WHERE {column} IS NOT NULL");
        let all: Vec<(i64, i64)> = sqlx::query_as(AssertSqlSafe(all)).fetch_all(db).await?;
        let read = format!("SELECT {column} FROM {table} WHERE {a} = $1 AND {b} = $2");
        // Unless someone has saved something else since, with the new key.
        let write = format!(
            "UPDATE {table} SET {column} = $3 WHERE {a} = $1 AND {b} = $2 AND {column} = $4"
        );
        for (a, b) in all {
            let sealed: Option<Option<Vec<u8>>> = sqlx::query_scalar(AssertSqlSafe(read.as_str()))
                .bind(a)
                .bind(b)
                .fetch_optional(db)
                .await?;
            // It may be gone by now.
            let Some(sealed) = sealed.flatten() else {
                continue;
            };
            match vault.renew(&place(a, b), &sealed) {
                Ok(None) => {}
                Ok(Some(new)) => {
                    sqlx::query(AssertSqlSafe(write.as_str()))
                        .bind(a)
                        .bind(b)
                        .bind(new)
                        .bind(sealed)
                        .execute(db)
                        .await?;
                    renewed += 1;
                }
                Err(_) => {
                    tracing::error!("cannot open {column} of {}", place(a, b));
                    lost += 1;
                }
            }
        }
    }
    Ok((renewed, lost))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::portal::SaveSwitchRequest;
    use openwrt_mgmt_proto::settings::{BlueprintLinks, DeviceSettings, SiteSettings, Webhook};
    use openwrt_mgmt_proto::v1::Apply;

    #[sqlx::test]
    async fn everything_gets_the_new_key(db: PgPool) {
        let (_, device) = crate::samples::app_with_router(&db).await;
        let [before, after] = ["0f", "f0"].map(|key| key.repeat(32));
        let old = Vault::new(&before, None).unwrap();
        let both = Vault::new(&after, Some(&before)).unwrap();
        let new = Vault::new(&after, None).unwrap();
        let query = "SELECT org_id, site_id FROM device";
        let (org, site): (i64, i64) = sqlx::query_as(query).fetch_one(&db).await.unwrap();

        let settings = SiteSettings {
            country: "CH".into(),
            ..Default::default()
        };
        let query = "INSERT INTO blueprint (org_id, name) VALUES ($1, 'b') RETURNING id";
        let query = sqlx::query_scalar(query).bind(org);
        let blueprint: i64 = query.fetch_one(&db).await.unwrap();
        // With the names that the rest of the server uses.
        let links = BlueprintLinks::default();
        let hook = Webhook::default();
        let own = DeviceSettings::default();
        let config = Apply::default();
        let query = "INSERT INTO switch (device_id, address) VALUES ($1, '10.0.0.2') RETURNING id";
        let query = sqlx::query_scalar(query).bind(device);
        let switch: i64 = query.fetch_one(&db).await.unwrap();
        let stored = [
            ("UPDATE site SET settings = $1", old.seal(&fleet::site_place(site), &settings)),
            ("UPDATE site SET blueprint_links = $1", old.seal(&blueprint::links_place(site), &links)),
            (
                "UPDATE blueprint SET settings = $1",
                old.seal(&blueprint::blueprint_place(blueprint), &settings),
            ),
            ("UPDATE device SET sealed_settings = $1", old.seal(&fleet::device_place(device), &own)),
            (
                "INSERT INTO webhook (org_id, sealed) SELECT id, $1 FROM org",
                old.seal(&webhook::place(org), &hook),
            ),
            (
                "UPDATE switch SET password = $1",
                old.seal(&switches::place(switch), &SaveSwitchRequest::default()),
            ),
            (
                "INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config)
                 SELECT org_id, id, 5, 1, true, false, $1 FROM device",
                old.seal(&fleet::revision_place(device, 5), &config),
            ),
            (
                "UPDATE revision SET replaced = $1",
                old.seal(&fleet::replaced_place(device, 5), &config),
            ),
        ];
        assert_eq!(stored.len(), SEALED.len());
        for (query, sealed) in stored {
            sqlx::query(query).bind(sealed).execute(&db).await.unwrap();
        }

        assert_eq!(renew_all(&db, &new).await.unwrap(), (0, 8));
        assert_eq!(renew_all(&db, &both).await.unwrap(), (8, 0));
        // Now without the old one, and nothing is left to do after that.
        assert_eq!(renew_all(&db, &new).await.unwrap(), (0, 0));
        let query = "SELECT settings FROM site";
        let sealed: Vec<u8> = sqlx::query_scalar(query).fetch_one(&db).await.unwrap();
        assert_eq!(new.open(&fleet::site_place(site), &sealed), Ok(settings));

        // Whoever adds a column has to decide whether it belongs into the list.
        let query = "SELECT table_name || '.' || column_name FROM information_schema.columns
             WHERE table_schema = 'public' AND data_type = 'bytea'";
        let mut found: Vec<String> = sqlx::query_scalar(query).fetch_all(&db).await.unwrap();
        let sealed = SEALED.map(|(table, column, ..)| format!("{table}.{column}"));
        found.retain(|column| !sealed.contains(column));
        found.sort();
        let others = [
            "_sqlx_migrations.checksum",
            "api_key.sha256",
            "device.enrollment_token",
            "device.inventory",
            "device.public_key",
            "device.settings",
            "enrollment_token.sha256",
            "refused_key.public_key",
            "refused_key.token",
            "session.sha256",
            "switch_config.files",
        ];
        assert_eq!(found, others);
    }
}
