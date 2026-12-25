//! Prometheus metrics: of all orgs on an address of their own, because they need
//! no login there, and of one org next to the API.

use crate::auth::Access;
use crate::exposure::Firewall;
use crate::{App, awaited, backup, cables, firmware, fleet, glance, rollout, switches, updates};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::AgentUpdate;
use openwrt_mgmt_proto::v1::System;
use std::fmt::Write;

pub fn routes(app: App) -> Router {
    Router::new().route("/metrics", get(of_all)).with_state(app)
}

async fn of_all(State(app): State<App>) -> Result<String, StatusCode> {
    metrics(&app, None).await
}

pub async fn of_org(
    State(app): State<App>,
    Extension(access): Extension<Access>,
) -> Result<String, StatusCode> {
    metrics(&app, Some(access.org)).await
}

async fn metrics(app: &App, org: Option<i64>) -> Result<String, StatusCode> {
    let failed = |e| {
        tracing::error!("metrics failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let routers = fleet::known(app, org).await.map_err(failed)?;
    let updates = updates::states(app, org).await.map_err(failed)?;
    let upgrades = firmware::open(app, org).await.map_err(failed)?;
    let returned = awaited::returned(&app.0.db, org).await.map_err(failed)?;
    let rollouts = rollout::open(app, org).await.map_err(failed)?;
    let orgs = "SELECT id FROM org WHERE $1::bigint IS NULL OR id = $1";
    let orgs = sqlx::query_scalar(orgs).bind(org).fetch_all(&app.0.db);
    let orgs: Vec<i64> = orgs.await.map_err(failed)?;
    let sights = glance::by_router(app, orgs).await.map_err(failed)?;
    let cables = cables::best(&app.0.db, org).await.map_err(failed)?;
    let mut out = String::new();
    let mut gauge = |name: &str, help: &str, value: &dyn Fn(&fleet::Known) -> Option<f64>| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge");
        for known in routers.iter().filter(|p| p.device.approved) {
            if let Some(value) = value(known) {
                let fleet::Row { id, org, site, .. } = &known.device;
                let (org, site) = (escape(org), escape(site));
                let router = escape(&known.device.hostname);
                let _ = writeln!(
                    out,
                    "{name}{{id=\"{id}\",org=\"{org}\",site=\"{site}\",router=\"{router}\"}} {value}"
                );
            }
        }
    };
    let report = |known: &fleet::Known| app.0.online.report(known.device.id);
    let summary = |known: &fleet::Known| app.0.online.summary(known.device.id);
    let yes = |value: bool| Some(f64::from(u8::from(value)));
    gauge(
        "openwrt_mgmt_router_online",
        "Connected to the server.",
        &|p| yes(app.0.online.contains(p.device.id)),
    );
    gauge(
        "openwrt_mgmt_router_config_failed",
        "The last config was refused or reverted.",
        &|p| {
            let failed = p.device.last_state.as_deref() == Some("failed");
            yes(failed && !fleet::is_only_monitored(&p.report))
        },
    );
    gauge(
        "openwrt_mgmt_router_database_restored",
        "Its last change was cancelled, or kept without a decision, as the database was restored or \
         replaced.",
        &|p| {
            let reason = p.device.last_reason.as_deref();
            let stopped = reason.is_some_and(|r| backup::REASONS.contains(&r));
            yes(stopped && !fleet::is_only_monitored(&p.report))
        },
    );
    gauge(
        "openwrt_mgmt_router_local_changes",
        "Managed sections that were edited on the router.",
        &|p| Some(report(p)?.local_changes.len() as f64),
    );
    gauge(
        "openwrt_mgmt_router_missing_clients",
        "Devices on its Wi-Fi before the last config, if none of them came back.",
        &|p| Some(awaited::gone(returned.get(&p.device.id)).into()),
    );
    gauge(
        "openwrt_mgmt_router_rollout_waits",
        "An admin has to decide about its last change: its clients did not come back, so other \
         routers wait, or it cannot go back.",
        &|p| {
            let open = rollouts.get(&p.device.id);
            yes(rollout::needs_decision(open, p.device.id))
        },
    );
    gauge(
        "openwrt_mgmt_router_silent_wifi",
        "Wi-Fi networks it should have on the air, but does not.",
        &|p| Some(sights.get(&p.device.id).map_or(0, |s| s.0.len()) as f64),
    );
    gauge(
        "openwrt_mgmt_router_open_to_internet",
        "Rules and policies of its firewall that let the internet in, such as port forwards.",
        &|p| {
            // Old agents do not report the config.
            p.report.config.iter().find(|c| c.name == "firewall")?;
            Some(Firewall::reported(&p.settings, &p.report).count() as f64)
        },
    );
    gauge(
        "openwrt_mgmt_router_agent_update_failed",
        "The router kept its old agent.",
        &|p| yes(updates.get(&p.device.id)?.state == AgentUpdate::Failed),
    );
    gauge(
        "openwrt_mgmt_router_agent_update_failing_seconds",
        "Since the update of its agent failed first, also while it is tried again.",
        &|p| Some(updates.get(&p.device.id)?.failing_secs),
    );
    gauge(
        "openwrt_mgmt_router_agent_update_silent",
        "The router was not seen since it was told to update its agent.",
        &|p| yes(updates.get(&p.device.id)?.state == AgentUpdate::Silent),
    );
    gauge(
        "openwrt_mgmt_router_openwrt_upgrade_silent",
        "The router did not come back from an upgrade of OpenWrt.",
        &|p| yes(upgrades.get(&p.device.id).is_some_and(|u| u.silent)),
    );
    gauge(
        "openwrt_mgmt_router_uptime_seconds",
        "Since the last boot.",
        &|p| Some(summary(p)?.uptime_secs),
    );
    gauge(
        "openwrt_mgmt_router_load1",
        "Load of the last minute.",
        &|p| Some(summary(p)?.load),
    );
    gauge(
        "openwrt_mgmt_router_memory_available_bytes",
        "Memory left for programs.",
        &|p| summary(p).map(|s| s.memory_total - s.memory_used),
    );
    let system = |known: &fleet::Known| app.0.online.system(known.device.id);
    gauge(
        "openwrt_mgmt_router_memory_available_ratio",
        "Memory left for programs, from 0 to 1.",
        &|p| {
            summary(p)
                .filter(|s| s.memory_total > 0.0)
                .map(|s| 1.0 - s.memory_used / s.memory_total)
        },
    );
    gauge(
        "openwrt_mgmt_router_storage_available_bytes",
        "Left for settings and packages.",
        &|p| {
            system(p)
                .filter(|s| s.storage_total > 0)
                .map(|s| s.storage_available as f64)
        },
    );
    gauge(
        "openwrt_mgmt_router_connections_ratio",
        "How full the table of connections is, from 0 to 1.",
        &|p| connections(&system(p)?),
    );
    gauge(
        "openwrt_mgmt_router_cable_slower",
        "Its cable towards the internet was faster within the last days.",
        &|p| yes(cables::slow(&report(p)?, cables.get(&p.device.id)).is_some()),
    );
    gauge(
        "openwrt_mgmt_router_switch_silent",
        "It cannot read one of its switches.",
        &|p| {
            yes(switches::have_problem(
                &app.0.online.switches(p.device.id)?,
            )?)
        },
    );
    gauge(
        "openwrt_mgmt_router_wifi_clients",
        "Devices on Wi-Fi.",
        &|p| Some(f64::from(summary(p)?.wifi_clients)),
    );
    gauge(
        "openwrt_mgmt_router_cpu_ratio",
        "Processor time in use, from 0 to 1.",
        &|p| summary(p)?.cpu,
    );
    gauge(
        "openwrt_mgmt_router_temperature_celsius",
        "Of the hottest sensor.",
        &|p| summary(p)?.temperature,
    );
    gauge(
        "openwrt_mgmt_router_packet_loss_ratio",
        "Lost on the way to the internet, from 0 to 1.",
        &|p| summary(p)?.packet_loss,
    );
    gauge(
        "openwrt_mgmt_router_wifi_channel_busy_ratio",
        "Time the busiest channel of its radios is in use, from 0 to 1.",
        &|p| summary(p)?.channel_use,
    );
    Ok(out)
}

/// How full the table of connections is. Without room in it, new ones do not work.
pub fn connections(system: &System) -> Option<f64> {
    let max = f64::from(system.max_connections);
    (max > 0.0).then(|| f64::from(system.connections) / max)
}

fn escape(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('\n', r"\n")
}
