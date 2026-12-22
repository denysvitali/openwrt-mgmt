//! Which config each router should have, and getting it there one step at a time.
//!
//! Saving settings changes no router. An admin looks at what would change and
//! applies it, which creates one revision per router. The first router goes
//! alone; the others follow once it works, and stay as they are if it does not.

use crate::App;
use crate::device::Event;
use crate::render;
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::settings::{DeviceSettings, SiteSettings};
use openwrt_mgmt_proto::v1::{Apply, Confirm, Package, Report, Status, server_message::Body};
use ring::hmac;
use std::collections::HashMap;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Agents before this version do not report what the renderer needs.
const MIN_PROTOCOL: i64 = 2;
const KEEP_REVISIONS: i64 = 50;

pub const NO_KEY: &str = "The server needs ENCRYPTION_KEY to store settings, see the README";

#[derive(sqlx::FromRow)]
pub struct Row {
    pub id: i64,
    pub site_id: i64,
    pub org: String,
    pub hostname: String,
    pub fingerprint: String,
    pub approved: bool,
    protocol_version: i64,
    applied_revision: i64,
    settings: Vec<u8>,
    inventory: Option<Vec<u8>>,
    pub last_state: Option<String>,
    pub last_reason: Option<String>,
    live_number: Option<i64>,
    live_config: Option<Vec<u8>>,
    done_number: Option<i64>,
    done_config: Option<Vec<u8>>,
}

/// What a router should have, compared to what it has.
pub struct Plan {
    pub device: Row,
    /// Or why there is none.
    pub wanted: Result<Vec<Package>, String>,
    /// What the router has, as far as the server knows.
    pub current: Vec<Package>,
    /// Applying would change something that is not on its way already.
    pub changed: bool,
}

impl Plan {
    /// Ties the approval of an admin to what they looked at.
    /// Only this server can compute it, or viewers could use it to guess the
    /// Wi-Fi passwords in there.
    pub fn digest(&self, app: &App) -> Vec<u8> {
        let apply = Apply {
            packages: self.wanted.clone().unwrap_or_default(),
            ..Default::default()
        };
        hmac::sign(&app.0.key, &apply.encode_to_vec())
            .as_ref()
            .into()
    }
}

pub fn site_place(site: i64) -> String {
    format!("site {site}")
}

pub fn revision_place(device: i64, number: i64) -> String {
    format!("revision {device} {number}")
}

pub fn open_site(app: &App, id: i64, sealed: Option<&[u8]>) -> Result<SiteSettings, String> {
    let Some(sealed) = sealed else {
        return Ok(SiteSettings::default());
    };
    let vault = app.0.vault.as_ref().ok_or(NO_KEY)?;
    Ok(vault.open(&site_place(id), sealed)?)
}

/// The plans of all routers, of one org or of one site.
pub async fn plans(
    app: &App,
    org: Option<i64>,
    site: Option<i64>,
) -> Result<Vec<Plan>, sqlx::Error> {
    let sites: Vec<(i64, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT id, settings FROM site
             WHERE ($1::bigint IS NULL OR id = $1) AND ($2::bigint IS NULL OR org_id = $2)",
    )
    .bind(site)
    .bind(org)
    .fetch_all(&app.0.db)
    .await?;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT device.id, site_id, org.name AS org, hostname, approved,
         left(encode(sha256(public_key), 'hex'), 16) AS fingerprint, protocol_version, applied_revision,
         settings, inventory, last.state AS last_state, last.reason AS last_reason,
         live.number AS live_number, live.config AS live_config,
         done.number AS done_number, done.config AS done_config
         FROM device JOIN org ON org.id = device.org_id
         LEFT JOIN LATERAL (SELECT state, reason FROM revision
             WHERE device_id = device.id ORDER BY number DESC LIMIT 1) last ON true
         LEFT JOIN LATERAL (SELECT number, config FROM revision
             WHERE device_id = device.id AND state IN ('queued', 'sent', 'applied')
             ORDER BY number DESC LIMIT 1) live ON true
         LEFT JOIN LATERAL (SELECT number, config FROM revision
             WHERE device_id = device.id AND state = 'applied'
             ORDER BY number DESC LIMIT 1) done ON true
         WHERE ($1::bigint IS NULL OR site_id = $1) AND ($2::bigint IS NULL OR org_id = $2)
         ORDER BY hostname, device.id",
    )
    .bind(site)
    .bind(org)
    .fetch_all(&app.0.db)
    .await?;

    let sites: HashMap<i64, Result<SiteSettings, String>> = (sites.into_iter())
        .map(|(id, sealed)| (id, open_site(app, id, sealed.as_deref())))
        .collect();
    let rows: Vec<(Row, DeviceSettings)> = (rows.into_iter())
        .map(|row| {
            let settings = DeviceSettings::decode(&*row.settings).unwrap_or_default();
            (row, settings)
        })
        .collect();
    let mut gateways: HashMap<i64, usize> = HashMap::new();
    for (row, settings) in &rows {
        if row.approved && !settings.access_point {
            *gateways.entry(row.site_id).or_default() += 1;
        }
    }
    let nothing = Err("The site was just removed".to_string());
    Ok(rows
        .into_iter()
        .map(|(row, settings)| {
            let site = sites.get(&row.site_id).unwrap_or(&nothing);
            let gateways = gateways.get(&row.site_id).copied().unwrap_or_default();
            plan(app, row, settings, site, gateways)
        })
        .collect())
}

fn plan(
    app: &App,
    device: Row,
    settings: DeviceSettings,
    site: &Result<SiteSettings, String>,
    gateways: usize,
) -> Plan {
    let inventory = device.inventory.as_deref().map(Report::decode);
    let inventory = inventory.and_then(Result::ok);
    let open = |number: Option<i64>, config: &Option<Vec<u8>>| match (number, config) {
        (Some(number), Some(config)) => open_revision(app, device.id, number, config).map(Some),
        _ => Ok(None),
    };
    let live = open(device.live_number, &device.live_config);
    let done = open(device.done_number, &device.done_config);

    let unknown_leftovers = matches!(live, Ok(None)) && device.applied_revision > 0;
    let current = done.clone().ok().flatten().unwrap_or_default();
    let wanted = (|| {
        let site = site.as_ref().map_err(Clone::clone)?;
        live.clone()?;
        done?;
        let untouched = site == &SiteSettings::default() && settings == DeviceSettings::default();
        if untouched && !unknown_leftovers && current.is_empty() {
            return Ok(Vec::new());
        }
        if device.protocol_version < MIN_PROTOCOL {
            return Err("Update the agent on this router to configure it".into());
        }
        let inventory = (inventory.as_ref())
            .ok_or("This router has not reported its radios and networks yet")?;
        render::render(site, &settings, inventory, &current, gateways)
    })();
    let live = live.ok().flatten().unwrap_or_default();
    let changed = unknown_leftovers
        || wanted
            .as_ref()
            .is_ok_and(|w| !render::diff(&live, w).is_empty());
    Plan {
        wanted,
        current,
        changed,
        device,
    }
}

pub fn open_revision(
    app: &App,
    device: i64,
    number: i64,
    config: &[u8],
) -> Result<Vec<Package>, String> {
    let vault = app.0.vault.as_ref().ok_or(NO_KEY)?;
    let apply: Apply = vault.open(&revision_place(device, number), config)?;
    Ok(apply.packages)
}

pub struct Change {
    pub device: i64,
    pub packages: Vec<Package>,
    /// Also replaces what was edited on the router.
    pub overwrite: bool,
}

/// Queues one revision per router and starts with the first.
pub async fn roll_out(app: &App, mut changes: Vec<Change>, author: &str) -> Result<(), Error> {
    let vault = app.0.vault.as_ref().ok_or(NO_KEY)?;
    // An offline router in front would hold up the others.
    changes.sort_by_key(|c| !app.0.online.contains(c.device));
    let mut tx = app.0.db.begin().await?;
    let rollout: i64 = sqlx::query_scalar("SELECT nextval('rollout_id')")
        .fetch_one(&mut *tx)
        .await?;
    // In a fixed order, so that two admins cannot lock each other out.
    let mut ids: Vec<i64> = changes.iter().map(|c| c.device).collect();
    ids.sort();
    sqlx::query("SELECT id FROM device WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    for (i, change) in changes.iter().enumerate() {
        // The router refuses numbers it has seen, also ones this database does
        // not know, such as after restoring a backup.
        let number: Option<i64> = sqlx::query_scalar(
            "SELECT 1 + greatest(applied_revision, failed_revision,
                 (SELECT max(number) FROM revision WHERE device_id = device.id))
             FROM device WHERE id = $1 AND approved",
        )
        .bind(change.device)
        .fetch_optional(&mut *tx)
        .await?;
        let number = number.ok_or("a router was removed in the meantime")?;
        sqlx::query(
            "UPDATE revision SET state = 'superseded' WHERE device_id = $1 AND state = 'queued'",
        )
        .bind(change.device)
        .execute(&mut *tx)
        .await?;
        let apply = Apply {
            packages: change.packages.clone(),
            ..Default::default()
        };
        sqlx::query(
            "INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config, author)
             SELECT org_id, id, $2, $3, $4, $5, $6, $7 FROM device WHERE id = $1",
        )
        .bind(change.device)
        .bind(number)
        .bind(rollout)
        .bind(i == 0)
        .bind(change.overwrite)
        .bind(vault.seal(&revision_place(change.device, number), &apply))
        .bind(author)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM revision WHERE device_id = $1 AND number <= $2 AND number <
             (SELECT max(number) FROM revision WHERE device_id = $1 AND state = 'applied')",
        )
        .bind(change.device)
        .bind(number - KEEP_REVISIONS)
        .execute(&mut *tx)
        .await?;
    }
    drop_orphans(&mut *tx).await?;
    tx.commit().await?;
    for change in &changes {
        app.0.online.send(change.device, Event::Config);
    }
    Ok(())
}

/// Cancels what waits for a first router that will not come through anymore,
/// because its revision failed or was cancelled, replaced or removed.
pub async fn drop_orphans(db: impl sqlx::PgExecutor<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE revision r SET state = 'cancelled', reason = 'The first router did not get it'
         WHERE state = 'queued' AND NOT EXISTS (SELECT FROM revision f
             WHERE f.rollout = r.rollout AND f.first AND f.state IN ('queued', 'sent', 'applied'))",
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Reacts to what a router says about its revisions. Returns what to answer.
/// Only for approved routers.
pub async fn react(app: &App, device: i64, status: &Status) -> Result<Option<Body>, Error> {
    let db = &app.0.db;
    let applied = i64::try_from(status.applied_revision)?;
    let rollout: Option<i64> = sqlx::query_scalar(
        // It may have been cancelled while the confirmation was on its way.
        "UPDATE revision SET state = 'applied', reason = '' WHERE device_id = $1 AND number = $2
         AND state IN ('sent', 'cancelled') RETURNING rollout",
    )
    .bind(device)
    .bind(applied)
    .fetch_optional(db)
    .await?;
    if let Some(rollout) = rollout {
        let waiting: Vec<i64> = sqlx::query_scalar(
            "SELECT device_id FROM revision WHERE rollout = $1 AND state = 'queued'",
        )
        .bind(rollout)
        .fetch_all(db)
        .await?;
        for other in waiting {
            app.0.online.send(other, Event::Config);
        }
    }

    let failure = status.last_failure.clone().unwrap_or_default();
    let failed = i64::try_from(failure.revision)?;
    let mut tx = db.begin().await?;
    let rollout: Option<i64> = sqlx::query_scalar(
        "UPDATE revision SET state = 'failed', reason = $3 WHERE device_id = $1 AND number = $2
         AND state = 'sent' RETURNING rollout",
    )
    .bind(device)
    .bind(failed)
    .bind(crate::device::clean(&failure.reason))
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(rollout) = rollout {
        // Those sent may not have arrived. A router that has it live already
        // gets no confirmation and goes back.
        sqlx::query(
            "UPDATE revision SET state = 'cancelled', reason = 'It failed on another router'
             WHERE rollout = $1 AND state IN ('queued', 'sent')",
        )
        .bind(rollout)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    if let Some(pending) = status.pending_revision {
        // Anything else goes back to what it had.
        let ours: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM revision WHERE device_id = $1 AND number = $2
             AND state = 'sent')",
        )
        .bind(device)
        .bind(i64::try_from(pending)?)
        .fetch_one(db)
        .await?;
        return Ok(ours.then_some(Body::Confirm(Confirm { revision: pending })));
    }
    next(app, device, applied.max(failed)).await
}

/// The revision to send now, if any. Sent ones are sent again: if the router
/// had received it, it would be applied, failed or pending.
async fn next(app: &App, device: i64, seen: i64) -> Result<Option<Body>, Error> {
    let found: Option<(i64, bool, Vec<u8>)> = sqlx::query_as(
        "SELECT number, overwrite, config FROM revision r WHERE device_id = $1 AND number > $2
         AND state IN ('queued', 'sent')
         AND (first OR EXISTS (SELECT FROM revision f
             WHERE f.rollout = r.rollout AND f.first AND f.state = 'applied'))
         ORDER BY number DESC LIMIT 1",
    )
    .bind(device)
    .bind(seen)
    .fetch_optional(&app.0.db)
    .await?;
    let Some((number, overwrite, config)) = found else {
        return Ok(None);
    };
    let packages = match open_revision(app, device, number, &config) {
        Ok(packages) => packages,
        Err(e) => {
            // The router stays connected, and the portal shows the reason.
            tracing::error!(device, revision = number, "cannot send config: {e}");
            return Ok(None);
        }
    };
    let mut tx = app.0.db.begin().await?;
    // It may have been cancelled or replaced since.
    let sent = sqlx::query(
        "UPDATE revision SET state = 'sent'
         WHERE device_id = $1 AND number = $2 AND state IN ('queued', 'sent')",
    )
    .bind(device)
    .bind(number)
    .execute(&mut *tx)
    .await?;
    if sent.rows_affected() == 0 {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE revision SET state = 'superseded'
         WHERE device_id = $1 AND number < $2 AND state IN ('queued', 'sent')",
    )
    .bind(device)
    .bind(number)
    .execute(&mut *tx)
    .await?;
    drop_orphans(&mut *tx).await?;
    tx.commit().await?;
    tracing::info!(device, revision = number, "sending config");
    Ok(Some(Body::Apply(Apply {
        revision: number.try_into()?,
        overwrite_local_changes: overwrite,
        packages,
        ..Default::default()
    })))
}
