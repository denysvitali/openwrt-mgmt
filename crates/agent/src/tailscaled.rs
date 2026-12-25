//! Runs Tailscale where OpenWrt's package does not fit.
//!
//! The package takes 30 MB of flash. So each version of the agent comes with a
//! smaller build of the same program, as an image of 4 MB. It is mounted without
//! unpacking it: the kernel does that with what is in use, and can drop it again
//! when it needs the memory. The image is on flash, unless that leaves too little
//! for an update of the agent. Then it is in memory, and downloaded again after
//! each reboot.
//!
//! It is a service of its own that gets what is missing by itself, because the
//! server may only be reachable through it.

use crate::agent::VERSION;
use crate::fsops;
use crate::report::{read, run as output_of};
use crate::system::{free_memory, free_storage, total_memory};
use crate::tailscale::{COMMAND_TIMEOUT, INSTALL_TIMEOUT, execute};
use crate::upgrade::{Source, hash_of};
use openwrt_mgmt_proto::{STORAGE_FOR_UPDATES, TAILSCALE_IMAGE, TAILSCALE_MEMORY, parse_version};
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
const MEMORY: &str = "/tmp/openwrt-mgmt";
/// A firmware upgrade deletes it, like everything that was installed.
const STORAGE: &str = "/usr/lib/openwrt-mgmt";
/// An image that is not complete yet.
const PARTIAL: &str = "/tmp/openwrt-mgmt/tailscale.partial";
/// Held while getting an image. Both the agent and the service may want one.
const LOCK: &str = "/tmp/openwrt-mgmt/tailscale.lock";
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
/// With less, everything on the router slows down to a crawl. The first time, there
/// has to be more, or it would not come back whenever a little less is free.
const MEMORY_TO_RUN: u64 = 22 * MB;
const STORAGE_FOR_MODULES: u64 = MB;
/// About what an image takes. Its real size decides where it goes.
const IMAGE_SIZE: u64 = 3_900_000;
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long memory and flash may stay in use after what they were in use for.
const SETTLE_TIME: Duration = Duration::from_secs(10);
const MAX_WAIT: Duration = Duration::from_secs(300);

/// As `mise run tailscale` calls it.
const ARCH: &str = if cfg!(all(target_arch = "mips", target_endian = "little")) {
    "mipsel"
} else if cfg!(target_arch = "arm") {
    "armv7"
} else {
    std::env::consts::ARCH
};

type Result<T = ()> = std::result::Result<T, String>;

/// Everything about an image is in its name: `tailscale-<version>-<checksum>.img`.
/// The version is that of the last agent that asked for one and got this.
#[derive(Debug)]
struct Image {
    path: PathBuf,
    version: Option<[u32; 4]>,
    hash: String,
}

impl Image {
    fn name(hash: &str) -> String {
        format!("tailscale-{VERSION}-{hash}.img")
    }

    fn at(path: PathBuf) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let name = name.strip_prefix("tailscale")?.strip_suffix(".img")?;
        // Agent 0.4.0 had other names. Its images are just the oldest ones.
        let parts = name.strip_prefix('-').and_then(|n| n.split_once('-'));
        let (version, hash) = parts.unwrap_or_default();
        Some(Self {
            version: parse_version(version),
            hash: hash.into(),
            path,
        })
    }

    fn is_current(&self) -> bool {
        self.version == parse_version(VERSION)
    }

    fn is_stored(&self) -> bool {
        self.path.starts_with(STORAGE)
    }

    fn size(&self) -> u64 {
        fs::metadata(&self.path).map_or(0, |m| m.len())
    }

    fn is_intact(&self) -> bool {
        hash_of(&self.path).is_ok_and(|hash| hash == self.hash)
    }
}

/// What it takes on flash.
pub fn stored() -> u64 {
    images()
        .iter()
        .filter(|i| i.is_stored())
        .map(Image::size)
        .sum()
}

/// The one to use comes last.
fn images() -> Vec<Image> {
    let dirs = [MEMORY, STORAGE]
        .iter()
        .filter_map(|d| fs::read_dir(d).ok());
    let files = dirs.flatten().flatten().map(|f| f.path());
    let mut images: Vec<Image> = files.filter_map(Image::at).collect();
    // The agent may have gone back to an older version.
    images.sort_by_key(|i| (i.is_current(), i.version, i.is_stored()));
    images
}

/// Whether an image of that size leaves enough flash for updates of the agent. What
/// the current one takes will be free again.
fn fits(source: &Source, size: u64) -> bool {
    free_storage() + source.fallback_size() >= size + STORAGE_FOR_UPDATES
}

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
    images().last().is_some_and(|image| !image.is_current())
}

/// Whether the image is in memory, or would have to be.
pub fn is_in_memory(source: &Source) -> bool {
    let images = images();
    let size = images.last().map_or(IMAGE_SIZE, Image::size);
    !images.iter().any(Image::is_stored) && !fits(source, size)
}

pub fn step() -> String {
    read(STEP)
}

pub fn problem() -> Option<String> {
    fs::read_to_string(PROBLEM).ok()
}

/// Gets what is missing: the kernel modules, and the image of this version. Tells
/// whether that is a new one.
pub fn prepare(source: &Source, show: impl Fn(&str)) -> Result<bool> {
    fs::create_dir_all(MEMORY).map_err(|e| e.to_string())?;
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
    let name = Image::name(image.hash());
    // Usually, a new agent has the same Tailscale as the one before.
    if let Some(same) = images().iter().find(|i| i.hash == image.hash()) {
        if !same.is_current() {
            let path = same.path.with_file_name(name);
            fsops::rename(&same.path, &path).map_err(|e| e.to_string())?;
        }
        return Ok(false);
    }
    let to_run = match is_enabled(source) {
        true => MEMORY_TO_RUN,
        false => TAILSCALE_MEMORY,
    };
    let needed = if is_running() {
        // It needs its image until it stops.
        2 * TAILSCALE_IMAGE
    } else if fits(source, IMAGE_SIZE) {
        to_run
    } else {
        TAILSCALE_IMAGE + to_run
    };
    enough_memory(needed)?;
    image
        .download(Path::new(PARTIAL))
        .map_err(|e| e.to_string())?;
    fs::rename(PARTIAL, Path::new(MEMORY).join(name)).map_err(|e| e.to_string())?;
    Ok(true)
}

fn enough_memory(needed: u64) -> Result {
    wait_for(|| free_memory() >= needed);
    enough("memory", needed, free_memory())
}

fn wait_for(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + SETTLE_TIME;
    while !condition() && Instant::now() < deadline {
        sleep(Duration::from_millis(500));
    }
}

pub fn enough(what: &str, needed: u64, free: u64) -> Result {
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
    // When it starts, it deletes all images but the one that it uses.
    if !is_running() || images().len() > 1 {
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

/// Stops it and frees all that it takes.
pub fn remove() {
    if is_in_use() {
        stop();
        unmount();
        let _ = fs::remove_dir(MOUNT);
        let _ = fs::write(MIN_TTL, "0");
    }
    clean(None);
    for file in [PARTIAL, STEP, PROBLEM] {
        let _ = fs::remove_file(file);
    }
    let _ = fs::remove_dir(STORAGE);
}

/// Deletes all images but one.
fn clean(except: Option<&Path>) {
    for image in images() {
        if Some(&*image.path) != except {
            let _ = fs::remove_file(image.path);
        }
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
    let image = loop {
        match images().pop() {
            // An older one is better than none.
            Some(image) if image.is_intact() => break image,
            Some(damaged) => fs::remove_file(&damaged.path).map_err(|e| e.to_string())?,
            None => {
                prepare(source, &show)?;
            }
        }
    };
    unmount();
    clean(Some(&image.path));
    let path = store(source, image, show);
    enough_memory(MEMORY_TO_RUN)?;
    let path = path.to_string_lossy();
    let mount = ["-t", "squashfs", "-o", "loop,ro,nosuid,nodev", &path, MOUNT];
    execute("mount", &mount, COMMAND_TIMEOUT)
}

/// Moves an image to flash if there is room for it. It is not earlier than this,
/// because there may be none next to the one before. If power is lost meanwhile,
/// its checksum does not match.
fn store(source: &Source, image: Image, show: impl Fn(&str)) -> PathBuf {
    if image.is_stored() || !fits(source, image.size()) {
        return image.path;
    }
    show("Installing");
    let stored = Path::new(STORAGE).join(image.path.file_name().unwrap_or_default());
    let result = fs::create_dir_all(STORAGE)
        .and_then(|()| fs::copy(&image.path, &stored))
        .and_then(|_| fsops::sync(&stored));
    let (used, unused) = match result {
        Ok(()) => (stored, image.path),
        Err(e) => {
            eprintln!("tailscale stays in memory, as it cannot be stored: {e}");
            (image.path, stored)
        }
    };
    let _ = fs::remove_file(unused);
    used
}

/// Something in there may still run, such as a question for the status. It can
/// finish, but its image takes space until then.
fn unmount() {
    let _ = execute("umount", &["-l", MOUNT], COMMAND_TIMEOUT);
    wait_for(|| !is_mounted());
}

/// Whether the kernel has an image open, even a deleted one.
fn is_mounted() -> bool {
    let devices = fs::read_dir("/sys/block").into_iter().flatten().flatten();
    let files = devices.map(|d| fs::read_to_string(d.path().join("loop/backing_file")));
    let is_ours = |file: String| [MEMORY, STORAGE].iter().any(|dir| file.starts_with(dir));
    files.flatten().any(is_ours)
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

    #[test]
    fn images_are_known_by_their_name() {
        let image = |name: &str| Image::at(Path::new(MEMORY).join(name));
        let new = image(&Image::name("abc")).unwrap();
        assert!(new.is_current() && new.hash == "abc" && !new.is_stored());
        let old = image("tailscale-0.0.1.2-abc.img").unwrap();
        assert_eq!((old.version, &*old.hash), (Some([0, 0, 1, 2]), "abc"));
        assert_eq!(image("tailscale.img").unwrap().version, None);
        assert!(Image::at(PARTIAL.into()).is_none() && image("tailscale").is_none());
    }
}
