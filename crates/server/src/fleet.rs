//! Which config each router should have, and getting it there one step at a time.
//!
//! Saving settings changes no router. An admin looks at what would change and
//! applies it, which creates one revision per router. The first router goes
//! alone; the others follow once it works, and stay as they are if it does not.
//! `rollout.rs` decides when that is.

use crate::App;
use crate::device::Event;
use crate::events::{self, About};
use crate::own::Own;
use crate::vault::Vault;
use crate::{awaited, edits, firmware, render, rollout, updates, window};
use openwrt_mgmt_proto::portal::EventKind;
use openwrt_mgmt_proto::settings::{DeviceSettings, SiteSettings};
use openwrt_mgmt_proto::v1::{Apply, Confirm, Report, Status, server_message::Body};
use openwrt_mgmt_proto::{Message, policy};
use ring::hmac;
use sqlx::AssertSqlSafe;
use std::collections::HashMap;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Agents before this version do not report what the renderer needs.
const MIN_PROTOCOL: i64 = 2;
/// Agents before this version cannot change the router's own config, such as its
/// radios, set up Tailscale or hand over Wi-Fi.
pub const FULL_CONTROL: i64 = 3;
/// Agents before this version leave out most options of the router's own Wi-Fi,
/// and refuse `bridge_isolate`.
pub const ALL_WIFI_OPTIONS: i64 = 5;
/// Agents before this version refuse `macfilter`.
const BLOCKING: i64 = 8;
const NO_FEATURES: &str = "Update the agent on this router, it does not know traffic shaping and \
    WireGuard yet";
const NO_TIMES: &str =
    "Update the agent on this router, it cannot pause devices at certain times yet";
const NO_PASSWORDS: &str =
    "Update the agent on this router, it does not know several passwords for one Wi-Fi yet";
pub const NO_PASSWORD_NETWORKS: &str = "Update the agent on this router. Only a newer one can set up \
     networks for single passwords of a Wi-Fi so that all devices get into them. If it has such \
     passwords already and the full wpad, devices of different networks could reach each other until \
     it has the new config.";
const UNKNOWN_RADIOS: &str = "The agent on this router was updated and has not said yet which \
     radios can have networks for single passwords. That takes a minute once it is online.";
const TOO_OLD: &str = "Update the agent on this router to configure it";
const ONLY_MONITOR: &str = "This router only allows monitoring. Its page says why.";
/// Agents take no config on older ones, see `limits.rs` there.
const OLDEST_OPENWRT: (u32, u32) = (25, 12);
const NO_TAILSCALE: &str = "This router does not allow Tailscale. Remove its settings, or allow it \
    on the router itself.";
const KEEP_REVISIONS: i64 = 50;

/// In place of the applied revision, if the database is from a backup and the router was
/// not there since. It may have any config, and has used any number.
pub const NOT_HEARD: i64 = -1;
pub const NOT_HEARD_YET: &str = "The database was restored from a backup, and this router has not \
    been online since. It can be changed once it has said what it has.";

pub const NO_KEY: &str = "The server needs ENCRYPTION_KEY to store settings, see the README";

#[derive(sqlx::FromRow)]
pub struct Row {
    pub id: i64,
    pub site_id: i64,
    pub org: String,
    pub site: String,
    pub hostname: String,
    pub fingerprint: String,
    pub approved: bool,
    pub protocol_version: i64,
    pub openwrt_release: String,
    applied_revision: i64,
    pub settings: Vec<u8>,
    pub sealed_settings: Option<Vec<u8>>,
    inventory: Option<Vec<u8>>,
    pub last_state: Option<String>,
    pub last_reason: Option<String>,
    live_number: Option<i64>,
    live_config: Option<Vec<u8>>,
    done_number: Option<i64>,
    done_config: Option<Vec<u8>>,
    /// What it said last is from before an update of its agent.
    outdated: bool,
    /// The router just said that the last one works.
    confirming: bool,
}

impl Row {
    /// The agent installs what some config needs, see `policy::Feature`.
    fn has_features(&self) -> bool {
        self.protocol_version >= i64::from(policy::FEATURES)
    }
}

/// What a router should have, compared to what it has.
pub struct Plan {
    pub device: Row,
    pub settings: DeviceSettings,
    /// Or why there is none.
    pub wanted: Result<Apply, String>,
    /// What the router has from the server, as far as it knows.
    pub current: Apply,
    /// The router has another revision than that, such as after restoring a
    /// backup of the database.
    pub unknown: bool,
    /// What the router said last.
    pub report: Report,
    /// Applying would change something that is not on its way already.
    pub changed: bool,
}

impl Plan {
    /// The agent can change the router's own config.
    pub fn full_control(&self) -> bool {
        self.device.protocol_version >= FULL_CONTROL
    }

    /// Why the router takes no config, if that is so. Not a problem, as someone wants it so or
    /// it cannot be otherwise.
    pub fn only_monitored(&self) -> Option<String> {
        is_only_monitored(&self.report).then(|| why_only_monitored(&self.device.openwrt_release))
    }

    /// The agent cannot keep devices off the Wi-Fi yet.
    pub fn cannot_block(&self) -> bool {
        self.device.protocol_version < BLOCKING
    }

    /// Ties the approval of an admin to what they looked at.
    /// Only this server can compute it, or viewers could use it to guess the
    /// Wi-Fi passwords in there.
    pub fn digest(&self, app: &App) -> Vec<u8> {
        let wanted = self.wanted.clone().unwrap_or_default();
        hmac::sign(&app.0.key, &wanted.encode_to_vec())
            .as_ref()
            .into()
    }
}

/// A router without what it should have, for those who only look.
pub struct Known {
    pub device: Row,
    pub settings: DeviceSettings,
    /// What the router said last.
    pub report: Report,
}

/// It only passes on the network of another router: an admin said so, or it
/// reaches the internet through its LAN. Only for show, as what a router
/// gets must not depend on a cable.
pub fn is_access_point(settings: &DeviceSettings, report: &Report) -> bool {
    let uplink = &report.uplink_device;
    settings.access_point
        || !uplink.is_empty() && Own::new(settings, report).lan_device() == uplink.as_str()
}

/// Whether the router lets the server change it at all. It refuses by itself, this only
/// says so earlier.
pub fn check_control(report: &Report) -> Result<(), String> {
    match is_only_monitored(report) {
        true => Err(ONLY_MONITOR.into()),
        false => Ok(()),
    }
}

pub fn is_only_monitored(report: &Report) -> bool {
    report.limits.is_some_and(|l| l.only_monitor)
}

/// Why a router only allows monitoring, and what changes that. The agent has one limit for
/// both reasons, but which OpenWrt is too old is known here too.
fn why_only_monitored(release: &str) -> String {
    // Vendors have versions such as 23.05-SNAPSHOT.
    let mut numbers = release.split(|c: char| !c.is_ascii_digit());
    let mut number = || numbers.next()?.parse::<u32>().ok();
    let version = number().zip(number());
    let forbidden = "/etc/config/openwrt-mgmt on the router says so or cannot be read";
    match version {
        Some(version) if version < OLDEST_OPENWRT => format!(
            "This router only allows monitoring, as its OpenWrt {release} is older than 25.12. That \
             changes by itself once it runs 25.12 or newer, for example with a newer firmware of \
             its manufacturer."
        ),
        Some(_) => format!(
            "This router only allows monitoring, as {forbidden}. Only someone on the router itself \
             can change that."
        ),
        None => format!(
            "This router only allows monitoring, as its OpenWrt is older than 25.12, or as \
             {forbidden}."
        ),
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

pub fn device_place(device: i64) -> String {
    format!("device {device}")
}

/// The settings of a router. They are only encrypted if they were saved since
/// they can have passwords.
pub fn open_device(
    vault: Option<&Vault>,
    id: i64,
    plain: &[u8],
    sealed: Option<&[u8]>,
) -> Result<DeviceSettings, String> {
    match sealed {
        Some(sealed) => Ok(vault.ok_or(NO_KEY)?.open(&device_place(id), sealed)?),
        None => DeviceSettings::decode(plain).map_err(|e| e.to_string()),
    }
}

/// Selects a `Row` for each router. Also what `glance.rs` compares, so everything
/// that a plan depends on belongs in here.
pub fn select(with_configs: bool) -> String {
    let [live, done] = match with_configs {
        true => ["live.config", "done.config"],
        false => ["NULL::bytea", "NULL::bytea"],
    };
    format!(
        "SELECT device.id, site_id, org.name AS org, site.name AS site, hostname, approved,
         left(encode(sha256(public_key), 'hex'), 16) AS fingerprint, protocol_version, openwrt_release, applied_revision,
         agent_version <> reported_version AS outdated,
         device.settings, sealed_settings, inventory, last.state AS last_state, last.reason AS last_reason,
         live.number AS live_number, {live} AS live_config,
         done.number AS done_number, {done} AS done_config,
         EXISTS (SELECT FROM revision WHERE device_id = device.id AND number = applied_revision
             AND state = 'sent') AS confirming
         FROM device JOIN org ON org.id = device.org_id JOIN site ON site.id = site_id
         LEFT JOIN LATERAL (SELECT state, reason FROM revision
             WHERE device_id = device.id ORDER BY number DESC LIMIT 1) last ON true
         LEFT JOIN LATERAL (SELECT number, config FROM revision
             WHERE device_id = device.id AND state IN ('planned', 'queued', 'sent', 'applied')
             ORDER BY number DESC LIMIT 1) live ON true
         LEFT JOIN LATERAL (SELECT number, config FROM revision
             WHERE device_id = device.id AND state = 'applied'
             ORDER BY number DESC LIMIT 1) done ON true
         WHERE ($1::bigint[] IS NULL OR site_id = ANY ($1)) AND ($2::bigint IS NULL OR device.org_id = $2)
         ORDER BY hostname, device.id"
    )
}

async fn rows(
    app: &App,
    org: Option<i64>,
    of_sites: Option<&[i64]>,
    with_configs: bool,
) -> Result<Vec<Row>, sqlx::Error> {
    sqlx::query_as(AssertSqlSafe(select(with_configs)))
        .bind(of_sites)
        .bind(org)
        .fetch_all(&app.0.db)
        .await
}

/// All routers, or those of one org.
pub async fn known(app: &App, org: Option<i64>) -> Result<Vec<Known>, sqlx::Error> {
    let rows = rows(app, org, None, false).await?.into_iter();
    let known = rows.map(|row| {
        let sealed = row.sealed_settings.as_deref();
        let settings = open_device(app.0.vault.as_ref(), row.id, &row.settings, sealed);
        let report = row.inventory.as_deref().map(Report::decode);
        Known {
            settings: settings.unwrap_or_default(),
            report: report.and_then(Result::ok).unwrap_or_default(),
            device: row,
        }
    });
    Ok(known.collect())
}

/// The plans of all routers, of one org or of some sites. That is much work, so
/// the portal has `glance.rs` for what it asks for all the time.
pub async fn plans(
    app: &App,
    org: Option<i64>,
    of_sites: Option<&[i64]>,
) -> Result<Vec<Plan>, sqlx::Error> {
    let sites: Vec<(i64, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT id, settings FROM site
             WHERE ($1::bigint[] IS NULL OR id = ANY ($1)) AND ($2::bigint IS NULL OR org_id = $2)",
    )
    .bind(of_sites)
    .bind(org)
    .fetch_all(&app.0.db)
    .await?;
    let rows = rows(app, org, of_sites, true).await?;
    let sites: HashMap<i64, Result<SiteSettings, String>> = (sites.into_iter())
        .map(|(id, sealed)| (id, open_site(app, id, sealed.as_deref())))
        .collect();
    let rows: Vec<(Row, Result<DeviceSettings, String>)> = (rows.into_iter())
        .map(|row| {
            let sealed = row.sealed_settings.as_deref();
            let settings = open_device(app.0.vault.as_ref(), row.id, &row.settings, sealed);
            (row, settings)
        })
        .collect();
    let mut gateways: HashMap<i64, usize> = HashMap::new();
    for (row, settings) in &rows {
        if row.approved && !settings.as_ref().is_ok_and(|s| s.access_point) {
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
    settings: Result<DeviceSettings, String>,
    site: &Result<SiteSettings, String>,
    gateways: usize,
) -> Plan {
    let inventory = device.inventory.as_deref().map(Report::decode);
    let inventory = inventory.and_then(Result::ok);
    let new_agent = device.protocol_version >= FULL_CONTROL;
    let open = |number: Option<i64>, config: &Option<Vec<u8>>| match (number, config) {
        (Some(number), Some(config)) => open_revision(app, device.id, number, config).map(Some),
        _ => Ok(None),
    };
    let live = open(device.live_number, &device.live_config);
    let done = open(device.done_number, &device.done_config);

    let applied = device.applied_revision;
    // Or a new one is on its way and replaces whatever it has.
    let replacing = device.live_number != device.done_number
        && device.live_number.is_some_and(|number| number > applied);
    let unknown = applied != device.done_number.unwrap_or(0) && !device.confirming && !replacing;
    let current = done.clone().ok().flatten().unwrap_or_default();
    let wanted = (|| {
        let site = site.as_ref().map_err(Clone::clone)?;
        let settings = settings.clone()?;
        if applied == NOT_HEARD {
            return Err(NOT_HEARD_YET.into());
        }
        live.clone()?;
        done?;
        let untouched = site == &SiteSettings::default() && settings == DeviceSettings::default();
        // What is on by default is no reason to complain about a router.
        let ready =
            app.0.vault.is_some() && device.protocol_version >= MIN_PROTOCOL && inventory.is_some();
        let limits = (inventory.as_ref().and_then(|i| i.limits)).unwrap_or_default();
        if untouched && (!ready || limits.only_monitor) && !unknown && current == Apply::default() {
            return Ok(Apply::default());
        }
        if device.protocol_version < MIN_PROTOCOL {
            return Err(TOO_OLD.into());
        }
        let inventory = (inventory.as_ref())
            .ok_or("This router has not reported its radios and networks yet")?;
        if is_only_monitored(inventory) {
            return Err(why_only_monitored(&device.openwrt_release));
        }
        if limits.no_tailscale && settings.tailscale.is_some() {
            return Err(NO_TAILSCALE.into());
        }
        if !new_agent && !(settings.edits.is_empty() && settings.tailscale.is_none()) {
            return Err("Update the agent on this router to change its own config".into());
        }
        let mut packages = render::render(site, &settings, inventory, &current.packages, gateways)?;
        if !new_agent && edits::needs_new_agent(&packages, None) {
            return Err(TOO_OLD.into());
        }
        if !device.has_features() && !policy::features(&packages).is_empty() {
            return Err(NO_FEATURES.into());
        }
        // Without the times, it would be a pause for good.
        if device.protocol_version < i64::from(policy::TIMES) && policy::has_times(&packages) {
            return Err(NO_TIMES.into());
        }
        let has_passwords = policy::has_passwords(&packages);
        if device.protocol_version < i64::from(policy::PASSWORDS) && has_passwords {
            return Err(NO_PASSWORDS.into());
        }
        // They would refuse it, or put devices in the network of the Wi-Fi.
        if policy::has_password_networks(&packages) {
            if device.protocol_version < i64::from(policy::PASSWORD_NETWORKS) {
                return Err(NO_PASSWORD_NETWORKS.into());
            }
            // One without hardware is never in there, so only this tells.
            if device.outdated {
                return Err(UNKNOWN_RADIOS.into());
            }
            render::check_password_networks(&packages, inventory)?;
        }
        for (since, options) in [
            (ALL_WIFI_OPTIONS, &["bridge_isolate"][..]),
            (BLOCKING, &["macfilter", "maclist"]),
        ] {
            if device.protocol_version < since {
                for section in packages.iter_mut().flat_map(|p| &mut p.sections) {
                    section.options.retain(|o| !options.contains(&&*o.name));
                }
            }
        }
        Ok(Apply {
            packages,
            tailscale: settings.tailscale,
            ..Default::default()
        })
    })();
    let live = live.ok().flatten().unwrap_or_default();
    let changed = unknown
        || wanted
            .as_ref()
            .is_ok_and(|w| !render::diff(&live, w).is_empty());
    Plan {
        settings: settings.unwrap_or_default(),
        wanted,
        current,
        unknown,
        report: inventory.unwrap_or_default(),
        changed,
        device,
    }
}

pub fn open_revision(app: &App, device: i64, number: i64, config: &[u8]) -> Result<Apply, String> {
    let vault = app.0.vault.as_ref().ok_or(NO_KEY)?;
    Ok(vault.open(&revision_place(device, number), config)?)
}

/// Next to the config of the same revision.
pub fn replaced_place(device: i64, number: i64) -> String {
    format!("{} replaced", revision_place(device, number))
}

pub fn open_replaced(app: &App, device: i64, number: i64, sealed: &[u8]) -> Result<Apply, String> {
    let vault = app.0.vault.as_ref().ok_or(NO_KEY)?;
    Ok(vault.open(&replaced_place(device, number), sealed)?)
}

pub struct Change {
    pub device: i64,
    pub config: Apply,
    /// What this takes from the router's own config.
    pub replaced: Apply,
    /// Also replaces what was edited on the router.
    pub overwrite: bool,
}

/// When a change begins.
#[derive(Clone, Copy, PartialEq)]
pub enum Start {
    Now,
    /// Unix time.
    At(i64),
    /// Each router while the window of its site is open.
    InWindow,
}

/// Queues one revision per router and starts with the first. They go back after
/// `undo_minutes` unless someone keeps them.
pub async fn roll_out(
    app: &App,
    mut changes: Vec<Change>,
    author: &str,
    undo_minutes: Option<i32>,
    start: Start,
) -> Result<(), Error> {
    let vault = app.0.vault.as_ref().ok_or(NO_KEY)?;
    let opens = match start {
        Start::InWindow => window::next(&app.0.db, &changes).await?,
        _ => HashMap::new(),
    };
    // An offline router in front would hold up the others, maybe over many windows,
    // and so would one whose window opens later. One without clients could not show
    // whether they are locked out.
    changes.sort_by_cached_key(|c| {
        let report = app.0.online.report(c.device);
        let has_clients = report.is_some_and(|r| awaited::has_wifi_clients(&r));
        let opens = opens.get(&c.device);
        (!app.0.online.contains(c.device), opens, !has_clients)
    });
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
    release(&mut tx, &ids, "The first router got another change").await?;
    let planned = start != Start::Now;
    if changes.len() > 1 || undo_minutes.is_some() || planned {
        let at = match start {
            Start::At(at) => Some(at as f64),
            _ => None,
        };
        sqlx::query(
            "INSERT INTO rollout (id, org_id, held, undo_minutes, starts_at, in_window)
             SELECT $1, org_id, $2, $3, to_timestamp($5), $6 FROM device WHERE id = $4",
        )
        .bind(rollout)
        .bind(changes.len() > 1)
        .bind(undo_minutes)
        .bind(ids[0])
        .bind(at)
        .bind(start == Start::InWindow)
        .execute(&mut *tx)
        .await?;
    }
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
            "UPDATE revision SET state = 'superseded'
             WHERE device_id = $1 AND state IN ('planned', 'queued')",
        )
        .bind(change.device)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO revision (org_id, device_id, number, rollout, first, overwrite, config,
             replaced, author, state)
             SELECT org_id, id, $2, $3, $4, $5, $6, $7, $8, $9 FROM device WHERE id = $1",
        )
        .bind(change.device)
        .bind(number)
        .bind(rollout)
        .bind(i == 0)
        .bind(change.overwrite)
        .bind(vault.seal(&revision_place(change.device, number), &change.config))
        .bind(vault.seal(&replaced_place(change.device, number), &change.replaced))
        .bind(author)
        .bind(if planned { "planned" } else { "queued" })
        .execute(&mut *tx)
        .await?;
        let what = format!("Revision {number}");
        events::record(
            &mut tx,
            About::Device(change.device),
            match planned {
                true => EventKind::ConfigPlanned,
                false => EventKind::ConfigApplied,
            },
            // Only people have done something.
            if author == rollout::NOBODY {
                ""
            } else {
                author
            },
            &what,
        )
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

/// Cancels what waits for the clients of one of these routers, as it would wait
/// for something else from now on.
pub async fn release(
    db: &mut sqlx::PgConnection,
    devices: &[i64],
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH ended AS (UPDATE rollout SET held = false WHERE held AND works_since IS NOT NULL
             AND id IN (SELECT rollout FROM revision WHERE first AND device_id = ANY($1))
             RETURNING id)
         UPDATE revision SET state = 'cancelled', reason = $2
         WHERE state IN ('planned', 'queued') AND rollout IN (SELECT id FROM ended)",
    )
    .bind(devices)
    .bind(reason)
    .execute(db)
    .await?;
    Ok(())
}

/// Cancels what waits for a first router that will not come through anymore,
/// because its revision failed or was cancelled, replaced or removed.
pub async fn drop_orphans(db: impl sqlx::PgExecutor<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE revision r SET state = 'cancelled', reason = 'The first router did not get it'
         WHERE state IN ('planned', 'queued') AND NOT EXISTS (SELECT FROM revision f
             WHERE f.rollout = r.rollout AND f.first
             AND f.state IN ('planned', 'queued', 'sent', 'applied'))",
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
    let mut tx = db.begin().await?;
    lock(&mut tx, device).await?;
    let works: Option<(i64, bool)> = sqlx::query_as(
        // It may have been cancelled while the confirmation was on its way.
        "UPDATE revision SET state = 'applied', reason = '' WHERE device_id = $1 AND number = $2
         AND state IN ('sent', 'cancelled') RETURNING rollout, first",
    )
    .bind(device)
    .bind(applied)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((id, first)) = works {
        awaited::config_works(&mut tx, device).await?;
        let what = format!("Revision {applied}");
        let kind = EventKind::ConfigWorks;
        events::record(&mut tx, About::Device(device), kind, "", &what).await?;
        if first {
            rollout::first_works(&mut tx, id, device).await?;
        }
    }
    tx.commit().await?;
    if let Some((id, true)) = works {
        rollout::wake(app, id).await?;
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
        awaited::config_failed(&mut tx, device).await?;
        events::record(
            &mut tx,
            About::Device(device),
            EventKind::ConfigFailed,
            "",
            &failure.reason,
        )
        .await?;
        // Those sent may not have arrived. A router that has it live already
        // gets no confirmation and goes back.
        sqlx::query(
            "UPDATE revision SET state = 'cancelled', reason = 'It failed on another router'
             WHERE rollout = $1 AND state IN ('planned', 'queued', 'sent')",
        )
        .bind(rollout)
        .execute(&mut *tx)
        .await?;
    }
    // The router refuses numbers it has seen, so it never gets these. They are
    // from a backup, and what it has under that number may be something else.
    let stuck = sqlx::query(
        "UPDATE revision SET state = 'superseded' WHERE device_id = $1
         AND (state IN ('planned', 'queued') AND number <= $2 OR state = 'sent' AND number < $2)",
    )
    .bind(device)
    .bind(applied.max(failed))
    .execute(&mut *tx)
    .await?;
    if stuck.rows_affected() > 0 {
        drop_orphans(&mut *tx).await?;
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
    next(app, device, applied.max(failed), status.protocol_version).await
}

/// Comes before its revisions, as in `roll_out`, or both could wait forever.
async fn lock(db: &mut sqlx::PgConnection, device: i64) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT FROM device WHERE id = $1 FOR UPDATE")
        .bind(device)
        .execute(db)
        .await?;
    Ok(())
}

/// The revision to send now, if any. None while the agent or OpenWrt is being updated, or
/// before the router said whose return the others will wait for. Sent ones are sent
/// again: if the router had received it, it would be applied, failed or pending.
async fn next(
    app: &App,
    device: i64,
    seen: i64,
    protocol_version: u32,
) -> Result<Option<Body>, Error> {
    let found: Option<(i64, bool, Vec<u8>, bool, bool)> = sqlx::query_as(
        "SELECT number, overwrite, config, state = 'sent',
         EXISTS (SELECT FROM rollout WHERE id = r.rollout AND held)
         FROM revision r WHERE device_id = $1 AND number > $2
         AND state IN ('queued', 'sent')
         AND (first OR EXISTS (SELECT FROM revision f
             WHERE f.rollout = r.rollout AND f.first AND f.state = 'applied')
             AND NOT EXISTS (SELECT FROM rollout WHERE id = r.rollout AND held))
         ORDER BY number DESC LIMIT 1",
    )
    .bind(device)
    .bind(seen)
    .fetch_optional(&app.0.db)
    .await?;
    let report = app.0.online.report(device);
    // The others wait for the clients of this one, so it first has to say who is there.
    let unheard = matches!(found, Some((.., false, true))) && report.is_none();
    let waits = unheard
        || found.is_some()
            && (updates::is_running(app, device).await?
                || firmware::is_running(app, device).await?);
    // If so, this is called again with the next news from the router.
    app.0.online.set_config_waits(device, waits);
    let Some((number, overwrite, config, again, _)) = found.filter(|_| !waits) else {
        return Ok(None);
    };
    let config = match open_revision(app, device, number, &config) {
        Ok(config) => config,
        Err(e) => {
            // The router stays connected, and the portal shows the reason.
            tracing::error!(device, revision = number, "cannot send config: {e}");
            return Ok(None);
        }
    };
    // After it went back to its old agent, or for an old revision.
    if i64::from(protocol_version) < FULL_CONTROL
        && edits::needs_new_agent(&config.packages, config.tailscale.as_ref())
    {
        tracing::warn!(
            device,
            revision = number,
            "the agent is too old for this config"
        );
        let mut tx = app.0.db.begin().await?;
        sqlx::query(
            "UPDATE revision SET state = 'failed', reason = 'The agent on this router is too old'
             WHERE device_id = $1 AND number = $2 AND state IN ('queued', 'sent')",
        )
        .bind(device)
        .bind(number)
        .execute(&mut *tx)
        .await?;
        let reason = "The agent on this router is too old";
        events::record(
            &mut tx,
            About::Device(device),
            EventKind::ConfigFailed,
            "",
            reason,
        )
        .await?;
        drop_orphans(&mut *tx).await?;
        tx.commit().await?;
        return Ok(None);
    }
    let mut tx = app.0.db.begin().await?;
    lock(&mut tx, device).await?;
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
    let mut report = report.unwrap_or_default();
    awaited::forget_blocked(&mut report, &config);
    awaited::remember(&mut tx, device, &report, again).await?;
    tx.commit().await?;
    tracing::info!(device, revision = number, "sending config");
    Ok(Some(Body::Apply(Apply {
        revision: number.try_into()?,
        overwrite_local_changes: overwrite,
        ..config
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Access;
    use crate::samples::{app_with_router, gateway};
    use openwrt_mgmt_proto::portal::ConfigState;
    use openwrt_mgmt_proto::settings::Network;
    use openwrt_mgmt_proto::v1::Limits;

    #[test]
    fn says_why_a_router_only_allows_monitoring() {
        for release in ["23.05.3", "23.05-SNAPSHOT", "24.10.8"] {
            let why = why_only_monitored(release);
            assert!(why.contains(release) && !why.contains("/etc/config"));
        }
        for release in ["25.12.0", "25.12-SNAPSHOT", "26.1.0"] {
            let why = why_only_monitored(release);
            assert!(why.contains("/etc/config") && !why.contains("older"));
        }
        // Nobody can tell.
        for release in ["", "SNAPSHOT", "r28739"] {
            let why = why_only_monitored(release);
            assert!(why.contains("/etc/config") && why.contains("older"));
        }
    }

    #[sqlx::test]
    async fn a_router_that_only_allows_monitoring_is_no_problem(db: sqlx::PgPool) {
        let (_, device) = app_with_router(&db).await;
        let config = crate::Config {
            public_url: "https://portal.example".into(),
            admin_password: Some("correct horse battery".into()),
            encryption_key: Some("07".repeat(32)),
            ..Default::default()
        };
        let app = App::new(db.clone(), config).unwrap();
        let (org, site): (i64, i64) = sqlx::query_as("SELECT org_id, site_id FROM device")
            .fetch_one(&db)
            .await
            .unwrap();
        let set = async |only_monitor: bool| {
            let report = Report {
                limits: Some(Limits {
                    only_monitor,
                    ..Default::default()
                }),
                ..gateway()
            };
            sqlx::query(
                "UPDATE device SET inventory = $1, protocol_version = 8, openwrt_release = '23.05.3'",
            )
            .bind(report.encode_to_vec())
            .execute(&db)
            .await
            .unwrap();
        };
        let look = async || {
            let plan = plans(&app, Some(org), None).await.unwrap().remove(0);
            assert_eq!(plan.device.id, device);
            let access = Access::for_tests(org);
            let preview = crate::config::preview_of(&app, &access, &[site]).await;
            let changes = preview.unwrap_or_else(|_| panic!("no preview")).0.changes;
            let change = changes
                .first()
                .map(|c| (c.only_monitored, c.problem.clone()));
            (crate::config::state(&plan), change)
        };
        set(true).await;
        let ((state, why), change) = look().await;
        assert_eq!((state, change), (ConfigState::OnlyMonitored, None));
        assert!(why.contains("23.05.3"));

        // This site has something that does not fit its router.
        let network = Network {
            id: 1,
            name: "Guests".into(),
            vlan: 30,
            address: "10.0.30.1/24".into(),
            ..Default::default()
        };
        let settings = SiteSettings {
            networks: vec![network],
            last_id: 1,
            ..Default::default()
        };
        let sealed = app.0.vault.as_ref().unwrap();
        let sealed = sealed.seal(&site_place(site), &settings);
        let save = sqlx::query("UPDATE site SET settings = $1").bind(sealed);
        save.execute(&db).await.unwrap();
        let ((state, again), change) = look().await;
        assert_eq!(state, ConfigState::OnlyMonitored);
        assert_eq!((again.clone(), change), (why, Some((true, again))));

        // Which is a problem if the router would take it.
        set(false).await;
        let ((state, _), change) = look().await;
        assert_eq!(state, ConfigState::Blocked);
        assert!(!change.unwrap().0);
    }
}
