//! Makes sure that DHCP and DNS run with their current config.
//!
//! `ujail`, which starts dnsmasq, ignores a request to stop for the first moments after a
//! start. OpenWrt's `procd` never sends a second one and holds the service for stopping
//! from then on, so dnsmasq ignores all further changes until the router restarts. That
//! happens when its config changes twice in a row, as at boot, where first the LAN and then
//! the internet comes up. A new network then has Wi-Fi, but gives no addresses.
//!
//! So this looks whether dnsmasq is older than the content of its file, and stops it if so.
//! Then `procd` starts it again at once.

use crate::report::{self, first_number, read};
use crate::upgrade;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Between two looks, nobody knows whether dnsmasq or the change came first. This only reads
/// small files from memory, as long as they stay the same.
const INTERVAL: Duration = Duration::from_secs(1);
/// It has to stop by itself until then: `ujail` kills it after 5 seconds.
const PATIENCE: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(10);
/// In the fields of `/proc/PID/stat`, on all architectures.
const TICKS: f64 = 100.0;

pub struct Dnsmasq {
    /// One for each instance, made by its init script.
    pub configs: PathBuf,
    pub ubus: PathBuf,
    pub interval: Duration,
    pub patience: Duration,
    looked: Option<Instant>,
    files: BTreeMap<PathBuf, File>,
}

struct File {
    content: Vec<u8>,
    /// Seen with another content, last and since.
    changed: Option<(Instant, Instant)>,
}

impl Default for Dnsmasq {
    fn default() -> Self {
        Self {
            configs: "/var/etc".into(),
            ubus: "ubus".into(),
            interval: INTERVAL,
            patience: PATIENCE,
            looked: None,
            files: BTreeMap::new(),
        }
    }
}

impl Dnsmasq {
    pub fn follow(&mut self) {
        if self.looked.is_none_or(|t| t.elapsed() >= self.interval) {
            self.look();
        }
    }

    /// For when it must be left alone.
    pub fn forget(&mut self) {
        self.looked = None;
        self.files.clear();
    }

    /// Returns whether all of them run with what is in their files.
    pub fn look(&mut self) -> bool {
        let ubus = self.ubus.clone();
        self.look_with(|| running(&ubus), stop)
    }

    fn look_with(
        &mut self,
        running: impl Fn() -> Option<Vec<Instance>>,
        mut stop: impl FnMut(u64),
    ) -> bool {
        let now = Instant::now();
        let before = self.looked.replace(now);
        let files = fs::read_dir(&self.configs).into_iter().flatten().flatten();
        for path in files.map(|f| f.path()) {
            // Not those that are still being written, which end in a number.
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let id = name.strip_prefix("dnsmasq.conf.");
            if id.is_none_or(|id| id.contains('.')) {
                continue;
            }
            let Ok(content) = fs::read(&path) else {
                continue;
            };
            match self.files.get_mut(&path) {
                Some(file) if file.content == content => {}
                Some(file) => {
                    file.content = content;
                    file.changed = before.map(|before| (before, now));
                }
                None => {
                    let changed = None;
                    self.files.insert(path, File { content, changed });
                }
            }
        }
        if self.files.values().all(|f| f.changed.is_none()) {
            return true;
        }
        let Some(running) = running() else {
            return false;
        };
        for (path, file) in &mut self.files {
            let Some((before, since)) = file.changed else {
                continue;
            };
            let old = (running.iter()).find(|i| i.config == *path && i.age > before.elapsed());
            match old {
                None => file.changed = None,
                Some(_) if since.elapsed() < self.patience => {}
                Some(old) => {
                    eprintln!("dnsmasq missed a change of its config, starting it again");
                    stop(old.pid);
                    // Once more if that did not help.
                    file.changed = Some((before, now));
                }
            }
        }
        self.files.values().all(|f| f.changed.is_none())
    }
}

struct Instance {
    pid: u64,
    config: PathBuf,
    age: Duration,
}

/// `None` if OpenWrt does not say.
fn running(ubus: &Path) -> Option<Vec<Instance>> {
    let text = report::run(
        &ubus.to_string_lossy(),
        &["call", "service", "list", r#"{"name":"dnsmasq"}"#],
    );
    let services: Value = serde_json::from_str(&text).ok()?;
    let uptime = first_number(&read("/proc/uptime"));
    let age = |pid| age(&read(&format!("/proc/{pid}/stat")), uptime);
    Some(instances(&services, age))
}

fn instances(services: &Value, age: impl Fn(u64) -> Option<Duration>) -> Vec<Instance> {
    let all = services["dnsmasq"]["instances"].as_object();
    let all = all.into_iter().flat_map(|i| i.values());
    all.filter_map(|instance| {
        let pid = instance["pid"].as_u64()?;
        let command = instance["command"].as_array()?;
        let option = command.iter().position(|c| c == "-C")?;
        Some(Instance {
            pid,
            config: command.get(option + 1)?.as_str()?.into(),
            age: age(pid)?,
        })
    })
    .collect()
}

/// The name in the second field can contain anything.
fn age(stat: &str, uptime: f64) -> Option<Duration> {
    let (_, fields) = stat.rsplit_once(") ")?;
    let started: f64 = fields.split(' ').nth(19)?.parse().ok()?;
    Duration::try_from_secs_f64(uptime - started / TICKS).ok()
}

fn stop(pid: u64) {
    if let Err(e) = upgrade::run(Command::new("kill").arg(pid.to_string()), TIMEOUT) {
        eprintln!("cannot stop dnsmasq: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    use std::thread::sleep;
    use tempfile::TempDir;

    const MOMENT: Duration = Duration::from_millis(20);

    struct Router {
        dir: TempDir,
        dnsmasq: Dnsmasq,
        started: Cell<Instant>,
        stopped: usize,
    }

    impl Router {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let dnsmasq = Dnsmasq {
                configs: dir.path().into(),
                ..Default::default()
            };
            let started = Cell::new(Instant::now());
            sleep(MOMENT);
            Self {
                dir,
                dnsmasq,
                started,
                stopped: 0,
            }
        }

        fn write(&self, name: &str, content: &str) {
            fs::write(self.dir.path().join(name), content).unwrap();
        }

        fn look(&mut self) -> bool {
            sleep(MOMENT);
            let (started, stopped) = (&self.started, &mut self.stopped);
            let running = || {
                Some(vec![Instance {
                    pid: 7,
                    config: self.dir.path().join("dnsmasq.conf.main"),
                    age: started.get().elapsed(),
                }])
            };
            self.dnsmasq.look_with(running, |pid| {
                assert_eq!(pid, 7);
                *stopped += 1;
                started.set(Instant::now());
            })
        }

        /// As if it had waited that long.
        fn wait(&mut self) {
            for file in self.dnsmasq.files.values_mut() {
                if let Some((_, since)) = &mut file.changed {
                    *since = since.checked_sub(PATIENCE).unwrap();
                }
            }
        }
    }

    #[test]
    fn starts_again_if_a_change_was_missed() {
        let mut router = Router::new();
        assert!(router.look());
        router.write("dnsmasq.conf.main", "a");
        // Nobody knows which one it has.
        assert!(router.look());
        router.write("dnsmasq.conf.main", "b");
        assert!(!router.look() && !router.look());
        assert_eq!(router.stopped, 0);
        router.wait();
        router.look();
        assert_eq!(router.stopped, 1);
        assert!(router.look());
        router.wait();
        assert!(router.look());
        assert_eq!(router.stopped, 1);
    }

    #[test]
    fn leaves_it_alone_if_it_has_the_config() {
        let mut router = Router::new();
        router.write("dnsmasq.conf.main", "a");
        assert!(router.look());
        // Written again, or not finished.
        router.write("dnsmasq.conf.main", "a");
        router.write("dnsmasq.conf.main.123", "b");
        assert!(router.look());
        router.write("dnsmasq.conf.main", "b");
        router.started.set(Instant::now());
        assert!(router.look());
        // Of one that is turned off.
        router.write("dnsmasq.conf.other", "a");
        assert!(router.look());
        router.write("dnsmasq.conf.other", "b");
        assert!(router.look());
        assert_eq!(router.stopped, 0);
    }

    #[test]
    fn finds_what_runs() {
        let config = "/var/etc/dnsmasq.conf.cfg01411c";
        let command = json!(["/usr/sbin/dnsmasq", "-C", config, "-k"]);
        let services = json!({"dnsmasq": {"instances": {
            "cfg01411c": {"running": true, "pid": 12, "command": command},
            "stopped": {"running": false, "command": command},
        }}});
        let stat = "12 (a) b) S 1 12 12 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 9000 1 2";
        let found = instances(&services, |_| age(stat, 100.5));
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].pid, &*found[0].config), (12, config.as_ref()));
        assert_eq!(found[0].age, Duration::from_millis(10500));
        assert!(instances(&Value::Null, |_| None).is_empty());
    }
}
