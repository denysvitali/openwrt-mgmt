//! Organizations, who belongs to them, and their API keys.

use crate::App;
use crate::auth::{self, Operator, OrgAdmin};
use crate::http::{Body, Proto, Result, missing, refuse};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use openwrt_mgmt_proto::portal::{
    ApiKey, ApiKeys, CreateApiKeyRequest, CreatedApiKey, Member, Members, Role, SaveMemberRequest,
    SaveOrgRequest,
};

/// For people who may manage all orgs.
pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/orgs", post(add_org))
        .route("/api/orgs/{id}", put(rename_org).delete(remove_org))
}

/// About the org of the request.
pub fn org_routes() -> Router<App> {
    Router::new()
        .route("/api/members", get(members).put(save_member))
        .route("/api/members/{id}", delete(remove_member))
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
    Body(request): Body<SaveOrgRequest>,
) -> Result<StatusCode> {
    sqlx::query("INSERT INTO org (name) VALUES ($1)")
        .bind(check_name(&request.name)?)
        .execute(&app.0.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rename_org(
    State(app): State<App>,
    _: Operator,
    Path(id): Path<i64>,
    Body(request): Body<SaveOrgRequest>,
) -> Result<StatusCode> {
    let renamed = sqlx::query("UPDATE org SET name = $2 WHERE id = $1")
        .bind(id)
        .bind(check_name(&request.name)?)
        .execute(&app.0.db)
        .await?;
    match renamed.rows_affected() {
        0 => Err(missing("organization")),
        _ => Ok(StatusCode::NO_CONTENT),
    }
}

async fn remove_org(
    State(app): State<App>,
    _: Operator,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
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
        "DELETE FROM account WHERE email <> ALL($1)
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
    email: String,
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
        email: row.email,
        name: row.name,
        role: auth::parse_role(&row.role).into(),
        last_login: row.last_login,
    };
    Ok(Proto(Members {
        members: rows.into_iter().map(member).collect(),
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
    lock_members(&mut tx, access.org).await?;
    sqlx::query(
        "WITH account AS (INSERT INTO account (email) VALUES ($2)
             ON CONFLICT (email) DO UPDATE SET email = $2 RETURNING id)
         INSERT INTO member (org_id, account_id, role) SELECT $1, id, $3 FROM account
         ON CONFLICT (org_id, account_id) DO UPDATE SET role = $3",
    )
    .bind(access.org)
    .bind(&email)
    .bind(role)
    .execute(&mut *tx)
    .await?;
    keep_an_admin(&mut tx, &access).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    lock_members(&mut tx, access.org).await?;
    sqlx::query("DELETE FROM member WHERE org_id = $1 AND account_id = $2")
        .bind(access.org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    keep_an_admin(&mut tx, &access).await?;
    forget_strangers(&app, &mut tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Two admins could otherwise remove each other at the same time.
async fn lock_members(db: &mut sqlx::PgConnection, org: i64) -> Result<()> {
    sqlx::query("SELECT id FROM org WHERE id = $1 FOR UPDATE")
        .bind(org)
        .execute(db)
        .await?;
    Ok(())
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
}

async fn keys(State(app): State<App>, OrgAdmin(access): OrgAdmin) -> Result<Proto<ApiKeys>> {
    let rows: Vec<KeyRow> = sqlx::query_as(
        "SELECT id, name, role, created_by, extract(epoch FROM created_at)::bigint AS created_at,
         extract(epoch FROM expires_at)::bigint AS expires_at,
         extract(epoch FROM last_used)::bigint AS last_used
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
        role @ (Role::Viewer | Role::Editor) => auth::role_name(role),
        _ => return Err(refuse("An API key can view or edit")),
    };
    if request.expires_in_days > 3650 {
        return Err(refuse("A key expires within ten years, or never"));
    }
    let key = auth::new_key();
    sqlx::query(
        "INSERT INTO api_key (org_id, sha256, name, role, created_by, expires_at)
         VALUES ($1, $2, $3, $4, $5, now() + make_interval(days => nullif($6, 0)))",
    )
    .bind(access.org)
    .bind(auth::hash(&key))
    .bind(name)
    .bind(role)
    .bind(&access.actor.name)
    .bind(request.expires_in_days as i32)
    .execute(&app.0.db)
    .await?;
    Ok(Proto(CreatedApiKey { key }))
}

async fn remove_key(
    State(app): State<App>,
    OrgAdmin(access): OrgAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    sqlx::query("DELETE FROM api_key WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(access.org)
        .execute(&app.0.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
