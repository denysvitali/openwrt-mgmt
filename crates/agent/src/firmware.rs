//! Upgrades OpenWrt within its release line, when an admin asks for it.
//!
//! OpenWrt's build service makes an image with the packages this router has, as an
//! image without them would lose its Wi-Fi or its way to the server. The server
//! only names a version, and the image it was told about. The router gets both from
//! its own source, so the server cannot supply another one.
//!
//! Most routers cannot go back. So everything is checked before `sysupgrade`
//! starts, and that refuses to start if the agent would not survive it.

use crate::agent::VERSION;
use crate::conn::post;
use crate::dns;
use crate::extroot::{self, Step};
use crate::identity::release_field;
use crate::report::{read, run as run_quietly};
use crate::store::is_applying;
use crate::system::{free_memory, free_storage, text, ubus};
use crate::upgrade::{Published, run, run_while};
use openwrt_mgmt_proto::parse_version;
use openwrt_mgmt_proto::v1::{FirmwareStatus, FirmwareStep};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, File};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

pub const BUILDS: &str = "https://sysupgrade.openwrt.org";

const LIST_TIMEOUT: Duration = Duration::from_secs(60);
/// Usually a few minutes, but others may be first.
const BUILD_TIMEOUT: Duration = Duration::from_secs(1200);
const POLL_INTERVAL: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(900);
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
/// Between the click and the point of no return. The server gives up after that too.
const ASKED_TIMEOUT: Duration = Duration::from_secs(1500);
/// Until then, `sysupgrade` has saved the settings and ended this process.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
/// What has to be left next to the image: for the settings and this agent, and for the
/// programs that OpenWrt writes the image with.
const MEMORY: u64 = 16 * 1024 * 1024;
/// Of an answer of the build service, most of which is a log.
const MAX_ANSWER: u64 = 4 * 1024 * 1024;
/// Not in OpenWrt's repositories. It takes care of itself.
const OWN_PACKAGE: &str = "openwrt-mgmt-agent";

/// How long the new system may be without the server before the router goes back to its disk.
const RETURN_AFTER: Duration = Duration::from_secs(600);
/// When to try again to install what was on a disk.
const AGAIN_AFTER: Duration = Duration::from_secs(600);
/// For the settings and this agent on flash, both twice for a moment. `sysupgrade` looks again,
/// when it knows how large they are.
const FLASH_RESERVE: u64 = 4 * 1024 * 1024;
/// What UBIFS needs for itself, in blocks.
const UBIFS_BLOCKS: u64 = 20;
/// Images for PCs have a root of this size, and may replace a larger one.
const PC_ROOT: u64 = 100 * 1024 * 1024;
/// More that a router may be online with. Neither drivers nor known by their files: modems that
/// start as a CD, phones, Wi-Fi as a client, and what tells it that a server is real.
const WAYS_OUT: [&str; 6] = [
    "usb-modeswitch",
    "usbmuxd",
    "hostapd",
    "wpa-supplicant",
    "ca-bundle",
    "ca-certificates",
];
/// What has to stay free on a disk with programs.
const DISK_RESERVE: u64 = 32 * 1024 * 1024;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// What decides about the image a router needs.
#[derive(Clone, Default, PartialEq)]
struct Router {
    release: String,
    target: String,
    /// The build service calls it that.
    profile: String,
    filesystem: String,
    efi: bool,
    packages: Vec<Installed>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Installed {
    /// Without the version of its interface: libubox instead of libubox20260213.
    name: String,
    provides: Vec<String>,
    /// Another package brings it along.
    needed: bool,
    /// The router may not get online without it.
    essential: bool,
    size: u64,
}

/// An image that was built for this router.
#[derive(Clone, Default)]
struct Image {
    router: Router,
    version: String,
    url: String,
    hash: String,
    size: u64,
    missing: Vec<String>,
    without: Vec<String>,
    /// The section of the disk with the programs, and what gets installed on it later.
    disk: Option<String>,
    later: Vec<String>,
}

enum News {
    Step(FirmwareStep),
    /// There is nothing newer.
    Newest,
    Built(Box<Image>),
    Checked,
    /// Except for these packages.
    Restored(Vec<String>),
    Again(String),
    Failed(String),
}

pub struct Manager {
    builds: String,
    state: PathBuf,
    run_dir: PathBuf,
    status: FirmwareStatus,
    image: Option<Image>,
    running: Option<Receiver<News>>,
    /// When an admin asked for the upgrade.
    asked: Option<Instant>,
    /// Everything is checked.
    ready: bool,
    /// After an upgrade, if the router keeps its programs on a disk.
    left: Option<Step>,
    again: Option<Instant>,
    host: String,
}

impl Manager {
    pub fn new(builds: String, state: PathBuf, run_dir: PathBuf, host: String) -> Self {
        let mut manager = Self {
            builds,
            state,
            run_dir,
            status: FirmwareStatus::default(),
            image: None,
            running: None,
            asked: None,
            ready: false,
            left: None,
            again: None,
            host,
        };
        match extroot::left(&manager.state) {
            Ok(left) => manager.left = left,
            Err(e) => manager.fail(e),
        }
        // Of an agent that was restarted meanwhile.
        let _ = fs::remove_file(manager.image_file());
        manager
    }

    pub fn status(&self) -> FirmwareStatus {
        self.status.clone()
    }

    /// Whether an upgrade was asked for and is not over.
    pub fn is_busy(&self) -> bool {
        self.asked.is_some() || self.left.is_some() && self.again.is_none()
    }

    /// Finds out whether there is a newer version, and has an image built. Changes
    /// nothing on the router. Asking again before it is done does not matter.
    pub fn find(&mut self) {
        if self.running.is_some() || self.is_busy() {
            return;
        }
        self.image = None;
        self.status = FirmwareStatus {
            step: FirmwareStep::Asking.into(),
            ..Default::default()
        };
        let (service, host) = (self.service(), self.host.clone());
        self.start(move |news| service.build(news, &host));
    }

    /// Gets and checks the image that an admin has seen.
    pub fn begin(&mut self, version: &str, hash: &str) {
        if self.is_busy() {
            return;
        }
        let seen = (self.image.clone()).filter(|i| i.version == version && i.hash == hash);
        let Some(image) = seen else {
            return self.fail("The router does not know this image anymore, look again".into());
        };
        eprintln!("upgrading OpenWrt to {version}");
        self.status.failure.clear();
        self.status.step = FirmwareStep::Downloading.into();
        self.asked = Some(Instant::now());
        let service = self.service();
        self.start(move |news| service.fetch(&image, news));
    }

    /// Notices what happened in the background. Whether the status has changed.
    /// `is_free` says that nothing else changes the router right now.
    pub fn tick(&mut self, is_free: bool) -> bool {
        let mut changed = false;
        while let Some(news) = self.running.as_ref().and_then(|r| r.try_recv().ok()) {
            // It says that it still waits for the build again and again, and each change
            // is a whole report. The server only takes some of these a minute.
            changed |= !matches!(&news, News::Step(step) if *step == self.status.step());
            match news {
                News::Step(step) => self.status.step = step.into(),
                News::Newest => {
                    self.status.step = FirmwareStep::Newest.into();
                    self.running = None;
                }
                News::Built(image) => {
                    self.status = FirmwareStatus {
                        step: FirmwareStep::Ready.into(),
                        version: image.version.clone(),
                        image: image.hash.clone(),
                        missing: image.missing.clone(),
                        without: image.without.clone(),
                        later: image.later.clone(),
                        ..Default::default()
                    };
                    self.image = Some(*image);
                    self.running = None;
                }
                News::Checked => {
                    self.ready = true;
                    self.running = None;
                }
                News::Restored(failed) => {
                    self.left = None;
                    self.running = None;
                    self.status = FirmwareStatus::default();
                    if !failed.is_empty() {
                        self.status.failure = format!(
                            "OpenWrt was upgraded, but these packages could not be installed \
                             again: {}",
                            failed.join(", ")
                        );
                    }
                }
                News::Again(why) => {
                    self.running = None;
                    self.again = Some(Instant::now());
                    self.status = FirmwareStatus {
                        failure: format!(
                            "OpenWrt was upgraded, but its other packages are not back yet. The \
                             router tries again: {why}"
                        ),
                        ..Default::default()
                    };
                }
                News::Failed(why) => self.fail(why),
            }
        }
        changed |= is_free && self.restore();
        // Nobody expects the router to go away hours later.
        if self.ready && self.asked.is_none_or(|t| t.elapsed() > ASKED_TIMEOUT) {
            self.fail("The router was busy with something else for too long".into());
            changed = true;
        }
        if self.ready && is_free && !is_applying(&self.state) {
            changed |= self.status.step() != FirmwareStep::Installing;
            self.status.step = FirmwareStep::Installing.into();
        }
        changed
    }

    /// Goes on after an upgrade. Whether the status has changed.
    fn restore(&mut self) -> bool {
        if self.running.is_some()
            || self.asked.is_some()
            || self.again.is_some_and(|t| t.elapsed() < AGAIN_AFTER)
            || self.status.step() == FirmwareStep::Restoring
        {
            return false;
        }
        match self.left {
            None => return false,
            Some(Step::Move) if !extroot::is_flash_ready() || is_applying(&self.state) => {
                return false;
            }
            Some(Step::Move) => {}
            Some(Step::Install) => {
                self.again = None;
                let state = self.state.clone();
                self.start(move |_| {
                    Ok(match extroot::install(&state) {
                        Ok(failed) => News::Restored(failed),
                        Err(e) => News::Again(e),
                    })
                });
            }
        }
        self.status = FirmwareStatus {
            step: FirmwareStep::Restoring.into(),
            ..Default::default()
        };
        true
    }

    /// The server cannot be reached for this long. Without what is on its disk, the router may
    /// never find the way.
    pub fn is_offline(&mut self, since: Duration) {
        if self.left.is_none() {
            return;
        }
        dns::repair(&self.host);
        if self.left != Some(Step::Move) || since < RETURN_AFTER || !extroot::is_flash_ready() {
            return;
        }
        let back = extroot::go_back(&self.state, &self.run_dir);
        match back {
            Ok(()) => {
                eprintln!("no server since the upgrade, going back to the disk");
                match self.explained(&mut Command::new("reboot"), CHECK_TIMEOUT) {
                    Ok(()) => sleep(INSTALL_TIMEOUT),
                    Err(e) => eprintln!("cannot restart: {e}"),
                }
            }
            Err(e) => eprintln!("cannot go back to the disk: {e}"),
        }
    }

    /// The router is about to restart, which can begin once the server knows about it.
    pub fn is_installing(&self) -> bool {
        match self.status.step() {
            FirmwareStep::Installing => true,
            FirmwareStep::Restoring => self.left == Some(Step::Move),
            _ => false,
        }
    }

    /// Writes the new system, which ends this process. Nothing else happens
    /// meanwhile, so no config can be on trial. Only returns if it did not work.
    pub fn install(&mut self) {
        if self.left == Some(Step::Move) {
            return self.move_back();
        }
        let image = self.image.clone().unwrap_or_default();
        let mut command = Command::new("sysupgrade");
        if let Some(disk) = &image.disk {
            let release = &image.router.release;
            if let Err(e) = extroot::prepare(&self.state, disk, release, &image.later) {
                extroot::cancel(&self.state);
                return self.fail(e);
            }
            // Otherwise it would look at the disk.
            let room = room_on_flash(image.size).unwrap_or_default();
            command.env("OPENWRT_MGMT_FREE", (room / 1024).to_string());
        }
        // See /lib/upgrade/openwrt-mgmt.sh.
        command.env("OPENWRT_MGMT_REQUIRED", "1");
        command.arg(self.image_file());
        let failure = match self.explained(&mut command, INSTALL_TIMEOUT) {
            Ok(()) => {
                sleep(INSTALL_TIMEOUT);
                "OpenWrt did not start to write it".into()
            }
            Err(e) => format!("OpenWrt refused to start: {e}"),
        };
        if image.disk.is_some() {
            extroot::cancel(&self.state);
        }
        self.fail(failure);
    }

    /// If this fails, the router goes on without its disk.
    fn move_back(&mut self) {
        eprintln!("moving the new system to the disk");
        let moved = extroot::move_back(&self.state, &self.run_dir);
        let restarted = moved.and_then(|()| {
            let reboot = self.explained(&mut Command::new("reboot"), CHECK_TIMEOUT);
            reboot.map_err(|e| e.to_string())
        });
        let failure = match restarted {
            Ok(()) => {
                sleep(INSTALL_TIMEOUT);
                "The router did not restart".into()
            }
            Err(e) => e,
        };
        self.left = None;
        self.fail(format!(
            "OpenWrt was upgraded, but runs from flash, without the disk and its packages: {failure}"
        ));
    }

    fn service(&self) -> Service {
        Service {
            url: self.builds.clone(),
            run_dir: self.run_dir.clone(),
        }
    }

    fn image_file(&self) -> PathBuf {
        self.service().image_file()
    }

    fn explained(&self, command: &mut Command, timeout: Duration) -> Result<()> {
        self.service().explained(command, timeout, &|| Ok(()))
    }

    fn start(&mut self, work: impl FnOnce(&Sender<News>) -> Result<News> + Send + 'static) {
        let (sender, receiver) = channel();
        self.running = Some(receiver);
        thread::spawn(move || {
            let end = work(&sender).unwrap_or_else(|e| News::Failed(e.to_string()));
            let _ = sender.send(end);
        });
    }

    /// While the image is on its way, this has to wait until it is there.
    pub fn refuse(&mut self, why: &str) {
        let is_moving = self.left.take().is_some();
        if !self.is_busy() || self.ready || is_moving {
            self.fail(why.into());
        }
    }

    fn fail(&mut self, why: String) {
        eprintln!("cannot upgrade OpenWrt: {why}");
        let _ = fs::remove_file(self.image_file());
        self.status = FirmwareStatus {
            failure: why,
            ..Default::default()
        };
        self.image = None;
        self.running = None;
        self.asked = None;
        self.ready = false;
    }
}

struct Service {
    url: String,
    run_dir: PathBuf,
}

impl Service {
    fn image_file(&self) -> PathBuf {
        self.run_dir.join("openwrt.bin")
    }

    fn build(&self, news: &Sender<News>, host: &str) -> Result<News> {
        fs::create_dir_all(&self.run_dir)?;
        let router = Router::read();
        router.check()?;
        let disk = extroot::find()?;
        if disk.is_some() && is_in_tailnet(host) {
            return Err(
                "The router reaches this server through Tailscale, which does not fit on \
                its flash next to the new system. Use an address of the server without it"
                    .into(),
            );
        }
        let latest: Value = serde_json::from_str(&self.get("json/v1/latest.json")?)?;
        let Some(version) = newest(&latest, &router.release)? else {
            return Ok(News::Newest);
        };
        // What it has of each, so that nobody waits minutes for a build that must fail.
        let place = format!("json/v1/releases/{version}");
        let target = self.get(&format!("{place}/targets/{}/index.json", router.target))?;
        let arch = read("/etc/apk/arch");
        let arch = arch.lines().next().unwrap_or_default().trim();
        let others = self.get(&format!("{place}/packages/{arch}-index.json"))?;
        let (wanted, mut missing) = select(&router.packages, &[&target, &others]);
        drop((target, others));
        let (wanted, later) = match disk {
            Some(_) => router.split(wanted)?,
            None => (wanted, Vec::new()),
        };

        let request = json!({
            "client": format!("openwrt-mgmt/{VERSION}"),
            "version": version,
            "target": router.target,
            "profile": router.profile,
            "filesystem": router.filesystem,
            "packages": wanted,
            // These are all, or it would add those that were replaced by others.
            "diff_packages": true,
        });
        let deadline = Instant::now() + BUILD_TIMEOUT;
        let answer = loop {
            if let Some(answer) = self.post(&request)? {
                break answer;
            }
            if Instant::now() > deadline {
                return Err("The build service of OpenWrt takes too long, try again later".into());
            }
            let _ = news.send(News::Step(FirmwareStep::Building));
            sleep(POLL_INTERVAL);
        };
        let mut image = select_image(&answer, &router, &version, &self.url)?;
        let has = |name: &&String| answer["manifest"].get(name.as_str()).is_none();
        missing.extend(wanted.iter().filter(has).cloned());
        image.missing = missing;
        image.router = router;
        (image.disk, image.later) = (disk, later);
        if image.disk.is_some() {
            let room = room_on_flash(image.size)
                .ok_or("The router cannot tell how much room its flash has for the new system")?;
            if room < FLASH_RESERVE {
                return Err(
                    "The flash has too little room for the new system and the settings, \
                    without which the router would be lost"
                        .into(),
                );
            }
        }
        Ok(News::Built(Box::new(image)))
    }

    fn get(&self, path: &str) -> Result<String> {
        let file = self.run_dir.join("openwrt.json");
        let mut wget = Command::new("wget");
        wget.arg("-q").arg("-O").arg(&file);
        wget.arg(format!("{}/{path}", self.url));
        run(&mut wget, LIST_TIMEOUT)
            .map_err(|e| format!("The build service of OpenWrt cannot be reached: {e}"))?;
        self.take(&file)
    }

    fn take(&self, file: &Path) -> Result<String> {
        let size = fs::metadata(file)?.len();
        let text = match size <= MAX_ANSWER {
            true => fs::read_to_string(file)?,
            false => String::new(),
        };
        fs::remove_file(file)?;
        if text.is_empty() {
            return Err("The build service of OpenWrt sent something else than expected".into());
        }
        Ok(text)
    }

    /// Asks for an image. `None` while it is being built. Asking for the same one
    /// again gets the same build.
    fn post(&self, request: &Value) -> Result<Option<Value>> {
        let url = format!("{}/api/v1/build", self.url);
        let (status, body) = post(&url, &request.to_string(), MAX_ANSWER, LIST_TIMEOUT)
            .map_err(|e| format!("The build service of OpenWrt cannot be reached: {e}"))?;
        let answer: Option<Value> = serde_json::from_str(&body).ok();
        match status {
            200 => Ok(Some(answer.ok_or(
                "The build service of OpenWrt sent something else than expected",
            )?)),
            202 => Ok(None),
            400 | 422 | 500 => Err(refusal(&answer.unwrap_or_default()).into()),
            _ => Err("The build service of OpenWrt is busy, try again later".into()),
        }
    }

    fn fetch(&self, image: &Image, news: &Sender<News>) -> Result<News> {
        if Router::read() != image.router {
            return Err("The packages of the router have changed, look again".into());
        }
        let file = self.image_file();
        let enough = |more: u64| match free_memory() >= MEMORY + more {
            true => Ok(()),
            false => Err("The router has too little memory for the image".to_string()),
        };
        enough(image.size)?;
        let mut wget = Command::new("wget");
        wget.arg("-q").arg("-O").arg(&file).arg(&image.url);
        // Not every service says how large it is.
        run_while(&mut wget, DOWNLOAD_TIMEOUT, &|| enough(0))
            .map_err(|e| format!("The image did not arrive: {e}"))?;
        Published::new(image.url.clone(), image.hash.clone()).check(&file)?;
        let _ = news.send(News::Step(FirmwareStep::Checking));
        // Whether it is for this router, and complete.
        let mut test = Command::new("sysupgrade");
        test.arg("-T").arg(&file);
        self.explained(&mut test, CHECK_TIMEOUT, &|| enough(0))
            .map_err(|e| format!("OpenWrt does not accept the image: {e}"))?;
        Ok(News::Checked)
    }

    /// Runs a command. If it fails, the error ends with the last it wrote.
    fn explained(
        &self,
        command: &mut Command,
        timeout: Duration,
        go_on: &dyn Fn() -> std::result::Result<(), String>,
    ) -> Result<()> {
        let log = self.run_dir.join("openwrt.log");
        command.stderr(File::create(&log)?);
        let result = run_while(command, timeout, go_on);
        let text = read(&log.to_string_lossy());
        let _ = fs::remove_file(&log);
        result.map_err(|e| {
            let last = text.trim().rsplit(['\n', '\r']).next().unwrap_or_default();
            format!("{e}: {last}").into()
        })
    }
}

impl Router {
    fn read() -> Self {
        let board = ubus("system", "board");
        let release = read("/etc/openwrt_release");
        let target = release_field(&release, "DISTRIB_TARGET");
        Self {
            // Others that build on OpenWrt have images and numbers of their own.
            release: match release_field(&release, "DISTRIB_ID").as_str() {
                "OpenWrt" => release_field(&release, "DISTRIB_RELEASE"),
                _ => String::new(),
            },
            profile: profile(&target, &text(&board["board_name"])),
            target,
            filesystem: text(&board["rootfs_type"]),
            efi: Path::new("/sys/firmware/efi").exists(),
            packages: installed(
                &read("/lib/apk/db/installed"),
                &read("/rom/lib/apk/db/installed"),
            ),
        }
    }

    /// What has to be in the image, and what gets installed on a disk afterwards.
    fn split(&self, wanted: Vec<String>) -> Result<(Vec<String>, Vec<String>)> {
        let others = || self.packages.iter().filter(|p| !p.essential);
        let needed = others().map(|p| p.size).sum::<u64>() + DISK_RESERVE;
        // The old ones stay on the disk too.
        if free_storage() < needed {
            let megabytes = needed.div_ceil(1024 * 1024);
            return Err(format!(
                "The disk with the programs needs {megabytes} MB of free space, as it \
                keeps the old ones"
            )
            .into());
        }
        let is_other = |name: &String| others().any(|p| p.name == *name);
        let (mut later, first): (Vec<_>, Vec<_>) = wanted.into_iter().partition(is_other);
        // The others bring these along.
        later.retain(|name| others().any(|p| p.name == *name && !p.needed));
        Ok((first, later))
    }

    fn check(&self) -> Result<()> {
        if parse_version(&self.release).is_none() {
            return Err("Only releases of OpenWrt can be upgraded from here".into());
        }
        if self.packages.is_empty() {
            return Err("The router does not know its packages".into());
        }
        // It goes into a URL.
        let word = |b: u8| b.is_ascii_alphanumeric() || b"_/".contains(&b);
        if !self.target.bytes().all(word) || self.target.split('/').count() != 2 {
            return Err("The router does not know what it is".into());
        }
        // Without a flash, for example.
        if !["squashfs", "ext4", "ubifs"].contains(&self.filesystem.as_str()) {
            return Err("The router does not run from its flash".into());
        }
        Ok(())
    }
}

/// PCs and virtual machines all share one.
fn profile(target: &str, board: &str) -> String {
    match target.split('/').next() {
        Some("x86" | "armsr" | "loongarch64") => "generic".into(),
        _ => board.replace(',', "_"),
    }
}

/// The newest version of the same release line, if it is newer.
fn newest(latest: &Value, current: &str) -> Result<Option<String>> {
    let current = parse_version(current).ok_or("This is not a release")?;
    let versions = latest["latest"].as_array().ok_or("no versions")?;
    let same = (versions.iter().filter_map(Value::as_str))
        .filter_map(|v| Some((parse_version(v)?, v)))
        .find(|(v, _)| v[..2] == current[..2]);
    match same {
        Some((version, name)) => Ok((version > current).then(|| name.into())),
        None => Err("OpenWrt does not support this release line anymore. \
            A step to another one has to be done by hand"
            .into()),
    }
}

/// Whether an address of the host is one of Tailscale.
fn is_in_tailnet(host: &str) -> bool {
    let mut addresses = (host.trim_matches(['[', ']']), 443)
        .to_socket_addrs()
        .into_iter()
        .flatten();
    addresses.any(|address| match address.ip() {
        IpAddr::V4(ip) => ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    })
}

/// What is left on flash next to an image, in bytes. `None` if it is unclear.
fn room_on_flash(image: u64) -> Option<u64> {
    room_in_firmware(&read("/proc/mtd"), image)
        .or_else(|| room_in_ubi(Path::new("/sys/class/ubi"), image))
        .or_else(|| room_on_block_device(&run_quietly("block", &["info"]), image))
}

/// The volumes that an upgrade makes anew share what they have now.
fn room_in_ubi(ubi: &Path, image: u64) -> Option<u64> {
    let text = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
    let number = |path: PathBuf| text(path).trim().parse::<u64>().ok();
    let volumes: Vec<(PathBuf, String)> = (fs::read_dir(ubi).ok()?.flatten())
        .map(|entry| (entry.path(), text(entry.path().join("name"))))
        .collect();
    let (data, _) = volumes.iter().find(|(_, n)| n.trim() == "rootfs_data")?;
    let (device, _) = data.file_name()?.to_str()?.split_once('_')?;
    let own = format!("{device}_");
    let blocks: u64 = volumes
        .iter()
        .filter(|(path, _)| {
            path.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(&own))
        })
        .filter(|(_, name)| ["rootfs_data", "rootfs", "kernel", "fit"].contains(&name.trim()))
        .filter_map(|(path, _)| number(path.join("reserved_ebs")))
        .sum();
    let free = number(ubi.join(device).join("avail_eraseblocks"))?;
    let size = number(data.join("usable_eb_size"))?;
    let room = (blocks + free).saturating_sub(UBIFS_BLOCKS) * size;
    Some(room.saturating_sub(image))
}

/// On PCs, SD cards and eMMC. What was added is behind the system in its partition, or in one
/// of its own.
fn room_on_block_device(devices: &str, image: u64) -> Option<u64> {
    let size = |device: &str| {
        let sectors = read(&format!("/sys/class/block/{device}/size"));
        Some(sectors.trim().parse::<u64>().ok()? * 512)
    };
    let has_name = |entry: &fs::DirEntry| {
        let about = fs::read_to_string(entry.path().join("uevent")).unwrap_or_default();
        about.lines().any(|l| l == "PARTNAME=rootfs_data")
    };
    let mut all = fs::read_dir("/sys/class/block").ok()?.flatten();
    if let Some(data) = all.find(has_name) {
        return size(&data.file_name().to_string_lossy());
    }
    let root = root_device(devices)?;
    Some(size(root)?.min(PC_ROOT).saturating_sub(image))
}

/// From lines such as `/dev/sda2: UUID="..." MOUNT="/rom" TYPE="squashfs"`.
fn root_device(devices: &str) -> Option<&str> {
    let line = devices.lines().find(|l| l.contains(" MOUNT=\"/rom\""))?;
    let device = line.split_once(':')?.0.strip_prefix("/dev/")?;
    // Others are too special to know.
    ["sd", "vd", "nvme", "mmcblk"]
        .iter()
        .any(|kind| device.starts_with(kind))
        .then_some(device)
}

fn room_in_firmware(partitions: &str, image: u64) -> Option<u64> {
    let line = partitions.lines().find(|l| l.ends_with("\"firmware\""))?;
    let size = u64::from_str_radix(line.split_whitespace().nth(1)?, 16).ok()?;
    Some(size.saturating_sub(image))
}

/// Reads what `apk` knows: entries of lines such as `P:name`, separated by empty ones.
/// `stock` is the same for the image that is on flash.
fn installed(database: &str, stock: &str) -> Vec<Installed> {
    let mut needed = BTreeSet::new();
    let mut found: Vec<Installed> = Vec::new();
    // Without a disk, both are the same, and this does not matter.
    let stock = match stock {
        "" => Vec::new(),
        _ => installed(stock, ""),
    };
    for entry in database.split("\n\n") {
        let field = |key: &str| {
            let line = entry.lines().find_map(|l| l.strip_prefix(key));
            line.unwrap_or_default()
                .split(' ')
                .filter(|w| !w.is_empty())
        };
        // Without a condition such as >=1.2.
        let bare = |word: &str| word.split(['=', '<', '>', '~']).next().map(String::from);
        let Some(name) = field("P:").next().filter(|n| *n != OWN_PACKAGE) else {
            continue;
        };
        needed.extend(field("D:").filter_map(bare));
        let mut provides: Vec<String> = field("p:").filter_map(bare).collect();
        provides.push(name.into());
        let is_way_out = provides.iter().any(|p| WAYS_OUT.contains(&p.as_str()));
        let version = field("g:").find_map(|t| t.strip_prefix("openwrt:abiversion="));
        found.push(Installed {
            name: version
                .map_or(name, |v| name.strip_suffix(v).unwrap_or(name))
                .into(),
            provides,
            needed: false,
            // Drivers, what they load, and ways to go online.
            essential: name.starts_with("kmod-")
                || name == "block-mount"
                || is_way_out
                || entry
                    .lines()
                    .any(|l| l.starts_with("F:lib/netifd") || l.starts_with("F:lib/firmware")),
            size: field("I:").next().and_then(|n| n.parse().ok()).unwrap_or(0),
        });
    }
    // The image has them already, or something they took the place of.
    let is_there = |name: &str| found.iter().any(|p| p.name == name);
    let (kept, replaced): (Vec<_>, Vec<_>) = stock.iter().partition(|p| is_there(&p.name));
    let kept: BTreeSet<&str> = kept.iter().map(|p| p.name.as_str()).collect();
    let replaced: BTreeSet<&String> = replaced.iter().flat_map(|p| &p.provides).collect();
    for package in &mut found {
        package.essential |= kept.contains(package.name.as_str())
            || package.provides.iter().any(|p| replaced.contains(p));
    }
    for package in &mut found {
        package.needed = package.provides.iter().any(|p| needed.contains(p));
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Which packages to ask for, and which the new version does not have. A library
/// may just have another name by now, and comes with what needs it.
fn select(packages: &[Installed], indexes: &[&str]) -> (Vec<String>, Vec<String>) {
    let known = |p: &&Installed| {
        let word = |b: u8| b.is_ascii_alphanumeric() || b"_.,-".contains(&b);
        let key = format!("\"{}\":", p.name);
        p.name.bytes().all(word) && indexes.iter().any(|i| i.contains(&key))
    };
    let (wanted, missing): (Vec<_>, Vec<_>) = packages.iter().partition(known);
    let names = |list: Vec<&Installed>| list.into_iter().map(|p| p.name.clone()).collect();
    let missing = missing.into_iter().filter(|p| !p.needed).collect();
    (names(wanted), names(missing))
}

/// Finds the image to install among those that were built.
fn select_image(answer: &Value, router: &Router, version: &str, url: &str) -> Result<Image> {
    let unexpected = "The build service of OpenWrt sent something else than expected";
    if answer["version_number"] != version || answer["target"] != *router.target {
        return Err(unexpected.into());
    }
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let images: Vec<Value> = (list(&answer["images"]).into_iter())
        .filter(|i| i["filesystem"] == *router.filesystem)
        .filter(|i| !text(&i["type"]).starts_with("factory"))
        .collect();
    let kind = match (router.profile.as_str(), router.efi) {
        ("generic", true) => "combined-efi",
        ("generic", false) => "combined",
        _ => "sysupgrade",
    };
    let image = match images.as_slice() {
        // Some boards only have one for the SD card, which is good for both.
        [only] if router.profile != "generic" => Some(only),
        all => all.iter().find(|i| i["type"] == kind),
    };
    let image = image.ok_or("OpenWrt has no image to upgrade this router with")?;
    let (dir, name) = (text(&answer["bin_dir"]), text(&image["name"]));
    let word = |b: u8| b.is_ascii_alphanumeric() || b"_.-".contains(&b);
    let hash = text(&image["sha256"]);
    let is_hash = |t: &str| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_hash(&dir) || !is_hash(&hash) || name.is_empty() || !name.bytes().all(word) {
        return Err(unexpected.into());
    }
    // What every other router of its kind has.
    let usual = [&answer["default_packages"], &answer["device_packages"]];
    let lacks = |name: &String| {
        let mut own = router.packages.iter();
        !own.any(|p| p.name == *name || p.provides.contains(name))
    };
    let usual: BTreeSet<String> = (usual.into_iter().flat_map(list))
        .map(|p| text(&p))
        .filter(|p| !p.starts_with('-') && lacks(p))
        .collect();
    Ok(Image {
        version: version.into(),
        url: format!("{url}/store/{dir}/{name}"),
        hash,
        size: image["size"].as_u64().unwrap_or_default(),
        without: usual.into_iter().collect(),
        ..Default::default()
    })
}

/// Why there is no image, in the words of the build service where it has some.
fn refusal(answer: &Value) -> String {
    let detail = text(&answer["detail"]);
    let why = detail.trim_start_matches("Error: ").trim();
    if why.contains("exceed device storage") {
        let logs = [text(&answer["stderr"]), text(&answer["stdout"])];
        let excess = logs.iter().find_map(|log| excess(log));
        let excess = excess.map_or(String::new(), |b| format!(" by {} KB", b.div_ceil(1024)));
        return format!(
            "An image with all packages of this router is too large for its flash{excess}. \
             Remove some that it does not need, and look again"
        );
    }
    match why {
        "" => "The build service of OpenWrt could not make an image, and did not say why".into(),
        why => format!("The build service of OpenWrt could not make an image: {why}"),
    }
}

/// From a line such as `WARNING: Image file x.bin is too big: 16580612 > 16449536`.
fn excess(log: &str) -> Option<u64> {
    let (_, sizes) = log.rsplit_once(" is too big: ")?;
    let (size, limit) = sizes.lines().next()?.split_once(" > ")?;
    let [size, limit] = [size, limit].map(|n| n.trim().parse::<u64>().ok());
    size?.checked_sub(limit?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATABASE: &str = "C:Q1x=\nP:firewall4\nV:2025.03.17-r2\nD:libc nftables-json ucode>=2022.03.22\np:firewall4-any uci-firewall=2025.03.17\nF:etc\nR:x\n\n\
        P:libjson-c5\nV:0.18-r1\nD:libc\np:libjson-c libjson-c-any\ng:openwrt:abiversion=5\n\n\
        P:nftables-json\nV:1\nD:libjson-c5\np:nftables nftables-any\n\n\
        P:libold1\nV:1\ng:openwrt:abiversion=1\n\n\
        P:my-tool\nV:1\nD:libold1\n\n\
        P:openwrt-mgmt-agent\nV:0.5.0-r1\nD:ca-bundle\n\n";

    fn router() -> Router {
        Router {
            release: "25.12.5".into(),
            target: "ath79/generic".into(),
            profile: "tplink_archer-c7-v2".into(),
            filesystem: "squashfs".into(),
            efi: false,
            packages: installed(DATABASE, ""),
        }
    }

    #[test]
    fn stays_in_its_release_line() {
        let latest = json!({ "latest": ["26.4.0", "25.12.7", "24.10.8"] });
        let newest = |current| newest(&latest, current).map_err(|e| e.to_string());
        assert_eq!(newest("25.12.5"), Ok(Some("25.12.7".into())));
        assert_eq!(newest("25.12.7"), Ok(None));
        assert_eq!(newest("25.12.8"), Ok(None));
        assert!(newest("23.05.5").is_err() && newest("25.12.0-rc1").is_err());
        for release in ["", "SNAPSHOT", "25.12-SNAPSHOT", "25.12.0-rc2"] {
            let release = release.into();
            let router = Router {
                release,
                ..router()
            };
            assert!(router.check().is_err());
        }
        router().check().unwrap();
    }

    #[test]
    fn asks_for_the_packages_it_has() {
        let index = r#"{"firewall4":"1","libjson-c":"1","nftables-json":"1"}"#;
        let (wanted, missing) = select(&router().packages, &["", index]);
        assert_eq!(wanted, ["firewall4", "libjson-c", "nftables-json"]);
        // Its library goes with it, and the agent comes back by itself.
        assert_eq!(missing, ["my-tool"]);
    }

    #[test]
    fn chooses_the_image() {
        let hash = "ab".repeat(32);
        let image = |kind: &str, filesystem: &str| json!({ "type": kind, "filesystem": filesystem, "name": format!("{kind}.bin"), "sha256": hash, "size": 7 });
        let answer = |images: Vec<Value>| {
            json!({
                "version_number": "25.12.7", "target": "ath79/generic", "bin_dir": hash,
                "images": images,
                "default_packages": ["nftables", "libjson-c", "kmod-ath9k", "-swconfig"],
                "device_packages": ["kmod-usb2"],
            })
        };
        let choose = |answer: &Value, router: &Router| {
            select_image(answer, router, "25.12.7", "https://x").map_err(|e| e.to_string())
        };
        let all = answer(vec![
            image("factory-us", "squashfs"),
            image("kernel", "initramfs"),
            image("sysupgrade", "squashfs"),
        ]);
        let found = choose(&all, &router()).unwrap();
        assert_eq!(found.url, format!("https://x/store/{hash}/sysupgrade.bin"));
        assert_eq!((found.hash.as_str(), found.size), (&*hash, 7));
        assert_eq!(found.without, ["kmod-ath9k", "kmod-usb2"]);

        let pc = |efi| Router {
            profile: profile("x86/64", "qemu standard pc"),
            efi,
            ..router()
        };
        let all = answer(vec![
            image("combined", "squashfs"),
            image("combined-efi", "squashfs"),
        ]);
        assert!(
            choose(&all, &pc(true))
                .unwrap()
                .url
                .ends_with("combined-efi.bin")
        );
        assert!(
            choose(&all, &pc(false))
                .unwrap()
                .url
                .ends_with("combined.bin")
        );
        assert!(choose(&all, &router()).is_err());

        for (key, value) in [
            ("version_number", "25.12.6"),
            ("target", "x86/64"),
            ("bin_dir", "../x"),
        ] {
            let mut other = answer(vec![image("sysupgrade", "squashfs")]);
            choose(&other, &router()).unwrap();
            other[key] = value.into();
            assert!(choose(&other, &router()).is_err(), "{key}");
        }
    }

    #[test]
    fn says_why_there_is_no_image() {
        let log = "x\n  WARNING: Image file /a/b.bin is too big: 16580612 > 16449536\nFailed\n";
        let too_large = "Error: Selected packages exceed device storage";
        let why = refusal(&json!({ "detail": too_large, "stderr": log, "stdout": "" }));
        assert!(why.contains("flash by 129 KB."), "{why}");
        let why = refusal(&json!({ "detail": too_large }));
        assert!(why.contains("flash."), "{why}");
        let conflict = "Impossible package selection: conflicts (a-1, b-1)";
        let why = refusal(&json!({ "detail": format!("Error: {conflict}") }));
        assert!(why.ends_with(conflict), "{why}");
        for unclear in [json!(null), json!({ "detail": [{ "msg": "x" }] })] {
            assert!(refusal(&unclear).ends_with("did not say why"));
        }
    }

    #[test]
    fn only_puts_on_flash_what_brings_it_online() {
        let stock = "P:wpad-basic\nV:1\np:wpad hostapd\n\nP:busybox\nV:1\n\nP:libubox2025\nV:1\ng:openwrt:abiversion=2025\n\n";
        let now = "P:wpad-openssl\nV:1\np:wpad hostapd\nD:libssl\nI:900\n\nP:busybox\nV:1\n\n\
            P:libubox2026\nV:2\ng:openwrt:abiversion=2026\n\nP:kmod-usb-net\nV:1\n\n\
            P:uqmi\nV:1\nF:lib/netifd/proto\nR:qmi.sh\n\nP:libssl\nV:1\nI:4000\n\n\
            P:usb-modeswitch\nV:1\n\nP:vim\nV:1\nD:terminfo\nI:800\n\nP:terminfo\nV:1\nI:30\n\n";
        let packages = installed(now, stock);
        let of = |essential| -> Vec<&str> {
            let some = packages.iter().filter(|p| p.essential == essential);
            some.map(|p| p.name.as_str()).collect()
        };
        assert_eq!(
            of(true),
            [
                "busybox",
                "kmod-usb-net",
                "libubox",
                "uqmi",
                "usb-modeswitch",
                "wpad-openssl"
            ]
        );
        assert_eq!(of(false), ["libssl", "terminfo", "vim"]);
        assert_eq!(packages.iter().map(|p| p.size).sum::<u64>(), 5730);

        let mtd = "dev:    size   erasesize  name\nmtd3: 00fb0000 00010000 \"firmware\"\n";
        assert_eq!(room_in_firmware(mtd, 0xb0000), Some(0xf00000));
        assert_eq!(room_in_firmware("", 1), None);
        // Wi-Fi was added to a PC, whose image has none.
        assert!(installed("P:wpad-openssl\nV:1\np:hostapd\n\n", "P:busybox\nV:1\n\n")[0].essential);
        assert!(is_in_tailnet("100.123.53.148") && is_in_tailnet("[fd7a:115c:a1e0::1]"));
        assert!(!is_in_tailnet("100.1.2.3") && !is_in_tailnet("192.0.2.1"));
    }

    #[test]
    fn knows_the_room_on_flash() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        assert_eq!(room_in_ubi(dir.path(), 1), None);
        write("ubi0/avail_eraseblocks", "5\n");
        // One of the manufacturer stays, and another chip does not count.
        let volumes = [
            ("0_0", "kernel", 40),
            ("0_1", "rootfs", 100),
            ("0_2", "rootfs_data", 200),
        ];
        for (id, name, blocks) in volumes
            .into_iter()
            .chain([("0_3", "art", 9), ("1_0", "rootfs", 9)])
        {
            write(&format!("ubi{id}/name"), &format!("{name}\n"));
            write(&format!("ubi{id}/reserved_ebs"), &format!("{blocks}\n"));
            write(&format!("ubi{id}/usable_eb_size"), "1000\n");
        }
        assert_eq!(room_in_ubi(dir.path(), 25_000), Some(300_000));
        assert_eq!(room_in_ubi(dir.path(), 900_000), Some(0));
        let devices = "/dev/sda1: MOUNT=\"/boot\" TYPE=\"ext4\"\n\
            /dev/sda2: VERSION=\"4.0\" MOUNT=\"/rom\" TYPE=\"squashfs\"\n";
        assert_eq!(root_device(devices), Some("sda2"));
        assert_eq!(root_device(&devices.replace("sda2", "mtdblock5")), None);
    }

    #[test]
    fn waits_for_the_build_service() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let service = Service {
            url: format!("http://{}", listener.local_addr().unwrap()),
            run_dir: dir.path().into(),
        };
        let done = r#"{"status":200,"bin_dir":"ab"}"#;
        let answers = [
            ("202 Accepted", r#"{"status":202}"#),
            ("200 OK", done),
            ("500 Error", r#"{"detail":"Error: Impossible"}"#),
            ("400 Bad Request", r#"{"detail":"Unsupported profile"}"#),
            ("529 Overloaded", "{}"),
        ];
        let server = thread::spawn(move || {
            for (status, body) in answers {
                let (mut tcp, _) = listener.accept().unwrap();
                let mut request = String::new();
                while !request.ends_with(r#"{"version":"25.12.7"}"#) {
                    let mut part = [0; 1024];
                    let size = tcp.read(&mut part).unwrap();
                    assert!(size > 0, "{request}");
                    request.push_str(&String::from_utf8_lossy(&part[..size]));
                }
                assert!(request.starts_with("POST /api/v1/build "));
                assert!(request.contains("Content-Type: application/json\r\n"));
                let size = body.len();
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {size}\r\n");
                write!(tcp, "{head}Connection: close\r\n\r\n{body}").unwrap();
            }
        });
        let ask = || service.post(&json!({ "version": "25.12.7" }));
        assert!(ask().unwrap().is_none());
        assert_eq!(ask().unwrap().unwrap()["bin_dir"], "ab");
        for why in ["image: Impossible", "image: Unsupported profile", "busy"] {
            let error = ask().unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
        }
        server.join().unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_tells_what_is_new() {
        let mut manager =
            Manager::new(String::new(), PathBuf::new(), PathBuf::new(), String::new());
        let (sender, receiver) = channel();
        manager.running = Some(receiver);
        let mut hear = |step| {
            sender.send(News::Step(step)).unwrap();
            manager.tick(true)
        };
        assert!(hear(FirmwareStep::Building));
        assert!(!hear(FirmwareStep::Building));
        assert!(hear(FirmwareStep::Checking));
    }

    #[test]
    fn only_installs_what_an_admin_has_seen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let mut manager = Manager::new(String::new(), path.clone(), path.clone(), String::new());
        manager.begin("25.12.7", "ab");
        assert!(!manager.is_busy() && !manager.status().failure.is_empty());
        manager.image = Some(Image {
            version: "25.12.7".into(),
            hash: "ab".into(),
            ..Default::default()
        });
        manager.begin("25.12.7", "cd");
        assert!(!manager.is_busy());

        manager.asked = Some(Instant::now());
        manager.refuse("no");
        assert!(manager.is_busy(), "it is still being written");
        manager.ready = true;
        manager.refuse("no");
        assert!(!manager.is_busy() && manager.status().failure == "no");

        // As if everything was checked.
        manager.asked = Some(Instant::now());
        manager.ready = true;
        manager.tick(false);
        assert!(!manager.is_installing(), "something else is going on");
        fs::create_dir(path.join("txn")).unwrap();
        manager.tick(true);
        assert!(!manager.is_installing(), "a config is being tested");
        fs::remove_dir(path.join("txn")).unwrap();
        assert!(manager.tick(true) && manager.is_installing());
        assert!(!manager.tick(true));

        manager.asked = Instant::now().checked_sub(ASKED_TIMEOUT * 2);
        assert!(manager.tick(true) && !manager.is_installing() && !manager.is_busy());
    }
}
