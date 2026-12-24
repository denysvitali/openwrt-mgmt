//! Keeps rules of the firewall right that only count at certain times.
//!
//! The kernel compares with UTC. What a time of the day is there gets decided when the rules
//! are loaded, and which day it is by an offset that the kernel is told at boot. Neither
//! follows when summer time begins, or once the clock of a router without a battery is
//! right. So this looks at how far the clock is from UTC, and loads the rules again if that
//! has changed.

use crate::reload::Reload;
use crate::report;
use crate::store::Store;
use crate::upgrade;
use openwrt_mgmt_proto::policy;
use std::process::Command;
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Clock {
    looked: Option<Instant>,
    /// Which offset the rules were loaded with. `None` if only OpenWrt knows.
    offset: Option<String>,
}

impl Clock {
    /// Only if the server gave the router such rules, and while no config is on trial.
    pub fn follow(&mut self, store: &Store, reload: &Reload) {
        if self.looked.is_some_and(|t| t.elapsed() < INTERVAL)
            || !policy::has_times(&store.applied().packages)
        {
            return;
        }
        self.looked = Some(Instant::now());
        // Not from this program, as OpenWrt keeps the time zone where only its own look.
        let offset = report::run("date", &["+%z"]);
        self.update(offset.trim(), || {
            // As OpenWrt does at boot. It does not touch the time.
            let mut hwclock = Command::new("hwclock");
            if let Err(e) = upgrade::run(hwclock.args(["-u", "--systz"]), TIMEOUT) {
                eprintln!("cannot tell the kernel the time zone: {e}");
            }
            reload.announce(&["firewall"])
        });
    }

    fn update(&mut self, offset: &str, load: impl FnOnce() -> bool) {
        if !offset.is_empty() && self.offset.as_deref() != Some(offset) && load() {
            eprintln!("loaded the firewall for a clock at {offset}");
            self.offset = Some(offset.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_the_rules_when_the_clocks_change() {
        let mut clock = Clock::default();
        let mut loads = |offset: &str, works: bool| {
            let mut loaded = false;
            clock.update(offset, || {
                loaded = true;
                works
            });
            loaded
        };
        // Nobody knows what the clock said when OpenWrt did it.
        assert!(loads("+0100", true));
        assert!(!loads("+0100", true));
        assert!(!loads("", true));
        // Until it works.
        assert!(loads("+0200", false));
        assert!(loads("+0200", true));
        assert!(!loads("+0200", true));
        assert!(loads("+0100", true));
    }
}
