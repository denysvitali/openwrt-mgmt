//! Looks at the database before anything else does: it may be an old one that
//! came back from a backup.
//!
//! Its routers went on without it. What was about to happen when the backup was
//! made may be long done, or someone decided against it. So nothing of that goes
//! on by itself, and a router first has to say what it has before it gets anything.

use crate::events::{self, About};
use crate::fleet::NOT_HEARD;
use crate::rekey::SEALED;
use crate::{App, vault};
use openwrt_mgmt_proto::portal::EventKind;
use sqlx::{AssertSqlSafe, PgPool};
use std::collections::BTreeSet;

/// Why the last revision of a router ended. Someone has to look at it, see `alerts.rs`.
const CANCELLED: &str = "The database was restored or replaced, so this was cancelled";
const KEPT: &str =
    "The database was restored or replaced, so this does not go back by itself anymore";
pub const REASONS: [&str; 2] = [CANCELLED, KEPT];
/// How many of each kind to try the key on.
const SAMPLE: i64 = 100;
/// Where the database is. A restored dump has a new table, and a server that was
/// recovered from its log is on another timeline. A copy of the whole disk looks
/// the same. It is kept in a comment, which is in every kind of backup.
const PLACE: &str = "SELECT concat_ws(' ', system_identifier,
         left(pg_walfile_name(pg_current_wal_lsn()), 8), 'server_run'::regclass::oid),
     obj_description('server_run'::regclass)
     FROM pg_control_system()";

/// To be called before routers connect and anything is due.
pub async fn check(app: &App) -> Result<(), sqlx::Error> {
    match sqlx::query_as(PLACE).fetch_one(&app.0.db).await {
        Ok((now, before)) => drop(stop_if_restored(&app.0.db, now, before).await?),
        // Not every Postgres of a cloud provider tells where it is.
        Err(e) => tracing::warn!("cannot tell whether the database is from a backup: {e}"),
    }
    let (wrong, all) = wrong_key(app).await?;
    if wrong > 0 && app.0.vault.is_none() {
        tracing::error!("the stored settings need the ENCRYPTION_KEY they were saved with");
    } else if wrong > 0 {
        tracing::error!(
            "{}. It opens {} of {all} that were tried",
            vault::WRONG,
            all - wrong
        );
    }
    Ok(())
}

/// Where the database is, and where it was at the last start.
async fn stop_if_restored(
    db: &PgPool,
    now: String,
    before: Option<String>,
) -> Result<bool, sqlx::Error> {
    if before.as_ref() == Some(&now) {
        return Ok(false);
    }
    let mut tx = db.begin().await?;
    if before.is_some() {
        // A router that got one of these meanwhile says so, and then it counts as applied.
        let cancelled: Vec<i64> = sqlx::query_scalar(
            "UPDATE revision SET state = 'cancelled', reason = $1
             WHERE state IN ('planned', 'queued', 'sent') RETURNING org_id",
        )
        .bind(CANCELLED)
        .fetch_all(&mut *tx)
        .await?;
        let kept: Vec<i64> = sqlx::query_scalar(
            "UPDATE revision SET reason = $1 FROM rollout WHERE rollout.id = rollout
             AND state = 'applied' AND (undo_minutes IS NOT NULL OR undone_by IS NOT NULL)
             RETURNING revision.org_id",
        )
        .bind(KEPT)
        .fetch_all(&mut *tx)
        .await?;
        let orgs: BTreeSet<i64> = cancelled.iter().chain(&kept).copied().collect();
        for org in orgs {
            let count = |all: &[i64]| all.iter().filter(|o| **o == org).count();
            let what = format!(
                "Changes that waited: {} cancelled. Changes on trial: {} kept",
                count(&cancelled),
                count(&kept)
            );
            let kind = EventKind::DatabaseRestored;
            events::record(&mut tx, About::Org(org), kind, "", &what).await?;
        }
        // Without them, nothing goes on or back.
        sqlx::query("DELETE FROM rollout").execute(&mut *tx).await?;
        // Someone may have ended them since.
        sqlx::query("DELETE FROM session").execute(&mut *tx).await?;
        sqlx::query("UPDATE device SET applied_revision = $1")
            .bind(NOT_HEARD)
            .execute(&mut *tx)
            .await?;
        tracing::warn!(
            cancelled = cancelled.len(),
            kept = kept.len(),
            "the database was restored from a backup, so routers keep what they have until \
             someone applies a change, and everyone has to log in again"
        );
    }
    // There are only digits and spaces in it, and no parameters for this.
    let remember = format!("COMMENT ON TABLE server_run IS '{now}'");
    sqlx::query(AssertSqlSafe(remember))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(before.is_some())
}

/// How many of the newest stored settings the key does not open, and how many there are.
async fn wrong_key(app: &App) -> Result<(usize, usize), sqlx::Error> {
    let (mut wrong, mut all) = (0, 0);
    for (table, column, [a, b], place) in SEALED {
        let query = format!(
            "SELECT {a}, {b}::bigint, {column} FROM {table} WHERE {column} IS NOT NULL
             ORDER BY 1 DESC, 2 DESC LIMIT {SAMPLE}"
        );
        let rows: Vec<(i64, i64, Vec<u8>)> = sqlx::query_as(AssertSqlSafe(query))
            .fetch_all(&app.0.db)
            .await?;
        let opens = |(a, b, sealed): &(i64, i64, Vec<u8>)| {
            (app.0.vault.as_ref()).is_some_and(|v| v.renew(&place(*a, *b), sealed).is_ok())
        };
        all += rows.len();
        wrong += rows.iter().filter(|row| !opens(row)).count();
    }
    Ok((wrong, all))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet;
    use openwrt_mgmt_proto::settings::SiteSettings;

    async fn start(db: &PgPool) -> bool {
        let (now, before) = sqlx::query_as(PLACE).fetch_one(db).await.unwrap();
        stop_if_restored(db, now, before).await.unwrap()
    }

    #[sqlx::test]
    async fn an_ordinary_start_stops_nothing(db: PgPool) {
        let (_, device) = crate::samples::app_with_router(&db).await;
        // With the version before this one, there was no comment.
        assert!(!start(&db).await);
        sqlx::raw_sql(
            "INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config, state)
             SELECT org_id, id, 5, 1, true, false, '', 'planned' FROM device;
             INSERT INTO rollout (id, org_id, held, in_window) SELECT 1, org_id, true, false FROM device",
        )
        .execute(&db)
        .await
        .unwrap();
        assert!(!start(&db).await);
        let open = async || -> (String, i64, i64) {
            let query = "SELECT state, (SELECT count(*) FROM rollout), applied_revision
                 FROM revision JOIN device ON device.id = device_id WHERE device_id = $1";
            let query = sqlx::query_as(query).bind(device);
            query.fetch_one(&db).await.unwrap()
        };
        assert_eq!(open().await, ("planned".into(), 1, 0));

        let elsewhere = "COMMENT ON TABLE server_run IS '1 00000001 2'";
        sqlx::query(elsewhere).execute(&db).await.unwrap();
        assert!(start(&db).await);
        assert_eq!(open().await, ("cancelled".into(), 0, NOT_HEARD));
        assert!(!start(&db).await);
    }

    #[sqlx::test]
    async fn says_what_it_stopped(db: PgPool) {
        crate::samples::app_with_router(&db).await;
        start(&db).await;
        // The second org has a change on trial, the third one that was kept.
        sqlx::raw_sql(
            "INSERT INTO org (id, name) OVERRIDING SYSTEM VALUE VALUES (72, 'b'), (73, 'c');
             INSERT INTO site (org_id, name) VALUES (72, 'b'), (73, 'c');
             INSERT INTO device (org_id, site_id, public_key, approved)
                 SELECT org_id, id, name::bytea, true FROM site WHERE org_id > 71;
             INSERT INTO rollout (id, org_id, held, undo_minutes)
                 SELECT org_id, org_id, false, CASE org_id WHEN 72 THEN 15 END FROM device;
             INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config, state)
                 SELECT org_id, id, 1, org_id, true, false, '',
                     CASE WHEN org_id > 71 THEN 'applied' ELSE 'queued' END FROM device;
             INSERT INTO session (sha256, expires_at) VALUES ('x', now() + interval '1 day');
             COMMENT ON TABLE server_run IS '1 00000001 2'",
        )
        .execute(&db)
        .await
        .unwrap();
        assert!(start(&db).await);
        let events = "SELECT kind, detail FROM event ORDER BY org_id";
        let events: Vec<(String, String)> = sqlx::query_as(events).fetch_all(&db).await.unwrap();
        let said = |cancelled, kept| {
            (
                "EVENT_KIND_DATABASE_RESTORED".to_string(),
                format!(
                    "Changes that waited: {cancelled} cancelled. Changes on trial: {kept} kept"
                ),
            )
        };
        assert_eq!(events, [said(1, 0), said(0, 1)]);
        let reasons = "SELECT reason FROM revision ORDER BY org_id";
        let reasons: Vec<String> = sqlx::query_scalar(reasons).fetch_all(&db).await.unwrap();
        assert_eq!(reasons, [CANCELLED, KEPT, ""]);
        let sessions = "SELECT count(*) FROM session";
        let sessions: i64 = sqlx::query_scalar(sessions).fetch_one(&db).await.unwrap();
        assert_eq!(sessions, 0);
    }

    #[sqlx::test]
    async fn notices_a_key_that_does_not_fit(db: PgPool) {
        crate::samples::app_with_router(&db).await;
        let app = |key: Option<&str>, old: Option<&str>| {
            let config = crate::Config {
                public_url: "https://portal.example".into(),
                admin_password: Some("correct horse battery".into()),
                encryption_key: key.map(|k| k.repeat(32)),
                old_encryption_key: old.map(|k| k.repeat(32)),
                ..Default::default()
            };
            App::new(db.clone(), config).unwrap()
        };
        let right = app(Some("0f"), None);
        assert_eq!(wrong_key(&app(None, None)).await.unwrap(), (0, 0));
        let site: i64 = sqlx::query_scalar("SELECT id FROM site")
            .fetch_one(&db)
            .await
            .unwrap();
        let vault = right.0.vault.as_ref().unwrap();
        let sealed = vault.seal(&fleet::site_place(site), &SiteSettings::default());
        let save = sqlx::query("UPDATE site SET settings = $1").bind(sealed);
        save.execute(&db).await.unwrap();
        for (app, wrong) in [
            (right, 0),
            (app(None, None), 1),
            (app(Some("f0"), None), 1),
            (app(Some("f0"), Some("0f")), 0),
        ] {
            assert_eq!(wrong_key(&app).await.unwrap(), (wrong, 1));
            // It only looks.
            check(&app).await.unwrap();
        }
    }
}
