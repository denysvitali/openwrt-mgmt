//! Organizations, who belongs to them, and their API keys.

use crate::App;
use crate::auth::{self, Actor, Operator, OrgAdmin};
use crate::events::{self, About};
use crate::google::lock_accounts;
use crate::http::{Body, Proto, Result, missing, refuse};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{
    ApiKey, ApiKeys, CreateApiKeyRequest, CreatedApiKey, EventKind, Invitation, Member, Members,
    RemoveMemberRequest, Role, SaveMemberRequest, SaveOrgRequest,
};

// Far more than anyone needs, but tenants share a server.
const MAX_INVITATIONS: i64 = 200;
const MAX_KEYS: i64 = 100;

/// About no org in particular.
pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/orgs", post(add_org))
        .route("/api/orgs/{id}", put(rename_org).delete(remove_org))
        .route(
            "/api/session/invitations/{id}",
            post(accept).delete(decline),
        )
}

/// About the org of the request.
pub fn org_routes() -> Router<App> {
    Router::new()
        .route("/api/members", get(members).put(save_member))
        .route("/api/members/{id}", delete(remove_member))
        .route("/api/invitations/{id}", delete(remove_invitation))
        .route("/api/keys", get(keys).post(add_key))
        .route("/api/keys/{id}", delete(remove_key))
}

pub fn check_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(refuse("A name has 1 to 64 characters"));
    }
    Ok(name)
}

async fn add_org(
    State(app): State<App>,
    _: Operator,
    Extension(actor): Extension<Actor>,
    Body(request): Body<SaveOrgRequest>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let org = sqlx::query_scalar("INSERT INTO org (name) VALUES ($1) RETURNING id")
        .bind(check_name(&request.name)?)
        .fetch_one(&mut *tx)
        .await?;
    events::record(
        &mut tx,
        About::Org(org),
        EventKind::OrgAdded,
        &actor.name,
        "",
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rename_org(
    State(app): State<App>,
    _: Operator,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    Body(request): Body<SaveOrgRequest>,
) -> Result<StatusCode> {
    let name = check_name(&request.name)?;
    let mut tx = app.0.db.begin().await?;
    let renamed = sqlx::query("UPDATE org SET name = $2 WHERE id = $1")
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    if renamed.rows_affected() == 0 {
        return Err(missing("organization"));
    }
    let kind = EventKind::OrgRenamed;
    events::record(&mut tx, About::Org(id), kind, &actor.name, name).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_org(
    State(app): State<App>,
    _: Operator,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    let removed = sqlx::query(
        "DELETE FROM org WHERE id = $1 AND NOT EXISTS (SELECT FROM site WHERE org_id = $1)
         AND EXISTS (SELECT FROM org WHERE id <> $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if removed.rows_affected() == 0 {
        return Err(refuse(
            "Remove its sites first. The last organization has to stay.",
        ));
    }
    forget_strangers(&app, &mut tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Removes accounts without any org, which also logs them out. Admins of the
/// server do not need one.
async fn forget_strangers(app: &App, db: &mut sqlx::PgConnection) -> Result<()> {
    sqlx::query(
        "DELETE FROM account WHERE (email IS NULL OR email <> ALL($1))
         AND NOT EXISTS (SELECT FROM member WHERE account_id = account.id)",
    )
    .bind(&app.0.admin_emails)
    .execute(db)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct MemberRow {
    id: i64,
    email: Option<String>,
    name: String,
    role: String,
    last_login: Option<i64>,
}

async fn members(State(app): State<App>, OrgAdmin(access): OrgAdmin) -> Result<Proto<Members>> {
    let rows: Vec<MemberRow> = sqlx::query_as(
        "SELECT id, email, name, role, extract(epoch FROM last_login)::bigint AS last_login
         FROM member JOIN account ON id = account_id WHERE org_id = $1 ORDER BY email",
    )
    .bind(access.org)
    .fetch_all(&app.0.db)
    .await?;
    let member = |row: MemberRow| Member {
        id: row.id,
        email: row.email.unwrap_or_default(),
        name: row.name,
        role: auth::parse_role(&row.role).into(),
        last_login: row.last_login,
    };
    let invitations: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT id, email, role FROM invitation WHERE org_id = $1 ORDER BY email")
            .bind(access.org)
            .fetch_all(&app.0.db)
            .await?;
    // Nothing about the person, whom the org may not know at all.
    let invitation = |(id, email, role): (i64, String, String)| Invitation {
        id,
        email,
        role: auth::parse_role(&role).into(),
        ..Default::default()
    };
    Ok(Proto(Members {
        members: rows.into_iter().map(member).collect(),
        invitations: invitations.into_iter().map(invitation).collect(),
    }))
}

/// Lets an address in, or changes its role.
async fn save_member(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Body(request): Body<SaveMemberRequest>,
) -> Result<StatusCode> {
    let email = request.email.trim().to_lowercase();
    let valid = email.len() <= 254
        && email.split_once('@').is_some_and(|(user, domain)| {
            !user.is_empty() && domain.contains('.') && !domain.contains('@')
        })
        && !email.contains(|c: char| c.is_whitespace() || c.is_control());
    if !valid {
        return Err(refuse("This is not an email address"));
    }
    let role = auth::role_name(request.role()).ok_or_else(|| refuse("Choose a role"))?;
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    let changed = sqlx::query(
        "UPDATE member SET role = $3 FROM account
         WHERE org_id = $1 AND account_id = id AND email = $2",
    )
    .bind(access.org)
    .bind(&email)
    .bind(role)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() == 0 {
        let invited = sqlx::query(
            "INSERT INTO invitation (org_id, email, role) SELECT $1, $2, $3
             WHERE (SELECT count(*) FROM invitation WHERE org_id = $1) < $4
             ON CONFLICT (org_id, email) DO UPDATE SET role = $3",
        )
        .bind(access.org)
        .bind(&email)
        .bind(role)
        .bind(MAX_INVITATIONS)
        .execute(&mut *tx)
        .await?;
        if invited.rows_affected() == 0 {
            return Err(refuse("There are too many open invitations"));
        }
    }
    let (about, kind) = (About::Org(access.org), EventKind::MemberSaved);
    let what = format!("{email} as {role}");
    events::record(&mut tx, about, kind, &access.actor.name, &what).await?;
    keep_an_admin(&mut tx, &access).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_invitation(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let query = "DELETE FROM invitation WHERE id = $1 AND org_id = $2 RETURNING email";
    let removed: Option<String> = sqlx::query_scalar(query)
        .bind(id)
        .bind(access.org)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(email) = removed {
        let (about, kind) = (About::Org(access.org), EventKind::InvitationRemoved);
        events::record(&mut tx, about, kind, &access.actor.name, &email).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn accept(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    answer(&app, &actor, id, true).await
}

async fn decline(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    answer(&app, &actor, id, false).await
}

async fn answer(app: &App, actor: &Actor, id: i64, join: bool) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    // The same condition as for showing it.
    let used: Option<(i64, String)> = sqlx::query_as(
        "DELETE FROM invitation USING account WHERE invitation.id = $1 AND account.id = $2
         AND account.email = invitation.email AND last_login > created_at
         RETURNING org_id, role",
    )
    .bind(id)
    .bind(actor.account)
    .fetch_optional(&mut *tx)
    .await?;
    let (org, role) = used.ok_or_else(|| missing("invitation"))?;
    if join {
        sqlx::query(
            "INSERT INTO member (org_id, account_id, role) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(org)
        .bind(actor.account)
        .bind(role)
        .execute(&mut *tx)
        .await?;
    }
    let kind = match join {
        true => EventKind::MemberJoined,
        false => EventKind::InvitationDeclined,
    };
    events::record(&mut tx, About::Org(org), kind, &actor.name, "").await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Path(id): Path<i64>,
    Body(request): Body<RemoveMemberRequest>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    let removed: Option<String> = sqlx::query_scalar(
        "DELETE FROM member USING account WHERE org_id = $1 AND account_id = $2 AND id = $2
         RETURNING coalesce(email, name)",
    )
    .bind(access.org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(who) = removed {
        let (about, kind) = (About::Org(access.org), EventKind::MemberRemoved);
        events::record(&mut tx, about, kind, &access.actor.name, &who).await?;
        if request.remove_keys {
            let query = "DELETE FROM api_key WHERE org_id = $1 AND account_id = $2 RETURNING name";
            let keys: Vec<String> = sqlx::query_scalar(query)
                .bind(access.org)
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
            for name in keys {
                let (about, kind) = (About::Org(access.org), EventKind::KeyRemoved);
                events::record(&mut tx, about, kind, &access.actor.name, &name).await?;
            }
        }
    }
    keep_an_admin(&mut tx, &access).await?;
    forget_strangers(&app, &mut tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Admins of the server can still get in if there is none, others could not.
async fn keep_an_admin(db: &mut sqlx::PgConnection, access: &auth::Access) -> Result<()> {
    let left: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM member WHERE org_id = $1 AND role = 'admin')",
    )
    .bind(access.org)
    .fetch_one(db)
    .await?;
    if !left && !access.actor.operator {
        return Err(refuse("The organization needs at least one admin"));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: i64,
    name: String,
    role: String,
    created_by: String,
    created_at: i64,
    expires_at: Option<i64>,
    last_used: Option<i64>,
    member: Option<i64>,
}

async fn keys(State(app): State<App>, OrgAdmin(access): OrgAdmin) -> Result<Proto<ApiKeys>> {
    let rows: Vec<KeyRow> = sqlx::query_as(
        "SELECT id, name, role, created_by, extract(epoch FROM created_at)::bigint AS created_at,
         extract(epoch FROM expires_at)::bigint AS expires_at,
         extract(epoch FROM last_used)::bigint AS last_used,
         (SELECT account_id FROM member WHERE org_id = $1 AND account_id = api_key.account_id) AS member
         FROM api_key WHERE org_id = $1 ORDER BY name, id",
    )
    .bind(access.org)
    .fetch_all(&app.0.db)
    .await?;
    let key = |row: KeyRow| ApiKey {
        id: row.id,
        name: row.name,
        role: auth::parse_role(&row.role).into(),
        created_by: row.created_by,
        created_at: row.created_at,
        expires_at: row.expires_at,
        last_used: row.last_used,
        member: row.member,
    };
    Ok(Proto(ApiKeys {
        keys: rows.into_iter().map(key).collect(),
    }))
}

async fn add_key(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Body(request): Body<CreateApiKeyRequest>,
) -> Result<Proto<CreatedApiKey>> {
    let name = check_name(&request.name)?;
    let role = match request.role() {
        Role::Viewer => "viewer",
        Role::Editor => "editor",
        _ => return Err(refuse("An API key can view or edit")),
    };
    if request.expires_in_days > 3650 {
        return Err(refuse("A key expires within ten years, or never"));
    }
    let key = auth::new_key();
    let mut tx = app.0.db.begin().await?;
    let added = sqlx::query(
        "INSERT INTO api_key (org_id, sha256, name, role, created_by, expires_at, account_id)
         SELECT $1, $2, $3, $4, $5, now() + make_interval(days => nullif($6, 0)), $8
         WHERE (SELECT count(*) FROM api_key WHERE org_id = $1) < $7",
    )
    .bind(access.org)
    .bind(auth::hash(&key))
    .bind(name)
    .bind(role)
    .bind(&access.actor.name)
    .bind(request.expires_in_days as i32)
    .bind(MAX_KEYS)
    .bind(access.actor.account)
    .execute(&mut *tx)
    .await?;
    if added.rows_affected() == 0 {
        return Err(refuse("There are too many API keys, remove one first"));
    }
    let (about, kind) = (About::Org(access.org), EventKind::KeyAdded);
    let what = format!("{name} as {role}");
    events::record(&mut tx, about, kind, &access.actor.name, &what).await?;
    tx.commit().await?;
    Ok(Proto(CreatedApiKey { key }))
}

async fn remove_key(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let query = "DELETE FROM api_key WHERE id = $1 AND org_id = $2 RETURNING name";
    let removed: Option<String> = sqlx::query_scalar(query)
        .bind(id)
        .bind(access.org)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(name) = removed {
        let (about, kind) = (About::Org(access.org), EventKind::KeyRemoved);
        events::record(&mut tx, about, kind, &access.actor.name, &name).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
