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
use crate::identity::release_field;
use crate::report::read;
use crate::store::is_applying;
use crate::system::{free_memory, text, ubus};
use crate::upgrade::{Published, run, run_while};
use openwrt_mgmt_proto::parse_version;
use openwrt_mgmt_proto::v1::{FirmwareStatus, FirmwareStep};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, File};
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
}

enum News {
    Step(FirmwareStep),
    /// There is nothing newer.
    Newest,
    Built(Box<Image>),
    Checked,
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
}

impl Manager {
    pub fn new(builds: String, state: PathBuf, run_dir: PathBuf) -> Self {
        let manager = Self {
            builds,
            state,
            run_dir,
            status: FirmwareStatus::default(),
            image: None,
            running: None,
            asked: None,
            ready: false,
        };
        // Of an agent that was restarted meanwhile.
        let _ = fs::remove_file(manager.image_file());
        manager
    }

    pub fn status(&self) -> FirmwareStatus {
        self.status.clone()
    }

    /// Whether an upgrade was asked for and is not over.
    pub fn is_busy(&self) -> bool {
        self.asked.is_some()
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
        let service = self.service();
        self.start(move |news| service.build(news));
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
                        ..Default::default()
                    };
                    self.image = Some(*image);
                    self.running = None;
                }
                News::Checked => {
                    self.ready = true;
                    self.running = None;
                }
                News::Failed(why) => self.fail(why),
            }
        }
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

    /// The last step can begin once the server knows about it.
    pub fn is_installing(&self) -> bool {
        self.status.step() == FirmwareStep::Installing
    }

    /// Writes the new system, which ends this process. Nothing else happens
    /// meanwhile, so no config can be on trial. Only returns if it did not work.
    pub fn install(&mut self) {
        let mut command = Command::new("sysupgrade");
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
        self.fail(failure);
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
        if !self.is_busy() || self.ready {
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

    fn build(&self, news: &Sender<News>) -> Result<News> {
        fs::create_dir_all(&self.run_dir)?;
        let router = Router::read();
        router.check()?;
        if has_extroot(&crate::report::run("uci", &["-q", "show", "fstab"])) {
            return Err("This router keeps its programs on a disk (extroot). They are for the \
                old system, so it might not come back from an upgrade. Do it by hand, next to the router"
                .into());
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
            packages: installed(&read("/lib/apk/db/installed")),
        }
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

/// Whether a disk takes the place of the flash. An upgrade only replaces what is on flash.
fn has_extroot(fstab: &str) -> bool {
    let is_root = |line: &str| {
        let (option, value) = line.split_once('=')?;
        let section = option.strip_suffix(".target")?;
        let is_root = ["/", "/overlay"].contains(&value.trim_matches('\''));
        let is_off = fstab.lines().any(|l| l == format!("{section}.enabled='0'"));
        Some(is_root && !is_off)
    };
    fstab.lines().any(|line| is_root(line) == Some(true))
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

/// Reads what `apk` knows: entries of lines such as `P:name`, separated by empty ones.
fn installed(database: &str) -> Vec<Installed> {
    let mut needed = BTreeSet::new();
    let mut found = Vec::new();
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
        let version = field("g:").find_map(|t| t.strip_prefix("openwrt:abiversion="));
        found.push(Installed {
            name: version
                .map_or(name, |v| name.strip_suffix(v).unwrap_or(name))
                .into(),
            provides,
            needed: false,
        });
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
            packages: installed(DATABASE),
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
    fn notices_a_disk_in_place_of_the_flash() {
        let mount = |target: &str, enabled: &str| {
            let name = "fstab.@mount[0]";
            format!("{name}=mount\n{name}.target='{target}'\n{name}.enabled='{enabled}'\n")
        };
        assert!(has_extroot(&mount("/overlay", "1")) && has_extroot(&mount("/", "1")));
        assert!(!has_extroot(&mount("/overlay", "0")) && !has_extroot(&mount("/mnt/sda1", "1")));
        assert!(!has_extroot(""));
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
        let mut manager = Manager::new(String::new(), PathBuf::new(), PathBuf::new());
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
        let mut manager = Manager::new(String::new(), path.clone(), path.clone());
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
