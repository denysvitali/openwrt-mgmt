//! What someone on the router has forbidden the server. It is read again each time, so
//! it counts at once, and neither the policy nor any message can change it.

use crate::report::scalar;
use crate::store::Store;
use crate::system::has_opkg;
use openwrt_mgmt_proto::v1::{Apply, Limits};

const FILE: &str = "openwrt-mgmt";
pub const ONLY_MONITOR: &str = "The router only allows monitoring: its OpenWrt is older than 25.12, or /etc/config/openwrt-mgmt says so";
const NO_TAILSCALE: &str = "The router does not allow Tailscale, see /etc/config/openwrt-mgmt";

pub fn read(store: &Store) -> Limits {
    // If nobody can tell what is allowed, nothing is.
    known(store).unwrap_or(Limits {
        only_monitor: true,
        no_tailscale: true,
        no_wifi_passwords: true,
    })
}

/// `None` if the file cannot be read.
pub fn known(store: &Store) -> Option<Limits> {
    let mut limits = configured(store)?;
    // No config was ever tried on these.
    limits.only_monitor |= has_opkg();
    Some(limits)
}

fn configured(store: &Store) -> Option<Limits> {
    if !store.config().join(FILE).exists() {
        return Some(Limits::default());
    }
    let document = store.read(FILE).ok()?;
    let is_on = |option: &str| {
        document.of_kind("agent").any(|(_, section)| {
            // As OpenWrt's own scripts read it.
            let value = scalar(section, option).unwrap_or_default();
            ["1", "on", "true", "yes", "enabled"].contains(&value.as_str())
        })
    };
    Some(Limits {
        only_monitor: is_on("only_monitor"),
        no_tailscale: is_on("no_tailscale"),
        no_wifi_passwords: is_on("no_wifi_passwords"),
    })
}

/// Whether the router may take this config.
pub fn check(apply: &Apply, limits: Limits) -> Result<(), String> {
    if limits.only_monitor {
        return Err(ONLY_MONITOR.into());
    }
    if limits.no_tailscale && apply.tailscale.is_some() {
        return Err(NO_TAILSCALE.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::v1::Tailscale;
    use std::fs;

    #[test]
    fn someone_on_the_router_decides() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(&dir.path().join("state"), dir.path()).unwrap();
        let write = |text: &str| fs::write(dir.path().join(FILE), text).unwrap();
        let all = Limits {
            only_monitor: true,
            no_tailscale: true,
            no_wifi_passwords: true,
        };
        assert_eq!(read(&store), Limits::default());
        write("config agent 'agent'\n\toption no_tailscale 'yes'\n\toption only_monitor '0'\n");
        let limits = read(&store);
        assert!(limits.no_tailscale && !limits.only_monitor && !limits.no_wifi_passwords);
        let mut apply = Apply::default();
        assert!(check(&apply, limits).is_ok() && check(&apply, all).is_err());
        apply.tailscale = Some(Tailscale::default());
        assert!(check(&apply, limits).is_err());
        // Not even a config that the server is allowed to send.
        assert!(openwrt_mgmt_proto::policy::allowed(FILE, "agent").is_none());
        write("not a config");
        assert_eq!((read(&store), known(&store)), (all, None));
    }
}
