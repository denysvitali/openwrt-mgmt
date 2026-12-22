//! Prometheus metrics, on an address of their own because they need no login.

use crate::{App, fleet};
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use std::fmt::Write;

pub fn routes(app: App) -> Router {
    Router::new()
        .route("/metrics", get(metrics))
        .with_state(app)
}

async fn metrics(State(app): State<App>) -> Result<String, StatusCode> {
    let plans = fleet::plans(&app, None, None).await.map_err(|e| {
        tracing::error!("metrics failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let mut out = String::new();
    let mut gauge = |name: &str, help: &str, value: &dyn Fn(&fleet::Plan) -> Option<f64>| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge");
        for plan in plans.iter().filter(|p| p.device.approved) {
            if let Some(value) = value(plan) {
                let id = plan.device.id;
                let (org, router) = (escape(&plan.device.org), escape(&plan.device.hostname));
                let _ = writeln!(
                    out,
                    "{name}{{id=\"{id}\",org=\"{org}\",router=\"{router}\"}} {value}"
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
    Ok(out)
}

fn escape(text: &str) -> String {
    text.replace('\\', r"\\").replace('"', "\\\"")
}
