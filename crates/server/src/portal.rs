//! The portal's files and the API behind it.

use crate::auth::{self, Access, DeviceId};
use crate::device::Event;
use crate::events::{self, About};
use crate::fleet;
use crate::glance::{self, Glance};
use crate::http::{self, Body, Error, Proto, Result, refuse};
use crate::{
    App, awaited, blueprint, cables, channel_plan, channels, clients, config, connections, daily,
    exposure, firmware, hex, metrics, oidc, orgs, outages, place, rollout, silent, switches,
    tokens, updates, webhook, window,
};
use axum::Extension;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use openwrt_mgmt_proto::portal::{
    AddSiteRequest, AgentUpdate, ArchivedDevice, Blueprint, Device, EventKind, Overview, Site,
};
use ring::digest;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Of one org. Far more than anyone needs, but tenants share a server.
const MAX_SITES: i64 = 500;

/// Changes with the portal, so that an open one notices that it is an old one.
static BUILD: LazyLock<HeaderValue> = LazyLock::new(|| {
    let app = include_bytes!("../../../web/dist/app.js.gz");
    let hash = hex(&digest::digest(&digest::SHA256, app).as_ref()[..8]);
    HeaderValue::from_str(&hash).expect("hex")
});

/// Includes a file that `mise run web` builds.
macro_rules! asset {
    ($kind:literal, $name:literal) => {
        get(|| async {
            let content = include_bytes!(concat!("../../../web/dist/", $name, ".gz"));
            let headers = [
                (header::CONTENT_TYPE, $kind),
                // Every browser of the last 20 years takes it.
                (header::CONTENT_ENCODING, "gzip"),
            ];
            (headers, content.as_slice())
        })
    };
}

pub fn routes(app: App) -> Router<App> {
    Router::new()
        .route("/api/overview", get(overview))
        .route("/api/metrics", get(metrics::of_org))
        .route("/api/devices/{id}", delete(remove))
        .route("/api/devices/{id}/approve", post(approve))
        .route("/api/sites", post(add_site))
        .merge(blueprint::routes())
        .merge(channel_plan::routes())
        .merge(clients::routes())
        .merge(config::routes())
        .merge(connections::routes())
        .merge(daily::routes())
        .merge(events::routes())
        .merge(firmware::routes())
        .merge(orgs::org_routes())
        .merge(outages::routes())
        .merge(place::routes())
        .merge(switches::routes())
        .merge(tokens::routes())
        .merge(webhook::routes())
        .merge(window::routes())
        .layer(middleware::from_fn_with_state(
            app.clone(),
            auth::require_org,
        ))
        .merge(orgs::routes())
        .layer(middleware::from_fn_with_state(
            app.clone(),
            auth::require_login,
        ))
        .route("/api/session", get(auth::session))
        .route("/api/login", post(auth::login))
        .route("/api/login/oidc", get(oidc::start))
        .route("/api/login/oidc/callback", get(oidc::callback))
        // From when there was only Google.
        .route("/api/login/google", get(oidc::start))
        .route("/api/login/google/callback", get(oidc::callback))
        .route("/api/logout", post(auth::logout))
        .route("/", asset!("text/html; charset=utf-8", "index.html"))
        .route("/app.js", asset!("text/javascript", "app.js"))
        .route("/app.css", asset!("text/css", "app.css"))
        .route("/app.woff2", asset!("font/woff2", "app.woff2"))
        .route("/icon.svg", asset!("image/svg+xml", "icon.svg"))
        .route("/icon.png", asset!("image/png", "icon.png"))
        .route(
            "/manifest.webmanifest",
            asset!("application/manifest+json", "manifest.webmanifest"),
        )
        // The largest site needs about half of it. As JSON, it can take 50 times
        // as much memory.
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(middleware::from_fn_with_state(app, protect))
}

/// Refuses changes requested by other websites, and limits what a page may load.
async fn protect(State(app): State<App>, request: Request, next: Next) -> Response {
    let origin = request.headers().get(header::ORIGIN);
    let same = origin.is_some_and(|o| {
        o.as_bytes() == app.0.origin.as_bytes()
            || (app.0.internal_origin.as_ref()).is_some_and(|i| o.as_bytes() == i.as_bytes())
    });
    // Browsers do not add this header on behalf of another website.
    let has_key = request.headers().contains_key(header::AUTHORIZATION);
    if !request.method().is_safe() && !same && !has_key {
        return (StatusCode::FORBIDDEN, "Open the portal at its PUBLIC_URL").into_response();
    }
    let json = http::wants_json(request.headers());
    let mut response = next.run(request).await;
    if json {
        response = http::into_json(response).await;
    }
    let headers = response.headers_mut();
    // Mantine adds styles to the page. They cannot load anything from elsewhere.
    let policy = "default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; \
                  base-uri 'none'; form-action 'self'";
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy),
    );
    headers.insert("portal-build", BUILD.clone());
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// Older releases let anyone who reaches the web interface become root
/// (GHSA-788h-w5m4-j5xv).
fn vulnerable(release: &str) -> bool {
    const FIXED: [u32; 3] = [25, 12, 7];
    let parts: Option<Vec<u32>> = release.split('.').map(|p| p.parse().ok()).collect();
    // Snapshots and release candidates do not parse, and we cannot tell.
    parts.is_some_and(|p| p.as_slice() < FIXED.as_slice())
}

#[derive(sqlx::FromRow)]
struct DeviceRow {
    id: i64,
    site_id: i64,
    site: String,
    approved: bool,
    hostname: String,
    model: String,
    openwrt_release: String,
    openwrt_target: String,
    agent_version: String,
    fingerprint: String,
    silent_secs: i64,
}

#[derive(sqlx::FromRow)]
struct ArchivedRow {
    id: i64,
    site_id: i64,
    hostname: String,
    model: String,
    archived_at: i64,
    replaced_by: Option<i64>,
}

async fn overview(
    State(app): State<App>,
    Extension(access): Extension<Access>,
) -> Result<Proto<Overview>> {
    // What is about all of the org below has to be looked up by the routers and sites in here.
    let only = access.sites();
    let mut windows = window::of_org(&app.0.db, access.org).await?;
    let sites: Vec<(i64, String, bool, bool, Option<i64>)> = sqlx::query_as(
        "SELECT id, name, auto_update, rolling_updates, blueprint_id FROM site WHERE org_id = $1
         AND ($2::bigint[] IS NULL OR id = ANY ($2)) ORDER BY name",
    )
    .bind(access.org)
    .bind(&only)
    .fetch_all(&app.0.db)
    .await?;
    let blueprints: Vec<(i64, String)> =
        // They are about several sites.
        sqlx::query_as("SELECT id, name FROM blueprint WHERE org_id = $1 AND NOT $2 ORDER BY name")
            .bind(access.org)
            .bind(only.is_some())
            .fetch_all(&app.0.db)
            .await?;
    let devices: Vec<DeviceRow> = sqlx::query_as(
        "SELECT device.id, site.id AS site_id, site.name AS site, approved, hostname, model, openwrt_release,
         openwrt_target, agent_version,
         left(encode(sha256(public_key), 'hex'), 16) AS fingerprint,
         extract(epoch FROM now() - last_seen)::bigint AS silent_secs
         FROM device JOIN site ON site.id = device.site_id
         WHERE device.org_id = $1 AND archived_at IS NULL
         AND ($2::bigint[] IS NULL OR site_id = ANY ($2))
         ORDER BY approved, site.name, hostname, device.id",
    )
    .bind(access.org)
    .bind(&only)
    .fetch_all(&app.0.db)
    .await?;
    let archived: Vec<ArchivedRow> = sqlx::query_as(
        "SELECT id, site_id, hostname, model, replaced_by,
         extract(epoch FROM archived_at)::bigint AS archived_at
         FROM device WHERE org_id = $1 AND archived_at IS NOT NULL
         AND ($2::bigint[] IS NULL OR site_id = ANY ($2)) ORDER BY device.archived_at DESC",
    )
    .bind(access.org)
    .bind(&only)
    .fetch_all(&app.0.db)
    .await?;
    // Another one may be in a site that they do not know.
    let is_known = {
        let known: HashSet<i64> = devices.iter().map(|d| d.id).collect();
        let known = known.into_iter().chain(archived.iter().map(|d| d.id));
        let known: HashSet<i64> = known.collect();
        let all = only.is_none();
        move |id: i64| all || known.contains(&id)
    };
    let archived = archived.into_iter().map(|row| ArchivedDevice {
        id: row.id,
        site_id: row.site_id,
        hostname: row.hostname,
        model: row.model,
        archived_at: row.archived_at,
        replaced_by: row.replaced_by.filter(|id| is_known(*id)),
    });
    let sights = glance::of_org(&app, access.org).await?;
    let sights: HashMap<i64, &Glance> = (sights.iter())
        .flat_map(|site| site.iter())
        .map(|glance| (glance.device, glance))
        .collect();
    let mut updates = updates::states(&app, Some(access.org)).await?;
    let mut returned = awaited::returned(&app.0.db, Some(access.org)).await?;
    let mut upgrades = firmware::open(&app, Some(access.org)).await?;
    let mut rollouts = rollout::open(&app, Some(access.org)).await?;
    let cables = cables::best(&app.0.db, Some(access.org)).await?;
    let live: Vec<_> = (devices.iter().filter(|d| d.approved))
        .filter_map(|d| {
            Some((
                d.site_id,
                d.id,
                d.hostname.clone(),
                app.0.online.report(d.id)?,
            ))
        })
        .collect();
    let mut overlaps = HashMap::new();
    for site in live
        .iter()
        .map(|(site, ..)| *site)
        .collect::<HashSet<i64>>()
    {
        let routers = live.iter().filter(|(s, ..)| *s == site);
        let routers: Vec<_> = routers
            .map(|(_, id, name, r)| (*id, name.as_str(), r))
            .collect();
        overlaps.extend(channels::overlaps(&routers));
    }
    let mut device = |row: DeviceRow| {
        let glance = sights.get(&row.id);
        let (config, config_message) = glance.map(|g| g.state.clone()).unwrap_or_default();
        let report = app.0.online.report(row.id);
        let openings = glance.iter().flat_map(|g| &g.openings);
        let openings = openings.map(|o| o.at(report.as_ref())).collect();
        let update = updates.remove(&row.id).unwrap_or_default();
        let upgrade = upgrades.remove(&row.id).unwrap_or_default();
        Device {
            id: row.id,
            site_id: row.site_id,
            config: config.into(),
            config_message,
            summary: app.0.online.summary(row.id),
            access_point: glance.is_some_and(|g| g.access_point),
            returned_clients: returned.remove(&row.id),
            rollout: rollouts.remove(&row.id).map(|mut rollout| {
                if !is_known(rollout.first) {
                    rollout.first = 0;
                }
                rollout
            }),
            agent_update: update.state.into(),
            agent_update_message: update.error,
            agent_update_step: match update.state {
                AgentUpdate::Running => updates::step(&app, row.id).into(),
                _ => 0,
            },
            new_agent: update.version,
            openwrt_upgrade: upgrade.version,
            openwrt_silent: upgrade.silent,
            silent_wifi: glance.map_or_else(Vec::new, |g| silent::names(&app, row.id, &g.wifi)),
            slow_cable: (report.as_ref()).and_then(|r| cables::slow(r, cables.get(&row.id))),
            network_in_front: (report.as_ref())
                .and_then(exposure::in_front)
                .unwrap_or_default(),
            channel_overlap: overlaps.remove(&row.id).unwrap_or_default(),
            local_changes: report.map_or(0, |r| r.local_changes.len() as u32),
            openings,
            site: row.site,
            approved: row.approved,
            online: app.0.online.contains(row.id),
            seconds_since_seen: row.silent_secs.clamp(0, u32::MAX.into()) as u32,
            fingerprint: row.fingerprint,
            hostname: row.hostname,
            model: row.model,
            vulnerable: vulnerable(&row.openwrt_release),
            openwrt_release: row.openwrt_release,
            openwrt_target: row.openwrt_target,
            agent_version: row.agent_version,
        }
    };
    Ok(Proto(Overview {
        devices: devices.into_iter().map(&mut device).collect(),
        sites: sites
            .into_iter()
            .map(|(id, name, auto_update, rolling_updates, blueprint)| {
                let (window, window_opens) = windows.remove(&id).unzip();
                Site {
                    id,
                    name,
                    auto_update,
                    rolling_updates,
                    blueprint_id: blueprint.filter(|_| only.is_none()).unwrap_or_default(),
                    window,
                    window_opens: window_opens.flatten(),
                }
            })
            .collect(),
        blueprints: (blueprints.into_iter())
            .map(|(id, name)| Blueprint { id, name })
            .collect(),
        latest_agent: updates::RELEASE.into(),
        archived: archived.collect(),
        rolling_agent: app.0.rolling_agent.clone().unwrap_or_default(),
    }))
}

async fn approve(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let approved = sqlx::query(
        "UPDATE device SET approved = true
         WHERE id = $1 AND NOT approved AND archived_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if approved.rows_affected() > 0 {
        let kind = EventKind::Approved;
        events::record(&mut tx, About::Device(id), kind, &access.actor.name, "").await?;
    }
    tx.commit().await?;
    app.0.online.send(id, Event::Approved);
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
) -> Result<StatusCode> {
    rollout::check_own(&app, &access, &[id]).await?;
    let mut tx = app.0.db.begin().await?;
    let kind = EventKind::Removed;
    events::record(&mut tx, About::Device(id), kind, &access.actor.name, "").await?;
    tokens::remove_router(&mut tx, id).await?;
    fleet::drop_orphans(&mut *tx).await?;
    tx.commit().await?;
    app.0.online.disconnect(id);
    Ok(StatusCode::NO_CONTENT)
}

async fn add_site(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    Body(request): Body<AddSiteRequest>,
) -> Result<Proto<Site>> {
    let name = orgs::check_name(&request.name)?;
    let mut tx = app.0.db.begin().await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM site WHERE org_id = $1")
        .bind(access.org)
        .fetch_one(&mut *tx)
        .await?;
    if count >= MAX_SITES {
        return Err(refuse(format!(
            "An organization can have {MAX_SITES} sites"
        )));
    }
    let added: Option<(i64, bool)> = sqlx::query_as(
        "INSERT INTO site (org_id, name) VALUES ($1, $2) ON CONFLICT DO NOTHING
         RETURNING id, auto_update",
    )
    .bind(access.org)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    let (id, auto_update) = added.ok_or(Error::Refused(
        StatusCode::CONFLICT,
        "There is a site with this name already".into(),
    ))?;
    let kind = EventKind::SiteAdded;
    events::record(&mut tx, About::Site(id), kind, &access.actor.name, "").await?;
    tx.commit().await?;
    Ok(Proto(Site {
        id,
        name: name.into(),
        auto_update,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_releases_with_the_uhttpd_hole() {
        assert!(vulnerable("24.10.8") && vulnerable("25.12.6"));
        assert!(!vulnerable("25.12.7") && !vulnerable("26.1.0"));
        assert!(!vulnerable("SNAPSHOT") && !vulnerable(""));
    }
}
