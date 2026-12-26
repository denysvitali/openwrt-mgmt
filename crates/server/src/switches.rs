//! Switches that a router reads for the server, as they cannot connect to it themselves.
//!
//! Nothing here changes a switch. What it does right now is only in memory, and the
//! database keeps its config, with those from before.

use crate::App;
use crate::auth::{Access, DeviceId};
use crate::device::Event;
use crate::events::{self, About};
use crate::fleet::NO_KEY;
use crate::http::{Body, Error, Proto, Result, missing, refuse};
use crate::swos::{self, CONFIG, Counters, Files, ranges};
use crate::telemetry::{self, Subject};
use crate::vault::Vault;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Extension, Router};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::portal::{
    EventKind, FoundSwitch, Metrics, SaveSwitchRequest, Switch, SwitchChange, SwitchChanges,
    SwitchPort, SwitchState, Switches,
};
use openwrt_mgmt_proto::v1::{Report, SwitchLogin, SwitchProblem, SwitchReport, WatchSwitches};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;

/// Older agents cannot read any.
pub const SINCE_VERSION: u32 = 13;
/// Of one router, which reads no more.
const MAX_SWITCHES: i64 = 8;
/// What SwOS takes.
const MAX_PASSWORD: usize = 15;
/// Of one switch.
const MAX_CONFIGS: i64 = 50;

/// The first half of their addresses.
const MIKROTIK: [&str; 20] = [
    "00:0c:42", "04:f4:1c", "08:55:31", "18:fd:74", "2c:c8:1b", "48:8f:5a", "48:a9:8a", "4c:5e:0c",
    "64:d1:54", "6c:3b:6b", "74:4d:28", "78:9a:18", "b8:69:f4", "c4:ad:34", "cc:2d:e0", "d0:ea:11",
    "d4:01:c3", "d4:ca:6d", "dc:2c:6e", "e4:8d:8c",
];

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/devices/{id}/switches", get(list).post(add))
        .route(
            "/api/devices/{id}/switches/{switch}",
            put(save).delete(remove),
        )
        .route("/api/devices/{id}/switches/{switch}/changes", get(changes))
        .route(
            "/api/devices/{id}/switches/{switch}/metrics/{hours}",
            get(metrics),
        )
}

/// How the password of a switch is sealed.
pub fn place(switch: i64) -> String {
    format!("switch {switch}")
}

/// The switches of a router that is online. Those it has not told about yet have nothing.
pub type Heard = HashMap<i64, Option<Sight>>;

/// What a router said last about a switch.
#[derive(Clone)]
pub struct Sight {
    state: SwitchState,
    files: HashMap<String, String>,
    /// Bytes per second that it received and sent, by port.
    rates: Vec<Option<(f64, f64)>>,
}

/// Whether one of them has a problem. `None` if nobody knows.
pub fn have_problem(heard: &Heard) -> Option<bool> {
    let bad = |sight: &Sight| sight.state != SwitchState::Online;
    if heard.values().flatten().any(bad) {
        return Some(true);
    }
    heard.values().all(Option::is_some).then_some(false)
}

/// What the router should read from now on.
pub async fn to_watch(app: &App, device: i64) -> std::result::Result<WatchSwitches, sqlx::Error> {
    let rows: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT id, address, password FROM switch WHERE device_id = $1 AND password IS NOT NULL
         ORDER BY id",
    )
    .bind(device)
    .fetch_all(&app.0.db)
    .await?;
    let open = |(id, address, sealed): (i64, String, Vec<u8>)| {
        let request = (app.0.vault.as_ref()).ok_or(NO_KEY);
        match request.and_then(|v| v.open::<SaveSwitchRequest>(&place(id), &sealed)) {
            Ok(SaveSwitchRequest { password, .. }) => Some(SwitchLogin {
                id,
                address,
                password,
            }),
            Err(e) => {
                tracing::error!(device, "cannot open the password of a switch: {e}");
                None
            }
        }
    };
    let switches: Vec<_> = rows.into_iter().filter_map(open).collect();
    let ids = switches.iter().map(|s| s.id).collect();
    app.0.online.watch_switches(device, &ids);
    Ok(WatchSwitches { switches })
}

/// Takes what a router says about one of its switches. `before` are the counters of each
/// from the last time.
pub async fn store(
    app: &App,
    device: i64,
    report: SwitchReport,
    before: &mut HashMap<i64, Counters>,
) -> std::result::Result<(), sqlx::Error> {
    let id = report.id;
    let state = match report.problem() {
        SwitchProblem::Unspecified => SwitchState::Online,
        SwitchProblem::Elsewhere => SwitchState::Elsewhere,
        SwitchProblem::Silent => SwitchState::Silent,
        SwitchProblem::WrongPassword => SwitchState::WrongPassword,
        SwitchProblem::NotSwos => SwitchState::NotSwos,
    };
    let mut sight = Sight {
        state,
        files: HashMap::new(),
        rates: Vec::new(),
    };
    let files = Files::parse(&report.files);
    let mac = files.mac();
    if state == SwitchState::Online && mac.is_empty() {
        sight.state = SwitchState::NotSwos;
    }
    if sight.state == SwitchState::Online {
        let mut tx = app.0.db.begin().await?;
        // It may be one that is gone, or of another router.
        let query = "SELECT mac, address FROM switch WHERE id = $1 AND device_id = $2 FOR UPDATE";
        let known: Option<(String, String)> = sqlx::query_as(query)
            .bind(id)
            .bind(device)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((known, address)) = known else {
            return Ok(());
        };
        if known.is_empty() || known == mac {
            let read = "UPDATE switch SET mac = $2, read_at = now() WHERE id = $1";
            let read = sqlx::query(read).bind(id).bind(&mac);
            read.execute(&mut *tx).await?;
            keep_config(&mut tx, device, id, &address, &report.files, &files).await?;
            tx.commit().await?;
            let counters = files.counters();
            if let Some(old) = before.get(&id) {
                sight.rates = counters.since(old);
            }
            let temperature = files.temperature();
            telemetry::store_switch(app, id, &counters, files.errors(), temperature).await?;
            before.insert(id, counters);
            sight.files = report.files;
        } else {
            sight.state = SwitchState::Replaced;
        }
    }
    app.0.online.see_switch(device, id, sight);
    Ok(())
}

/// Remembers the config of a switch if it is another one than before.
async fn keep_config(
    db: &mut PgConnection,
    device: i64,
    id: i64,
    address: &str,
    raw: &HashMap<String, String>,
    files: &Files,
) -> std::result::Result<(), sqlx::Error> {
    // With only a part of it, the rest would look as if it was gone.
    if !CONFIG.iter().all(|name| raw.contains_key(*name)) {
        return Ok(());
    }
    let last = last_config(db, id).await?;
    if let Some(last) = &last
        && swos::changes(&Files::parse(last), files).is_empty()
    {
        return Ok(());
    }
    let config = SwitchReport {
        files: (raw.iter())
            .filter(|(name, _)| CONFIG.contains(&name.as_str()))
            .map(|(name, text)| (name.clone(), text.clone()))
            .collect(),
        ..Default::default()
    };
    sqlx::query("INSERT INTO switch_config (switch_id, files) VALUES ($1, $2)")
        .bind(id)
        .bind(config.encode_to_vec())
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "DELETE FROM switch_config WHERE switch_id = $1 AND id NOT IN (
             SELECT id FROM switch_config WHERE switch_id = $1 ORDER BY id DESC LIMIT $2)",
    )
    .bind(id)
    .bind(MAX_CONFIGS)
    .execute(&mut *db)
    .await?;
    if last.is_some() {
        let name = files.describe(&HashMap::new()).name;
        let what = titled(&name, address);
        let kind = EventKind::SwitchChanged;
        events::record(db, About::Device(device), kind, "", &what).await?;
    }
    Ok(())
}

fn titled(name: &str, address: &str) -> String {
    match name {
        "" => address.into(),
        name => format!("{name} ({address})"),
    }
}

async fn last_config(
    db: &mut PgConnection,
    id: i64,
) -> std::result::Result<Option<HashMap<String, String>>, sqlx::Error> {
    let query = "SELECT files FROM switch_config WHERE switch_id = $1 ORDER BY id DESC LIMIT 1";
    let files: Option<Vec<u8>> = sqlx::query_scalar(query)
        .bind(id)
        .fetch_optional(db)
        .await?;
    // Nothing else writes there.
    Ok(files.and_then(|f| Some(SwitchReport::decode(&*f).ok()?.files)))
}

/// Names of devices as a router knows them, by MAC address.
fn names(report: Option<&Report>) -> HashMap<String, String> {
    let leases = report.into_iter().flat_map(|r| &r.leases);
    (leases.filter(|l| !l.hostname.is_empty()))
        .map(|l| (l.mac.to_ascii_lowercase(), l.hostname.clone()))
        .collect()
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    address: String,
    mac: String,
    read_at: i64,
}

async fn list(State(app): State<App>, DeviceId(device): DeviceId) -> Result<Proto<Switches>> {
    let mut db = app.0.db.acquire().await?;
    let version: i64 = sqlx::query_scalar("SELECT protocol_version FROM device WHERE id = $1")
        .bind(device)
        .fetch_one(&mut *db)
        .await?;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, address, mac, coalesce(extract(epoch FROM read_at)::bigint, 0) AS read_at
         FROM switch WHERE device_id = $1 ORDER BY id",
    )
    .bind(device)
    .fetch_all(&mut *db)
    .await?;
    let online = app.0.online.contains(device);
    let report = app.0.online.report(device);
    let heard = app.0.online.switches(device).unwrap_or_default();
    let mut names = names(report.as_ref());
    let routers: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, hostname FROM device WHERE approved AND hostname <> ''
         AND site_id = (SELECT site_id FROM device WHERE id = $1)",
    )
    .bind(device)
    .fetch_all(&mut *db)
    .await?;
    for (id, name) in routers {
        let devices = app.0.online.report(id).map_or_else(Vec::new, |r| r.devices);
        // Tunnels have none, or only zeros.
        let macs = devices.into_iter().map(|d| d.mac.to_ascii_lowercase());
        let macs = macs.filter(|m| !["", "00:00:00:00:00:00"].contains(&m.as_str()));
        names.extend(macs.map(|mac| (mac, name.clone())));
    }
    let mut switches = Vec::new();
    for row in &rows {
        let sight = heard.get(&row.id).cloned().flatten();
        let state = match &sight {
            _ if !online => SwitchState::RouterOffline,
            Some(sight) => sight.state,
            None => SwitchState::Unspecified,
        };
        let mut switch = match &sight {
            Some(sight) if state == SwitchState::Online => {
                let mut switch = Files::parse(&sight.files).describe(&names);
                for (port, rates) in switch.ports.iter_mut().zip(&sight.rates) {
                    (port.received_per_sec, port.sent_per_sec) = rates.unzip();
                }
                switch
            }
            _ => {
                let config = last_config(&mut db, row.id).await?.unwrap_or_default();
                as_it_was(Files::parse(&config).describe(&names))
            }
        };
        switch.id = row.id;
        switch.address.clone_from(&row.address);
        switch.mac.clone_from(&row.mac);
        switch.read_at = row.read_at;
        switch.set_state(state);
        switches.push(switch);
    }
    connect(&mut switches);
    let problem = match u32::try_from(version) {
        Ok(version) if version >= SINCE_VERSION => "",
        _ => "This router needs a newer agent to read switches",
    };
    Ok(Proto(Switches {
        found: report.map_or_else(Vec::new, |r| found(&r, &rows)),
        switches,
        problem: problem.into(),
    }))
}

/// Without what may be another way by now.
fn as_it_was(mut switch: Switch) -> Switch {
    (switch.uptime_secs, switch.temperature) = (0, None);
    for port in &mut switch.ports {
        (port.up, port.speed) = (false, 0);
    }
    switch
}

/// Which port of a switch leads to another one, by their places in the list.
pub type Ends = HashMap<(usize, usize), usize>;

/// A switch that nobody talked to for a while is only heard by those that did, so one end
/// is enough: what is on the other ports there has to be behind the same port here.
pub fn ends(switches: &[&Switch]) -> Ends {
    let mut ends = Ends::new();
    for (from, switch) in switches.iter().enumerate() {
        for (to, other) in switches.iter().enumerate().filter(|(to, _)| *to != from) {
            let hears = |p: &SwitchPort| p.clients.iter().any(|c| c.mac == other.mac);
            if let Some(port) = switch.ports.iter().position(hears)
                && !other.mac.is_empty()
            {
                ends.insert((from, to), port);
            }
        }
    }
    let known: Vec<_> = ends.iter().map(|(ends, port)| (*ends, *port)).collect();
    for ((from, to), port) in known {
        if ends.contains_key(&(to, from)) {
            continue;
        }
        let ports = switches[from].ports.iter().enumerate();
        let near: HashSet<&str> = (ports.filter(|(p, _)| *p != port))
            .flat_map(|(_, p)| p.clients.iter().map(|c| c.mac.as_str()))
            .collect();
        let ports = switches[to].ports.iter().enumerate();
        let mut counts: Vec<(usize, usize)> = ports
            .map(|(p, on)| {
                let there = on.clients.iter().filter(|c| near.contains(&*c.mac));
                (there.count(), p)
            })
            .collect();
        counts.sort();
        // Without a clear answer, there is none.
        if let [.., (second, _), (most, back)] = counts[..]
            && most > second
        {
            ends.insert((to, from), back);
        }
    }
    ends
}

/// Whether no other switch of the list is between the two.
fn are_next(ends: &Ends, count: usize, a: usize, b: usize) -> bool {
    let same = |from, to, other| ends.get(&(from, other)) == ends.get(&(from, to));
    !(0..count).any(|c| c != a && c != b && same(a, b, c) && same(b, a, c))
}

/// Says which ports lead to other switches of the list, and compares both ends.
fn connect(switches: &mut [Switch]) {
    let ends = ends(&switches.iter().collect::<Vec<_>>());
    let count = switches.len();
    let mut warnings = Vec::new();
    let mut names = Vec::new();
    for ((from, to), port) in &ends {
        if !are_next(&ends, count, *from, *to) {
            continue;
        }
        let (here, there) = (&switches[*from], &switches[*to]);
        let other = titled(&there.name, &there.address);
        names.push((*from, *port, other.clone()));
        let Some(back) = ends.get(&(*to, *from)) else {
            continue;
        };
        let (near, far) = (&here.ports[*port], &there.ports[*back]);
        let missing: Vec<u32> = (near.vlans.iter())
            .filter(|v| !far.vlans.contains(v))
            .copied()
            .collect();
        if !missing.is_empty() {
            let warning = format!(
                "Port {} leads to {other}, whose port {} is not in VLAN {}. Devices in there do \
                 not get across.",
                near.number,
                far.number,
                ranges(&missing)
            );
            warnings.push((*from, warning));
        }
    }
    warnings.sort();
    for (switch, warning) in warnings {
        switches[switch].warnings.push(warning);
    }
    names.sort();
    for (switch, port, name) in names {
        switches[switch].ports[port].leads_to.push(name);
    }
}

/// The switches that these routers can read right now, each with the one that does.
pub async fn of_routers(
    app: &App,
    routers: &[i64],
) -> std::result::Result<Vec<(i64, Switch)>, sqlx::Error> {
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, device_id, address FROM switch WHERE device_id = ANY ($1) ORDER BY id",
    )
    .bind(routers)
    .fetch_all(&app.0.db)
    .await?;
    let heard: HashMap<i64, Heard> = (routers.iter())
        .filter_map(|id| Some((*id, app.0.online.switches(*id)?)))
        .collect();
    let mut macs = HashSet::new();
    let found = rows.into_iter().filter_map(|(id, device, address)| {
        let sight = heard.get(&device)?.get(&id)?.as_ref()?;
        let mut switch = Files::parse(&sight.files).describe(&HashMap::new());
        (switch.id, switch.address) = (id, address);
        // Two routers may read the same one.
        let is_new = sight.state == SwitchState::Online && macs.insert(switch.mac.clone());
        is_new.then_some((device, switch))
    });
    Ok(found.collect())
}

/// Neighbors by the same maker that nobody has added.
fn found(report: &Report, rows: &[Row]) -> Vec<FoundSwitch> {
    let mut seen: HashSet<&str> = HashSet::new();
    (report.neighbors.iter())
        .filter(|n| {
            MIKROTIK
                .iter()
                .any(|m| n.mac.to_ascii_lowercase().starts_with(m))
        })
        .filter(|n| parse_address(&n.ip).is_some())
        .filter(|n| {
            !rows
                .iter()
                .any(|r| r.address == n.ip || r.mac.eq_ignore_ascii_case(&n.mac))
        })
        .filter(|n| seen.insert(&n.ip))
        .take(20)
        .map(|n| FoundSwitch {
            address: n.ip.clone(),
            mac: n.mac.clone(),
        })
        .collect()
}

fn parse_address(text: &str) -> Option<Ipv4Addr> {
    text.parse().ok().filter(Ipv4Addr::is_private)
}

fn check(request: &mut SaveSwitchRequest) -> Result<()> {
    let address = parse_address(request.address.trim());
    let address =
        address.ok_or_else(|| refuse("The switch needs a private address, such as 192.168.1.2"))?;
    request.address = address.to_string();
    let good = |c: char| c.is_ascii() && !c.is_ascii_control();
    if request.password.len() > MAX_PASSWORD || !request.password.chars().all(good) {
        return Err(refuse(format!(
            "SwOS only takes passwords with up to {MAX_PASSWORD} letters, digits and signs"
        )));
    }
    Ok(())
}

fn vault(app: &App) -> Result<&Vault> {
    app.0.vault.as_ref().ok_or_else(|| refuse(NO_KEY))
}

fn is_taken(e: sqlx::Error) -> Error {
    match &e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            refuse("This router reads that switch already")
        }
        _ => e.into(),
    }
}

async fn add(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Body(mut request): Body<SaveSwitchRequest>,
) -> Result<StatusCode> {
    check(&mut request)?;
    let vault = vault(&app)?;
    let mut tx = app.0.db.begin().await?;
    // Also has others wait who add one.
    let query = "SELECT approved FROM device WHERE id = $1 FOR UPDATE";
    let approved: bool = sqlx::query_scalar(query)
        .bind(device)
        .fetch_one(&mut *tx)
        .await?;
    if !approved {
        return Err(refuse("Approve this router first"));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM switch WHERE device_id = $1")
        .bind(device)
        .fetch_one(&mut *tx)
        .await?;
    if count >= MAX_SWITCHES {
        return Err(refuse(format!(
            "A router can read {MAX_SWITCHES} switches. Add this one to another router."
        )));
    }
    let id: i64 =
        sqlx::query_scalar("INSERT INTO switch (device_id, address) VALUES ($1, $2) RETURNING id")
            .bind(device)
            .bind(&request.address)
            .fetch_one(&mut *tx)
            .await
            .map_err(is_taken)?;
    set_password(&mut tx, vault, id, &request.password).await?;
    let (kind, who) = (EventKind::SwitchAdded, &access.actor.name);
    events::record(&mut tx, About::Device(device), kind, who, &request.address).await?;
    tx.commit().await?;
    app.0.online.send(device, Event::Switches);
    Ok(StatusCode::NO_CONTENT)
}

async fn set_password(db: &mut PgConnection, vault: &Vault, id: i64, password: &str) -> Result<()> {
    let request = SaveSwitchRequest {
        password: password.into(),
        ..Default::default()
    };
    sqlx::query("UPDATE switch SET password = $2 WHERE id = $1")
        .bind(id)
        .bind(vault.seal(&place(id), &request))
        .execute(db)
        .await?;
    Ok(())
}

async fn save(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, id)): Path<(i64, i64)>,
    Body(mut request): Body<SaveSwitchRequest>,
) -> Result<StatusCode> {
    check(&mut request)?;
    let vault = vault(&app)?;
    let mut tx = app.0.db.begin().await?;
    let query = "SELECT address FROM switch WHERE id = $1 AND device_id = $2 FOR UPDATE";
    let old: Option<String> = sqlx::query_scalar(query)
        .bind(id)
        .bind(device)
        .fetch_optional(&mut *tx)
        .await?;
    let old = old.ok_or_else(|| missing("switch"))?;
    if !request.password.is_empty() {
        set_password(&mut tx, vault, id, &request.password).await?;
    } else if old != request.address {
        // Or someone who does not know it could have it sent to a device of their own.
        return Err(refuse("Enter the password too when the address changes"));
    }
    sqlx::query("UPDATE switch SET address = $2 WHERE id = $1")
        .bind(id)
        .bind(&request.address)
        .execute(&mut *tx)
        .await
        .map_err(is_taken)?;
    let (kind, who) = (EventKind::SwitchSaved, &access.actor.name);
    events::record(&mut tx, About::Device(device), kind, who, &request.address).await?;
    tx.commit().await?;
    app.0.online.send(device, Event::Switches);
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, id)): Path<(i64, i64)>,
) -> Result<StatusCode> {
    let mut tx = app.0.db.begin().await?;
    let query = "DELETE FROM switch WHERE id = $1 AND device_id = $2 RETURNING address";
    let address: Option<String> = sqlx::query_scalar(query)
        .bind(id)
        .bind(device)
        .fetch_optional(&mut *tx)
        .await?;
    let address = address.ok_or_else(|| missing("switch"))?;
    let (kind, who) = (EventKind::SwitchRemoved, &access.actor.name);
    events::record(&mut tx, About::Device(device), kind, who, &address).await?;
    tx.commit().await?;
    app.0.online.send(device, Event::Switches);
    Ok(StatusCode::NO_CONTENT)
}

/// Whether the router reads this switch.
async fn check_reads(app: &App, device: i64, id: i64) -> Result<()> {
    let query = "SELECT EXISTS (SELECT FROM switch WHERE id = $1 AND device_id = $2)";
    let exists: bool = sqlx::query_scalar(query)
        .bind(id)
        .bind(device)
        .fetch_one(&app.0.db)
        .await?;
    exists.then_some(()).ok_or_else(|| missing("switch"))
}

async fn metrics(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, id, hours)): Path<(i64, i64, i64)>,
) -> Result<Proto<Metrics>> {
    check_reads(&app, device, id).await?;
    let subject = Subject::Router(device);
    let Some(hours) = telemetry::visible(&app, &access, subject, hours).await? else {
        return Ok(Proto(Metrics::default()));
    };
    let metrics = telemetry::of_switch(&app, access.org, id, hours).await;
    Ok(Proto(metrics.map_err(Error::Internal)?))
}

async fn changes(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(device): DeviceId,
    Path((_, id)): Path<(i64, i64)>,
) -> Result<Proto<SwitchChanges>> {
    check_reads(&app, device, id).await?;
    // What it was in another site is not for people who only see this one.
    let only_here = access.sites().map(|_| device);
    let changes = configs(&app, id, only_here).await?;
    Ok(Proto(SwitchChanges { changes }))
}

/// How the config of a switch has changed. With a router, only since that one is in its site.
async fn configs(app: &App, id: i64, since: Option<i64>) -> Result<Vec<SwitchChange>> {
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT extract(epoch FROM at)::bigint, files FROM switch_config WHERE switch_id = $1
         AND at > coalesce((SELECT came_at FROM device WHERE id = $2), '-infinity')
         ORDER BY id DESC",
    )
    .bind(id)
    .bind(since)
    .fetch_all(&app.0.db)
    .await?;
    let mut configs = Vec::new();
    for (at, files) in rows {
        configs.push((at, Files::parse(&SwitchReport::decode(&*files)?.files)));
    }
    let changes = configs
        .iter()
        .enumerate()
        .map(|(i, (at, new))| SwitchChange {
            at: *at,
            lines: (configs.get(i + 1)).map_or_else(Vec::new, |(_, old)| swos::changes(old, new)),
        });
    Ok(changes.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::app_with_router;
    use crate::swos::tests::{css326, with};
    use openwrt_mgmt_proto::portal::{Switch, SwitchClient};
    use openwrt_mgmt_proto::v1::{Lease, Neighbor};
    use sqlx::PgPool;

    async fn add_switch(db: &PgPool, device: i64, address: &str) -> i64 {
        let query = "INSERT INTO switch (device_id, address) VALUES ($1, $2) RETURNING id";
        let query = sqlx::query_scalar(query).bind(device).bind(address);
        query.fetch_one(db).await.unwrap()
    }

    fn says(id: i64, files: HashMap<String, String>) -> SwitchReport {
        SwitchReport {
            id,
            files,
            ..Default::default()
        }
    }

    fn fails(id: i64, problem: SwitchProblem) -> SwitchReport {
        SwitchReport {
            id,
            problem: problem.into(),
            ..Default::default()
        }
    }

    /// As another switch, with the other one behind the last port.
    fn second() -> HashMap<String, String> {
        let mut files = with("sys.b", "mac:'020000000001'", "mac:'020000000009'");
        let hosts = "[{adr:'020000000001',vid:0x0001,prt:0x18}]";
        files.insert("!dhost.b".into(), hosts.into());
        let vlans = files.get_mut("vlan.b").unwrap();
        *vlans = vlans.replace("mbr:0x03000000", "mbr:0x02000000");
        files
    }

    async fn shown(app: &App, device: i64) -> Vec<Switch> {
        let Ok(Proto(all)) = list(State(app.clone()), DeviceId(device)).await else {
            panic!("the list does not work");
        };
        all.switches
    }

    /// Without who asks.
    async fn changes_of(app: &App, id: i64) -> Vec<SwitchChange> {
        let known = configs(app, id, None).await;
        known.unwrap_or_else(|_| panic!("no changes"))
    }

    async fn events(db: &PgPool) -> Vec<(String, String)> {
        let query = "SELECT kind, detail FROM event ORDER BY id";
        sqlx::query_as(query).fetch_all(db).await.unwrap()
    }

    #[sqlx::test]
    async fn remembers_what_changed(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let id = add_switch(&db, device, "10.1.1.2").await;
        let elsewhere = add_switch(&db, device, "10.1.1.3").await;
        let lease = Lease {
            mac: "02:00:00:00:01:01".into(),
            hostname: "nas".into(),
            ..Default::default()
        };
        let _events = app.0.online.pretend(
            device,
            Report {
                leases: vec![lease],
                ..Default::default()
            },
        );
        app.0.online.watch_switches(device, &HashSet::from([id]));
        assert_eq!(
            shown(&app, device).await[0].state(),
            SwitchState::Unspecified
        );
        assert_eq!(have_problem(&app.0.online.switches(device).unwrap()), None);

        let mut counters = HashMap::new();
        let mut hear = async |report| store(&app, device, report, &mut counters).await.unwrap();
        hear(says(id, css326())).await;
        let switch = &shown(&app, device).await[0];
        assert_eq!(switch.state(), SwitchState::Online);
        assert_eq!((switch.id, &*switch.address), (id, "10.1.1.2"));
        assert!(switch.read_at > 0 && switch.ports[1].up);
        let clients = switch.ports.iter().flat_map(|p| &p.clients);
        assert_eq!(clients.filter(|c| c.name == "nas").count(), 1);
        let heard = app.0.online.switches(device).unwrap();
        assert_eq!(have_problem(&heard), Some(false));
        // The first time is no change, and neither is the same again.
        let mut later = with("sys.b", "upt:0x000072a2", "upt:0x00008a12");
        hear(says(id, later.clone())).await;
        assert!(events(&db).await.is_empty());

        let vlans = later.get_mut("vlan.b").unwrap();
        *vlans = vlans.replace("mbr:0x03000000", "mbr:0x02000000");
        hear(says(id, later.clone())).await;
        let changed = ("EVENT_KIND_SWITCH_CHANGED", "switch-1 (10.1.1.2)");
        let changed = (changed.0.to_string(), changed.1.to_string());
        assert_eq!(events(&db).await, [changed]);
        // Half of the files say nothing about the others.
        later.remove("fwd.b");
        hear(says(id, later)).await;
        assert_eq!(events(&db).await.len(), 1);
        let known = changes_of(&app, id).await;
        let lines: Vec<usize> = known.iter().map(|c| c.lines.len()).collect();
        assert_eq!(lines, [2, 0]);

        // What it cannot read now is shown as it was.
        hear(fails(id, SwitchProblem::Silent)).await;
        let switch = &shown(&app, device).await[0];
        assert_eq!(switch.state(), SwitchState::Silent);
        assert_eq!(switch.vlans.len(), 5);
        assert!(switch.ports.iter().all(|p| !p.up && p.clients.is_empty()));
        let heard = app.0.online.switches(device).unwrap();
        assert_eq!(have_problem(&heard), Some(true));

        // Another one at its address does not get mixed up with it.
        hear(says(id, second())).await;
        let switch = &shown(&app, device).await[0];
        assert_eq!(switch.state(), SwitchState::Replaced);
        assert_eq!(switch.mac, "02:00:00:00:00:01");
        assert_eq!(events(&db).await.len(), 1);
        for nonsense in [
            HashMap::new(),
            HashMap::from([("sys.b".into(), "<".into())]),
        ] {
            hear(says(id, nonsense)).await;
            assert_eq!(shown(&app, device).await[0].state(), SwitchState::NotSwos);
        }

        // It was not asked about this one, and that one is not there.
        hear(says(elsewhere, css326())).await;
        hear(says(999_999, css326())).await;
        assert_eq!(app.0.online.switches(device).unwrap().len(), 1);
        app.0.online.disconnect(device);
        let state = shown(&app, device).await[0].state();
        assert_eq!(state, SwitchState::RouterOffline);
    }

    #[sqlx::test]
    async fn charts_what_it_counts(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let id = add_switch(&db, device, "10.1.1.2").await;
        let hear = async |files| {
            store(&app, device, says(id, files), &mut HashMap::new())
                .await
                .unwrap();
        };
        hear(css326()).await;
        // Too early for another one.
        hear(css326()).await;
        let count = "SELECT count(*) FROM switch_sample";
        let count: i64 = sqlx::query_scalar(count).fetch_one(&db).await.unwrap();
        assert_eq!(count, 1);
        let earlier = "UPDATE switch_sample SET at = at - interval '1 minute'";
        sqlx::query(earlier).execute(&db).await.unwrap();
        // 6000 bytes more on port 2, and a broken packet.
        let mut files = with(
            "stats.b",
            "rb:[0x00000000,0x00001a0d",
            "rb:[0x00000000,0x0000317d",
        );
        let stats = files.get_mut("stats.b").unwrap();
        *stats = stats.replacen(
            "rfcs:[0x00000000,0x00000000",
            "rfcs:[0x00000000,0x00000006",
            1,
        );
        hear(files).await;

        let metrics = telemetry::of_switch(&app, 1, id, 1).await.unwrap();
        assert_eq!(metrics.step, 60);
        let of = |name: &str, port: &str, way: &str| {
            let mut all = metrics.series.iter().filter(|s| s.name == name);
            let found = all.find(|s| {
                s.attributes
                    .get("network.interface.name")
                    .is_none_or(|n| n == port)
                    && s.attributes
                        .get("network.io.direction")
                        .is_none_or(|w| w == way)
            });
            found.map(|s| s.value.clone())
        };
        let io = "system.network.io";
        assert_eq!(of(io, "2", "receive").unwrap(), [100.0]);
        assert_eq!(of(io, "2", "transmit").unwrap(), [0.0]);
        assert_eq!(of("system.network.errors", "2", "receive").unwrap(), [0.1]);
        assert_eq!(of("hw.temperature", "", "").unwrap(), [62.0, 62.0]);
        // Nothing was ever on this one.
        assert_eq!(of(io, "4", "receive"), None);
        let ports: HashSet<&String> = (metrics.series.iter())
            .filter_map(|s| s.attributes.get("network.interface.name"))
            .collect();
        assert_eq!(ports.len(), 4);
        // They go away with it.
        sqlx::query("DELETE FROM switch")
            .execute(&db)
            .await
            .unwrap();
        let metrics = telemetry::of_switch(&app, 1, id, 720).await.unwrap();
        assert!(metrics.series.is_empty());
    }

    #[sqlx::test]
    async fn what_was_in_another_site_stays_there(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let id = add_switch(&db, device, "10.1.1.2").await;
        let hear = async |files| {
            store(&app, device, says(id, files), &mut HashMap::new())
                .await
                .unwrap();
        };
        hear(css326()).await;
        let earlier = "UPDATE switch_config SET at = at - interval '1 hour'";
        sqlx::query(earlier).execute(&db).await.unwrap();
        let came = "UPDATE device SET came_at = now() - interval '1 minute'";
        sqlx::query(came).execute(&db).await.unwrap();
        hear(with("fwd.b", "dvid:[0x001e", "dvid:[0x0014")).await;
        let lines = |all: &[SwitchChange]| all.iter().map(|c| c.lines.len()).collect::<Vec<_>>();
        assert_eq!(lines(&changes_of(&app, id).await), [2, 0]);
        // Not even what it was before the first change here.
        let Ok(here) = configs(&app, id, Some(device)).await else {
            panic!("no changes");
        };
        assert_eq!(lines(&here), [0]);
    }

    #[sqlx::test]
    async fn a_router_only_speaks_for_its_own(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let other: i64 = sqlx::query_scalar(
            "INSERT INTO device (org_id, site_id, public_key, approved)
             SELECT org_id, site_id, 'other', true FROM device RETURNING id",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let id = add_switch(&db, device, "10.1.1.2").await;
        let _events = app.0.online.pretend(other, Report::default());
        app.0.online.watch_switches(other, &HashSet::from([id]));
        let report = says(id, css326());
        store(&app, other, report, &mut HashMap::new())
            .await
            .unwrap();
        let mac: String = sqlx::query_scalar("SELECT mac FROM switch")
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(mac.is_empty());
    }

    #[sqlx::test]
    async fn keeps_only_so_many(db: PgPool) {
        let (app, device) = app_with_router(&db).await;
        let id = add_switch(&db, device, "10.1.1.2").await;
        for vlan in 0..MAX_CONFIGS + 5 {
            let files = with(
                "fwd.b",
                "dvid:[0x001e",
                &format!("dvid:[0x{:04x}", vlan + 2),
            );
            let report = says(id, files);
            store(&app, device, report, &mut HashMap::new())
                .await
                .unwrap();
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM switch_config")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(count, MAX_CONFIGS);
    }

    #[test]
    fn compares_both_ends_of_a_cable() {
        let mut first = with("!dhost.b", "adr:'020000000101'", "adr:'020000000009'");
        // They are all on one port, whichever that is.
        let hosts = "[{adr:'020000000009',vid:0x0001,prt:0x19}]";
        first.insert("!dhost.b".into(), hosts.into());
        let describe = |id, files| {
            let mut switch = Files::parse(files).describe(&HashMap::new());
            (switch.id, switch.address) = (id, format!("10.1.1.{id}"));
            switch
        };
        let mut both = [describe(1, &first), describe(2, &second())];
        let own = both.clone().map(|s| s.warnings.len());
        connect(&mut both);
        assert_eq!(both[0].ports[25].leads_to, ["switch-1 (10.1.1.2)"]);
        assert_eq!(both[1].ports[24].leads_to, ["switch-1 (10.1.1.1)"]);
        assert_eq!(both[0].warnings.len(), own[0] + 1);
        assert!(both[0].warnings[own[0]].contains("is not in VLAN 50"));
        assert_eq!(both[1].warnings.len(), own[1]);
    }

    /// As with a real pair: the first one never hears the second, but both hear what is
    /// behind the other.
    #[test]
    fn one_end_is_enough() {
        let port = |number, macs: &[&str], vlans: &[u32]| SwitchPort {
            number,
            vlans: vlans.into(),
            clients: (macs.iter())
                .map(|mac| SwitchClient {
                    mac: mac.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let switch = |name: &str, ports| Switch {
            name: name.into(),
            mac: name.into(),
            address: format!("ip-{name}"),
            ports,
            ..Default::default()
        };
        let first = switch(
            "one",
            vec![
                port(1, &["ap", "tv"], &[30]),
                port(2, &["phone", "gw"], &[30, 50]),
            ],
        );
        let second = switch(
            "two",
            vec![
                port(1, &["phone", "gw"], &[30]),
                port(2, &["one", "ap"], &[30]),
            ],
        );
        let mut both = [first.clone(), second.clone()];
        connect(&mut both);
        assert_eq!(both[0].ports[1].leads_to, ["two (ip-two)"]);
        assert!(both[0].ports[0].leads_to.is_empty());
        assert_eq!(both[1].ports[1].leads_to, ["one (ip-one)"]);
        assert!(both[0].warnings[0].contains("is not in VLAN 50"));

        // Nothing in common, so nobody knows.
        let lonely = switch("one", vec![port(1, &["tv"], &[30]), port(2, &[], &[30])]);
        let mut both = [lonely, second.clone()];
        connect(&mut both);
        assert!(both[0].ports.iter().all(|p| p.leads_to.is_empty()));

        // With a third one in between, the outer ones are not next to each other.
        let middle = switch(
            "mid",
            vec![
                port(1, &["one", "ap"], &[30]),
                port(2, &["two", "gw"], &[30]),
            ],
        );
        let outer = switch(
            "one",
            vec![
                port(1, &["ap"], &[30]),
                port(2, &["mid", "two", "gw"], &[30]),
            ],
        );
        let last = switch(
            "two",
            vec![
                port(1, &["gw"], &[30]),
                port(2, &["mid", "one", "ap"], &[30]),
            ],
        );
        let mut all = [outer, middle, last];
        connect(&mut all);
        assert_eq!(all[0].ports[1].leads_to, ["mid (ip-mid)"]);
        assert_eq!(all[2].ports[1].leads_to, ["mid (ip-mid)"]);
        assert_eq!(all[1].ports[1].leads_to, ["two (ip-two)"]);
    }

    #[test]
    fn finds_others() {
        let neighbor = |ip: &str, mac: &str| Neighbor {
            ip: ip.into(),
            mac: mac.into(),
            ..Default::default()
        };
        let report = Report {
            neighbors: vec![
                neighbor("10.1.1.2", "cc:2d:e0:00:00:01"),
                neighbor("10.1.0.2", "CC:2D:E0:00:00:02"),
                neighbor("10.1.0.2", "cc:2d:e0:00:00:02"),
                neighbor("10.1.0.3", "02:00:00:00:00:03"),
                neighbor("fe80::1", "cc:2d:e0:00:00:04"),
                neighbor("", "cc:2d:e0:00:00:05"),
                neighbor("8.8.8.8", "cc:2d:e0:00:00:06"),
            ],
            ..Default::default()
        };
        let row = Row {
            id: 1,
            address: "10.1.1.2".into(),
            mac: String::new(),
            read_at: 0,
        };
        let found: Vec<String> = (found(&report, &[row]).into_iter())
            .map(|f| f.address)
            .collect();
        assert_eq!(found, ["10.1.0.2"]);
    }

    #[test]
    fn checks_what_someone_types() {
        let check = |address: &str, password: &str| {
            let mut request = SaveSwitchRequest {
                address: address.into(),
                password: password.into(),
            };
            check(&mut request).is_ok().then_some(request.address)
        };
        assert_eq!(check(" 10.1.1.2 ", "").unwrap(), "10.1.1.2");
        assert!(check("10.1.1.2", "fifteen letters").is_some());
        for (address, password) in [
            ("10.1.1.2", "sixteen letters!"),
            ("10.1.1.2", "grün"),
            ("10.1.1.2", "a\r\nb"),
            ("8.8.8.8", ""),
            ("127.0.0.1", ""),
            ("switch.lan", ""),
            ("10.1.1.2:8080", ""),
            ("", ""),
        ] {
            assert_eq!(check(address, password), None, "{address} {password}");
        }
    }
}
