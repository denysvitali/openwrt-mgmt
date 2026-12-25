//! Upgrades of OpenWrt on routers that keep their programs on a disk instead of the
//! flash ("extroot").
//!
//! An upgrade only replaces what is on flash. The disk would then put the programs and
//! drivers of the old system over the new one, and nothing keeps the router from
//! starting like that. So this happens instead, and until its last step, the router can
//! do without the disk:
//!
//! 1. The image only gets what the router needs to go online. The disk is turned off in the
//!    config that the new system gets, which starts from flash.
//! 2. Once it has reached the server, what was on the disk is set aside there, and the
//!    new system is copied to it. The disk is turned on again, and the router restarts.
//! 3. The other packages are installed again.
//!
//! If the new system does not reach the server, the disk is turned on again as it was, once.
//! The old programs then run on the new system, which works within a release line.
//!
//! What is left to do is in the state directory, which moves along.

use crate::dns;
use crate::fsops;
use crate::identity::release_field;
use crate::report::{read, run};
use crate::tailscale::{COMMAND_TIMEOUT, execute};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Large packages on slow disks take a while.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(1800);
const COPY_TIMEOUT: Duration = Duration::from_secs(300);
const FILE: &str = "extroot";
/// Followed by the version that was there. Only the last one is kept.
const SET_ASIDE: &str = "openwrt-mgmt-before-";
/// Where packages come from.
const PACKAGES: &str = "downloads.openwrt.org";
const GONE: &str = "The disk that this router keeps its programs on (extroot) is not there";

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// The new system runs from flash.
    Move,
    /// It runs from the disk.
    Install,
}

struct Plan {
    /// Whether what is set aside on the disk is from this upgrade.
    begun: bool,
    /// Whether the disk has the new system.
    moved: bool,
    /// Whether the old one on the disk got another chance, as the new one was cut off.
    returned: bool,
    /// The version before the upgrade, for the name of what is set aside.
    from: String,
    /// The disk in the config `fstab`.
    section: String,
    packages: Vec<String>,
}

impl Plan {
    fn read(state: &Path) -> Option<Self> {
        let text = fs::read_to_string(state.join(FILE)).ok()?;
        let plan: Value = serde_json::from_str(&text).ok()?;
        let text = |key: &str| plan[key].as_str().map(String::from);
        let packages = plan["packages"].as_array()?.iter();
        Some(Self {
            begun: plan["begun"] == true,
            moved: plan["moved"] == true,
            returned: plan["returned"] == true,
            from: text("from")?,
            section: text("section")?,
            packages: packages.filter_map(|p| Some(p.as_str()?.into())).collect(),
        })
    }

    fn write(&self, state: &Path) -> Result<()> {
        let plan = json!({
            "begun": self.begun,
            "moved": self.moved,
            "returned": self.returned,
            "from": self.from,
            "section": self.section,
            "packages": self.packages,
        });
        let tmp = state.join("extroot.tmp");
        fsops::write(&tmp, plan.to_string().as_bytes())
            .and_then(|()| fsops::rename(&tmp, &state.join(FILE)))
            .map_err(|e| format!("Cannot remember what to do after the upgrade: {e}"))
    }
}

/// The sections of disks for programs in the config `fstab` that are turned on, and what
/// they replace.
fn configured(fstab: &str) -> impl Iterator<Item = (&str, &str)> {
    fstab.lines().filter_map(move |line| {
        let (option, value) = line.split_once('=')?;
        let section = option.strip_suffix(".target")?;
        let target = value.trim_matches('\'');
        let is_on = option_of(fstab, section, "enabled") != Some("0");
        (is_on && ["/", "/overlay"].contains(&target)).then_some((section, target))
    })
}

fn option_of<'a>(fstab: &'a str, section: &str, option: &str) -> Option<&'a str> {
    let key = format!("{section}.{option}=");
    let value = fstab.lines().find_map(|l| l.strip_prefix(&key))?;
    Some(value.trim_matches('\'')).filter(|v| !v.is_empty())
}

/// Which device a section is about. `devices` is what `block info` says: lines such as
/// `/dev/sda1: UUID="..." LABEL="..." TYPE="ext4"`.
fn device_of<'a>(fstab: &str, section: &str, devices: &'a str) -> Option<&'a str> {
    let of = |option| option_of(fstab, section, option);
    // In the order of OpenWrt, which only looks at the first one.
    let (key, value) = [
        ("UUID", of("uuid")),
        ("LABEL", of("label")),
        ("", of("device")),
    ]
    .into_iter()
    .find_map(|(key, value)| Some((key, value?)))?;
    devices.lines().find_map(|line| {
        let (device, about) = line.split_once(": ")?;
        let is_it = match key {
            "" => device == value,
            _ => {
                let about = format!(" {about}").to_lowercase();
                about.contains(&format!(" {key}=\"{value}\"").to_lowercase())
            }
        };
        is_it.then_some(device)
    })
}

/// What is mounted there. The last one counts.
fn mounted<'a>(mounts: &'a str, on: &str) -> Option<&'a str> {
    let mut found = mounts.lines().rev().filter_map(|line| {
        let (device, rest) = line.split_once(' ')?;
        (rest.split(' ').next() == Some(on)).then_some(device)
    });
    found.next()
}

fn fstab() -> String {
    run("uci", &["-q", "show", "fstab"])
}

fn is_in_use(fstab: &str, section: &str) -> bool {
    let device = run("block", &["info"]);
    let device = device_of(fstab, section, &device);
    device.is_some() && device == mounted(&read("/proc/mounts"), "/overlay")
}

/// The section of the disk that the router runs from, if it does.
pub fn find() -> Result<Option<String>> {
    let fstab = fstab();
    let disks: Vec<_> = configured(&fstab).collect();
    if disks.is_empty() {
        return Ok(None);
    }
    if disks.iter().any(|(_, target)| *target == "/") {
        return Err(
            "The whole system of this router is on a disk, and not only what was \
            added to it. Only an extroot on /overlay can be upgraded from here"
                .into(),
        );
    }
    let used = disks.iter().find(|(section, _)| is_in_use(&fstab, section));
    match used {
        Some((section, _)) => Ok(Some(section.to_string())),
        None => Err(format!(
            "{GONE}. Bring it back, or turn it off under Mount Points in LuCI, and look again"
        )),
    }
}

fn turn(section: &str, on: bool, config: &Path) -> Result<()> {
    let config = config.to_string_lossy();
    let set = format!("{section}.enabled={}", u8::from(on));
    execute("uci", &["-c", &config, "set", &set], COMMAND_TIMEOUT)?;
    execute("uci", &["-c", &config, "commit", "fstab"], COMMAND_TIMEOUT)
}

const CONFIG: &str = "/etc/config";

/// The last step before `sysupgrade` takes the config. Which disk the router starts from
/// is up to the copy on flash, so this changes nothing until then.
pub fn prepare(state: &Path, section: &str, from: &str, packages: &[String]) -> Result<()> {
    let plan = Plan {
        begun: false,
        moved: false,
        returned: false,
        from: from.into(),
        section: section.into(),
        packages: packages.to_vec(),
    };
    plan.write(state)?;
    // Another section may be about the same disk, and bring the old system back.
    for (other, _) in configured(&fstab()) {
        turn(other, false, Path::new(CONFIG))?;
    }
    Ok(())
}

/// There was no upgrade after all.
pub fn cancel(state: &Path) {
    let Some(plan) = Plan::read(state) else {
        return;
    };
    let result = turn(&plan.section, true, Path::new(CONFIG));
    // Without a plan, nobody would turn it on again.
    if let Err(e) = result.and_then(|()| forget(state)) {
        eprintln!("cannot turn on the disk again: {e}");
    }
}

fn forget(state: &Path) -> Result<()> {
    fsops::remove_file(&state.join(FILE)).map_err(|e| e.to_string())
}

/// What is left to do after an upgrade.
pub fn left(state: &Path) -> Result<Option<Step>> {
    let Some(plan) = Plan::read(state) else {
        return Ok(None);
    };
    let fstab = fstab();
    let is_on = option_of(&fstab, &plan.section, "enabled") != Some("0");
    // With the disk turned off, only the new system starts without it.
    match (is_in_use(&fstab, &plan.section), plan.moved) {
        (true, true) => Ok(Some(Step::Install)),
        (true, false) => {
            cancel(state);
            let now = release_field(&read("/etc/openwrt_release"), "DISTRIB_RELEASE");
            match now == plan.from {
                true => Ok(None),
                false => Err(RETURNED.into()),
            }
        }
        (false, true) if is_on => Err(format!(
            "{GONE} since the upgrade, so it runs from its flash"
        )),
        (false, _) => Ok(Some(Step::Move)),
    }
}

/// OpenWrt runs from memory until it has prepared the flash.
pub fn is_flash_ready() -> bool {
    fs::read_link("/overlay/.fs_state").is_ok_and(|state| state == Path::new("2"))
}

const RETURNED: &str = "OpenWrt was upgraded, but the new system could not reach this server without \
    the programs on the disk. So the router runs the old ones from its disk again. Install its \
    packages again, or upgrade it by hand";

/// Turns the disk on again as it was. For a new system that does not reach the server, and
/// only once, as the router might never stop restarting. It counts once it has restarted.
pub fn go_back(state: &Path, run_dir: &Path) -> Result<()> {
    let mut plan = Plan::read(state).ok_or("The router does not know what to do")?;
    if plan.begun || plan.moved || plan.returned {
        return Err("The disk does not have the old system anymore, or it did not help".into());
    }
    let devices = run("block", &["info"]);
    let device = device_of(&fstab(), &plan.section, &devices).ok_or(GONE)?;
    let disk = run_dir.join("disk");
    let path = disk.to_string_lossy();
    fs::create_dir_all(&disk).map_err(|e| e.to_string())?;
    execute("mount", &["-o", "ro", device, &path], COMMAND_TIMEOUT)?;
    let is_there = disk.join("upper/etc").exists();
    execute("umount", &[&path], COMMAND_TIMEOUT)?;
    if !is_there {
        return Err("The disk has no system".into());
    }
    turn(&plan.section, true, Path::new(CONFIG))?;
    plan.returned = true;
    plan.write(state)?;
    execute("sync", &[], COPY_TIMEOUT)
}

/// Makes sure that `apk` can reach its repositories. Whether that took a repair.
fn update_packages() -> Result<bool> {
    let repaired = dns::repair(PACKAGES);
    execute("apk", &["--wait", "60", "update"], INSTALL_TIMEOUT)?;
    Ok(repaired)
}

/// Puts the new system on the disk. It counts once the router has restarted.
pub fn move_back(state: &Path, run_dir: &Path) -> Result<()> {
    let mut plan = Plan::read(state).ok_or("The router does not know what to do")?;
    if !Path::new("/sbin/block").exists() {
        update_packages()?;
        let add = ["--wait", "60", "add", "block-mount"];
        execute("apk", &add, INSTALL_TIMEOUT)?;
    }
    let devices = run("block", &["info"]);
    let device = device_of(&fstab(), &plan.section, &devices).ok_or(GONE)?;
    let disk = run_dir.join("disk");
    let path = disk.to_string_lossy();
    fs::create_dir_all(&disk).map_err(|e| e.to_string())?;
    execute("mount", &[device, &path], COMMAND_TIMEOUT)?;
    let copied = copy(&mut plan, state, &disk);
    let unmounted = execute("umount", &[&path], COPY_TIMEOUT);
    copied.and(unmounted)?;

    plan.write(state)?;
    turn(&plan.section, true, Path::new(CONFIG))?;
    execute("sync", &[], COPY_TIMEOUT)
}

fn copy(plan: &mut Plan, state: &Path, disk: &Path) -> Result<()> {
    make_room(plan, state, disk)?;
    let script = "set -o pipefail; tar -C /overlay -cf - upper | tar -C \"$1\" -xf -";
    let path = disk.to_string_lossy();
    execute("sh", &["-c", script, "sh", &path], COPY_TIMEOUT)
        .map_err(|e| format!("Cannot copy the new system to the disk: {e}"))?;
    fs::create_dir(disk.join("work")).map_err(|e| e.to_string())?;
    let upper = disk.join("upper");
    let inside = |path: &Path| -> PathBuf { upper.join(path.strip_prefix("/").unwrap_or(path)) };
    plan.moved = true;
    plan.write(&inside(state))?;
    turn(&plan.section, true, &inside(Path::new(CONFIG)))
}

/// Leaves only what was there before this upgrade, and that set aside.
fn make_room(plan: &mut Plan, state: &Path, disk: &Path) -> Result<()> {
    let failed = |e: std::io::Error| format!("Cannot set aside what is on the disk: {e}");
    if !plan.begun {
        // From an earlier upgrade of the same version. Has to be gone for good before the
        // plan says so, or it would be taken for what this one has set aside.
        let old = disk.join(format!("{SET_ASIDE}{}", plan.from));
        fsops::remove_dir_all(&old).map_err(failed)?;
        plan.begun = true;
        plan.write(state)?;
    }
    set_aside(disk, &plan.from).map_err(failed)
}

/// Can be done again if it was interrupted.
fn set_aside(disk: &Path, version: &str) -> std::io::Result<()> {
    let name = format!("{SET_ASIDE}{version}");
    let old = disk.join(&name);
    fs::create_dir_all(&old)?;
    // `upper` comes last: once it is there, the others are what this has made.
    let is_done = old.join("upper").exists();
    for part in ["etc", "work", "upper"] {
        let (from, to) = (disk.join(part), old.join(part));
        match from.exists() {
            true if is_done => fs::remove_dir_all(from)?,
            true => fs::rename(from, to)?,
            false => {}
        }
    }
    for entry in fs::read_dir(disk)?.flatten() {
        let other = entry.file_name().into_string().unwrap_or_default();
        if other.starts_with(SET_ASIDE) && other != name {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Returns the packages that did not work. `Err` if it is worth trying again.
pub fn install(state: &Path) -> Result<Vec<String>> {
    let plan = Plan::read(state).ok_or("The router does not know its packages")?;
    let mut failed = Vec::new();
    let repaired = !plan.packages.is_empty() && update_packages()?;
    // One by one, so that one that is gone does not keep the others away.
    for package in plan.packages {
        let add = ["--wait", "60", "add", &package];
        if let Err(e) = execute("apk", &add, INSTALL_TIMEOUT) {
            eprintln!("{package}: {e}");
            failed.push(package);
        }
    }
    if repaired {
        // The packages that the config was about are back.
        let _ = execute("/etc/init.d/dnsmasq", &["restart"], COMMAND_TIMEOUT);
    }
    forget(state)?;
    Ok(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FSTAB: &str = "fstab.@global[0]=global\nfstab.@mount[0]=mount\n\
        fstab.@mount[0].target='/overlay'\nfstab.@mount[0].uuid='4DFD-e5'\n\
        fstab.@mount[0].enabled='1'\nfstab.rwm=mount\nfstab.rwm.device='/dev/mtdblock6'\n\
        fstab.rwm.target='/rwm'\nfstab.rwm.enabled='1'\n";

    #[test]
    fn finds_the_disk() {
        let section = "fstab.@mount[0]";
        let all = |fstab| configured(fstab).collect::<Vec<_>>();
        assert_eq!(all(FSTAB), [(section, "/overlay")]);
        let off = FSTAB.replace("[0].enabled='1'", "[0].enabled='0'");
        assert!(all(&off).is_empty() && all("").is_empty());
        let twice = format!("{FSTAB}{}", FSTAB.replace("[0]", "[1]"));
        assert_eq!(all(&twice).len(), 2);
        let devices = "/dev/mtdblock6: MOUNT=\"/rwm\" TYPE=\"jffs2\"\n\
            /dev/sda1: PARTUUID=\"4dfd-e5\" TYPE=\"ext4\"\n\
            /dev/mmcblk0p1: UUID=\"4dfd-e5\" VERSION=\"1.0\" TYPE=\"ext4\"\n";
        assert_eq!(device_of(FSTAB, section, devices), Some("/dev/mmcblk0p1"));
        assert_eq!(
            device_of(FSTAB, "fstab.rwm", devices),
            Some("/dev/mtdblock6")
        );
        assert_eq!(device_of(FSTAB, section, "/dev/sda1: TYPE=\"ext4\""), None);
        let mounts = "/dev/loop0 /overlay f2fs rw 0 0\n/dev/sda1 /overlay ext4 rw 0 0\n\
            overlayfs:/overlay / overlay rw 0 0\n";
        assert_eq!(mounted(mounts, "/overlay"), Some("/dev/sda1"));
        assert_eq!(mounted(mounts, "/mnt"), None);
    }

    #[test]
    fn sets_aside_the_old_system_once() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path();
        let write = |path: &str, text: &str| {
            fs::create_dir_all(disk.join(path).parent().unwrap()).unwrap();
            fs::write(disk.join(path), text).unwrap();
        };
        write("upper/bin/tool", "old");
        write("work/x", "");
        write("photos/cat", "mine");
        write("openwrt-mgmt-before-25.12.4/upper/x", "");
        set_aside(disk, "25.12.6").unwrap();
        assert!(!disk.join("upper").exists() && !disk.join("work").exists());
        assert!(!disk.join("openwrt-mgmt-before-25.12.4").exists());
        // The power was cut while the new one was copied.
        write("upper/bin/tool", "half");
        set_aside(disk, "25.12.6").unwrap();
        assert!(!disk.join("upper").exists());
        assert_eq!(read(&disk.join("photos/cat").to_string_lossy()), "mine");
        let kept = disk.join("openwrt-mgmt-before-25.12.6/upper/bin/tool");
        assert_eq!(read(&kept.to_string_lossy()), "old");
    }

    /// Someone installed the old version again, and then upgrades once more.
    #[test]
    fn sets_aside_what_is_there_now() {
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let [state, disk] = dirs.each_ref().map(|d| d.path());
        let write = |path: &str, text: &str| {
            fs::create_dir_all(disk.join(path).parent().unwrap()).unwrap();
            fs::write(disk.join(path), text).unwrap();
        };
        let kept = disk.join("openwrt-mgmt-before-25.12.6/upper/tool");
        let new = Plan {
            begun: false,
            moved: false,
            returned: false,
            from: "25.12.6".into(),
            section: "fstab.rwm".into(),
            packages: Vec::new(),
        };
        for system in ["first", "second"] {
            write("upper/tool", system);
            new.write(state).unwrap();
            // The power is cut twice while the new system is copied.
            for _ in 0..3 {
                make_room(&mut Plan::read(state).unwrap(), state, disk).unwrap();
                assert_eq!(read(&kept.to_string_lossy()), system);
                assert!(!disk.join("upper").exists());
                write("upper/tool", "half");
            }
        }
    }

    #[test]
    fn remembers_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(left(dir.path()), Ok(None));
        let plan = Plan {
            begun: false,
            moved: false,
            returned: false,
            from: "25.12.6".into(),
            section: "fstab.@mount[0]".into(),
            packages: vec!["vim".into()],
        };
        plan.write(dir.path()).unwrap();
        let known = Plan::read(dir.path()).unwrap();
        assert_eq!((known.moved, known.from), (false, plan.from));
        assert_eq!(
            (known.section, known.packages),
            (plan.section, plan.packages)
        );
        assert_eq!(left(dir.path()), Ok(Some(Step::Move)));
        // Nothing to go back to once the disk was touched, or if that did not help.
        for change in [
            |p: &mut Plan| p.begun = true,
            |p: &mut Plan| p.returned = true,
        ] {
            let mut plan = Plan::read(dir.path()).unwrap();
            change(&mut plan);
            plan.write(dir.path()).unwrap();
            assert!(
                go_back(dir.path(), dir.path())
                    .unwrap_err()
                    .contains("anymore")
            );
            (plan.begun, plan.returned) = (false, false);
            plan.write(dir.path()).unwrap();
        }
    }
}
