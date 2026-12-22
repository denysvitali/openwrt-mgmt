//! Applies config as a transaction that survives losing power at any point.
//!
//! State directory:
//!
//! - `applied.pb`: last confirmed `Apply`, which defines what the server owns.
//! - `failed.pb`: last failure since then.
//! - `txn.new/`: being staged. Ignored and deleted on recovery.
//! - `txn/`: live but unconfirmed. Recovery rolls it back.
//! - `txn.done/`: confirmed. Recovery finishes it.
//!
//! Moving between those states is one rename. A transaction holds the new
//! files (`new/`), the originals (`old/`), markers for files that did not exist
//! (`absent/`), and `applied.pb` / `failed.pb` ready to be moved into place.
//! Everything is written before the config is touched; from then on, going
//! forward or back is only renames and cannot fail because flash is full.

use crate::uci::{Document, Section, Value};
use crate::{fsops, policy};
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::v1::{Apply, Failure, FailureKind, Section as PbSection, option};
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

pub struct Store {
    state: PathBuf,
    config: PathBuf,
    applied: Apply,
    failed: Option<Failure>,
    _lock: File,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Recovered {
    Nothing,
    Committed,
    RolledBack,
}

impl Store {
    /// Opens the state and settles whatever was interrupted.
    pub fn open(state: &Path, config: &Path) -> io::Result<(Self, Recovered)> {
        fs::create_dir_all(state)?;
        let lock = File::create(state.join("lock"))?;
        lock.try_lock().map_err(|e| match e {
            TryLockError::Error(e) => e,
            TryLockError::WouldBlock => io::Error::other("another agent is running"),
        })?;
        let mut store = Self {
            state: state.into(),
            config: config.into(),
            applied: Apply::default(),
            failed: None,
            _lock: lock,
        };
        let recovered = store.recover()?;
        Ok((store, recovered))
    }

    pub fn applied_revision(&self) -> u64 {
        self.applied.revision
    }

    pub fn last_failure(&self) -> Option<&Failure> {
        self.failed.as_ref()
    }

    pub fn owns(&self, package: &str, section: &str) -> bool {
        let mut packages = self.applied.packages.iter();
        packages.any(|p| p.name == package && p.sections.iter().any(|s| s.name == section))
    }

    pub fn read(&self, package: &str) -> Result<Document, String> {
        let text = fs::read_to_string(self.config.join(package)).map_err(|e| e.to_string())?;
        Document::parse(text)
    }

    /// Owned sections that were edited on the router, as `package.section`.
    pub fn local_changes(&self) -> Vec<String> {
        let mut changed = Vec::new();
        for package in &self.applied.packages {
            let doc = self.read(&package.name);
            for section in &package.sections {
                let same = (doc.as_ref())
                    .is_ok_and(|d| d.get(&section.name) == Ok(Some(&to_uci(section))));
                if !same {
                    changed.push(format!("{}.{}", package.name, section.name));
                }
            }
        }
        changed
    }

    /// Makes `apply` live but unconfirmed. On `Failure` the config is untouched
    /// and the failure is recorded. An outer error means the config is in an
    /// unknown state and only `recover` can settle it.
    pub fn begin(&mut self, apply: &Apply) -> io::Result<Result<(), Failure>> {
        let staged = self.plan(apply).and_then(|files| {
            self.stage(apply, &files)
                .map_err(|e| (FailureKind::Rejected, format!("cannot stage: {e}")))
        });
        if let Err((kind, reason)) = staged {
            let failure = failure(apply.revision, kind, reason);
            let _ = fsops::remove_dir_all(&self.state.join("txn.new"));
            // A stale revision must not hide the failure of a newer one.
            if apply.revision > self.highest_revision() {
                if let Err(e) = self.write_failure(&failure) {
                    eprintln!("cannot record failure: {e}");
                }
                self.failed = Some(failure.clone());
            }
            return Ok(Err(failure));
        }
        if let Err(e) = self.install() {
            eprintln!("cannot install revision {}: {e}", apply.revision);
            self.recover()?;
            return Ok(Err(self.failed.clone().unwrap_or_default()));
        }
        Ok(Ok(()))
    }

    /// Keeps the live revision.
    pub fn commit(&mut self) -> io::Result<()> {
        fsops::rename(&self.state.join("txn"), &self.state.join("txn.done"))?;
        self.recover().map(drop)
    }

    /// Finishes a confirmed transaction or reverts an unconfirmed one.
    /// Safe to interrupt and repeat.
    pub fn recover(&mut self) -> io::Result<Recovered> {
        let mut outcome = Recovered::Nothing;
        let path = |name: &str| self.state.join(name);

        let done = path("txn.done");
        if done.exists() {
            move_if_present(&done.join("applied.pb"), &path("applied.pb"))?;
            fsops::remove_file(&path("failed.pb"))?;
            fsops::remove_dir_all(&done)?;
            outcome = Recovered::Committed;
        }

        let txn = path("txn");
        if txn.exists() {
            for name in list(&txn.join("old"))? {
                move_if_present(&txn.join("old").join(&name), &self.config.join(&name))?;
            }
            for name in list(&txn.join("absent"))? {
                fsops::remove_file(&self.config.join(&name))?;
            }
            move_if_present(&txn.join("failed.pb"), &path("failed.pb"))?;
            fsops::remove_dir_all(&txn)?;
            outcome = Recovered::RolledBack;
        }
        fsops::remove_dir_all(&path("txn.new"))?;

        self.applied = read_message(&path("applied.pb"))?.unwrap_or_default();
        self.failed = read_message(&path("failed.pb"))?;
        Ok(outcome)
    }

    fn highest_revision(&self) -> u64 {
        let failed = self.failed.as_ref().map_or(0, |f| f.revision);
        self.applied.revision.max(failed)
    }

    /// Computes the new content of every file that changes.
    fn plan(&self, apply: &Apply) -> Result<BTreeMap<String, String>, (FailureKind, String)> {
        let reject = |reason: String| (FailureKind::Rejected, reason);
        if apply.revision <= self.highest_revision() {
            return Err(reject(format!(
                "revision {} is not newer than {}",
                apply.revision,
                self.highest_revision()
            )));
        }
        policy::check(apply).map_err(reject)?;

        let owned = by_package(&self.applied);
        let wanted = by_package(apply);
        let mut files = BTreeMap::new();
        for package in owned.keys().chain(wanted.keys()) {
            if files.contains_key(*package) {
                continue;
            }
            let none = BTreeMap::new();
            let owned = owned.get(package).unwrap_or(&none);
            let wanted = wanted.get(package).unwrap_or(&none);
            let text = self
                .edit(package, owned, wanted, apply.overwrite_local_changes)
                .map_err(|(kind, e)| (kind, format!("{package}: {e}")))?;
            files.insert(package.to_string(), text);
        }
        Ok(files
            .into_iter()
            .filter_map(|(name, text)| Some((name, text?)))
            .collect())
    }

    /// Returns the new text of one package, or `None` if it stays the same.
    fn edit(
        &self,
        package: &str,
        owned: &BTreeMap<&str, &PbSection>,
        wanted: &BTreeMap<&str, &PbSection>,
        overwrite: bool,
    ) -> Result<Option<String>, (FailureKind, String)> {
        let reject = |reason: String| (FailureKind::Rejected, reason);
        let before = match fs::read_to_string(self.config.join(package)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(reject(e.to_string())),
        };
        let mut doc = Document::parse(before.clone()).map_err(reject)?;

        for (name, section) in owned {
            let current = doc.get(name).map_err(reject)?;
            if !overwrite && current != Some(&to_uci(section)) {
                let reason = format!("section '{name}' was changed on the router");
                return Err((FailureKind::LocalChanges, reason));
            }
        }
        for (name, section) in wanted {
            if let Some(current) = doc.get(name).map_err(reject)?
                && !owned.contains_key(name)
            {
                if !section.adopt {
                    return Err(reject(format!("section '{name}' exists and is not ours")));
                }
                let expected = &section.fingerprint;
                if !overwrite && !expected.is_empty() && *expected != current.fingerprint() {
                    let reason = format!("section '{name}' was changed on the router");
                    return Err((FailureKind::LocalChanges, reason));
                }
            }
            doc.set(name, Some(&to_uci(section))).map_err(reject)?;
        }
        for (name, section) in owned {
            if !wanted.contains_key(name) && !section.adopt {
                doc.set(name, None).map_err(reject)?;
            }
        }
        // dnsmasq refuses to start with these, which takes down DNS and DHCP.
        let mut addresses = BTreeMap::new();
        for (name, host) in doc.of_kind("host") {
            let Some(Value::Scalar(ip)) = host.options.get("ip") else {
                continue;
            };
            if let Some(other) = addresses.insert(ip, name)
                && (wanted.contains_key(name) || wanted.contains_key(other))
            {
                return Err(reject(format!("{ip} already has a fixed address entry")));
            }
        }
        // Never install a file that does not read back as intended.
        for (name, section) in wanted {
            if doc.get(name).map_err(reject)? != Some(&to_uci(section)) {
                return Err(reject(format!(
                    "section '{name}' does not survive encoding"
                )));
            }
        }
        let after = doc.into_text();
        Ok((after != before).then_some(after))
    }

    /// Writes the whole transaction to flash, then marks it live.
    fn stage(&self, apply: &Apply, files: &BTreeMap<String, String>) -> io::Result<()> {
        let dir = self.state.join("txn.new");
        for sub in ["new", "old", "absent"] {
            fs::create_dir_all(dir.join(sub))?;
        }
        for (name, text) in files {
            let live = self.config.join(name);
            let new = dir.join("new").join(name);
            if live.exists() {
                let old = dir.join("old").join(name);
                // Copies keep the permissions, for the new file as well.
                fs::copy(&live, &old)?;
                fsops::sync(&old)?;
                fs::copy(&live, &new)?;
            } else {
                fsops::write(&dir.join("absent").join(name), b"")?;
            }
            fsops::write(&new, text.as_bytes())?;
        }
        fsops::write(&dir.join("applied.pb"), &apply.encode_to_vec())?;
        let failure = failure(
            apply.revision,
            FailureKind::RolledBack,
            "not confirmed in time, or interrupted before that".into(),
        );
        fsops::write(&dir.join("failed.pb"), &failure.encode_to_vec())?;
        for sub in ["new", "old", "absent", ""] {
            fsops::sync(&dir.join(sub))?;
        }
        fsops::rename(&dir, &self.state.join("txn"))
    }

    fn install(&self) -> io::Result<()> {
        let new = self.state.join("txn/new");
        for name in list(&new)? {
            fsops::rename(&new.join(&name), &self.config.join(&name))?;
        }
        Ok(())
    }

    fn write_failure(&self, failure: &Failure) -> io::Result<()> {
        let tmp = self.state.join("failed.tmp");
        fsops::write(&tmp, &failure.encode_to_vec())?;
        fsops::rename(&tmp, &self.state.join("failed.pb"))
    }
}

fn failure(revision: u64, kind: FailureKind, reason: String) -> Failure {
    Failure {
        revision,
        kind: kind.into(),
        reason,
    }
}

fn by_package(apply: &Apply) -> BTreeMap<&str, BTreeMap<&str, &PbSection>> {
    apply
        .packages
        .iter()
        .map(|p| {
            let sections = p.sections.iter().map(|s| (s.name.as_str(), s));
            (p.name.as_str(), sections.collect())
        })
        .collect()
}

fn to_uci(section: &PbSection) -> Section {
    let value = |v: &option::Value| match v {
        option::Value::Scalar(s) => Value::Scalar(s.clone()),
        option::Value::List(l) => Value::List(l.values.clone()),
    };
    Section {
        kind: section.r#type.clone(),
        options: section
            .options
            .iter()
            .filter_map(|o| Some((o.name.clone(), value(o.value.as_ref()?))))
            .collect(),
    }
}

fn read_message<M: Message + Default>(path: &Path) -> io::Result<Option<M>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(M::decode(bytes.as_slice())?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn move_if_present(from: &Path, to: &Path) -> io::Result<()> {
    if from.exists() {
        fsops::rename(from, to)?;
    }
    Ok(())
}

fn list(dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.map(|e| Ok(e?.file_name())).collect(),
        // Recovery was interrupted while deleting the transaction.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::crash_after;
    use openwrt_mgmt_proto::v1::{Option as PbOption, Package};
    use tempfile::TempDir;

    const NETWORK: &str = "config interface 'wan'\n\toption proto 'dhcp'\n";

    struct Router(TempDir);

    /// In memory if possible: the power-loss test makes thousands of files.
    fn scratch() -> TempDir {
        tempfile::tempdir_in("/dev/shm")
            .or_else(|_| tempfile::tempdir())
            .unwrap()
    }

    impl Router {
        fn new() -> Self {
            let dir = scratch();
            fs::create_dir(dir.path().join("config")).unwrap();
            fs::write(dir.path().join("config/network"), NETWORK).unwrap();
            Self(dir)
        }

        fn try_open(&self) -> io::Result<(Store, Recovered)> {
            Store::open(&self.0.path().join("state"), &self.0.path().join("config"))
        }

        fn open(&self) -> (Store, Recovered) {
            self.try_open().unwrap()
        }

        fn copy(&self) -> Self {
            fn copy_dir(from: &Path, to: &Path) {
                for entry in fs::read_dir(from).unwrap() {
                    let from = entry.unwrap().path();
                    let to = to.join(from.file_name().unwrap());
                    if from.is_dir() {
                        fs::create_dir(&to).unwrap();
                        copy_dir(&from, &to);
                    } else {
                        fs::copy(&from, &to).unwrap();
                    }
                }
            }
            let copy = scratch();
            copy_dir(self.0.path(), copy.path());
            Self(copy)
        }

        fn files(&self) -> BTreeMap<String, String> {
            fs::read_dir(self.0.path().join("config"))
                .unwrap()
                .map(|e| e.unwrap().path())
                .map(|p| {
                    let name = p.file_name().unwrap().to_str().unwrap().to_string();
                    (name, fs::read_to_string(p).unwrap())
                })
                .collect()
        }
    }

    fn section(kind: &str, name: &str, option: (&str, &str)) -> PbSection {
        PbSection {
            r#type: kind.into(),
            name: name.into(),
            adopt: false,
            fingerprint: Vec::new(),
            options: vec![PbOption {
                name: option.0.into(),
                value: Some(option::Value::Scalar(option.1.into())),
            }],
        }
    }

    /// Changes one existing file and creates another.
    fn change(revision: u64, ip: &str) -> Apply {
        let package = |name: &str, section| Package {
            name: name.into(),
            sections: vec![section],
        };
        Apply {
            revision,
            packages: vec![
                package("network", section("interface", "guest", ("ipaddr", ip))),
                package("dhcp", section("host", "tv", ("ip", ip))),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn commit_keeps_and_empty_apply_removes() {
        let router = Router::new();
        let (mut store, _) = router.open();
        store.begin(&change(1, "10.0.0.1")).unwrap().unwrap();
        store.commit().unwrap();
        assert_eq!(store.applied_revision(), 1);
        let files = router.files();
        assert!(files["network"].starts_with(NETWORK));
        assert!(files["dhcp"].contains("10.0.0.1"));

        let empty = Apply {
            revision: 2,
            ..Default::default()
        };
        store.begin(&empty).unwrap().unwrap();
        store.commit().unwrap();
        assert_eq!(router.files()["network"].trim_end(), NETWORK.trim_end());
        assert!(!router.files()["dhcp"].contains("tv"));
    }

    #[test]
    fn failed_revision_is_refused_until_a_newer_one() {
        let router = Router::new();
        let before = router.files();
        let (mut store, _) = router.open();
        store.begin(&change(5, "10.0.0.1")).unwrap().unwrap();
        assert_eq!(store.recover().unwrap(), Recovered::RolledBack);
        assert_eq!(router.files(), before);
        assert_eq!(store.last_failure().unwrap().revision, 5);
        assert!(store.begin(&change(5, "10.0.0.1")).unwrap().is_err());
        assert_eq!(
            store.last_failure().unwrap().kind(),
            FailureKind::RolledBack
        );
        store.begin(&change(6, "10.0.0.1")).unwrap().unwrap();
        store.commit().unwrap();
        assert!(store.last_failure().is_none());
    }

    #[test]
    fn foreign_sections_need_adoption_and_survive_release() {
        let router = Router::new();
        let (mut store, _) = router.open();
        let wan = |revision, adopt| Apply {
            revision,
            packages: vec![Package {
                name: "network".into(),
                sections: vec![PbSection {
                    adopt,
                    ..section("interface", "wan", ("proto", "none"))
                }],
            }],
            ..Default::default()
        };
        assert!(store.begin(&wan(1, false)).unwrap().is_err());
        store.begin(&wan(2, true)).unwrap().unwrap();
        store.commit().unwrap();
        let release = Apply {
            revision: 3,
            ..Default::default()
        };
        store.begin(&release).unwrap().unwrap();
        store.commit().unwrap();
        assert!(router.files()["network"].contains("'none'"));
    }

    #[test]
    fn local_changes_are_not_overwritten_silently() {
        let router = Router::new();
        let (mut store, _) = router.open();
        store.begin(&change(1, "10.0.0.1")).unwrap().unwrap();
        store.commit().unwrap();
        let path = router.0.path().join("config/dhcp");
        let edited = fs::read_to_string(&path).unwrap().replace("0.1", "0.9");
        fs::write(&path, edited).unwrap();

        let failure = store.begin(&change(2, "10.0.0.2")).unwrap().unwrap_err();
        assert_eq!(failure.kind(), FailureKind::LocalChanges);
        assert!(router.files()["dhcp"].contains("10.0.0.9"));

        let mut forced = change(3, "10.0.0.2");
        forced.overwrite_local_changes = true;
        store.begin(&forced).unwrap().unwrap();
        assert!(router.files()["dhcp"].contains("10.0.0.2"));
    }

    /// Loses power at every file operation of an apply, and again at every
    /// operation of the recovery. The router must end up entirely on the old or
    /// entirely on the new config, and the state must agree.
    #[test]
    fn power_loss_anywhere_leaves_old_or_new() {
        let before = Router::new();
        let (mut store, _) = before.open();
        store.begin(&change(1, "10.0.0.1")).unwrap().unwrap();
        store.commit().unwrap();
        let old = before.files();

        let mut outcomes = [0, 0];
        for confirm in [false, true] {
            for first in 0.. {
                let crashed = before.copy();
                let (mut store, _) = crashed.open();
                crash_after(Some(first));
                let mut finished = matches!(store.begin(&change(2, "10.0.0.2")), Ok(Ok(())));
                if finished && confirm {
                    finished = store.commit().is_ok();
                }
                crash_after(None);

                for second in 0.. {
                    let router = crashed.copy();
                    crash_after(Some(second));
                    let recovered = router.try_open().is_ok();
                    crash_after(None);

                    let (store, _) = router.open();
                    let files = router.files();
                    let new = files["dhcp"].contains("10.0.0.2");
                    if new {
                        assert!(confirm);
                        assert!(files["network"].contains("10.0.0.2"));
                        assert_eq!(store.applied_revision(), 2);
                    } else {
                        assert!(!(confirm && finished));
                        assert_eq!(files, old, "crash at {first}, then {second}");
                        assert_eq!(store.applied_revision(), 1);
                    }
                    assert!(!router.0.path().join("state/txn").exists());
                    outcomes[new as usize] += 1;
                    if recovered {
                        break;
                    }
                }
                if finished {
                    break;
                }
            }
        }
        assert!(outcomes[0] > 50 && outcomes[1] > 5, "{outcomes:?}");
    }

    #[test]
    fn refuses_two_entries_for_one_address() {
        let router = Router(scratch());
        let config = router.0.path().join("config");
        fs::create_dir_all(&config).unwrap();
        // Unnamed, as LuCI creates them.
        let dhcp = "config host\n\toption ip '10.0.0.2'\n";
        fs::write(config.join("dhcp"), dhcp).unwrap();
        let (mut store, _) = Store::open(&router.0.path().join("state"), &config).unwrap();
        let mut apply = |revision, ip| {
            let sections = vec![section("host", "tv", ("ip", ip))];
            let name = "dhcp".into();
            let packages = vec![Package { name, sections }];
            let apply = Apply {
                revision,
                packages,
                ..Default::default()
            };
            store.begin(&apply).unwrap()
        };
        assert!(
            apply(1, "10.0.0.2")
                .unwrap_err()
                .reason
                .contains("10.0.0.2")
        );
        assert_eq!(apply(2, "10.0.0.3"), Ok(()));
    }
}
