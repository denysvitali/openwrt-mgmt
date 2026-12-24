//! Prometheus metrics: of all orgs on an address of their own, because they need
//! no login there, and of one org next to the API.

use crate::auth::Access;
use crate::awaited::{self, BACK_AFTER};
use crate::exposure::Firewall;
use crate::{App, firmware, fleet, rollout, silent, updates};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{AgentUpdate, RolloutState};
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
    let plans = fleet::plans(app, org, None).await.map_err(failed)?;
    let updates = updates::states(app, org).await.map_err(failed)?;
    let upgrades = firmware::open(app, org).await.map_err(failed)?;
    let returned = awaited::returned(&app.0.db, org).await.map_err(failed)?;
    let rollouts = rollout::open(app, org).await.map_err(failed)?;
    let mut out = String::new();
    let mut gauge = |name: &str, help: &str, value: &dyn Fn(&fleet::Plan) -> Option<f64>| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge");
        for plan in plans.iter().filter(|p| p.device.approved) {
            if let Some(value) = value(plan) {
                let fleet::Row { id, org, site, .. } = &plan.device;
                let (org, site) = (escape(org), escape(site));
                let router = escape(&plan.device.hostname);
                let _ = writeln!(
                    out,
                    "{name}{{id=\"{id}\",org=\"{org}\",site=\"{site}\",router=\"{router}\"}} {value}"
                );
            }
        }
    };
    let report = |plan: &fleet::Plan| app.0.online.report(plan.device.id);
    let summary = |plan: &fleet::Plan| app.0.online.summary(plan.device.id);
    let yes = |value: bool| Some(f64::from(u8::from(value)));
    gauge(
        "openwrt_mgmt_router_online",
        "Connected to the server.",
        &|p| yes(app.0.online.contains(p.device.id)),
    );
    gauge(
        "openwrt_mgmt_router_config_failed",
        "The last config was refused or reverted.",
        &|p| yes(p.device.last_state.as_deref() == Some("failed")),
    );
    gauge(
        "openwrt_mgmt_router_local_changes",
        "Managed sections that were edited on the router.",
        &|p| Some(report(p)?.local_changes.len() as f64),
    );
    gauge(
        "openwrt_mgmt_router_missing_clients",
        "Devices on its Wi-Fi before the last config, if none of them came back.",
        &|p| {
            let clients = returned.get(&p.device.id);
            let gone = clients.filter(|c| c.back == 0 && c.seconds as u64 > BACK_AFTER.as_secs());
            Some(gone.map_or(0.0, |c| c.before.into()))
        },
    );
    gauge(
        "openwrt_mgmt_router_rollout_waits",
        "An admin has to decide about its last change: its clients did not come back, so other \
         routers wait, or it cannot go back.",
        &|p| {
            let open = rollouts.get(&p.device.id);
            yes(open.is_some_and(|r| match r.state() {
                RolloutState::Paused => r.first == p.device.id,
                state => state == RolloutState::Stuck,
            }))
        },
    );
    gauge(
        "openwrt_mgmt_router_silent_wifi",
        "Wi-Fi networks it should have on the air, but does not.",
        &|p| Some(silent::names(app, p).len() as f64),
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

fn escape(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('\n', r"\n")
}
