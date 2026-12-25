//! Organizations, who belongs to them, and their API keys.

use crate::App;
use crate::auth::{self, Actor, Operator, OrgAdmin};
use crate::events::{self, About};
use crate::http::{Body, Proto, Result, missing, refuse};
use crate::oidc::lock_accounts;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{
    ApiKey, ApiKeys, CreateApiKeyRequest, CreatedApiKey, EventKind, Invitation, Member, Members,
    RemoveMemberRequest, Role, SaveMemberRequest, SaveOrgRequest, SiteRole,
};
use sqlx::AssertSqlSafe;
use std::collections::HashMap;

// Far more than anyone needs, but tenants share a server.
const MAX_INVITATIONS: i64 = 200;
const MAX_KEYS: i64 = 100;
/// The role of an invitation to only some sites.
const SITES: &str = "sites";
/// Whether an `account` may see something of the org $1.
const BELONGS: &str = "(EXISTS (SELECT FROM member WHERE org_id = $1 AND account_id = account.id)
    OR EXISTS (SELECT FROM site_member JOIN site ON site.id = site_id
        WHERE org_id = $1 AND account_id = account.id))";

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
         AND NOT EXISTS (SELECT FROM member WHERE account_id = account.id)
         AND NOT EXISTS (SELECT FROM site_member WHERE account_id = account.id)",
    )
    .bind(&app.0.admin_emails)
    .execute(db)
    .await?;
    Ok(())
}

/// Has to come before a site is removed. Those who may only see this one lose their access,
/// and so do invitations to it. Nobody else notices.
pub async fn leave_site(
    app: &App,
    tx: &mut sqlx::PgConnection,
    site: i64,
    actor: &str,
) -> Result<()> {
    lock_accounts(tx).await?;
    let gone: Vec<(EventKind, String)> = {
        let people = sqlx::query_scalar(
            "DELETE FROM site_member mine USING account WHERE site_id = $1 AND account.id = account_id
             RETURNING CASE WHEN NOT EXISTS (SELECT FROM site_member other
                 JOIN site ON site.id = other.site_id WHERE other.account_id = mine.account_id
                 AND other.site_id <> $1 AND org_id = (SELECT org_id FROM site WHERE id = $1))
             THEN coalesce(email, name) END",
        );
        let people: Vec<Option<String>> = people.bind(site).fetch_all(&mut *tx).await?;
        let invited = sqlx::query_scalar(
            "DELETE FROM invitation USING site_invitation mine
             WHERE invitation_id = id AND site_id = $1 AND invitation.role = $2
             AND NOT EXISTS (SELECT FROM site_invitation other
                 WHERE other.invitation_id = id AND other.site_id <> $1) RETURNING email",
        );
        let invited: Vec<String> = invited.bind(site).bind(SITES).fetch_all(&mut *tx).await?;
        let people = people.into_iter().flatten();
        let people = people.map(|who| (EventKind::MemberRemoved, who));
        let invited = (invited.into_iter()).map(|who| (EventKind::InvitationRemoved, who));
        people.chain(invited).collect()
    };
    let org = "SELECT org_id FROM site WHERE id = $1";
    let org: i64 = sqlx::query_scalar(org)
        .bind(site)
        .fetch_one(&mut *tx)
        .await?;
    for (kind, who) in gone {
        events::record(tx, About::Org(org), kind, actor, &who).await?;
    }
    forget_strangers(app, tx).await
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
    let rows: Vec<MemberRow> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT id, email, name, coalesce(role, '') AS role,
         extract(epoch FROM last_login)::bigint AS last_login
         FROM account LEFT JOIN member ON id = account_id AND org_id = $1
         WHERE {BELONGS} ORDER BY email"
    )))
    .bind(access.org)
    .fetch_all(&app.0.db)
    .await?;
    let mut of_people = roles_at_sites(
        &app,
        access.org,
        "SELECT account_id, site_id, site_member.role FROM site_member
         JOIN site ON site.id = site_id WHERE org_id = $1 ORDER BY site.name",
    )
    .await?;
    let mut of_invitations = roles_at_sites(
        &app,
        access.org,
        "SELECT invitation_id, site_id, i.role FROM site_invitation i
         JOIN site ON site.id = site_id JOIN invitation ON invitation.id = invitation_id
         WHERE site.org_id = $1 AND invitation.role = 'sites' ORDER BY site.name",
    )
    .await?;
    let member = |row: MemberRow| Member {
        id: row.id,
        sites: of_people.remove(&row.id).unwrap_or_default(),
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
        sites: of_invitations.remove(&id).unwrap_or_default(),
        ..Default::default()
    };
    Ok(Proto(Members {
        members: rows.into_iter().map(member).collect(),
        invitations: invitations.into_iter().map(invitation).collect(),
    }))
}

/// By the id of what the query says first.
async fn roles_at_sites(
    app: &App,
    org: i64,
    query: &'static str,
) -> Result<HashMap<i64, Vec<SiteRole>>> {
    let rows: Vec<(i64, i64, String)> =
        sqlx::query_as(query).bind(org).fetch_all(&app.0.db).await?;
    let mut found: HashMap<i64, Vec<SiteRole>> = HashMap::new();
    for (id, site, role) in rows {
        let role = auth::site_roles([(site, auth::parse_role(&role))]);
        found.entry(id).or_default().extend(role);
    }
    Ok(found)
}

/// The access someone gets.
enum Grant {
    Org(&'static str),
    Sites {
        ids: Vec<i64>,
        roles: Vec<&'static str>,
    },
}

/// Also returns it in words.
async fn check_grant(
    db: &mut sqlx::PgConnection,
    org: i64,
    request: &SaveMemberRequest,
) -> Result<(Grant, String)> {
    let role = auth::role_name(request.role());
    if let (Some(role), true) = (role, request.sites.is_empty()) {
        return Ok((Grant::Org(role), role.into()));
    }
    if role.is_some() {
        return Err(refuse(
            "Choose a role for the whole organization or for sites, not both",
        ));
    }
    if request.sites.is_empty() {
        return Err(refuse("Choose a role"));
    }
    let query = "SELECT id, name FROM site WHERE org_id = $1";
    let known: Vec<(i64, String)> = sqlx::query_as(query).bind(org).fetch_all(db).await?;
    let known: HashMap<i64, String> = known.into_iter().collect();
    let (mut ids, mut roles, mut text) = (Vec::new(), Vec::new(), String::new());
    for (i, site) in request.sites.iter().enumerate() {
        let name = known.get(&site.site_id).ok_or_else(|| missing("site"))?;
        let role = match site.role() {
            Role::Viewer => "viewer",
            Role::Editor => "editor",
            _ => return Err(refuse("People can view or edit a site")),
        };
        if ids.contains(&site.site_id) {
            return Err(refuse("A site is listed twice"));
        }
        ids.push(site.site_id);
        roles.push(role);
        // Events are short.
        let more = request.sites.len() - i;
        if i < 2 {
            let and = if i == 0 { "" } else { ", " };
            text += &format!("{and}{role} of {name}");
        } else if i == 2 {
            text += &format!(" and {more} more");
        }
    }
    Ok((Grant::Sites { ids, roles }, text))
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
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    let (grant, text) = check_grant(&mut tx, access.org, &request).await?;
    let account = format!("SELECT id FROM account WHERE email = $2 AND {BELONGS}");
    let account: Option<i64> = sqlx::query_scalar(AssertSqlSafe(account))
        .bind(access.org)
        .bind(&email)
        .fetch_optional(&mut *tx)
        .await?;
    match account {
        Some(account) => {
            change_member(&mut tx, access.org, account, &grant).await?;
            // From a server that did not know them. It would bring that role back.
            sqlx::query("DELETE FROM invitation WHERE org_id = $1 AND email = $2")
                .bind(access.org)
                .bind(&email)
                .execute(&mut *tx)
                .await?;
        }
        None => invite(&mut tx, access.org, &email, &grant).await?,
    }
    let (about, kind) = (About::Org(access.org), EventKind::MemberSaved);
    let what = format!("{email} as {text}");
    events::record(&mut tx, about, kind, &access.actor.name, &what).await?;
    if let Some(account) = account.filter(|_| request.remove_keys) {
        remove_keys_of(&mut tx, &access, account).await?;
    }
    keep_an_admin(&mut tx, &access).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn change_member(
    db: &mut sqlx::PgConnection,
    org: i64,
    account: i64,
    grant: &Grant,
) -> Result<()> {
    match grant {
        Grant::Org(role) => {
            // This also takes away what they had at single sites.
            sqlx::query(
                "INSERT INTO member (org_id, account_id, role) VALUES ($1, $2, $3)
                 ON CONFLICT (org_id, account_id) DO UPDATE SET role = $3",
            )
            .bind(org)
            .bind(account)
            .bind(role)
            .execute(db)
            .await?;
        }
        Grant::Sites { ids, roles } => {
            take_access(db, org, account).await?;
            sqlx::query(
                "INSERT INTO site_member (account_id, site_id, role)
                 SELECT $1, * FROM unnest($2::bigint[], $3::text[])",
            )
            .bind(account)
            .bind(ids)
            .bind(roles)
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

/// All of it, to the org and to its sites.
async fn take_access(db: &mut sqlx::PgConnection, org: i64, account: i64) -> Result<()> {
    for query in [
        "DELETE FROM member WHERE org_id = $1 AND account_id = $2",
        "DELETE FROM site_member USING site
         WHERE site.id = site_id AND org_id = $1 AND account_id = $2",
    ] {
        let query = sqlx::query(query).bind(org).bind(account);
        query.execute(&mut *db).await?;
    }
    Ok(())
}

async fn invite(db: &mut sqlx::PgConnection, org: i64, email: &str, grant: &Grant) -> Result<()> {
    let role = match grant {
        Grant::Org(role) => role,
        Grant::Sites { .. } => SITES,
    };
    let invited: Option<i64> = sqlx::query_scalar(
        "INSERT INTO invitation (org_id, email, role) SELECT $1, $2, $3
         WHERE (SELECT count(*) FROM invitation WHERE org_id = $1) < $4
         ON CONFLICT (org_id, email) DO UPDATE SET role = $3 RETURNING id",
    )
    .bind(org)
    .bind(email)
    .bind(role)
    .bind(MAX_INVITATIONS)
    .fetch_optional(&mut *db)
    .await?;
    let invited = invited.ok_or_else(|| refuse("There are too many open invitations"))?;
    sqlx::query("DELETE FROM site_invitation WHERE invitation_id = $1")
        .bind(invited)
        .execute(&mut *db)
        .await?;
    if let Grant::Sites { ids, roles } = grant {
        sqlx::query(
            "INSERT INTO site_invitation (invitation_id, site_id, role)
             SELECT $1, * FROM unnest($2::bigint[], $3::text[])",
        )
        .bind(invited)
        .bind(ids)
        .bind(roles)
        .execute(db)
        .await?;
    }
    Ok(())
}

/// Uses up an invitation. Returns the org, or nothing if the sites it was for are gone.
pub async fn join(db: &mut sqlx::PgConnection, id: i64, account: i64) -> Result<Option<i64>> {
    let query = "SELECT org_id, role FROM invitation WHERE id = $1";
    let (org, role): (i64, String) = sqlx::query_as(query).bind(id).fetch_one(&mut *db).await?;
    let joined = if role == SITES {
        let query = "SELECT site_id, role FROM site_invitation WHERE invitation_id = $1";
        let sites: Vec<(i64, String)> = sqlx::query_as(query).bind(id).fetch_all(&mut *db).await?;
        for (site, role) in &sites {
            // Whoever sees all of the org already keeps that.
            sqlx::query(
                "INSERT INTO site_member (account_id, site_id, role) SELECT $1, $2, $3
                 WHERE NOT EXISTS (SELECT FROM member WHERE org_id = $4 AND account_id = $1)
                 ON CONFLICT (account_id, site_id) DO UPDATE SET role = $3",
            )
            .bind(account)
            .bind(site)
            .bind(role)
            .bind(org)
            .execute(&mut *db)
            .await?;
        }
        !sites.is_empty()
    } else {
        sqlx::query(
            "INSERT INTO member (org_id, account_id, role) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(org)
        .bind(account)
        .bind(role)
        .execute(&mut *db)
        .await?;
        true
    };
    sqlx::query("DELETE FROM invitation WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(joined.then_some(org))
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

async fn answer(app: &App, actor: &Actor, id: i64, accepted: bool) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    lock_accounts(&mut tx).await?;
    // The same condition as for showing it.
    let theirs: Option<(i64, i64)> = sqlx::query_as(
        "SELECT org_id, account.id FROM invitation JOIN account ON account.email = invitation.email
         WHERE invitation.id = $1 AND account.id = $2 AND last_login > created_at",
    )
    .bind(id)
    .bind(actor.account)
    .fetch_optional(&mut *tx)
    .await?;
    let (org, account) = theirs.ok_or_else(|| missing("invitation"))?;
    let kind = if accepted {
        join(&mut tx, id, account)
            .await?
            .ok_or_else(|| missing("invitation"))?;
        EventKind::MemberJoined
    } else {
        sqlx::query("DELETE FROM invitation WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        EventKind::InvitationDeclined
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
    let known = format!("SELECT coalesce(email, name) FROM account WHERE id = $2 AND {BELONGS}");
    let removed: Option<String> = sqlx::query_scalar(AssertSqlSafe(known))
        .bind(access.org)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(who) = removed {
        take_access(&mut tx, access.org, id).await?;
        // Or the next login would use it.
        sqlx::query(
            "DELETE FROM invitation USING account WHERE account.id = $2
             AND invitation.org_id = $1 AND invitation.email = account.email",
        )
        .bind(access.org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let (about, kind) = (About::Org(access.org), EventKind::MemberRemoved);
        events::record(&mut tx, about, kind, &access.actor.name, &who).await?;
        if request.remove_keys {
            remove_keys_of(&mut tx, &access, id).await?;
        }
    }
    keep_an_admin(&mut tx, &access).await?;
    forget_strangers(&app, &mut tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The API keys that someone created.
async fn remove_keys_of(
    db: &mut sqlx::PgConnection,
    access: &auth::Access,
    account: i64,
) -> Result<()> {
    let query = "DELETE FROM api_key WHERE org_id = $1 AND account_id = $2 RETURNING name";
    let keys: Vec<String> = sqlx::query_scalar(query)
        .bind(access.org)
        .bind(account)
        .fetch_all(&mut *db)
        .await?;
    for name in keys {
        let (about, kind) = (About::Org(access.org), EventKind::KeyRemoved);
        events::record(db, about, kind, &access.actor.name, &name).await?;
    }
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
    member: Option<i64>,
}

async fn keys(State(app): State<App>, OrgAdmin(access): OrgAdmin) -> Result<Proto<ApiKeys>> {
    let rows: Vec<KeyRow> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT id, name, role, created_by, extract(epoch FROM created_at)::bigint AS created_at,
         extract(epoch FROM expires_at)::bigint AS expires_at,
         extract(epoch FROM last_used)::bigint AS last_used,
         (SELECT id FROM account WHERE id = api_key.account_id AND {BELONGS}) AS member
         FROM api_key WHERE org_id = $1 ORDER BY name, id"
    )))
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
