//! What happened to routers and settings, and who did it. This is the audit log
//! too, so an event is written in the transaction of the change itself.
//!
//! Events outlive what they are about and carry its name. They never have the
//! values of settings.

use crate::App;
use crate::auth::{Access, DeviceId};
use crate::device::clean;
use crate::http::{Proto, Result};
use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{Event, EventKind, Events};
use serde::Deserialize;
use sqlx::{AssertSqlSafe, PgConnection};

/// Of one kind and router in a day, if nobody did it. Routers are not trusted.
const MAX_OF_ROUTER: i64 = 20;
/// Of one org, and as many again for what nobody did, so that routers cannot
/// push out what people did.
const MAX_EVENTS: i64 = 50_000;
const PAGE: usize = 100;

/// Only admins know who has access.
const ACCESS: [EventKind; 9] = [
    EventKind::OrgAdded,
    EventKind::OrgRenamed,
    EventKind::MemberSaved,
    EventKind::MemberJoined,
    EventKind::MemberRemoved,
    EventKind::InvitationDeclined,
    EventKind::InvitationRemoved,
    EventKind::KeyAdded,
    EventKind::KeyRemoved,
];

/// These name other sites or blueprints, so only those who see the whole org get them.
const ELSEWHERE: [EventKind; 5] = [
    EventKind::Moved,
    EventKind::SettingsCopied,
    EventKind::BlueprintJoined,
    EventKind::BlueprintLeft,
    EventKind::BlueprintFollowed,
];

/// When a `device` was last heard of in another site than now. NULL if it never was.
pub const CAME: &str = "(SELECT max(event.at) FROM event
    WHERE event.device_id = device.id AND event.site_id <> device.site_id)";

pub enum About {
    Org(i64),
    Site(i64),
    Device(i64),
    Blueprint(i64),
}

/// Remembers an event. `actor` is empty if nobody did it. Has to come before the
/// removal of what it is about.
pub async fn record(
    db: &mut PgConnection,
    about: About,
    kind: EventKind,
    actor: &str,
    detail: &str,
) -> std::result::Result<(), sqlx::Error> {
    let (id, found) = match about {
        About::Org(id) => (id, "id, NULL::bigint, NULL::bigint, '' FROM org"),
        About::Site(id) => (id, "org_id, id, NULL::bigint, name FROM site"),
        About::Blueprint(id) => (
            id,
            "org_id, NULL::bigint, NULL::bigint, name FROM blueprint",
        ),
        About::Device(id) => (id, "org_id, site_id, id, hostname FROM device"),
    };
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO event (org_id, site_id, device_id, name, kind, actor, detail)
         SELECT about.*, $2, $3, $4
         FROM (SELECT {found} WHERE id = $1) about (org_id, site_id, device_id, name)
         WHERE $3 <> '' OR $5 > (SELECT count(*) FROM event e
             WHERE e.device_id = about.device_id AND e.kind = $2 AND e.actor = ''
             AND e.at > now() - interval '1 day')"
    )))
    .bind(id)
    .bind(kind.as_str_name())
    .bind(clean(actor))
    .bind(clean(detail))
    .bind(MAX_OF_ROUTER)
    .execute(db)
    .await?;
    Ok(())
}

/// Deletes those that are older than a year, or too many.
pub async fn clean_up(app: &App) -> std::result::Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM event WHERE at < now() - interval '1 year' OR id IN (
             SELECT id FROM (SELECT id, row_number() OVER (
                 PARTITION BY org_id, actor = '' ORDER BY id DESC) FROM event) e
             WHERE row_number > $1)",
    )
    .bind(MAX_EVENTS)
    .execute(&app.0.db)
    .await?;
    Ok(())
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/events", get(of_org))
        .route("/api/devices/{id}/events", get(of_device))
}

#[derive(Deserialize)]
struct Page {
    /// The id of the last one that is known.
    before: Option<i64>,
}

async fn of_org(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    Query(page): Query<Page>,
) -> Result<Proto<Events>> {
    list(&app, &access, None, page).await
}

async fn of_device(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Query(page): Query<Page>,
) -> Result<Proto<Events>> {
    list(&app, &access, Some(id), page).await
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    at: i64,
    kind: String,
    actor: String,
    site_id: Option<i64>,
    device_id: Option<i64>,
    name: String,
    detail: String,
}

async fn list(
    app: &App,
    access: &Access,
    device: Option<i64>,
    page: Page,
) -> Result<Proto<Events>> {
    let hidden: &[EventKind] = if access.is_admin() { &[] } else { &ACCESS };
    let sites = access.sites();
    let elsewhere: &[EventKind] = if sites.is_none() { &[] } else { &ELSEWHERE };
    let hidden = hidden.iter().chain(elsewhere);
    let hidden: Vec<&str> = hidden.map(EventKind::as_str_name).collect();
    let mut rows: Vec<Row> = sqlx::query_as(
        "SELECT id, extract(epoch FROM at)::bigint AS at, kind, actor, site_id, device_id, name, detail
         FROM event WHERE org_id = $1 AND ($2::bigint IS NULL OR device_id = $2)
         AND ($3::bigint IS NULL OR id < $3) AND kind <> ALL ($4)
         -- Those about no site are not for people who only see some.
         AND ($6::bigint[] IS NULL OR coalesce(site_id = ANY ($6), false))
         ORDER BY id DESC LIMIT $5",
    )
    .bind(access.org)
    .bind(device)
    .bind(page.before)
    .bind(hidden)
    .bind(PAGE as i64 + 1)
    .bind(&sites)
    .fetch_all(&app.0.db)
    .await?;
    let more = rows.len() > PAGE;
    rows.truncate(PAGE);
    let event = |row: Row| Event {
        id: row.id,
        at: row.at,
        // A newer server may know more.
        kind: EventKind::from_str_name(&row.kind)
            .unwrap_or_default()
            .into(),
        actor: row.actor,
        site_id: row.site_id,
        device_id: row.device_id,
        name: row.name,
        // That the site was connected with others.
        detail: match sites.is_some() && row.kind == EventKind::SettingsSaved.as_str_name() {
            true => String::new(),
            false => row.detail,
        },
    };
    Ok(Proto(Events {
        events: rows.into_iter().map(event).collect(),
        more,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::app_with_router;
    use sqlx::PgPool;

    #[sqlx::test]
    async fn routers_cannot_flood_the_log(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let mut tx = db.begin().await.unwrap();
        for actor in ["", "ann"] {
            for _ in 0..MAX_OF_ROUTER + 5 {
                let kind = EventKind::ConfigFailed;
                let noise = record(&mut tx, About::Device(device), kind, actor, "a\0\nb");
                noise.await.unwrap();
            }
        }
        let kind = EventKind::Restarted;
        let other = record(&mut tx, About::Device(device), kind, "", "");
        other.await.unwrap();
        tx.commit().await.unwrap();
        let count = async || -> i64 {
            let query = "SELECT count(*) FROM event";
            sqlx::query_scalar(query).fetch_one(&db).await.unwrap()
        };
        assert_eq!(count().await, 2 * MAX_OF_ROUTER + 5 + 1);
        let detail = "SELECT DISTINCT detail FROM event WHERE detail <> ''";
        let detail: String = sqlx::query_scalar(detail).fetch_one(&db).await.unwrap();
        assert_eq!(detail, "ab");

        // The oldest go first, and what routers did does not push out the rest.
        let many = "INSERT INTO event (org_id, kind, actor, name, detail)
            SELECT org_id, 'x', '', '', '' FROM device, generate_series(1, $1);";
        let many = sqlx::query(many).bind(MAX_EVENTS as i32);
        many.execute(&db).await.unwrap();
        clean_up(&app).await.unwrap();
        assert_eq!(count().await, MAX_EVENTS + MAX_OF_ROUTER + 5);
        let old = "UPDATE event SET at = now() - interval '2 years' WHERE actor = ''";
        sqlx::query(old).execute(&db).await.unwrap();
        clean_up(&app).await.unwrap();
        assert_eq!(count().await, MAX_OF_ROUTER + 5);
    }
}
