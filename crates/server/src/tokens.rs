//! What new routers join a site with. An admin still approves each one.
//!
//! One without a name is for a router that someone sets up right now. The others
//! have a name and are for many, such as in the image that they are installed with.

use crate::auth::{self, Access, SiteId};
use crate::events::{self, About};
use crate::http::{Body, Proto, Result, missing, refuse};
use crate::orgs::check_name;
use crate::{App, hex, random};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{AddTokenRequest, EnrollmentToken, EventKind, Token, Tokens};
use sqlx::PgConnection;

const MAX_DAYS: u32 = 366;
/// Of one org. Far more than anyone needs, but tenants share a server.
const MAX_TOKENS: i64 = 100;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/sites/{id}/token", post(add))
        .route("/api/tokens", get(list))
        .route("/api/tokens/{id}", delete(remove))
}

/// `/etc/config/openwrt-mgmt` of a router that joins with this token. The rest is
/// as in the package.
fn config(url: &str, token: &str) -> String {
    format!(
        "config agent 'agent'
\toption enabled '1'
\toption url '{url}'
\toption token '{token}'
\toption ca '/etc/ssl/certs/ca-certificates.crt'
"
    )
}

async fn add(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(site): SiteId,
    Body(request): Body<AddTokenRequest>,
) -> Result<Proto<EnrollmentToken>> {
    let name = match request.name.trim() {
        "" if request.days > 0 || request.max_routers > 0 => {
            return Err(refuse("A token for more than an hour needs a name"));
        }
        "" => "",
        name => check_name(name)?,
    };
    if !name.is_empty() && !(1..=MAX_DAYS).contains(&request.days) {
        return Err(refuse("A token is good for 1 to 366 days"));
    }
    let max_routers = match i32::try_from(request.max_routers) {
        Ok(0) => None,
        Ok(max) => Some(max),
        Err(_) => return Err(refuse("That are too many routers")),
    };
    let token = hex(&random::<20>());
    sqlx::query("DELETE FROM enrollment_token WHERE expires_at < now()")
        .execute(&app.0.db)
        .await?;
    let mut tx = app.0.db.begin().await?;
    let added = sqlx::query(
        "INSERT INTO enrollment_token (sha256, org_id, site_id, expires_at, name, created_by, max_routers)
         SELECT $1, org_id, id, now() + CASE WHEN $3 = '' THEN interval '1 hour'
             ELSE make_interval(days => $4) END, $3, $5, $6
         FROM site WHERE id = $2 AND ($3 = '' OR $7 >
             (SELECT count(*) FROM enrollment_token t WHERE t.org_id = site.org_id AND t.name <> ''))",
    )
    .bind(auth::hash(&token))
    .bind(site)
    .bind(name)
    .bind(request.days as i32)
    .bind(&access.actor.name)
    .bind(max_routers)
    .bind(MAX_TOKENS)
    .execute(&mut *tx)
    .await?;
    if added.rows_affected() == 0 {
        // They would count those of other sites.
        if access.sites().is_some() {
            return Err(refuse(
                "There cannot be another token now. Ask an admin of the organization.",
            ));
        }
        return Err(refuse(
            "An organization can have 100 tokens. Revoke one that is not needed anymore.",
        ));
    }
    let kind = EventKind::TokenAdded;
    events::record(&mut tx, About::Site(site), kind, &access.actor.name, name).await?;
    tx.commit().await?;
    let host = app.0.origin.trim_start_matches("https://");
    let url = format!("wss://{host}/agent");
    Ok(Proto(EnrollmentToken {
        config: config(&url, &token),
        token,
        url,
    }))
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    site_id: i64,
    name: String,
    created_by: String,
    created_at: i64,
    expires_at: i64,
    max_routers: Option<i32>,
    routers: i32,
}

async fn list(
    State(app): State<App>,
    Extension(access): Extension<Access>,
) -> Result<Proto<Tokens>> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, site_id, name, created_by, extract(epoch FROM created_at)::bigint AS created_at,
         extract(epoch FROM expires_at)::bigint AS expires_at, max_routers, routers
         FROM enrollment_token WHERE org_id = $1 AND expires_at > now()
         AND ($2::bigint[] IS NULL OR site_id = ANY ($2)) ORDER BY id DESC",
    )
    .bind(access.org)
    .bind(access.sites())
    .fetch_all(&app.0.db)
    .await?;
    let token = |row: Row| Token {
        id: row.id,
        site_id: row.site_id,
        name: row.name,
        created_by: row.created_by,
        created_at: row.created_at,
        expires_at: row.expires_at,
        max_routers: row.max_routers.unwrap_or_default() as u32,
        routers: row.routers as u32,
    };
    Ok(Proto(Tokens {
        tokens: rows.into_iter().map(token).collect(),
    }))
}

/// Routers that joined with it stay.
async fn remove(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let removed: Option<(i64, String)> = sqlx::query_as(
        "DELETE FROM enrollment_token WHERE id = $1 AND org_id = $2 RETURNING site_id, name",
    )
    .bind(id)
    .bind(access.org)
    .fetch_optional(&mut *tx)
    .await?;
    let (site, name) = removed.ok_or_else(|| missing("token"))?;
    // Nothing is removed without the commit below.
    access.check(Some(site), true, "token")?;
    let kind = EventKind::TokenRemoved;
    events::record(&mut tx, About::Site(site), kind, &access.actor.name, &name).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes a router. It cannot use its token again, or it would be back at once.
/// One that was made for a single router has to go, as someone else may have it.
pub async fn remove_router(db: &mut PgConnection, id: i64) -> sqlx::Result<()> {
    sqlx::query(
        "WITH removed AS (DELETE FROM device WHERE id = $1 RETURNING enrollment_token, public_key),
         refused AS (INSERT INTO refused_key (token, public_key)
             SELECT sha256, public_key FROM removed JOIN enrollment_token ON sha256 = enrollment_token
             WHERE name <> '' ON CONFLICT DO NOTHING)
         DELETE FROM enrollment_token WHERE name = ''
             AND sha256 IN (SELECT enrollment_token FROM removed)",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_routers_have_the_config_of_the_package() {
        let package = include_str!("../../../openwrt/files/etc/config/openwrt-mgmt");
        let prepared = config("wss://mgmt.example.com/agent", "")
            .replace("option enabled '1'", "option enabled '0'");
        assert_eq!(prepared, package);
    }
}
