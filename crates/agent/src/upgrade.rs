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
//! In the state directory, both are there from before the installation until the
//! new agent has reported:
//!
//! - `fallback.apk`: the old version, or `fallback.ipk` with opkg. The boot script installs it.
//! - `upgrade-failed`: the version, whether it was rolled back, and the reason.

use crate::agent::VERSION;
use crate::fsops;
use crate::identity::release_field;
use crate::report::read;
use crate::store::is_applying;
use crate::system::{free_storage, has_opkg};
use openwrt_mgmt_proto::parse_version;
use openwrt_mgmt_proto::v1::{UpgradeFailure, UpgradeStep};
use ring::digest::{Context, SHA256};
use ring::signature::{ED25519, UnparsedPublicKey};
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

/// Those who may sign releases.
const KEYS: &str = include_str!("release-keys.txt");

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone)]
pub struct Source {
    pub url: String,
    pub state: PathBuf,
    /// `DIR`, except in tests.
    pub run_dir: PathBuf,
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

    /// What the old version takes on flash until the new one has proved that it works.
    pub fn fallback_size(&self) -> u64 {
        fs::metadata(self.fallback()).map_or(0, |m| m.len())
    }

    pub fn failure(&self) -> Option<UpgradeFailure> {
        // Not decided yet.
        if self.fallback().exists() {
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
            if ready.is_err() {
                let _ = fs::remove_file(&old);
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
        fsops::rename(&old, &self.fallback())?;

        let result = self.install(&new, version);
        let _ = fs::remove_file(&new);
        if let Err(e) = result {
            eprintln!("going back from {version}: {e}");
            self.write_failure(version, true, &e.to_string())?;
            install(&self.fallback())?;
            return Ok(fsops::remove_file(&self.fallback())?);
        }
        // In this order, or losing power in between would look like a failure
        // that did not happen.
        fsops::remove_file(&self.failure_file())?;
        fsops::remove_file(&self.fallback())?;
        eprintln!("upgraded to {version}");
        Ok(())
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

    /// Gets both packages. The old one ends up on flash.
    fn prepare(&self, version: &str) -> Result<(PathBuf, PathBuf)> {
        fs::create_dir_all(&self.run_dir)?;
        let (arch, kind) = (package_arch()?, extension());
        let package = |version: &str| format!("openwrt-mgmt-agent-{version}-r1-{arch}.{kind}");
        let (old, new) = (
            self.temporary("old"),
            self.temporary(&format!("new.{kind}")),
        );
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
        if free_storage() < fs::metadata(&new)?.len() * 5 / 4 {
            let _ = fs::remove_file(&kept);
            return Err("not enough flash is free for the new version".into());
        }
        Ok((new, kept))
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
}
