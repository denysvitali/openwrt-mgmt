//! Replaces the agent with a newer version, and goes back if that one cannot
//! report to the server.
//!
//! The server only names a version. The router gets it from its own source and
//! refuses older ones, so the server can neither supply code nor bring back old
//! holes. Another process does the work, because the agent gets restarted.
//!
//! The packages are compared with published checksums. These can be signed, which protects
//! against someone who can change releases, but only counts once there are keys in
//! `release-keys.txt`.
//!
//! Both are there from before the installation until the new agent has reported:
//!
//! - `/usr/lib/openwrt-mgmt-old`: links to the files of the old version and to what `apk`
//!   knows about it, which take no space until the new ones are in their place, and
//!   `go-back.sh`. An upgrade of OpenWrt must not keep these. With opkg, it is the package
//!   as `fallback.ipk` in the state directory.
//! - `upgrade-failed` in the state directory: the version, whether it was rolled back, and
//!   the reason.

use crate::agent::VERSION;
use crate::fsops;
use crate::identity::release_field;
use crate::report::read;
use crate::store::is_applying;
use crate::system::{free_storage, has_opkg};
use crate::tailscaled;
use openwrt_mgmt_proto::v1::{UpgradeFailure, UpgradeStep};
use openwrt_mgmt_proto::{STORAGE_FOR_UPDATES, parse_version};
use ring::digest::{Context, SHA256};
use ring::signature::{ED25519, UnparsedPublicKey};
use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

pub const RELEASES: &str = "https://github.com/denysvitali/openwrt-mgmt/releases/download";

/// In memory. Gone after a reboot, like the processes that use it.
pub const DIR: &str = "/tmp/openwrt-mgmt";
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(180);
/// How long to wait for the test of a config. Most take two minutes at most.
const APPLY_TIMEOUT: Duration = Duration::from_secs(600);
/// How long each `UpgradeStep` takes at most, so that a process that died
/// does not keep the router from getting its config.
pub const HOLD_TIMEOUT: Duration = Duration::from_secs(1800);

const PROGRAM: &str = "usr/sbin/openwrt-mgmt-agent";
/// The files of the package.
const FILES: &str = "lib/apk/packages/openwrt-mgmt-agent.list";
/// What `apk` changes when it installs something. It puts new files in their place.
const APK: [&str; 4] = [
    "etc/apk/world",
    "lib/apk/db/installed",
    "lib/apk/db/scripts.tar.gz",
    "lib/apk/db/triggers",
];
const GO_BACK: &str = include_str!("go-back.sh");
/// JFFS2 says that this much is free, and refuses to write anything. Measured were 0.16 MB
/// of 10 MB, and it grows with the size of the flash. If it is more, the update goes back.
const UNUSABLE: u64 = 160 * 1024;

/// Those who may sign releases.
const KEYS: &str = include_str!("release-keys.txt");

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone)]
pub struct Source {
    pub url: String,
    pub state: PathBuf,
    /// `DIR`, except in tests.
    pub run_dir: PathBuf,
    /// `/`, except in tests.
    pub root: PathBuf,
}

/// Something that was published with a version.
pub struct Published {
    url: String,
    hash: String,
}

pub fn temporary(name: &str) -> PathBuf {
    Path::new(DIR).join(name)
}

/// The release that comes before a version such as 1.2.3.4. `None` for releases.
fn release_before(version: &str) -> Option<String> {
    match parse_version(version)? {
        [_, _, _, 0] => None,
        [a, b, c, _] => Some(format!("{a}.{b}.{c}")),
    }
}

/// The directory of a version, and the file in it with the checksums.
fn location(version: &str) -> (String, String) {
    match release_before(version) {
        None => (format!("v{version}"), "SHA256SUMS".into()),
        // What comes between releases shares one.
        Some(_) => ("rolling".into(), format!("SHA256SUMS-{version}")),
    }
}

impl Source {
    fn temporary(&self, name: &str) -> PathBuf {
        self.run_dir.join(name)
    }

    /// Leaves a sign that this version does its job.
    pub fn works(&self) {
        let _ = fs::create_dir_all(&self.run_dir).and_then(|()| fs::write(self.sign(), VERSION));
    }

    /// The version before this one looks for it, so it cannot get another name.
    fn sign(&self) -> PathBuf {
        self.temporary("connected")
    }

    /// How far the other process is.
    pub fn step(&self) -> UpgradeStep {
        let step = fs::read_to_string(self.temporary("step")).unwrap_or_default();
        let step = step.parse().ok().and_then(|n: i32| n.try_into().ok());
        step.unwrap_or_default()
    }

    /// Except for `Installing`, only for show, so it does not matter if this fails.
    pub fn set_step(&self, step: UpgradeStep) {
        let _ = match step {
            UpgradeStep::Unspecified => fs::remove_file(self.temporary("step")),
            _ => fs::write(self.temporary("step"), (step as i32).to_string()),
        };
    }

    fn failure_file(&self) -> PathBuf {
        self.state.join("upgrade-failed")
    }

    fn fallback(&self) -> PathBuf {
        self.state.join(format!("fallback.{}", extension()))
    }

    fn old(&self) -> PathBuf {
        self.root.join("usr/lib/openwrt-mgmt-old")
    }

    /// Whether the new version still has to prove that it works.
    fn is_open(&self) -> bool {
        self.fallback().exists() || self.old().exists()
    }

    /// What the old version takes on flash until the new one has proved that it works.
    pub fn fallback_size(&self) -> u64 {
        match self.old().exists() {
            true => STORAGE_FOR_UPDATES - UNUSABLE,
            false => fs::metadata(self.fallback()).map_or(0, |m| m.len()),
        }
    }

    pub fn failure(&self) -> Option<UpgradeFailure> {
        // Not decided yet.
        if self.is_open() {
            return None;
        }
        let text = fs::read_to_string(self.failure_file()).ok()?;
        let mut lines = text.splitn(3, '\n');
        Some(UpgradeFailure {
            version: lines.next()?.into(),
            rolled_back: lines.next()? == "1",
            reason: lines.next()?.trim().into(),
        })
    }

    fn write_failure(&self, version: &str, rolled_back: bool, reason: &str) -> Result<()> {
        let text = format!("{version}\n{}\n{reason}", u8::from(rolled_back));
        let tmp = self.state.join("upgrade-failed.tmp");
        fsops::write(&tmp, text.as_bytes())?;
        Ok(fsops::rename(&tmp, &self.failure_file())?)
    }

    pub fn cannot_start(&self, version: &str, reason: &str) {
        if let Err(e) = self.write_failure(version, false, reason) {
            eprintln!("cannot record that: {e}");
        }
    }

    /// Runs `run` as a service of its own, from a copy of this program.
    pub fn start(&self, version: &str) -> Result<()> {
        if parse_version(version) <= parse_version(VERSION) {
            return Err(format!("{version} is not newer than {VERSION}").into());
        }
        let state = self.state.to_str().ok_or("bad state directory")?;
        let run_dir = self.run_dir.to_str().ok_or("bad directory")?;
        if [&self.url, state, run_dir]
            .iter()
            .any(|v| v.contains(['"', '\\']))
        {
            return Err("quotes in the release URL or a directory".into());
        }
        fs::create_dir_all(&self.run_dir)?;
        let program = self.temporary("upgrade");
        // Not in place: it is busy if an upgrade is running already.
        let tmp = self.temporary("upgrade.tmp");
        fs::copy("/proc/self/exe", &tmp)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700))?;
        fs::rename(&tmp, &program)?;
        let service = format!(
            r#"{{"name":"openwrt-mgmt-upgrade","instances":{{"upgrade":{{"stderr":true,"command":["{}","upgrade","--version","{version}","--releases","{}","--state-dir","{state}","--run-dir","{run_dir}"]}}}}}}"#,
            program.display(),
            self.url,
        );
        run(
            Command::new("ubus").args(["call", "service", "add", &service]),
            INSTALL_TIMEOUT,
        )
    }

    pub fn run(&self, version: &str) -> Result<()> {
        if parse_version(version) <= parse_version(VERSION) {
            return Err(format!("{version} is not newer than {VERSION}").into());
        }
        let result = self.replace(version);
        self.set_step(UpgradeStep::Unspecified);
        // The copy that `start` made of this program takes memory.
        let _ = fs::remove_file(self.temporary("upgrade"));
        result
    }

    fn replace(&self, version: &str) -> Result<()> {
        fsops::remove_file(&self.failure_file())?;
        let prepared = self.prepare(version).and_then(|(new, old)| {
            // The agent begins no other revision from here on.
            self.set_step(UpgradeStep::Installing);
            let ready = self.wait_for_config(APPLY_TIMEOUT);
            if let (Err(_), Some(old)) = (&ready, &old) {
                let _ = fs::remove_file(old);
            }
            ready.map(|()| (new, old))
        });
        let (new, old) = match prepared {
            Ok(packages) => packages,
            Err(e) => {
                let _ = fs::remove_file(self.temporary(&format!("new.{}", extension())));
                eprintln!("cannot upgrade to {version}: {e}");
                return self.write_failure(version, false, &e.to_string());
            }
        };
        // What holds if the power is cut from here on.
        self.write_failure(version, false, "it was interrupted")?;
        let kept = match &old {
            Some(old) => fsops::rename(old, &self.fallback()),
            None => self.keep_old(),
        };
        if let Err(e) = kept {
            let _ = fs::remove_file(&new);
            let _ = fs::remove_dir_all(self.old());
            return self.write_failure(version, false, &format!("cannot keep the old one: {e}"));
        }

        let result = self.install(&new, version);
        let _ = fs::remove_file(&new);
        if let Err(e) = result {
            eprintln!("going back from {version}: {e}");
            if old.is_none() {
                // First, as the flash may be too full to write anything.
                let gone_back = self.go_back();
                let written = self.write_failure(version, true, &e.to_string());
                let mut restart = Command::new("/etc/init.d/openwrt-mgmt");
                run(restart.arg("restart"), INSTALL_TIMEOUT)?;
                return gone_back.and(written);
            }
            self.write_failure(version, true, &e.to_string())?;
            install(&self.fallback())?;
            return Ok(fsops::remove_file(&self.fallback())?);
        }
        flush_all();
        // In this order, or losing power in between would look like a failure
        // that did not happen.
        fsops::remove_file(&self.failure_file())?;
        self.settle()?;
        eprintln!("upgraded to {version}");
        Ok(())
    }

    /// Keeps the files of this version, and what `apk` knows about it.
    fn keep_old(&self) -> io::Result<()> {
        let (old, new) = (self.old(), self.old().with_extension("new"));
        fsops::remove_dir_all(&new)?;
        fsops::remove_dir_all(&old)?;
        let files = fs::read_to_string(self.root.join(FILES))?;
        let files = files.lines().map(|f| f.trim_start_matches('/'));
        let files = files.filter(|f| !f.is_empty() && !f.starts_with("etc/config/"));
        let all = (files.chain([FILES, PROGRAM]).map(|f| ("files", f)))
            .chain(APK.map(|f| ("apk", f)))
            .collect::<BTreeSet<_>>();
        let (upper, rom) = (self.root.join("overlay/upper"), self.root.join("rom"));
        let mut in_rom = String::new();
        for (dir, name) in all {
            let from = self.root.join(name);
            if !from.exists() {
                continue;
            }
            // A link would copy it to the flash.
            if upper.is_dir() && !upper.join(name).exists() && rom.join(name).exists() {
                in_rom += &format!("{dir}/{name}\n");
                continue;
            }
            let to = new.join(dir).join(name);
            fs::create_dir_all(to.parent().unwrap_or(&new))?;
            fs::hard_link(&from, &to)?;
        }
        for dir in ["files", "apk"] {
            fs::create_dir_all(new.join(dir))?;
        }
        fsops::write(&new.join("rom"), in_rom.as_bytes())?;
        fsops::write(&new.join("go-back"), GO_BACK.as_bytes())?;
        fs::set_permissions(new.join("go-back"), fs::Permissions::from_mode(0o700))?;
        flush_all();
        // The boot script looks for it.
        fsops::rename(&new, &old)
    }

    /// Says that what `apk` knows from now on is only about the new version.
    fn note_installed(&self) {
        let known = File::open(self.root.join(APK[1]));
        let sum = known.and_then(|f| Command::new("md5sum").stdin(f).output());
        if let Ok(sum) = sum {
            let _ = fsops::write(&self.old().join("after"), &sum.stdout);
        }
    }

    fn go_back(&self) -> Result<()> {
        let mut script = Command::new("sh");
        script.arg(self.old().join("go-back"));
        if self.root != Path::new("/") {
            script.env("ROOT", &self.root);
        }
        run(&mut script, INSTALL_TIMEOUT)
    }

    /// For the agent, if the process that did this died.
    pub fn settle_if_works(&self) -> io::Result<()> {
        let works = fs::read_to_string(self.sign()).is_ok_and(|v| v == VERSION);
        // Another one may be installed already, which did not start yet.
        let is_installed = fs::read_link("/proc/self/exe")? == self.root.join(PROGRAM);
        match works && is_installed {
            true => self.settle(),
            false => Ok(()),
        }
    }

    /// The new version works, so the old one can go.
    pub fn settle(&self) -> io::Result<()> {
        let gone = self.old().with_extension("gone");
        if self.old().exists() {
            // At once: with a part of it, the boot script could not go back.
            fsops::remove_dir_all(&gone)?;
            fsops::rename(&self.old(), &gone)?;
        }
        fsops::remove_dir_all(&gone)?;
        fsops::remove_file(&self.fallback())
    }

    /// Installing restarts the agent, which would revert it.
    fn wait_for_config(&self, timeout: Duration) -> Result<()> {
        if self.step() != UpgradeStep::Installing {
            return Err("no memory is free".into());
        }
        let deadline = Instant::now() + timeout;
        while is_applying(&self.state) {
            if Instant::now() > deadline {
                return Err("a config is being applied".into());
            }
            sleep(Duration::from_secs(1));
        }
        Ok(())
    }

    /// Gets the new package. With opkg, also the old one, which ends up on flash.
    fn prepare(&self, version: &str) -> Result<(PathBuf, Option<PathBuf>)> {
        fs::create_dir_all(&self.run_dir)?;
        let (arch, kind) = (package_arch()?, extension());
        let package = |version: &str| format!("openwrt-mgmt-agent-{version}-r1-{arch}.{kind}");
        let (old, new) = (
            self.temporary("old"),
            self.temporary(&format!("new.{kind}")),
        );
        if !has_opkg() {
            // The new program is about as large, and compressed to a bit less than half of it.
            let program = fs::metadata(self.root.join(PROGRAM)).map_or(0, |m| m.len());
            enough_flash(program / 2 + UNUSABLE, free_storage())?;
            self.set_step(UpgradeStep::Downloading);
            self.find(version, &package(version))?.download(&new)?;
            let needed = needed(fs::metadata(&new)?.len());
            return match enough_flash(needed, free_storage()) {
                Ok(()) => Ok((new, None)),
                Err(e) => Err(e.into()),
            };
        }
        self.set_step(UpgradeStep::SavingCurrent);
        self.find_own(package)?.download(&old)?;
        self.set_step(UpgradeStep::Downloading);
        self.find(version, &package(version))?.download(&new)?;
        let kept = self.state.join("fallback.tmp");
        let content = fs::read(&old)?;
        let _ = fs::remove_file(&old);
        if let Err(e) = fsops::write(&kept, &content) {
            let _ = fs::remove_file(&kept);
            return Err(format!("no space to keep the old version: {e}").into());
        }
        // Installed, it takes even more than its package, as flash is compressed in small parts.
        if let Err(e) = enough_flash(fs::metadata(&new)?.len() * 5 / 4, free_storage()) {
            let _ = fs::remove_file(&kept);
            return Err(e.into());
        }
        Ok((new, Some(kept)))
    }

    /// Finds what was published with this agent. Only releases are kept forever, so
    /// the last one has to do for what came between them.
    pub fn find_own(&self, name: impl Fn(&str) -> String) -> Result<Published> {
        self.find(VERSION, &name(VERSION)).or_else(|e| {
            let release = release_before(VERSION).ok_or(e)?;
            self.find(&release, &name(&release))
        })
    }

    fn find(&self, version: &str, name: &str) -> Result<Published> {
        let (dir, sums) = location(version);
        // More than one process may look for something.
        let list = self.temporary(&format!("{sums}-{}", std::process::id()));
        fetch(&format!("{}/{dir}/{sums}", self.url), &list)?;
        let text = fs::read_to_string(&list)?;
        let _ = fs::remove_file(&list);
        let keys = parse_keys(KEYS);
        if !keys.is_empty() {
            fetch(&format!("{}/{dir}/{sums}.sig", self.url), &list)?;
            let signature = fs::read_to_string(&list)?;
            let _ = fs::remove_file(&list);
            verify(version, &text, &signature, &keys)?;
        }
        let (hash, _) = text
            .lines()
            .find_map(|l| l.split_once("  ").filter(|(_, file)| *file == name))
            .ok_or_else(|| format!("there is no {name}"))?;
        Ok(Published {
            url: format!("{}/{dir}/{name}", self.url),
            hash: hash.into(),
        })
    }

    /// Installs the new agent and waits until it does its job.
    fn install(&self, package: &Path, version: &str) -> Result<()> {
        let _ = fs::remove_file(self.sign());
        install(package)?;
        if !has_opkg() {
            self.note_installed();
        }
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        while Instant::now() < deadline {
            // The old agent may leave one more sign while it is replaced.
            if fs::read_to_string(self.sign()).is_ok_and(|v| v == version) {
                return Ok(());
            }
            sleep(Duration::from_secs(1));
        }
        Err("the new agent did not report to the server".into())
    }
}

impl Published {
    pub fn new(url: String, hash: String) -> Self {
        Self { url, hash }
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn download(&self, to: &Path) -> Result<()> {
        fetch(&self.url, to)?;
        self.check(to)
    }

    /// Whether this is what was published. It is gone if not.
    pub fn check(&self, to: &Path) -> Result<()> {
        if hash_of(to)? != self.hash {
            let _ = fs::remove_file(to);
            return Err(format!("{} arrived damaged", self.url).into());
        }
        Ok(())
    }
}

/// `apk` leaves this to the kernel.
fn flush_all() {
    let _ = Command::new("sync").status();
}

/// What has to be free to install a package. Measured on JFFS2, one of 1.11 MB took 1.25 MB
/// with what `apk` knows, as flash is compressed in small parts.
fn needed(package: u64) -> u64 {
    package * 6 / 5 + UNUSABLE
}

fn enough_flash(needed: u64, free: u64) -> std::result::Result<(), String> {
    if free >= needed {
        return Ok(());
    }
    // Rounded so that it is clear why. Without floats, which would take 20 KB here.
    let mb = |hundredths: u64| format!("{}.{:02} MB", hundredths / 100, hundredths % 100);
    let tailscale = match tailscaled::stored() {
        0 => String::new(),
        size => format!(", or turn off Tailscale, which takes {}", mb(size / 10_000)),
    };
    Err(format!(
        "not enough flash is free: it has {}, and this needs {}. Remove packages \
         that the router does not need{tailscale}",
        mb(free / 10_000),
        mb(needed.div_ceil(10_000)),
    ))
}

/// The lines without comments. One that is no key fits no signature.
fn parse_keys(text: &str) -> Vec<&str> {
    let lines = text.lines().map(str::trim);
    lines
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim().as_bytes().chunks(2);
    digits
        .map(|pair| {
            let pair = std::str::from_utf8(pair).ok().filter(|p| p.len() == 2)?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect()
}

/// Whether one of the keys has signed the checksums of this version, as `mise-tasks/sign`
/// does.
fn verify(version: &str, sums: &str, signature: &str, keys: &[&str]) -> Result<()> {
    let signature = from_hex(signature).unwrap_or_default();
    let parts = [
        b"openwrt-mgmt release v1",
        version.as_bytes(),
        sums.as_bytes(),
    ];
    let message = parts.join(&0);
    let fits = |key: &&str| {
        from_hex(key).is_some_and(|key| {
            let key = UnparsedPublicKey::new(&ED25519, key);
            key.verify(&message, &signature).is_ok()
        })
    };
    match keys.iter().any(fits) {
        true => Ok(()),
        false => Err(format!("nobody we trust has signed {version}").into()),
    }
}

/// In parts, as it may be too much to have in memory twice.
pub fn hash_of(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut context = Context::new(&SHA256);
    let mut buffer = [0; 8192];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            size => context.update(&buffer[..size]),
        }
    }
    let hash = context.finish();
    Ok(hash.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

fn fetch(url: &str, to: &Path) -> Result<()> {
    // The wget of 2023 on routers of GL.iNet does not get through to GitHub, their curl does.
    let has_curl = has_opkg() && Path::new("/usr/bin/curl").exists();
    let mut command = Command::new(if has_curl { "curl" } else { "wget" });
    match has_curl {
        true => command.args(["-fsSL", "-o"]),
        false => command.args(["-q", "-O"]),
    };
    run(command.arg(to).arg(url), DOWNLOAD_TIMEOUT).map_err(|e| {
        let _ = fs::remove_file(to);
        format!("cannot download {url}: {e}").into()
    })
}

fn extension() -> &'static str {
    if has_opkg() { "ipk" } else { "apk" }
}

/// What OpenWrt calls the processor. Packages are only for one of these.
fn package_arch() -> Result<String> {
    if has_opkg() {
        return Ok(release_field(&read("/etc/openwrt_release"), "DISTRIB_ARCH"));
    }
    let arch = fs::read_to_string("/etc/apk/arch")?;
    Ok(arch.lines().next().unwrap_or_default().trim().into())
}

/// The package's own script restarts the agent. The checksum was compared, so
/// the missing signature does not matter.
fn install(package: &Path) -> Result<()> {
    let mut command = match has_opkg() {
        true => Command::new("opkg"),
        false => Command::new("apk"),
    };
    match has_opkg() {
        // Also for going back, even to a version that was only installed in part.
        true => command.args(["install", "--force-downgrade", "--force-reinstall"]),
        false => command.args(["add", "--allow-untrusted", "--no-network"]),
    };
    run(command.arg(package), INSTALL_TIMEOUT)
        .map_err(|e| format!("cannot install the package: {e}").into())
}

pub fn run(command: &mut Command, timeout: Duration) -> Result<()> {
    run_while(command, timeout, &|| Ok(()))
}

/// Ends the command once `go_on` says why.
pub fn run_while(
    command: &mut Command,
    timeout: Duration,
    go_on: &dyn Fn() -> std::result::Result<(), String>,
) -> Result<()> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(status.to_string().into()),
            None => {
                let problem = match Instant::now() > deadline {
                    true => Err("timed out".into()),
                    false => go_on(),
                };
                if let Err(e) = problem {
                    child.kill()?;
                    child.wait()?;
                    return Err(e.into());
                }
                sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_failures_only_once_decided() {
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            url: String::new(),
            state: dir.path().into(),
            run_dir: dir.path().into(),
            root: dir.path().into(),
        };
        assert_eq!(source.failure(), None);
        source.write_failure("9.0.0", true, "no luck").unwrap();
        let failure = UpgradeFailure {
            version: "9.0.0".into(),
            reason: "no luck".into(),
            rolled_back: true,
        };
        assert_eq!(source.failure(), Some(failure));
        fs::write(source.fallback(), "").unwrap();
        assert_eq!(source.failure(), None);
    }

    #[test]
    fn waits_for_a_config() {
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            url: String::new(),
            state: dir.path().into(),
            run_dir: dir.path().into(),
            root: dir.path().into(),
        };
        let wait = |seconds| source.wait_for_config(Duration::from_secs(seconds));
        assert!(wait(0).is_err(), "the agent does not know");
        source.set_step(UpgradeStep::Installing);
        wait(0).unwrap();
        for name in ["txn.new", "txn"] {
            let txn = dir.path().join(name);
            fs::create_dir(&txn).unwrap();
            assert!(wait(0).is_err());
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    sleep(Duration::from_millis(200));
                    fs::remove_dir(&txn).unwrap();
                });
                wait(20).unwrap();
            });
        }
    }

    #[test]
    fn only_goes_forward() {
        let source = Source {
            url: String::new(),
            state: "/nonexistent".into(),
            run_dir: "/nonexistent".into(),
            root: "/nonexistent".into(),
        };
        for version in [
            "0.0.1",
            VERSION,
            "",
            "9.0",
            "9.0.0/../x",
            "+9.0.0",
            "9.0.0.1.1",
        ] {
            assert!(source.start(version).is_err(), "{version}");
            assert!(source.run(version).is_err(), "{version}");
        }
        for (old, new) in [
            ("1.2.3", "1.2.3.1"),
            ("1.2.3.9", "1.2.3.10"),
            ("1.2.3.10", "1.2.4"),
        ] {
            assert!(parse_version(old) < parse_version(new), "{old} {new}");
        }
    }

    #[test]
    fn the_keys_are_keys() {
        for key in parse_keys(KEYS) {
            assert_eq!(from_hex(key).map(|k| k.len()), Some(32), "{key}");
            assert!(key.bytes().all(|b| !b.is_ascii_uppercase()), "{key}");
        }
    }

    /// With what the workflows use, or routers would refuse everything one day.
    #[test]
    fn takes_what_the_script_signs() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let script = |name: &str| {
            let tasks = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mise-tasks");
            Command::new(tasks.join(name))
        };
        let made = script("signing-key").arg(path("key")).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        let key = String::from_utf8(made.stdout).unwrap();
        let sums = "ab  openwrt-mgmt-agent-1.2.3-r1-x86_64.apk\n";
        fs::write(path("sums"), sums).unwrap();
        let sign = |key: &str| {
            let mut sign = script("sign");
            sign.arg("1.2.3").arg(path("sums")).env("SIGNING_KEY", key);
            sign.output().unwrap().status.success()
        };
        if !parse_keys(KEYS).is_empty() {
            // It would sign with no key that routers do not know.
            assert!(!sign("") && !sign(&fs::read_to_string(path("key")).unwrap()));
            return;
        }
        assert!(sign("") && !path("sums.sig").exists());
        assert!(!sign("nonsense") && !path("sums.sig").exists());
        assert!(sign(&fs::read_to_string(path("key")).unwrap()));

        let signature = fs::read_to_string(path("sums.sig")).unwrap();
        let other = "00".repeat(32);
        let keys = [other.as_str(), key.trim()];
        let is_good = |version, sums: &str, signature: &str, keys: &[&str]| {
            verify(version, sums, signature, keys).is_ok()
        };
        assert!(is_good("1.2.3", sums, &signature, &keys));
        assert!(!is_good("1.2.4", sums, &signature, &keys));
        assert!(!is_good(
            "1.2.3",
            &sums.replace("ab", "ac"),
            &signature,
            &keys
        ));
        assert!(!is_good("1.2.3", sums, &signature, &keys[..1]));
        assert!(!is_good("1.2.3", sums, &signature[2..], &keys));
        assert!(!is_good("1.2.3", sums, "", &keys));
        assert!(!is_good("1.2.3", sums, "é", &["é"]));
    }

    #[test]
    fn knows_where_versions_are() {
        let expected = ("v1.2.3".into(), "SHA256SUMS".into());
        assert_eq!(location("1.2.3"), expected);
        let expected = ("rolling".into(), "SHA256SUMS-1.2.3.4".into());
        assert_eq!(location("1.2.3.4"), expected);
        assert_eq!(release_before("1.2.3.4").unwrap(), "1.2.3");
        assert_eq!(release_before("1.2.3"), None);
    }

    const NEW_ONLY: &str = "usr/share/openwrt-mgmt/new";

    fn put(root: &Path, name: &str, content: &str) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // As `apk` does it, which leaves links to the old one alone.
        let tmp = root.join("put");
        fs::write(&tmp, content).unwrap();
        fs::rename(&tmp, &path).unwrap();
    }

    /// A router with the old version, and how to install the new one.
    fn router(in_rom: bool) -> (tempfile::TempDir, Source) {
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            url: String::new(),
            state: dir.path().into(),
            run_dir: dir.path().into(),
            root: dir.path().into(),
        };
        for name in [PROGRAM, "etc/init.d/openwrt-mgmt"].iter().chain(&APK[..3]) {
            put(dir.path(), name, "old");
            if in_rom {
                put(&dir.path().join("rom"), name, "old");
            }
        }
        let list = format!("/{PROGRAM}\n/etc/init.d/openwrt-mgmt\n/etc/config/openwrt-mgmt\n");
        put(dir.path(), FILES, &list);
        put(dir.path(), "etc/config/openwrt-mgmt", "settings");
        if in_rom {
            fs::create_dir_all(dir.path().join("overlay/upper")).unwrap();
        }
        (dir, source)
    }

    fn install_new(root: &Path) {
        for name in [PROGRAM, "etc/init.d/openwrt-mgmt", NEW_ONLY]
            .iter()
            .chain(&APK)
        {
            put(root, name, "new");
        }
        let list = format!("/{PROGRAM}\n/{NEW_ONLY}\n/etc/config/openwrt-mgmt\n");
        put(root, FILES, &list);
    }

    fn assert_old(root: &Path) {
        let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
        for name in [PROGRAM, "etc/init.d/openwrt-mgmt"].iter().chain(&APK[..3]) {
            assert_eq!(read(name), "old", "{name}");
        }
        assert!(read(FILES).contains("/etc/init.d/openwrt-mgmt"));
        assert_eq!(read("etc/config/openwrt-mgmt"), "settings");
        assert!(!root.join(NEW_ONLY).exists());
        for entry in fs::read_dir(root.join("usr/sbin")).unwrap() {
            assert_eq!(entry.unwrap().file_name(), "openwrt-mgmt-agent");
        }
        assert_eq!(fs::read_dir(root.join("usr/lib")).unwrap().count(), 0);
    }

    #[test]
    fn goes_back_wherever_the_power_is_cut() {
        for in_rom in [false, true] {
            let mut cuts = 0;
            loop {
                let (dir, source) = router(in_rom);
                source.keep_old().unwrap();
                let kept = source.old().join("files").join(PROGRAM);
                assert_eq!(kept.exists(), !in_rom);
                install_new(dir.path());
                put(dir.path(), "usr/sbin/.apk.1234", "half");
                source.note_installed();
                // Commands that change nothing any more after a few.
                let bin = tempfile::tempdir().unwrap();
                let count = bin.path().join("count");
                for name in ["rm", "ln", "mv", "cp", "mkdir"] {
                    let script = format!(
                        "#!/bin/sh\necho >>{0}\n[ $(wc -l <{0}) -le {cuts} ] || exit 1\n\
                         PATH=/usr/bin:/bin exec {name} \"$@\"\n",
                        count.display()
                    );
                    let path = bin.path().join(name);
                    fs::write(&path, script).unwrap();
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                }
                let path = format!("{}:/usr/bin:/bin", bin.path().display());
                let mut script = Command::new("sh");
                script.arg(source.old().join("go-back"));
                script.env("ROOT", dir.path()).env("PATH", path);
                let _ = script.stderr(Stdio::null()).status().unwrap();
                let was_cut = fs::read_to_string(&count).unwrap().len() > cuts;
                // The next boot.
                if source.old().exists() {
                    source.go_back().unwrap();
                }
                let _ = fs::remove_dir_all(source.old().with_extension("gone"));
                assert_old(dir.path());
                if !was_cut {
                    break;
                }
                cuts += 1;
            }
            assert!(cuts > 10, "{cuts}");
        }
    }

    #[test]
    fn keeps_all_of_the_old_version_or_nothing() {
        for cuts in 0.. {
            let (dir, source) = router(false);
            fsops::crash_after(Some(cuts));
            let kept = source.keep_old();
            fsops::crash_after(None);
            if source.old().exists() {
                install_new(dir.path());
                source.go_back().unwrap();
                assert_old(dir.path());
            }
            if kept.is_ok() {
                break;
            }
        }
    }

    #[test]
    fn keeps_what_apk_installed_since() {
        let (dir, source) = router(false);
        source.keep_old().unwrap();
        install_new(dir.path());
        source.note_installed();
        put(dir.path(), APK[1], "and tcpdump");
        source.go_back().unwrap();
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(
            (read(PROGRAM), read(APK[1])),
            ("old".into(), "and tcpdump".into())
        );
    }

    #[test]
    fn says_what_is_missing() {
        let package = 1_092_032;
        assert!(needed(package) <= STORAGE_FOR_UPDATES);
        assert_eq!(enough_flash(needed(package), needed(package)), Ok(()));
        let error = enough_flash(needed(package), 1_200_000).unwrap_err();
        assert!(
            error.contains("it has 1.20 MB, and this needs 1.48 MB"),
            "{error}"
        );
    }
}
