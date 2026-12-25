//! Makes services pick up changed files.
//!
//! OpenWrt's `reload_config` compares the files with checksums, announces those
//! that differ, and writes the new checksums last. If it stops between the two,
//! it sees nothing to announce once the old files are back, and the services
//! keep running with the new ones. So this remembers which files may differ from
//! what runs, and announces those itself if it cannot rely on `reload_config`. That
//! also says nothing about files it has no checksum of, such as those of a package
//! that was just installed.
//!
//! The file for that survives the agent, but not a reboot, which reloads
//! everything anyway. It has the number of attempts and then the packages.

use crate::dnsmasq::Dnsmasq;
use crate::fsops;
use crate::upgrade::run;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Of the config that `reload_config` has seen.
const CHECKSUMS: &str = "/var/run/config.md5";
/// Some routers are slow, but a hang must not keep a bad config for long.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one attempt takes at most.
pub const TIMEOUT: Duration = COMMAND_TIMEOUT.saturating_add(ANNOUNCE_TIMEOUT);
/// Doubles with each attempt.
const RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(3600);

pub struct Reload {
    command: PathBuf,
    ubus: PathBuf,
    checksums: PathBuf,
    timeout: Duration,
    file: PathBuf,
    owed: BTreeSet<String>,
    /// An earlier attempt did not finish, so `reload_config` may miss something.
    in_doubt: bool,
    attempts: u32,
    retry: Option<Instant>,
    dnsmasq: Dnsmasq,
}

impl Reload {
    pub fn open(command: &Path, dir: &Path) -> Self {
        let file = dir.join("reload");
        let left = fs::read_to_string(&file).ok();
        let mut lines = left.as_deref().unwrap_or_default().lines();
        let attempts = lines.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        Self {
            command: command.into(),
            ubus: "ubus".into(),
            checksums: CHECKSUMS.into(),
            timeout: COMMAND_TIMEOUT,
            owed: lines.map(String::from).collect(),
            in_doubt: left.is_some(),
            attempts,
            // Also if it is the reload that keeps stopping the agent.
            retry: left.map(|_| Instant::now() + delay(attempts)),
            dnsmasq: Dnsmasq::default(),
            file,
        }
    }

    /// Has to come before these files change.
    pub fn owe(&mut self, packages: &[&str]) {
        self.owed.extend(packages.iter().map(|p| p.to_string()));
        self.attempts = 0;
        self.save();
    }

    /// Returns whether the services were told. What is owed stays so, as the
    /// files may have to go back.
    pub fn run(&mut self) -> bool {
        self.attempts = self.attempts.saturating_add(1);
        self.save();
        // To know later whether it is from before.
        self.dnsmasq.look();
        let owed: Vec<_> = self.owed.iter().map(String::as_str).collect();
        // First, as this is the one that works.
        let mut told = self.in_doubt && self.announce(&owed);
        let new = self.without_checksum(&owed);
        let result = run(&mut Command::new(&self.command), self.timeout);
        if let Err(e) = &result {
            eprintln!("reload: {e}");
        }
        if !self.in_doubt {
            told = self.announce(if result.is_ok() { &new } else { &owed });
        }
        self.in_doubt = result.is_err() || !told;
        self.retry = (!told).then(|| Instant::now() + delay(self.attempts));
        told
    }

    fn without_checksum<'a>(&self, packages: &[&'a str]) -> Vec<&'a str> {
        let Ok(known) = fs::read_to_string(&self.checksums) else {
            return Vec::new();
        };
        let known: BTreeSet<_> = known.lines().filter_map(|l| l.rsplit('/').next()).collect();
        let new = packages.iter().filter(|p| !known.contains(*p));
        new.copied().collect()
    }

    /// The files will stay as they are.
    pub fn finish(&mut self) {
        if !self.in_doubt {
            self.owed.clear();
            let _ = fs::remove_file(&self.file);
        }
    }

    /// Waits for services that may miss what they were told, but not for longer than this.
    pub fn settle(&mut self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while !self.dnsmasq.look() && Instant::now() < deadline {
            sleep(Duration::from_secs(1));
        }
    }

    /// Tries again if it is time to.
    pub fn retry(&mut self) {
        self.dnsmasq.follow();
        if self.retry.is_some_and(|t| Instant::now() >= t) && self.run() {
            self.finish();
        }
    }

    /// Does what `reload_config` does for files that differ.
    pub fn announce(&self, packages: &[&str]) -> bool {
        let deadline = Instant::now() + ANNOUNCE_TIMEOUT;
        let mut told = true;
        for package in packages {
            let event = format!(r#"{{"type":"config.change","data":{{"package":"{package}"}}}}"#);
            let mut ubus = Command::new(&self.ubus);
            ubus.args(["call", "service", "event", &event]);
            let left = deadline.saturating_duration_since(Instant::now());
            if let Err(e) = run(&mut ubus, left) {
                eprintln!("cannot announce the change of {package}: {e}");
                told = false;
            }
        }
        told
    }

    fn save(&self) {
        let mut text = self.attempts.to_string();
        for package in &self.owed {
            text = text + "\n" + package;
        }
        let tmp = self.file.with_extension("tmp");
        let saved = fs::create_dir_all(self.file.parent().unwrap_or(Path::new("/")))
            .and_then(|()| fsops::write(&tmp, text.as_bytes()))
            .and_then(|()| fsops::rename(&tmp, &self.file));
        if let Err(e) = saved {
            // Only matters if the agent stops too.
            eprintln!("cannot remember what to reload: {e}");
        }
    }
}

fn delay(attempts: u32) -> Duration {
    (RETRY * 2u32.pow(attempts.min(10))).min(MAX_RETRY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Records what is announced, and fails while `broken` is there.
    const UBUS: &str = "[ ! -f broken ] || exit 1\necho \"$4\" >>announced";
    const COMMAND: &str = "echo reload >>announced\n[ ! -f hangs ] || exec sleep 5";

    struct Router(TempDir);

    impl Router {
        fn new() -> Self {
            let router = Self(tempfile::tempdir().unwrap());
            for (name, script) in [("ubus", UBUS), ("command", COMMAND)] {
                let dir = router.0.path().display();
                router.write("script", &format!("#!/bin/sh\ncd {dir}\n{script}\n"));
                // What this program writes itself cannot run while one that
                // another test starts has a copy of the open file.
                let mut install = Command::new("install");
                install.args(["-m", "700"]);
                install.args([router.path("script"), router.path(name)]);
                assert!(install.status().unwrap().success());
            }
            router
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }

        fn write(&self, name: &str, content: &str) {
            fs::write(self.path(name), content).unwrap();
        }

        fn remove(&self, name: &str) {
            fs::remove_file(self.path(name)).unwrap();
        }

        fn open(&self) -> Reload {
            Reload {
                ubus: self.path("ubus"),
                checksums: self.path("checksums"),
                timeout: Duration::from_millis(500),
                ..Reload::open(&self.path("command"), &self.path("run"))
            }
        }

        /// What was announced since the last time.
        fn announced(&self) -> Vec<String> {
            let text = fs::read_to_string(self.path("announced")).unwrap_or_default();
            let _ = fs::remove_file(self.path("announced"));
            text.lines().map(String::from).collect()
        }
    }

    fn event(package: &str) -> String {
        format!(r#"{{"type":"config.change","data":{{"package":"{package}"}}}}"#)
    }

    #[test]
    fn leaves_it_to_the_command_if_that_works() {
        let router = Router::new();
        let mut reload = router.open();
        reload.owe(&["dhcp", "network"]);
        assert!(reload.run() && router.path("run/reload").exists());
        // Back again.
        assert!(reload.run());
        reload.finish();
        assert!(!router.path("run/reload").exists());
        assert_eq!(router.announced(), ["reload", "reload"]);
        assert!(router.open().retry.is_none());
    }

    #[test]
    fn announces_what_the_command_does_not_know() {
        let router = Router::new();
        router.write("checksums", "ab  /var/run/config.check/network\n");
        let mut reload = router.open();
        reload.owe(&["network", "sqm"]);
        assert!(reload.run());
        assert_eq!(router.announced(), ["reload".into(), event("sqm")]);
        reload.finish();
        assert!(!router.path("run/reload").exists());
    }

    #[test]
    fn announces_what_a_hanging_command_may_have_missed() {
        let router = Router::new();
        router.write("hangs", "");
        let mut reload = router.open();
        reload.owe(&["dhcp", "network"]);
        assert!(reload.run());
        let events = [event("dhcp"), event("network")];
        assert_eq!(router.announced()[1..], events);
        // Going back: at once, whether or not it still hangs.
        assert!(reload.run());
        assert_eq!(router.announced()[..2], events);
        reload.finish();
        assert!(reload.retry.is_none());

        // The checksums may still be wrong, so the next one takes care too.
        router.remove("hangs");
        reload.owe(&["wireless"]);
        assert!(reload.run());
        assert!(router.announced().contains(&event("wireless")));
        reload.finish();
        assert!(!router.path("run/reload").exists());
    }

    #[test]
    fn survives_the_agent_without_a_loop() {
        let router = Router::new();
        router.open().owe(&["network"]);
        router.write("broken", "");
        let mut last = Duration::ZERO;
        for _ in 0..4 {
            // The agent restarts, and nothing is known to have worked.
            let mut reload = router.open();
            let wait = reload.retry.unwrap() - Instant::now();
            assert!(wait > last, "{wait:?}");
            last = wait;
            reload.retry();
            assert!(router.announced().is_empty(), "too early");
            assert!(!reload.run());
            reload.finish();
            router.announced();
        }
        router.remove("broken");
        let mut reload = router.open();
        reload.retry = Some(Instant::now());
        reload.retry();
        assert_eq!(router.announced(), [event("network"), "reload".into()]);
        assert!(!router.path("run/reload").exists());
        assert_eq!(delay(u32::MAX), MAX_RETRY);
    }
}
