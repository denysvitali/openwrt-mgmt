//! Tells orgs with a webhook about problems of their routers, once when one
//! starts and once when it is over.
//!
//! Which problems there are is in the database, with who knows of them, so a
//! restart of the server changes nothing. What could not be sent stays there and
//! is tried again. Problems from before the webhook are never mentioned.

use crate::metrics::connections;
use crate::webhook::{self, Message};
use crate::{App, awaited, backup, cables, firmware, glance, rollout, switches, updates};
use openwrt_mgmt_proto::portal::AgentUpdate;
use openwrt_mgmt_proto::settings::Webhook;
use serde_json::json;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Duration;
use tokio::task::{self, JoinSet};

/// The routers of a site rarely fail in the same second. A message waits until
/// nothing was added for so long,
const SETTLED: f64 = 120.0;
/// but not longer than this.
const OVERDUE: f64 = 600.0;
/// Those that could not be sent for so long after the end are dropped.
const STALE: &str = "1 day";
/// To one org at once. The rest follows a minute later.
const MAX_AT_ONCE: usize = 5;
const MAX_NAMES: usize = 10;
/// How many minutes of packet loss are averaged, as a minute has only 30 pings.
const LOSS_MINUTES: usize = 15;

/// The same as in the rules of the Helm chart.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Offline,
    ConfigFailed,
    Restored,
    RolloutWaits,
    ClientsMissing,
    UpdateFailed,
    UpdateSilent,
    WifiSilent,
    UpgradeSilent,
    Hot,
    PacketLoss,
    ConnectionsFull,
    StorageFull,
    MemoryFull,
    SlowCable,
    SwitchSilent,
}

impl Kind {
    const ALL: [Self; 16] = [
        Self::Offline,
        Self::ConfigFailed,
        Self::Restored,
        Self::RolloutWaits,
        Self::ClientsMissing,
        Self::UpdateFailed,
        Self::UpdateSilent,
        Self::WifiSilent,
        Self::UpgradeSilent,
        Self::Hot,
        Self::PacketLoss,
        Self::ConnectionsFull,
        Self::StorageFull,
        Self::MemoryFull,
        Self::SlowCable,
        Self::SwitchSilent,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::ConfigFailed => "config_failed",
            Self::Restored => "database_restored",
            Self::RolloutWaits => "rollout_waits",
            Self::ClientsMissing => "clients_missing",
            Self::UpdateFailed => "agent_update_failed",
            Self::UpdateSilent => "agent_update_silent",
            Self::WifiSilent => "wifi_silent",
            Self::UpgradeSilent => "openwrt_upgrade_silent",
            Self::Hot => "hot",
            Self::PacketLoss => "packet_loss",
            Self::ConnectionsFull => "connections_full",
            Self::StorageFull => "storage_full",
            Self::MemoryFull => "memory_full",
            Self::SlowCable => "slow_cable",
            Self::SwitchSilent => "switch_silent",
        }
    }

    /// How many seconds it has to last to be worth a message, which comes at
    /// least `SETTLED` later.
    fn patience(self) -> f64 {
        let minutes = match self {
            Self::ConfigFailed => 0,
            // After a restart of the server, routers have to say who is there, and what they have.
            Self::RolloutWaits | Self::ClientsMissing | Self::Restored => 2,
            // These have waited long before that.
            Self::WifiSilent => 2,
            Self::PacketLoss | Self::UpgradeSilent | Self::ConnectionsFull | Self::SwitchSilent => {
                5
            }
            // Longer than an update of the server takes.
            Self::Offline | Self::UpdateSilent => 8,
            // An update of the agent needs storage for a while.
            Self::Hot | Self::StorageFull | Self::MemoryFull | Self::SlowCable => 15,
            // The server tries it every 10 minutes.
            Self::UpdateFailed => 60,
        };
        f64::from(minutes * 60)
    }

    /// The title and the text, with `{}` for the routers and their site.
    fn words(self, over: bool, many: bool) -> (&'static str, String) {
        let is = if many { "are" } else { "is" };
        let have = if many { "have" } else { "has" };
        let lose = if many { "lose" } else { "loses" };
        let lost = "after the last change";
        match (self, over) {
            (Self::Offline, false) => ("Offline", format!("{{}} {is} offline.")),
            (Self::Offline, true) => ("Back online", format!("{{}} {is} back.")),
            (Self::ConfigFailed, false) => (
                "Change failed",
                "A change did not work on {}. The old config is back.".into(),
            ),
            (Self::ConfigFailed, true) => (
                "Failed change settled",
                format!("{{}} {have} got another change since the one that failed."),
            ),
            (Self::Restored, false) => (
                "Changes stopped",
                "The database of the server was restored or replaced. A change of {} that waited \
                 was cancelled, or one on trial was kept. Look at it, and apply it again if needed."
                    .into(),
            ),
            (Self::Restored, true) => (
                "Stopped changes settled",
                format!(
                    "{{}} {have} got another change since the database was restored or replaced."
                ),
            ),
            (Self::RolloutWaits, false) => (
                "Decision needed",
                "The last change of {} needs a decision: devices did not come back to the Wi-Fi, \
                 it goes back unless someone keeps it, or it cannot go back."
                    .into(),
            ),
            (Self::RolloutWaits, true) => (
                "Decision made",
                "The last change of {} does not need a decision anymore.".into(),
            ),
            (Self::ClientsMissing, false) => (
                "Wi-Fi devices missing",
                format!(
                    "Nothing came back to the Wi-Fi of {{}} {lost}. Devices may need another \
                     password, or the config from before."
                ),
            ),
            (Self::ClientsMissing, true) => (
                "Wi-Fi devices not missing",
                format!("The Wi-Fi of {{}} is not waiting for devices anymore {lost}."),
            ),
            (Self::UpdateFailed, false) => (
                "Agent update failed",
                "The agent of {} cannot be updated.".into(),
            ),
            (Self::UpdateFailed, true) => (
                "Agent update settled",
                "The agent update of {} does not fail anymore.".into(),
            ),
            (Self::UpdateSilent, false) => (
                "Lost after agent update",
                "{} did not come back after an agent update.".into(),
            ),
            (Self::UpdateSilent, true) => (
                "Back after agent update",
                format!("{{}} {is} back after an agent update."),
            ),
            (Self::WifiSilent, false) => (
                "Wi-Fi not on the air",
                format!(
                    "{{}} {have} Wi-Fi that is not on the air. Often, its channel is not allowed \
                     in the country."
                ),
            ),
            (Self::WifiSilent, true) => (
                "Wi-Fi on the air again",
                "All Wi-Fi of {} is on the air.".into(),
            ),
            (Self::UpgradeSilent, false) => (
                "Lost after OpenWrt upgrade",
                "{} did not come back from an upgrade of OpenWrt. Someone may have to go there."
                    .into(),
            ),
            (Self::UpgradeSilent, true) => (
                "Back after OpenWrt upgrade",
                format!("{{}} {is} back after an upgrade of OpenWrt."),
            ),
            (Self::Hot, false) => ("Too hot", format!("{{}} {is} over 100 °C hot.")),
            (Self::Hot, true) => ("Cooled down", format!("{{}} {have} cooled down.")),
            (Self::PacketLoss, false) => (
                "Packet loss",
                format!("{{}} {lose} more than 10% of the packets to the internet."),
            ),
            (Self::PacketLoss, true) => (
                "Packet loss over",
                format!("{{}} {lose} hardly any packets anymore."),
            ),
            (Self::ConnectionsFull, false) => (
                "Too many connections",
                "The table of connections of {} is over 90% full. Once it is full, nothing new \
                 gets through, as if the line was dead. Often, a single device opens too many."
                    .into(),
            ),
            (Self::ConnectionsFull, true) => (
                "Room for connections again",
                "The table of connections of {} has room again.".into(),
            ),
            (Self::StorageFull, false) => (
                "Storage full",
                "The storage of {} is almost full, so changes and updates may not work.".into(),
            ),
            (Self::StorageFull, true) => (
                "Room in storage again",
                "The storage of {} has room again.".into(),
            ),
            (Self::MemoryFull, false) => (
                "Memory full",
                format!("{{}} {have} less than 5% of the memory left."),
            ),
            (Self::MemoryFull, true) => (
                "Room in memory again",
                "The memory of {} has room again.".into(),
            ),
            (Self::SlowCable, false) => (
                "Slow cable",
                "The cable from {} towards the internet is slower than before. Often, the cable \
                 or its plug is broken."
                    .into(),
            ),
            (Self::SlowCable, true) => (
                "Cable not slow anymore",
                "The cable from {} towards the internet is as fast as before, or has been like \
                 this for a week."
                    .into(),
            ),
            (Self::SwitchSilent, false) => (
                "Switch cannot be read",
                "A switch next to {} does not answer, or not as expected.".into(),
            ),
            (Self::SwitchSilent, true) => (
                "Switch answers again",
                "All switches next to {} answer.".into(),
            ),
        }
    }
}

/// What can be said about a problem right now.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Now {
    /// Such as the temperature of a router that is offline.
    Unknown,
    Fine,
    /// For so many seconds, or since now if nobody knows.
    Lasts(f64),
}

impl Now {
    fn is(problem: bool) -> Self {
        match problem {
            true => Self::Lasts(0.0),
            false => Self::Fine,
        }
    }

    /// It has to be clearly better to be over, or it would come and go.
    fn above(value: Option<f64>, limit: f64, fine: f64, known: bool) -> Self {
        value.map_or(Self::Unknown, |value| {
            Self::is(value > if known { fine } else { limit })
        })
    }

    fn below(value: Option<f64>, limit: f64, fine: f64, known: bool) -> Self {
        Self::above(value.map(|v| -v), -limit, -fine, known)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    /// May still go away by itself.
    New,
    /// Has to be told.
    Due,
    Told,
    /// Was there before the webhook.
    Quiet,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Due => "due",
            Self::Told => "told",
            Self::Quiet => "quiet",
        }
    }

    fn parse(name: &str) -> Self {
        match name {
            "new" => Self::New,
            "due" => Self::Due,
            "told" => Self::Told,
            _ => Self::Quiet,
        }
    }
}

struct Known {
    state: State,
    /// How many seconds ago it began.
    since: f64,
    ended: bool,
}

#[derive(PartialEq, Debug)]
enum Step {
    Nothing,
    Add(State, f64),
    Due,
    /// It is over. Whoever knows of it will be told.
    End,
    /// It was not over after all.
    Resume,
    Forget,
}

/// `watched` is for how many seconds problems are looked for. `None` if this is
/// the first time.
fn step(known: Option<&Known>, now: Now, patience: f64, watched: Option<f64>) -> Step {
    let Some(known) = known else {
        let Now::Lasts(since) = now else {
            return Step::Nothing;
        };
        let state = if watched.is_none_or(|watched| since > watched) {
            State::Quiet
        } else if since >= patience {
            State::Due
        } else {
            State::New
        };
        return Step::Add(state, since);
    };
    match (known.state, now) {
        (State::New, Now::Lasts(since)) if known.since.max(since) >= patience => Step::Due,
        (State::New, Now::Fine | Now::Unknown) => Step::Forget,
        (State::Quiet, Now::Fine) => Step::Forget,
        (State::Due | State::Told, Now::Fine) if !known.ended => Step::End,
        (State::Due | State::Told, Now::Lasts(_)) if known.ended => Step::Resume,
        _ => Step::Nothing,
    }
}

/// The packet loss of the last minutes of each router.
#[derive(Default)]
struct Losses(HashMap<i64, VecDeque<f64>>);

impl Losses {
    /// The average, once there is one.
    fn add(&mut self, router: i64, loss: Option<f64>) -> Option<f64> {
        let Some(loss) = loss else {
            self.0.remove(&router);
            return None;
        };
        let last = self.0.entry(router).or_default();
        last.push_back(loss);
        if last.len() > LOSS_MINUTES {
            last.pop_front();
        }
        (last.len() == LOSS_MINUTES).then(|| last.iter().sum::<f64>() / LOSS_MINUTES as f64)
    }
}

/// Looks for problems every minute, and sends messages about them.
pub async fn watch(app: App) {
    let mut minutely = tokio::time::interval(Duration::from_secs(60));
    let mut losses = Losses::default();
    let mut sending: JoinSet<()> = JoinSet::new();
    // Orgs with a slow server do not hold up the others.
    let mut busy: HashMap<task::Id, i64> = HashMap::new();
    loop {
        minutely.tick().await;
        while let Some(done) = sending.try_join_next_with_id() {
            let id = done.map_or_else(|e| e.id(), |(id, ())| id);
            busy.remove(&id);
        }
        let told: HashSet<i64> = busy.values().copied().collect();
        if let Err(e) = observe(&app, &mut losses, &told).await {
            tracing::error!("cannot look for problems: {e}");
            continue;
        }
        let orgs = "SELECT DISTINCT org_id FROM alert JOIN webhook USING (org_id)
             WHERE retry_at <= now() AND (state = 'due' OR state = 'told' AND ended_at IS NOT NULL)";
        let orgs: Vec<i64> = match sqlx::query_scalar(orgs).fetch_all(&app.0.db).await {
            Ok(orgs) => orgs,
            Err(e) => {
                tracing::error!("cannot look for messages to send: {e}");
                continue;
            }
        };
        for org in orgs {
            if told.contains(&org) {
                continue;
            }
            let app = app.clone();
            let sender = sending.spawn(async move {
                let send = |hook, message| webhook::send(app.clone(), hook, message);
                if let Err(e) = tell(&app, org, send).await {
                    tracing::error!("cannot send the messages of an org: {e}");
                }
            });
            busy.insert(sender.id(), org);
        }
    }
}

#[derive(sqlx::FromRow)]
struct Router {
    id: i64,
    org_id: i64,
    /// For how many seconds problems are looked for.
    watched: Option<f64>,
    config_failed: bool,
    /// The server stopped its last change, see `backup.rs`.
    restored: bool,
    /// For how many seconds it is gone.
    offline: Option<f64>,
}

/// Compares the problems of all routers with those that are known. Leaves out
/// orgs that are being told about theirs.
async fn observe(app: &App, losses: &mut Losses, busy: &HashSet<i64>) -> sqlx::Result<()> {
    let db = &app.0.db;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM alert USING device WHERE device.id = device_id
         AND (NOT approved OR ended_at < now() - interval '{STALE}')"
    )))
    .execute(db)
    .await?;
    let new = "SELECT org_id FROM webhook WHERE watched_since IS NULL";
    let new: Vec<i64> = sqlx::query_scalar(new).fetch_all(db).await?;
    let routers: Vec<Router> = sqlx::query_as(
        "SELECT device.id, device.org_id,
         extract(epoch FROM now() - watched_since)::float8 AS watched,
         coalesce((SELECT state = 'failed' FROM revision WHERE device_id = device.id
             ORDER BY number DESC LIMIT 1), false) AS config_failed,
         coalesce((SELECT reason = ANY($1) FROM revision WHERE device_id = device.id
             ORDER BY number DESC LIMIT 1), false) AS restored,
         (SELECT extract(epoch FROM now() - started_at)::float8 FROM outage
             WHERE device_id = device.id AND ended_at IS NULL) AS offline
         FROM device JOIN webhook USING (org_id) WHERE approved",
    )
    .bind(backup::REASONS)
    .fetch_all(db)
    .await?;
    let ids: HashSet<i64> = routers.iter().map(|r| r.id).collect();
    losses.0.retain(|id, _| ids.contains(id));
    if !routers.is_empty() {
        let known: Vec<(i64, String, String, f64, bool)> = sqlx::query_as(
            "SELECT device_id, kind, state, extract(epoch FROM now() - since)::float8,
             ended_at IS NOT NULL FROM alert",
        )
        .fetch_all(db)
        .await?;
        let known: HashMap<(i64, String), Known> = (known.into_iter())
            .map(|(router, kind, state, since, ended)| {
                let state = State::parse(&state);
                (
                    (router, kind),
                    Known {
                        state,
                        since,
                        ended,
                    },
                )
            })
            .collect();
        let updates = updates::states(app, None).await?;
        let returned = awaited::returned(db, None).await?;
        let rollouts = rollout::open(app, None).await?;
        let upgrades = firmware::open(app, None).await?;
        let orgs: HashSet<i64> = routers.iter().map(|r| r.org_id).collect();
        let sights = glance::by_router(app, orgs).await?;
        let cables = cables::best(db, None).await?;
        for router in &routers {
            let id = router.id;
            let summary = app.0.online.summary(id);
            let loss = losses.add(id, summary.as_ref().and_then(|s| s.packet_loss));
            if busy.contains(&router.org_id) {
                continue;
            }
            let update = updates.get(&id);
            let report = app.0.online.report(id);
            let system = report.as_ref().and_then(|r| r.system.as_ref());
            let (silent, only_monitored) = sights.get(&id).cloned().unwrap_or_default();
            for kind in Kind::ALL {
                let known = known.get(&(id, kind.name().to_string()));
                let is_known = known.is_some_and(|k| k.state != State::New);
                let now = match kind {
                    Kind::Offline => router.offline.map_or(Now::Fine, Now::Lasts),
                    // Nobody can apply another one, so this would never end.
                    Kind::ConfigFailed | Kind::Restored if only_monitored => Now::Fine,
                    Kind::ConfigFailed => Now::is(router.config_failed),
                    Kind::Restored => Now::is(router.restored),
                    Kind::RolloutWaits => Now::is(rollout::needs_decision(rollouts.get(&id), id)),
                    Kind::ClientsMissing => Now::is(awaited::gone(returned.get(&id)) > 0),
                    Kind::UpdateFailed => (update.map(|u| u.failing_secs))
                        .filter(|s| *s > 0.0)
                        .map_or(Now::Fine, Now::Lasts),
                    Kind::UpdateSilent => {
                        Now::is(update.is_some_and(|u| u.state == AgentUpdate::Silent))
                    }
                    // After a disconnect, nobody knows.
                    Kind::WifiSilent if !app.0.online.contains(id) => Now::Unknown,
                    Kind::WifiSilent => Now::is(!silent.is_empty()),
                    Kind::UpgradeSilent => Now::is(upgrades.get(&id).is_some_and(|u| u.silent)),
                    Kind::Hot => {
                        let temperature = summary.as_ref().and_then(|s| s.temperature);
                        Now::above(temperature, 100.0, 95.0, is_known)
                    }
                    Kind::PacketLoss => Now::above(loss, 0.1, 0.05, is_known),
                    Kind::ConnectionsFull => {
                        Now::above(system.and_then(connections), 0.9, 0.8, is_known)
                    }
                    Kind::StorageFull => {
                        let left = system.filter(|s| s.storage_total > 0);
                        let left = left.map(|s| s.storage_available as f64 / 1024.0);
                        Now::below(left, 512.0, 1024.0, is_known)
                    }
                    Kind::MemoryFull => {
                        let left = system.filter(|s| s.memory_total > 0);
                        let left = left.map(|s| s.memory_available as f64 / s.memory_total as f64);
                        Now::below(left, 0.05, 0.08, is_known)
                    }
                    Kind::SlowCable => report.as_ref().map_or(Now::Unknown, |r| {
                        Now::is(cables::slow(r, cables.get(&id)).is_some())
                    }),
                    Kind::SwitchSilent => (app.0.online.switches(id))
                        .and_then(|heard| switches::have_problem(&heard))
                        .map_or(Now::Unknown, Now::is),
                };
                let step = step(known, now, kind.patience(), router.watched);
                take(db, id, kind, step).await?;
            }
        }
    }
    sqlx::query("UPDATE webhook SET watched_since = now() WHERE org_id = ANY($1)")
        .bind(new)
        .execute(db)
        .await?;
    Ok(())
}

async fn take(db: &PgPool, router: i64, kind: Kind, step: Step) -> sqlx::Result<()> {
    let change = match step {
        Step::Nothing => return Ok(()),
        Step::Add(state, since) => {
            // The router or the webhook may be gone since.
            let add = "INSERT INTO alert (org_id, device_id, kind, since, state)
                 SELECT org_id, id, $2, now() - make_interval(secs => $3), $4
                 FROM device JOIN webhook USING (org_id) WHERE id = $1 ON CONFLICT DO NOTHING";
            sqlx::query(add)
                .bind(router)
                .bind(kind.name())
                .bind(since)
                .bind(state.name())
                .execute(db)
                .await?;
            return Ok(());
        }
        Step::Due => "UPDATE alert SET state = 'due' WHERE device_id = $1 AND kind = $2",
        Step::End => "UPDATE alert SET ended_at = now() WHERE device_id = $1 AND kind = $2",
        Step::Resume => "UPDATE alert SET ended_at = NULL WHERE device_id = $1 AND kind = $2",
        Step::Forget => "DELETE FROM alert WHERE device_id = $1 AND kind = $2",
    };
    let change = sqlx::query(change).bind(router).bind(kind.name());
    change.execute(db).await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct News {
    device_id: i64,
    kind: String,
    org: String,
    site_id: i64,
    site: String,
    hostname: String,
    /// Unix time.
    since: i64,
    ended_at: Option<i64>,
    now: i64,
}

impl News {
    /// For how many seconds there is something to tell.
    fn settled(&self, kind: Kind) -> f64 {
        match self.ended_at {
            Some(ended) => (self.now - ended) as f64,
            None => (self.now - self.since) as f64 - kind.patience(),
        }
    }
}

/// Tells an org what it does not know yet. Nothing else changes these problems
/// meanwhile, see `observe`.
async fn tell<F: Future<Output = Result<(), &'static str>>>(
    app: &App,
    org: i64,
    send: impl Fn(Webhook, Message) -> F,
) -> sqlx::Result<()> {
    let db = &app.0.db;
    let query = "SELECT sealed FROM webhook WHERE org_id = $1 AND retry_at <= now()";
    let sealed: Option<Vec<u8>> = (sqlx::query_scalar(query).bind(org))
        .fetch_optional(db)
        .await?;
    let Some(sealed) = sealed else {
        return Ok(());
    };
    let news: Vec<News> = sqlx::query_as(
        "SELECT device_id, kind, org.name AS org, site_id, site.name AS site, hostname,
         extract(epoch FROM since)::bigint AS since,
         extract(epoch FROM ended_at)::bigint AS ended_at,
         extract(epoch FROM now())::bigint AS now
         FROM alert JOIN device ON device.id = device_id JOIN site ON site.id = site_id
         JOIN org ON org.id = alert.org_id
         WHERE alert.org_id = $1 AND (state = 'due' OR state = 'told' AND ended_at IS NOT NULL)
         ORDER BY hostname, device_id",
    )
    .bind(org)
    .fetch_all(db)
    .await?;
    // One message for each kind of problem of a site.
    let mut messages: BTreeMap<(Kind, i64, bool), Vec<News>> = BTreeMap::new();
    for news in news {
        // Another server version may know more.
        let Some(kind) = Kind::ALL.into_iter().find(|k| k.name() == news.kind) else {
            continue;
        };
        let key = (kind, news.site_id, news.ended_at.is_some());
        messages.entry(key).or_default().push(news);
    }
    let ready = messages.into_iter().filter(|((kind, ..), news)| {
        let settled = || news.iter().map(|n| n.settled(*kind));
        settled().all(|s| s >= SETTLED) || settled().any(|s| s >= OVERDUE)
    });
    for ((kind, _, over), news) in ready.take(MAX_AT_ONCE) {
        if !app.0.webhooks.take(org) {
            break;
        }
        let message = message(&app.0.origin, kind, over, &news);
        let sent = match webhook::open(app, org, &sealed) {
            Ok(hook) => send(hook, message).await,
            Err(problem) => Err(problem),
        };
        if let Err(problem) = sent {
            sqlx::query(
                "UPDATE webhook SET failures = failures + 1, problem = $2, retry_at = now()
                     + least(interval '1 minute' * 2 ^ least(failures, 10), interval '1 hour')
                 WHERE org_id = $1 AND sealed = $3",
            )
            .bind(org)
            .bind(problem)
            .bind(&sealed)
            .execute(db)
            .await?;
            break;
        }
        let routers: Vec<i64> = news.iter().map(|n| n.device_id).collect();
        let told = match over {
            true => "DELETE FROM alert WHERE device_id = ANY($1) AND kind = $2",
            false => "UPDATE alert SET state = 'told' WHERE device_id = ANY($1) AND kind = $2",
        };
        sqlx::query(told)
            .bind(routers)
            .bind(kind.name())
            .execute(db)
            .await?;
        sqlx::query(
            "UPDATE webhook SET failures = 0, problem = '' WHERE org_id = $1 AND failures > 0",
        )
        .bind(org)
        .execute(db)
        .await?;
    }
    Ok(())
}

/// Hostnames only have these characters. A router that says something else wants
/// to be more than a name.
fn router_name(hostname: &str) -> String {
    let good = |c: &char| c.is_alphanumeric() || " -_.".contains(*c);
    let name: String = hostname.chars().filter(good).take(64).collect();
    match name.trim() {
        "" => "Unnamed router".into(),
        name => name.into(),
    }
}

/// `news` is about routers of the same site, and never empty.
fn message(origin: &str, kind: Kind, over: bool, news: &[News]) -> Message {
    let first = &news[0];
    let mut names: Vec<String> = news.iter().map(|n| router_name(&n.hostname)).collect();
    if names.len() > MAX_NAMES {
        names.truncate(MAX_NAMES - 1);
        names.push(format!("{} others", news.len() - names.len()));
    }
    let last = names.pop().unwrap_or_default();
    let names = match names.is_empty() {
        true => last,
        false => format!("{} and {last}", names.join(", ")),
    };
    let since = news.iter().map(|n| n.since).min().unwrap_or_default();
    let until = news.iter().filter_map(|n| n.ended_at).max();
    let (title, mut text) = kind.words(over, news.len() > 1);
    if let Some(until) = until {
        text += &format!(" It took {}.", duration(until - since));
    }
    let page = match news {
        [router] => format!("routers/{}", router.device_id),
        _ => format!("sites/{}", first.site_id),
    };
    let query: String = form_urlencoded::byte_serialize(first.org.as_bytes()).collect();
    let routers = news.iter().take(100);
    let routers = routers.map(|n| json!({ "id": n.device_id, "name": router_name(&n.hostname) }));
    Message {
        title: title.into(),
        text,
        about: format!("{names} in {}", first.site),
        link: format!("{origin}/#{page}?org={query}"),
        details: json!({
            "event": if over { "over" } else { "problem" },
            "problem": kind.name(),
            "org": first.org,
            "site": first.site,
            "routers": routers.collect::<Vec<_>>(),
            "since": since,
            "until": until,
        }),
    }
}

fn duration(secs: i64) -> String {
    let (count, unit) = match secs.max(0) / 60 {
        minutes @ 0..120 => (minutes.max(1), "minute"),
        minutes @ 120..2880 => (minutes / 60, "hour"),
        minutes => (minutes / 1440, "day"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::app_with_router;
    use openwrt_mgmt_proto::v1::{Report, System};
    use std::cell::RefCell;

    #[test]
    fn problems_begin_and_end() {
        let known = |state, since, ended| {
            Some(Known {
                state,
                since,
                ended,
            })
        };
        let cases = [
            (None, Now::Fine, Step::Nothing),
            (None, Now::Unknown, Step::Nothing),
            (None, Now::Lasts(0.0), Step::Add(State::New, 0.0)),
            (None, Now::Lasts(70.0), Step::Add(State::Due, 70.0)),
            // From before anyone looked.
            (None, Now::Lasts(2000.0), Step::Add(State::Quiet, 2000.0)),
            (
                known(State::New, 30.0, false),
                Now::Lasts(0.0),
                Step::Nothing,
            ),
            (known(State::New, 60.0, false), Now::Lasts(0.0), Step::Due),
            (known(State::New, 60.0, false), Now::Fine, Step::Forget),
            // Whether it lasted all the time is not clear.
            (known(State::New, 60.0, false), Now::Unknown, Step::Forget),
            (known(State::Due, 60.0, false), Now::Fine, Step::End),
            (known(State::Told, 60.0, false), Now::Fine, Step::End),
            (known(State::Told, 60.0, true), Now::Fine, Step::Nothing),
            (
                known(State::Told, 60.0, true),
                Now::Lasts(0.0),
                Step::Resume,
            ),
            (
                known(State::Told, 60.0, false),
                Now::Lasts(0.0),
                Step::Nothing,
            ),
            (known(State::Told, 60.0, false), Now::Unknown, Step::Nothing),
            (
                known(State::Quiet, 60.0, false),
                Now::Lasts(0.0),
                Step::Nothing,
            ),
            (known(State::Quiet, 60.0, false), Now::Fine, Step::Forget),
        ];
        for (i, (known, now, expected)) in cases.into_iter().enumerate() {
            let step = step(known.as_ref(), now, 60.0, Some(1000.0));
            assert_eq!(step, expected, "case {i}");
        }
        let first = step(None, Now::Lasts(0.0), 60.0, None);
        assert_eq!(first, Step::Add(State::Quiet, 0.0));

        assert_eq!(Now::above(Some(98.0), 100.0, 95.0, false), Now::Fine);
        assert_eq!(Now::above(Some(98.0), 100.0, 95.0, true), Now::Lasts(0.0));
        assert_eq!(Now::below(Some(0.04), 0.05, 0.08, false), Now::Lasts(0.0));
        assert_eq!(Now::below(Some(0.06), 0.05, 0.08, false), Now::Fine);
        assert_eq!(Now::below(Some(0.06), 0.05, 0.08, true), Now::Lasts(0.0));
        let mut losses = Losses::default();
        let last = (0..LOSS_MINUTES).map(|i| losses.add(1, Some(f64::from(i == 0))));
        assert_eq!(last.last().flatten(), Some(1.0 / LOSS_MINUTES as f64));
        assert_eq!(losses.add(1, None), None);
        assert_eq!(losses.add(1, Some(1.0)), None, "starts again");
    }

    #[test]
    fn messages_say_what_happened() {
        let news = |id: i64, hostname: &str, ended_at| News {
            device_id: id,
            kind: String::new(),
            org: "A & B".into(),
            site_id: 7,
            site: "Home".into(),
            hostname: hostname.into(),
            since: 1000,
            ended_at,
            now: 9000,
        };
        let text = |m: &Message| m.text.replacen("{}", &m.about, 1);
        let one = message("https://x", Kind::Offline, false, &[news(1, "hall", None)]);
        assert_eq!(text(&one), "hall in Home is offline.");
        assert_eq!(one.link, "https://x/#routers/1?org=A+%26+B");
        let two = [
            news(1, "hall", Some(1600)),
            news(2, "<@here> http://x.y/", Some(1700)),
        ];
        let two = message("https://x", Kind::Offline, true, &two);
        assert_eq!(
            text(&two),
            "hall and here httpx.y in Home are back. It took 11 minutes."
        );
        assert_eq!(two.link, "https://x/#sites/7?org=A+%26+B");
        let many: Vec<News> = (0..12).map(|i| news(i, "r", None)).collect();
        let many = message("https://x", Kind::Hot, false, &many);
        assert!(text(&many).ends_with("r and 3 others in Home are over 100 °C hot."));
        for kind in Kind::ALL {
            for (over, many) in [(false, false), (false, true), (true, false), (true, true)] {
                let (title, text) = kind.words(over, many);
                assert!(title.is_ascii() && text.matches("{}").count() == 1);
            }
        }
    }

    /// A server that was just started, with the same database.
    fn start(db: &PgPool) -> App {
        let config = crate::Config {
            public_url: "https://portal.example".into(),
            admin_password: Some("correct horse battery".into()),
            encryption_key: Some("5a".repeat(32)),
            ..Default::default()
        };
        App::new(db.clone(), config).unwrap()
    }

    async fn run(db: &PgPool, sql: String) {
        let sql = sqlx::AssertSqlSafe(sql);
        sqlx::raw_sql(sql).execute(db).await.unwrap();
    }

    /// Lets some minutes pass, and returns what was said.
    async fn minutes(app: &App, org: i64, count: usize, works: bool) -> Vec<String> {
        let said = RefCell::new(Vec::new());
        for _ in 0..count {
            let ago = "interval '1 minute'";
            let pass = format!(
                "UPDATE outage SET started_at = started_at - {ago}, ended_at = ended_at - {ago};
                 UPDATE alert SET since = since - {ago}, ended_at = ended_at - {ago};
                 UPDATE webhook SET watched_since = watched_since - {ago},
                     retry_at = retry_at - {ago};"
            );
            run(&app.0.db, pass).await;
            observe(app, &mut Losses::default(), &HashSet::new())
                .await
                .unwrap();
            let send = |_: Webhook, message: Message| {
                let text = message.text.replacen("{}", &message.about, 1);
                said.borrow_mut().push(text);
                std::future::ready(if works { Ok(()) } else { Err("nobody there") })
            };
            tell(app, org, send).await.unwrap();
        }
        said.into_inner()
    }

    #[sqlx::test]
    async fn tells_once_when_it_starts_and_when_it_ends(db: PgPool) {
        let (_, first) = app_with_router(&db).await;
        let app = start(&db);
        let org = "SELECT org_id FROM device";
        let org: i64 = sqlx::query_scalar(org).fetch_one(&db).await.unwrap();
        run(
            &db,
            "INSERT INTO device (org_id, site_id, public_key, approved, hostname)
                 SELECT org_id, site_id, n::text::bytea, true, 'router' || n
                 FROM device, generate_series(2, 4) n;"
                .into(),
        )
        .await;
        let gone = async |which: &str| {
            let sql = format!(
                "INSERT INTO outage (org_id, device_id, started_at)
                 SELECT org_id, id, now() - interval '3 minutes' FROM device WHERE {which}"
            );
            run(&db, sql).await;
        };
        let back = async |which: &str| {
            let sql = format!(
                "UPDATE outage SET ended_at = now() FROM device
                 WHERE device.id = device_id AND ended_at IS NULL AND {which}"
            );
            run(&db, sql).await;
        };

        // Gone before anyone wanted to know.
        gone("hostname = 'router4'").await;
        assert_eq!(minutes(&app, org, 1, true).await, [""; 0]);
        let hook = Webhook {
            url: "https://hooks.example".into(),
            ..Default::default()
        };
        let sealed = app.0.vault.as_ref().unwrap();
        let sealed = sealed.seal(&format!("webhook {org}"), &hook);
        sqlx::query("INSERT INTO webhook (org_id, sealed) VALUES ($1, $2)")
            .bind(org)
            .bind(sealed)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(minutes(&app, org, 20, true).await, [""; 0]);
        back("hostname = 'router4'").await;
        assert_eq!(minutes(&app, org, 20, true).await, [""; 0]);

        // A short one is not worth a message.
        gone("hostname = 'router2'").await;
        assert_eq!(minutes(&app, org, 3, true).await, [""; 0]);
        back("hostname = 'router2'").await;
        assert_eq!(minutes(&app, org, 20, true).await, [""; 0]);

        // The power fails, but not all are noticed in the same minute. The
        // server is restarted in between, and right after the message too.
        gone("hostname = 'router2'").await;
        assert_eq!(minutes(&app, org, 1, true).await, [""; 0]);
        gone("hostname = 'router3'").await;
        assert_eq!(minutes(&app, org, 5, true).await, [""; 0]);
        let app = start(&db);
        let said = minutes(&app, org, 5, true).await;
        assert_eq!(said, ["router2 and router3 in Home are offline."]);
        let app = start(&db);
        assert_eq!(minutes(&app, org, 30, true).await, [""; 0]);
        back("hostname = 'router2'").await;
        assert_eq!(minutes(&app, org, 1, true).await, [""; 0]);
        let app = start(&db);
        let said = minutes(&app, org, 5, true).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("router2 in Home is back. It took 4"));
        // Removed by an admin, who knows.
        run(&db, "DELETE FROM device WHERE hostname = 'router3'".into()).await;
        assert_eq!(minutes(&app, org, 20, true).await, [""; 0]);

        // What nobody received is tried again, less and less often. If it is over
        // by then, that is all there is to say.
        gone(&format!("id = {first}")).await;
        let said = minutes(&app, org, 60, false).await;
        assert!((4..=8).contains(&said.len()), "{said:?}");
        let problem = "SELECT problem FROM webhook";
        let problem: String = sqlx::query_scalar(problem).fetch_one(&db).await.unwrap();
        assert_eq!(problem, "nobody there");
        back("true").await;
        let said = minutes(&app, org, 70, true).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("router in Home is back. It took 6"));
        let left = "SELECT count(*) FROM alert";
        let left: i64 = sqlx::query_scalar(left).fetch_one(&db).await.unwrap();
        assert_eq!(left, 0);
    }

    #[sqlx::test]
    async fn tells_about_what_is_full(db: PgPool) {
        let (_, device) = app_with_router(&db).await;
        let app = start(&db);
        let org = "SELECT org_id FROM device";
        let org: i64 = sqlx::query_scalar(org).fetch_one(&db).await.unwrap();
        let sealed = app.0.vault.as_ref().unwrap();
        let sealed = sealed.seal(&format!("webhook {org}"), &Webhook::default());
        sqlx::query("INSERT INTO webhook (org_id, sealed) VALUES ($1, $2)")
            .bind(org)
            .bind(sealed)
            .execute(&db)
            .await
            .unwrap();
        let system = |connections| System {
            connections,
            max_connections: 1000,
            memory_total: 100,
            memory_available: 50,
            storage_total: 8 << 20,
            storage_available: 4 << 20,
            ..Default::default()
        };
        let say = |system| {
            let system = Some(system);
            let report = Report {
                system,
                ..Default::default()
            };
            app.0.online.pretend(device, report);
        };
        say(system(500));
        assert_eq!(minutes(&app, org, 20, true).await, [""; 0]);
        say(system(950));
        let said = minutes(&app, org, 20, true).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("The table of connections of router in Home is over 90%"));
        // It has to be clearly better.
        say(system(850));
        assert_eq!(minutes(&app, org, 20, true).await, [""; 0]);
        say(System {
            memory_available: 3,
            storage_available: 100 << 10,
            ..system(100)
        });
        let said = minutes(&app, org, 30, true).await;
        assert_eq!(said.len(), 3, "{said:?}");
    }

    #[sqlx::test]
    async fn tells_about_failed_changes(db: PgPool) {
        let (_, device) = app_with_router(&db).await;
        let app = start(&db);
        let org = "SELECT org_id FROM device";
        let org: i64 = sqlx::query_scalar(org).fetch_one(&db).await.unwrap();
        let sealed = app.0.vault.as_ref().unwrap();
        let sealed = sealed.seal(&format!("webhook {org}"), &Webhook::default());
        let revision = async |number: i32, state: &str| {
            let sql = format!(
                "INSERT INTO revision (org_id, device_id, number, rollout, first, state,
                     overwrite, config)
                 VALUES ({org}, {device}, {number}, {number}, true, '{state}', false, '')"
            );
            run(&db, sql).await;
        };
        revision(1, "failed").await;
        sqlx::query("INSERT INTO webhook (org_id, sealed) VALUES ($1, $2)")
            .bind(org)
            .bind(sealed)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(minutes(&app, org, 5, true).await, [""; 0], "known already");
        revision(2, "applied").await;
        assert_eq!(minutes(&app, org, 5, true).await, [""; 0]);
        revision(3, "failed").await;
        let said = minutes(&app, org, 5, true).await;
        let failed = "A change did not work on router in Home. The old config is back.";
        assert_eq!(said, [failed]);
        revision(4, "applied").await;
        let said = minutes(&app, org, 5, true).await;
        assert_eq!(said.len(), 1);
        assert!(said[0].starts_with("router in Home has got another change"));

        revision(5, "planned").await;
        run(&db, "COMMENT ON TABLE server_run IS '1 00000001 2'".into()).await;
        backup::check(&app).await.unwrap();
        let said = minutes(&app, org, 8, true).await;
        assert_eq!(said.len(), 1);
        assert!(said[0].starts_with("The database of the server was restored or replaced."));
        revision(6, "applied").await;
        assert_eq!(minutes(&app, org, 5, true).await.len(), 1);

        // Nobody can apply anything else to it.
        let limits = openwrt_mgmt_proto::v1::Limits {
            only_monitor: true,
            ..Default::default()
        };
        let report = Report {
            limits: Some(limits),
            ..Default::default()
        };
        let monitored = sqlx::query("UPDATE device SET inventory = $1");
        let monitored = monitored.bind(openwrt_mgmt_proto::Message::encode_to_vec(&report));
        monitored.execute(&db).await.unwrap();
        revision(7, "failed").await;
        assert_eq!(minutes(&app, org, 5, true).await, [""; 0]);
    }
}
