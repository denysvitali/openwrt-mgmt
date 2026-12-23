//! Runs Tailscale from memory, where OpenWrt's package does not fit.
//!
//! The package takes 30 MB of flash. So each version of the agent comes with a
//! smaller build of the same program, as an image of 5 MB. It stays in memory
//! and is mounted from there: only what is in use gets unpacked, and the kernel
//! can drop that again when it needs the space. All that goes to flash are two
//! kernel modules.
//!
//! It is a service of its own that gets the image again after a reboot, because
//! the server may only be reachable through it.

use crate::agent::VERSION;
use crate::fsops;
use crate::report::{read, run as output_of};
use crate::system::{free_memory, free_storage, total_memory};
use crate::tailscale::{COMMAND_TIMEOUT, INSTALL_TIMEOUT, execute};
use crate::upgrade::Source;
use openwrt_mgmt_proto::TAILSCALE_MEMORY;
use serde_json::json;
use std::error::Error;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

const SERVICE: &str = "openwrt-mgmt-tailscale";
pub const PROGRAM: &str = "/tmp/openwrt-mgmt/tailscale/tailscale";
const DAEMON: &str = "/tmp/openwrt-mgmt/tailscale/tailscaled";
/// Where the image is mounted. The directory is there as long as this is in use.
const MOUNT: &str = "/tmp/openwrt-mgmt/tailscale";
const IMAGE: &str = "/tmp/openwrt-mgmt/tailscale.img";
/// Takes the place of the other one at the next start.
const NEW_IMAGE: &str = "/tmp/openwrt-mgmt/tailscale-new.img";
const PARTIAL: &str = "/tmp/openwrt-mgmt/tailscale-partial.img";
/// Held while getting an image. Both the agent and the service may want one.
const LOCK: &str = "/tmp/openwrt-mgmt/tailscale.lock";
/// The version of the agent that was the last to look for an image.
const CHECKED_BY: &str = "/tmp/openwrt-mgmt/tailscale-checked-by";
/// What the service does until Tailscale runs, and why that did not work yet.
const STEP: &str = "/tmp/openwrt-mgmt/tailscale-step";
const PROBLEM: &str = "/tmp/openwrt-mgmt/tailscale-problem";
/// The same as with OpenWrt's package, so that a router can move from one to the
/// other and stay in its tailnet.
const STATE: &str = "/etc/tailscale";
/// Makes the kernel end a program instead of unpacking the same things all the
/// time, once what was in use within that many milliseconds does not fit anymore.
const MIN_TTL: &str = "/sys/kernel/mm/lru_gen/min_ttl_ms";

const MB: u64 = 1024 * 1024;
const MEMORY_FOR_IMAGE: u64 = 6 * MB;
/// With less, everything on the router slows down to a crawl. The first time, there
/// has to be more, or it would not come back whenever a little less is free.
const MEMORY_TO_RUN: u64 = 22 * MB;
const STORAGE_FOR_MODULES: u64 = MB;
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_WAIT: Duration = Duration::from_secs(300);

/// As `mise run tailscale` calls it.
const ARCH: &str = if cfg!(all(target_arch = "mips", target_endian = "little")) {
    "mipsel"
} else if cfg!(target_arch = "arm") {
    "armv7"
} else {
    std::env::consts::ARCH
};

type Result = std::result::Result<(), String>;

/// There if it has to start again after a reboot.
fn marker(source: &Source) -> PathBuf {
    source.state.join("tailscale-in-memory")
}

pub fn is_enabled(source: &Source) -> bool {
    marker(source).exists()
}

pub fn disable(source: &Source) -> Result {
    fsops::remove_file(&marker(source)).map_err(|e| e.to_string())
}

pub fn is_in_use() -> bool {
    Path::new(MOUNT).exists()
}

/// The agent was upgraded, and may have brought another image.
pub fn is_outdated() -> bool {
    fs::read_to_string(CHECKED_BY).is_ok_and(|version| version != VERSION)
}

pub fn step() -> String {
    read(STEP)
}

pub fn problem() -> Option<String> {
    fs::read_to_string(PROBLEM).ok()
}

/// Gets what is missing: the kernel modules, and the image of this version.
pub fn prepare(source: &Source, show: impl Fn(&str)) -> Result {
    fs::create_dir_all("/tmp/openwrt-mgmt").map_err(|e| e.to_string())?;
    let lock = File::create(LOCK).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;

    let modules = [
        ("/dev/loop-control", "kmod-loop"),
        ("/dev/net/tun", "kmod-tun"),
    ];
    let missing = modules.iter().filter(|(d, _)| !Path::new(d).exists());
    let missing: Vec<&str> = missing.map(|(_, package)| *package).collect();
    if !missing.is_empty() {
        enough("storage", STORAGE_FOR_MODULES, free_storage())?;
        show("Installing kernel modules");
        execute("apk", &["--wait", "60", "update"], INSTALL_TIMEOUT)?;
        let add = [&["--wait", "60", "add"], &missing[..]].concat();
        execute("apk", &add, INSTALL_TIMEOUT)?;
    }

    show("Downloading");
    let image = source
        .find_own(|version| format!("openwrt-mgmt-tailscale-{version}-r1-{ARCH}.img"))
        .map_err(|e| e.to_string())?;
    // Usually, a new agent has the same Tailscale as the one before.
    if ![IMAGE, NEW_IMAGE].iter().any(|i| image.is_at(Path::new(i))) {
        let needed = if is_running() {
            // It needs its image until it stops.
            2 * MEMORY_FOR_IMAGE
        } else if is_enabled(source) {
            MEMORY_FOR_IMAGE + MEMORY_TO_RUN
        } else {
            TAILSCALE_MEMORY
        };
        enough("memory", needed, free_memory())?;
        image
            .download(Path::new(PARTIAL))
            .map_err(|e| e.to_string())?;
        fs::rename(PARTIAL, NEW_IMAGE).map_err(|e| e.to_string())?;
    }
    fs::write(CHECKED_BY, VERSION).map_err(|e| e.to_string())
}

fn enough(what: &str, needed: u64, free: u64) -> Result {
    if free >= needed {
        return Ok(());
    }
    Err(format!(
        "not enough {what}, as it needs {} MB and {} MB are free",
        needed.div_ceil(1_000_000),
        free / 1_000_000
    ))
}

/// Starts the service, unless it runs already and there is no new image for it.
pub fn start(source: &Source) -> Result {
    if !is_running() || Path::new(NEW_IMAGE).exists() {
        // It may be waiting for its next try, or be that of an older agent.
        stop();
    }
    fs::create_dir_all(MOUNT).map_err(|e| e.to_string())?;
    if !is_enabled(source) {
        fsops::write(&marker(source), b"").map_err(|e| e.to_string())?;
    }
    let service = json!({
        "name": SERVICE,
        "instances": { "tailscale": {
            "command": [
                "/usr/sbin/openwrt-mgmt-agent", "tailscale",
                "--releases", source.url, "--state-dir", source.state,
            ],
            // Never gives up, as the server may be out of reach without it.
            "respawn": ["3600", "60", "0"],
            "stderr": true,
        }},
    });
    let arguments = ["call", "service", "add", &service.to_string()];
    execute("ubus", &arguments, COMMAND_TIMEOUT)
}

fn is_running() -> bool {
    !output_of("pidof", &["tailscaled"]).is_empty()
}

pub fn stop() {
    let service = json!({ "name": SERVICE }).to_string();
    // Fails if there is none.
    let _ = execute(
        "ubus",
        &["call", "service", "delete", &service],
        COMMAND_TIMEOUT,
    );
    let deadline = Instant::now() + STOP_TIMEOUT;
    while is_running() && Instant::now() < deadline {
        sleep(Duration::from_millis(200));
    }
    // If the kernel ended it, its firewall rules are still there.
    let _ = execute(DAEMON, &["--cleanup"], COMMAND_TIMEOUT);
}

/// Stops it and frees the memory.
pub fn remove() {
    if is_in_use() {
        stop();
        unmount();
        let _ = fs::remove_dir(MOUNT);
        let _ = fs::write(MIN_TTL, "0");
    }
    for file in [IMAGE, NEW_IMAGE, PARTIAL, CHECKED_BY, STEP, PROBLEM] {
        let _ = fs::remove_file(file);
    }
}

/// The service: turns into tailscaled as soon as everything is there.
pub fn run(source: &Source) -> std::result::Result<(), Box<dyn Error>> {
    let show = |step: &str| {
        let _ = fs::write(STEP, step);
    };
    let mut wait = Duration::from_secs(5);
    while let Err(e) = get_ready(source, show) {
        eprintln!("tailscale cannot start yet: {e}");
        let _ = fs::write(PROBLEM, &e);
        let _ = fs::remove_file(STEP);
        sleep(wait);
        wait = (wait * 2).min(MAX_WAIT);
    }
    let _ = fs::remove_file(STEP);
    let _ = fs::remove_file(PROBLEM);

    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(STATE)?;
    // If memory runs out, this is what the router can do without.
    let _ = fs::write("/proc/self/oom_score_adj", "1000");
    let _ = fs::write(MIN_TTL, "1000");
    let error = Command::new(DAEMON)
        .arg("--port=41641")
        .arg(format!("--state={STATE}/tailscaled.state"))
        .env("GOMEMLIMIT", format!("{}MiB", total_memory() / 4 / MB))
        // As in OpenWrt's package. The second one keeps the log on the router.
        .env("TS_DEBUG_FIREWALL_MODE", "nftables")
        .env("TS_NO_LOGS_NO_SUPPORT", "true")
        .exec();
    Err(format!("cannot run {DAEMON}: {error}").into())
}

fn get_ready(source: &Source, show: impl Fn(&str)) -> Result {
    // Only the first time after a reboot. An older one is better than none.
    if ![IMAGE, NEW_IMAGE].iter().any(|i| Path::new(i).exists()) {
        prepare(source, show)?;
    }
    unmount();
    if Path::new(NEW_IMAGE).exists() {
        fs::rename(NEW_IMAGE, IMAGE).map_err(|e| e.to_string())?;
    }
    enough("memory", MEMORY_TO_RUN, free_memory())?;
    let mount = ["-t", "squashfs", "-o", "loop,ro,nosuid,nodev", IMAGE, MOUNT];
    execute("mount", &mount, COMMAND_TIMEOUT)
}

/// Even if something in there still runs, which can then finish.
fn unmount() {
    let _ = execute("umount", &["-l", MOUNT], COMMAND_TIMEOUT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing() {
        assert_eq!(enough("memory", 32 * MB, 32 * MB), Ok(()));
        assert_eq!(
            enough("memory", 32 * MB, 23_900_000).unwrap_err(),
            "not enough memory, as it needs 34 MB and 23 MB are free"
        );
    }
}
