//! Applies config as a transaction that survives losing power at any point.
//!
//! State directory:
//!
//! - `applied.pb`: last confirmed `Apply`, which defines what the server owns.
//! - `failed.pb`: last failure since then.
//! - `txn.new/`: being staged. Ignored and deleted on recovery.
//! - `txn/`: live but unconfirmed. Recovery rolls it back.
//! - `txn.done/`: confirmed. Recovery finishes it.
//! - `edited/`: files that someone edited while a revision was live that got
//!   reverted. Only the latest of each, for people to look at.
//!
//! - `restarted`: the last revision that the router restarted for.
//! - `wireguard.key`, `fingerprint.key`: see `wireguard.rs` and `fingerprint.rs`. Not part of
//!   any transaction.
//!
//! Moving between those states is one rename. A transaction holds the new
//! files (`new/`) and their checksums (`sums/`), the originals (`old/`), markers
//! for files that did not exist (`absent/`), and `applied.pb` / `failed.pb` ready
//! to be moved into place.
//! Everything is written before the config is touched; from then on, going
//! forward or back is only renames. JFFS2 refuses even these if it is almost full,
//! so a transaction only starts with some space left.

use crate::fingerprint::Fingerprints;
use crate::system::is_flash_full;
use crate::uci::{Document, Section, Value};
use crate::{fsops, limits, wireguard};
use openwrt_mgmt_proto::v1::{
    Apply, Failure, FailureKind, Section as PbSection, Tailscale, option,
};
use openwrt_mgmt_proto::{Message, policy};
use ring::digest::{SHA256, digest};
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

const LOCKED: &str = "another agent is running";

pub struct Store {
    state: PathBuf,
    config: PathBuf,
    applied: Apply,
    failed: Option<Failure>,
    fingerprints: OnceCell<Fingerprints>,
    _lock: File,
}

/// Whether a revision is being staged or tested, possibly by another process.
pub fn is_applying(state: &Path) -> bool {
    // In this order, as the first one becomes the second.
    ["txn.new", "txn"].iter().any(|d| state.join(d).exists())
}

/// By name.
type Files = BTreeMap<String, Planned>;

/// How a file changes.
struct Planned {
    /// `None` if there is no such file.
    before: Option<String>,
    after: String,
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
            TryLockError::WouldBlock => io::Error::other(LOCKED),
        })?;
        let mut store = Self {
            state: state.into(),
            config: config.into(),
            applied: Apply::default(),
            failed: None,
            fingerprints: OnceCell::new(),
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

    /// Whether the whole section is the server's, not just some of its options.
    pub fn owns(&self, package: &str, section: &str) -> bool {
        let packages = self.applied.packages.iter().filter(|p| p.name == package);
        let mut sections = packages.flat_map(|p| &p.sections);
        sections.any(|s| s.name == section && !s.patch && !s.remove)
    }

    /// The config in use.
    pub fn applied(&self) -> &Apply {
        &self.applied
    }

    /// Only once someone asks, as recovering at boot must not wait for a new key.
    pub fn fingerprints(&self) -> &Fingerprints {
        let open = || Fingerprints::open(&self.state, self.highest_revision());
        self.fingerprints.get_or_init(open)
    }

    pub fn tailscale(&self) -> Option<&Tailscale> {
        self.applied.tailscale.as_ref()
    }

    /// The directory with the config, usually `/etc/config`.
    pub fn config(&self) -> &Path {
        &self.config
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
                let current = doc.as_ref().map(|d| d.get(&section.name));
                let same = matches!(current, Ok(Ok(current)) if is_as_wanted(current, section));
                if !same {
                    changed.push(format!("{}.{}", package.name, section.name));
                }
            }
        }
        changed
    }

    /// Leaves a sign that a revision is about to begin. `begin` and `recover`
    /// take care of it.
    pub fn reserve(&self) -> io::Result<()> {
        fs::create_dir_all(self.state.join("txn.new"))
    }

    /// Makes `apply` live but unconfirmed. On `Failure` the config is untouched
    /// and the failure is recorded. An outer error means the config is in an
    /// unknown state and only `recover` can settle it. `installing` is called
    /// right before the first file changes.
    pub fn begin(
        &mut self,
        apply: &Apply,
        installing: impl FnOnce(&[&str]),
    ) -> io::Result<Result<(), Failure>> {
        let staged = self.plan(apply).and_then(|(apply, files)| {
            self.stage(&apply, &files)
                .map_err(|e| (FailureKind::Rejected, format!("cannot stage: {e}")))?;
            Ok(files)
        });
        let files = match staged {
            Ok(files) => files,
            Err((kind, reason)) => {
                let failure = failure(apply.revision, kind, reason);
                let _ = fsops::remove_dir_all(&self.state.join("txn.new"));
                // A stale revision must not hide the failure of a newer one.
                if apply.revision > self.highest_revision() {
                    self.set_failure(&failure);
                }
                return Ok(Err(failure));
            }
        };
        installing(&files.keys().map(String::as_str).collect::<Vec<_>>());
        match self.install(&files) {
            Ok(None) => return Ok(Ok(())),
            Ok(Some(name)) => {
                self.recover()?;
                let reason = format!("{name} was edited on the router at the same moment");
                self.set_failure(&failure(apply.revision, FailureKind::LocalChanges, reason));
            }
            Err(e) => {
                eprintln!("cannot install revision {}: {e}", apply.revision);
                self.recover()?;
            }
        }
        Ok(Err(self.failed.clone().unwrap_or_default()))
    }

    /// Whether `begin` would take this now.
    pub fn accepts(&self, apply: &Apply) -> bool {
        self.plan(apply).is_ok()
    }

    /// Records that a revision never got as far as `begin`.
    pub fn reject(&mut self, revision: u64, reason: String) {
        if revision > self.highest_revision() {
            self.set_failure(&failure(revision, FailureKind::Rejected, reason));
        }
    }

    pub fn has_restarted_for(&self, revision: u64) -> bool {
        let last = fs::read_to_string(self.state.join("restarted"));
        last.is_ok_and(|last| last == revision.to_string())
    }

    /// Whether the router may restart to be ready for a revision. Only once for each, or
    /// it might never stop.
    pub fn restart_for(&self, revision: u64) -> bool {
        let file = self.state.join("restarted");
        !self.has_restarted_for(revision)
            && fsops::write(&file, revision.to_string().as_bytes()).is_ok()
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
                if self.prepare_restore(&name) {
                    move_if_present(&txn.join("old").join(&name), &self.config.join(&name))?;
                }
            }
            for name in list(&txn.join("absent"))? {
                if self.prepare_restore(&name) {
                    fsops::remove_file(&self.config.join(&name))?;
                }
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

    /// Whether the original has to come back, because ours took its place. Then,
    /// an edit made since is kept in `edited/`. That may fail, and restoring
    /// must not.
    fn prepare_restore(&self, name: &OsStr) -> bool {
        let read = |path: PathBuf| fs::read(path.join(name)).ok();
        let txn = self.state.join("txn");
        let live = read(self.config.clone());
        // Losing power can leave ours in both places.
        let waiting = read(txn.join("new"));
        if waiting.is_some() && waiting != live {
            return false;
        }
        // Older agents left no checksums.
        if let (Some(live), Some(sum)) = (live, read(txn.join("sums")))
            && digest(&SHA256, &live).as_ref() != sum
            && read(txn.join("old")).as_ref() != Some(&live)
        {
            let dir = self.state.join("edited");
            let kept = dir.join(name);
            let result =
                fs::create_dir_all(&dir).and_then(|()| fsops::link(&self.config.join(name), &kept));
            match result {
                Ok(()) => eprintln!("what was edited meanwhile is in {}", kept.display()),
                Err(e) => eprintln!("cannot keep the edited {}: {e}", kept.display()),
            }
        }
        true
    }

    fn highest_revision(&self) -> u64 {
        let failed = self.failed.as_ref().map_or(0, |f| f.revision);
        self.applied.revision.max(failed)
    }

    /// Computes the new content of every file that changes, and what the server owns
    /// from then on.
    fn plan(&self, apply: &Apply) -> Result<(Apply, Files), (FailureKind, String)> {
        let reject = |reason: String| (FailureKind::Rejected, reason);
        if apply.revision <= self.highest_revision() {
            return Err(reject(format!(
                "revision {} is not newer than {}",
                apply.revision,
                self.highest_revision()
            )));
        }
        limits::check(apply, limits::read(self)).map_err(reject)?;
        policy::check(apply).map_err(reject)?;
        let apply = wireguard::with_key(apply, &self.state)
            .map_err(|e| reject(format!("cannot make a key for WireGuard: {e}")))?;

        let owned = by_package(&self.applied);
        let wanted = by_package(&apply);
        let mut files = BTreeMap::new();
        for package in owned.keys().chain(wanted.keys()) {
            if files.contains_key(*package) {
                continue;
            }
            let none = BTreeMap::new();
            let owned = owned.get(package).unwrap_or(&none);
            let wanted = wanted.get(package).unwrap_or(&none);
            let planned = self
                .edit(package, owned, wanted, &apply)
                .map_err(|(kind, e)| (kind, format!("{package}: {e}")))?;
            files.insert(package.to_string(), planned);
        }
        let files = files
            .into_iter()
            .filter_map(|(name, planned)| Some((name, planned?)))
            .collect();
        Ok((apply, files))
    }

    /// Returns how one package changes, or `None` if it stays the same.
    fn edit(
        &self,
        package: &str,
        owned: &BTreeMap<&str, &PbSection>,
        wanted: &BTreeMap<&str, &PbSection>,
        apply: &Apply,
    ) -> Result<Option<Planned>, (FailureKind, String)> {
        let reject = |reason: String| (FailureKind::Rejected, reason);
        let overwrite = apply.overwrite_local_changes;
        let fingerprints = self.fingerprints();
        let takes_plain = fingerprints.takes_plain(apply);
        let fits = |name: &str, section: &Section, expected: &[u8]| {
            fingerprints.fits(name, section, expected, takes_plain)
        };
        let before = match fs::read_to_string(self.config.join(package)) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(reject(e.to_string())),
        };
        let mut doc = Document::parse(before.clone().unwrap_or_default()).map_err(reject)?;

        for (name, section) in owned {
            let current = doc.get(name).map_err(reject)?;
            if !overwrite && !is_as_wanted(current, section) {
                let reason = format!("section '{name}' was changed on the router");
                return Err((FailureKind::LocalChanges, reason));
            }
        }
        for (name, section) in wanted {
            let existing = section.patch || section.remove;
            let mut is_known = false;
            if existing && doc.get(name).map_err(reject)?.is_none() {
                let is_it = |found: &Section| fits("", found, &section.fingerprint);
                is_known = doc
                    .name_unnamed(&section.r#type, is_it, name)
                    .map_err(reject)?;
            }
            let current = doc.get(name).map_err(reject)?.cloned();
            if let Some(current) = &current
                && !owned.contains_key(name)
            {
                if !section.adopt && !existing {
                    return Err(reject(format!("section '{name}' exists and is not ours")));
                }
                let expected = &section.fingerprint;
                if !(overwrite || is_known || expected.is_empty() || fits(name, current, expected))
                {
                    let reason = format!("section '{name}' was changed on the router");
                    return Err((FailureKind::LocalChanges, reason));
                }
            }
            let new = if section.remove {
                None
            } else if section.patch {
                let current = current.filter(|c| c.kind == section.r#type);
                let gone = || format!("section '{name}' is gone or was changed on the router");
                let current = current.ok_or_else(|| (FailureKind::LocalChanges, gone()))?;
                Some(patched(current, section))
            } else {
                Some(to_uci(section))
            };
            doc.set(name, new.as_ref()).map_err(reject)?;
        }
        for (name, section) in owned {
            let created = !section.adopt && !section.patch && !section.remove;
            if !wanted.contains_key(name) && created {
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
            if !is_as_wanted(doc.get(name).map_err(reject)?, section) {
                return Err(reject(format!(
                    "section '{name}' does not survive encoding"
                )));
            }
        }
        let after = doc.into_text();
        let changes = after != before.as_deref().unwrap_or_default();
        Ok(changes.then_some(Planned { before, after }))
    }

    /// Writes the whole transaction to flash, then marks it live.
    fn stage(&self, apply: &Apply, files: &Files) -> io::Result<()> {
        let dir = self.state.join("txn.new");
        for sub in ["new", "sums", "old", "absent"] {
            fs::create_dir_all(dir.join(sub))?;
        }
        for (name, Planned { before, after }) in files {
            let live = self.config.join(name);
            let new = dir.join("new").join(name);
            if let Some(before) = before {
                let old = dir.join("old").join(name);
                // Copies keep the permissions. The content is what was read
                // before, as it may have changed.
                fs::copy(&live, &old)?;
                fsops::write(&old, before.as_bytes())?;
                fs::copy(&live, &new)?;
            } else {
                fsops::write(&dir.join("absent").join(name), b"")?;
            }
            fsops::write(&new, after.as_bytes())?;
            let sum = digest(&SHA256, after.as_bytes());
            fsops::write(&dir.join("sums").join(name), sum.as_ref())?;
        }
        fsops::write(&dir.join("applied.pb"), &apply.encode_to_vec())?;
        let failure = failure(
            apply.revision,
            FailureKind::RolledBack,
            "not confirmed in time, or interrupted before that".into(),
        );
        fsops::write(&dir.join("failed.pb"), &failure.encode_to_vec())?;
        for sub in ["new", "sums", "old", "absent", ""] {
            fsops::sync(&dir.join(sub))?;
        }
        // Now that all is written: going back must not be what fails.
        if is_flash_full() == Some(true) {
            return Err(io::Error::other(
                "less than 0.26 MB of flash would be left, too little to go back safely. \
                 Remove packages that the router does not need",
            ));
        }
        fsops::rename(&dir, &self.state.join("txn"))
    }

    /// Returns the name of a file that is not what the new one was made from.
    fn install(&self, files: &Files) -> io::Result<Option<String>> {
        let new = self.state.join("txn/new");
        // First all of them, as staging takes a while. If services reload while
        // some are in place, they keep running with what is taken back.
        for (name, planned) in files {
            if self.is_edited(name, planned)? {
                return Ok(Some(name.clone()));
            }
        }
        for (name, planned) in files {
            if self.is_edited(name, planned)? {
                return Ok(Some(name.clone()));
            }
            fsops::rename(&new.join(name), &self.config.join(name))?;
        }
        Ok(None)
    }

    /// Whether a file changed since it was read.
    fn is_edited(&self, name: &str, planned: &Planned) -> io::Result<bool> {
        let now = match fs::read(self.config.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            result => Some(result?),
        };
        Ok(now.as_deref() != planned.before.as_deref().map(str::as_bytes))
    }

    fn set_failure(&mut self, failure: &Failure) {
        if let Err(e) = self.write_failure(failure) {
            eprintln!("cannot record failure: {e}");
        }
        self.failed = Some(failure.clone());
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

fn to_value(value: &option::Value) -> Value {
    match value {
        option::Value::Scalar(s) => Value::Scalar(s.clone()),
        option::Value::List(l) => Value::List(l.values.clone()),
    }
}

fn to_uci(section: &PbSection) -> Section {
    let options = section.options.iter();
    Section {
        kind: section.r#type.clone(),
        options: options
            .filter_map(|o| Some((o.name.clone(), to_value(o.value.as_ref()?))))
            .collect(),
    }
}

/// Sets or removes the options of `patch` and leaves the others.
fn patched(mut section: Section, patch: &PbSection) -> Section {
    for option in &patch.options {
        match &option.value {
            Some(value) => section.options.insert(option.name.clone(), to_value(value)),
            None => section.options.remove(&option.name),
        };
    }
    section
}

/// Whether a section on the router has what the server set.
fn is_as_wanted(current: Option<&Section>, wanted: &PbSection) -> bool {
    match current {
        None => wanted.remove,
        Some(_) if wanted.remove => false,
        Some(current) if wanted.patch => {
            current.kind == wanted.r#type && patched(current.clone(), wanted) == *current
        }
        Some(current) => *current == to_uci(wanted),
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

fn list(dir: &Path) -> io::Result<Vec<OsString>> {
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
    use crate::fingerprint::plain;
    use crate::fsops::crash_after;
    use openwrt_mgmt_proto::v1::{Option as PbOption, Package};
    use std::os::unix::fs::MetadataExt;
    use std::time::{Duration, Instant};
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
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match self.try_open() {
                    // A program that another test is starting right now has a
                    // copy of the lock for a moment.
                    Err(e) if e.to_string() == LOCKED && Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    result => return result.unwrap(),
                }
            }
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
                ..Default::default()
            }],
            ..Default::default()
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
        store
            .begin(&change(1, "10.0.0.1"), |_| {})
            .unwrap()
            .unwrap();
        store.commit().unwrap();
        assert_eq!(store.applied_revision(), 1);
        let files = router.files();
        assert!(files["network"].starts_with(NETWORK));
        assert!(files["dhcp"].contains("10.0.0.1"));

        let empty = Apply {
            revision: 2,
            ..Default::default()
        };
        store.begin(&empty, |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        assert_eq!(router.files()["network"], NETWORK);
        assert!(!router.files()["dhcp"].contains("tv"));
    }

    #[test]
    fn failed_revision_is_refused_until_a_newer_one() {
        let router = Router::new();
        let before = router.files();
        let (mut store, _) = router.open();
        store
            .begin(&change(5, "10.0.0.1"), |_| {})
            .unwrap()
            .unwrap();
        assert_eq!(store.recover().unwrap(), Recovered::RolledBack);
        assert_eq!(router.files(), before);
        assert_eq!(store.last_failure().unwrap().revision, 5);
        assert!(
            store
                .begin(&change(5, "10.0.0.1"), |_| {})
                .unwrap()
                .is_err()
        );
        assert_eq!(
            store.last_failure().unwrap().kind(),
            FailureKind::RolledBack
        );
        store
            .begin(&change(6, "10.0.0.1"), |_| {})
            .unwrap()
            .unwrap();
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
        assert!(store.begin(&wan(1, false), |_| {}).unwrap().is_err());
        store.begin(&wan(2, true), |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        let release = Apply {
            revision: 3,
            ..Default::default()
        };
        store.begin(&release, |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        assert!(router.files()["network"].contains("'none'"));
    }

    #[test]
    fn patches_touch_only_their_options() {
        const FIREWALL: &str = "config defaults\n\toption input 'REJECT'\n\nconfig rule\n\toption name 'Ping'\n\toption extra 'x'\n\toption limit '5'\n\nconfig rule\n\toption name 'IGMP'\n";
        let router = Router::new();
        let path = router.0.path().join("config/firewall");
        fs::write(&path, FIREWALL).unwrap();
        let (mut store, _) = router.open();
        let document = store.read("firewall").unwrap();
        let mut rules = document
            .of_kind("rule")
            .map(|(name, s)| store.fingerprints().of(name, s));
        let (ping, igmp) = (rules.next().unwrap(), rules.next().unwrap());
        let mut patch = PbSection {
            patch: true,
            fingerprint: ping,
            ..section("rule", "mgxping", ("target", "DROP"))
        };
        patch.options.push(PbOption {
            name: "limit".into(),
            ..Default::default()
        });
        let removal = PbSection {
            remove: true,
            fingerprint: igmp,
            r#type: "rule".into(),
            name: "mgxigmp".into(),
            ..Default::default()
        };
        let apply = |revision, sections: &[PbSection]| Apply {
            revision,
            packages: vec![Package {
                name: "firewall".into(),
                sections: sections.into(),
            }],
            ..Default::default()
        };
        let both = [patch.clone(), removal];
        store.begin(&apply(1, &both), |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        let now = router.files()["firewall"].clone();
        assert!(
            now.starts_with("config defaults\n\toption input 'REJECT'\n\nconfig rule 'mgxping'")
        );
        assert!(now.contains("option extra 'x'") && now.contains("option target 'DROP'"));
        assert!(!now.contains("limit") && !now.contains("IGMP"));
        assert!(!store.owns("firewall", "mgxping"));

        // The same again changes nothing, although the fingerprints are old.
        store.begin(&apply(2, &both), |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        assert_eq!(router.files()["firewall"], now);

        // Other options are not ours, but this one is.
        fs::write(&path, now.replace("extra 'x'", "extra 'y'")).unwrap();
        assert!(store.local_changes().is_empty());
        fs::write(&path, now.replace("DROP", "ACCEPT")).unwrap();
        assert_eq!(store.local_changes(), ["firewall.mgxping"]);
        fs::write(&path, &now).unwrap();

        // Letting go leaves things as they are.
        store.begin(&apply(3, &[]), |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        assert_eq!(router.files()["firewall"], now);

        // What is gone, or not what the admin saw, is left alone.
        patch.name = "mgxother".into();
        let failure = store.begin(&apply(4, &[patch.clone()]), |_| {}).unwrap();
        assert_eq!(failure.unwrap_err().kind(), FailureKind::LocalChanges);
        patch.name = "mgxping".into();
        let failure = store.begin(&apply(5, &[patch]), |_| {}).unwrap();
        assert_eq!(failure.unwrap_err().kind(), FailureKind::LocalChanges);
        assert_eq!(router.files()["firewall"], now);
    }

    /// With the plain hash that agents reported before, and with the one of now.
    #[test]
    fn a_change_from_before_the_key_still_works() {
        let router = Router::new();
        let path = router.0.path().join("config/network");
        let network = NETWORK.to_string() + "\toption password 'secret'\n";
        fs::write(&path, &network).unwrap();
        let key = router.0.path().join("state/fingerprint.key");
        let patch = |revision, fingerprint: &[u8]| Apply {
            revision,
            packages: vec![Package {
                name: "network".into(),
                sections: vec![PbSection {
                    patch: true,
                    fingerprint: fingerprint.into(),
                    ..section("interface", "wan", ("proto", "none"))
                }],
            }],
            ..Default::default()
        };
        let (store, _) = router.open();
        let wan = store.read("network").unwrap().get("wan").unwrap().cloned();
        let old = plain(&wan.unwrap());
        assert!(!key.exists());
        drop(store);

        // The agent is updated while one is on trial, and the next one was queued already.
        let (mut store, _) = router.open();
        store.begin(&patch(1, &old), |_| {}).unwrap().unwrap();
        fs::remove_file(&key).unwrap();
        drop(store);
        let (mut store, recovered) = router.open();
        assert_eq!(recovered, Recovered::RolledBack);
        assert!(!key.exists(), "it would wait for randomness at boot");
        assert_eq!(router.files()["network"], network);
        assert!(store.begin(&patch(2, &old[1..]), |_| {}).unwrap().is_err());
        store.begin(&patch(3, &old), |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        assert!(key.exists());

        // Another key is no change, neither here nor for what the server has set.
        for damaged in [&b""[..], b"half of it"] {
            drop(store);
            fs::write(&key, damaged).unwrap();
            (store, _) = router.open();
            assert!(store.local_changes().is_empty());
            let next = store.applied_revision() + 1;
            store.begin(&patch(next, &old), |_| {}).unwrap().unwrap();
            store.commit().unwrap();
        }
    }

    /// As radios were once.
    #[test]
    fn a_section_can_be_given_back_except_for_some_options() {
        let router = Router::new();
        let (mut store, _) = router.open();
        let apply = |revision, section| Apply {
            revision,
            packages: vec![Package {
                name: "network".into(),
                sections: vec![section],
            }],
            ..Default::default()
        };
        let whole = PbSection {
            adopt: true,
            ..section("interface", "wan", ("proto", "none"))
        };
        store
            .begin(&apply(1, whole.clone()), |_| {})
            .unwrap()
            .unwrap();
        store.commit().unwrap();
        let path = router.0.path().join("config/network");
        let applied = fs::read_to_string(&path).unwrap();
        let patch = PbSection {
            patch: true,
            ..section("interface", "wan", ("proto", "none"))
        };
        store
            .begin(&apply(2, patch.clone()), |_| {})
            .unwrap()
            .unwrap();
        store.commit().unwrap();
        assert_eq!(router.files()["network"], applied);

        // Now an admin may add to it, also what the server could not set.
        let edited = format!("{applied}\toption unknown '1'\n");
        fs::write(&path, &edited).unwrap();
        assert!(store.local_changes().is_empty());
        store.begin(&apply(3, patch), |_| {}).unwrap().unwrap();
        assert_eq!(router.files()["network"], edited);
        store.recover().unwrap();
        assert_eq!(router.files()["network"], edited);
        store.begin(&apply(4, whole), |_| {}).unwrap().unwrap();
        store.commit().unwrap();
        assert_eq!(router.files()["network"], applied);
    }

    #[test]
    fn local_changes_are_not_overwritten_silently() {
        let router = Router::new();
        let (mut store, _) = router.open();
        store
            .begin(&change(1, "10.0.0.1"), |_| {})
            .unwrap()
            .unwrap();
        store.commit().unwrap();
        let path = router.0.path().join("config/dhcp");
        let edited = fs::read_to_string(&path).unwrap().replace("0.1", "0.9");
        fs::write(&path, edited).unwrap();

        let failure = store
            .begin(&change(2, "10.0.0.2"), |_| {})
            .unwrap()
            .unwrap_err();
        assert_eq!(failure.kind(), FailureKind::LocalChanges);
        assert!(router.files()["dhcp"].contains("10.0.0.9"));

        let mut forced = change(3, "10.0.0.2");
        forced.overwrite_local_changes = true;
        store.begin(&forced, |_| {}).unwrap().unwrap();
        assert!(router.files()["dhcp"].contains("10.0.0.2"));
    }

    /// Loses power at every file operation of an apply, and again at every
    /// operation of the recovery. The router must end up entirely on the old or
    /// entirely on the new config, and the state must agree.
    #[test]
    fn power_loss_anywhere_leaves_old_or_new() {
        let before = Router::new();
        let (mut store, _) = before.open();
        store
            .begin(&change(1, "10.0.0.1"), |_| {})
            .unwrap()
            .unwrap();
        store.commit().unwrap();
        let old = before.files();

        let mut outcomes = [0, 0];
        for confirm in [false, true] {
            for first in 0.. {
                let crashed = before.copy();
                let (mut store, _) = crashed.open();
                crash_after(Some(first));
                let mut finished =
                    matches!(store.begin(&change(2, "10.0.0.2"), |_| {}), Ok(Ok(())));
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
    fn edits_while_staging_stay() {
        let router = Router::new();
        let path = |name| router.0.path().join("config").join(name);
        let (mut store, _) = router.open();
        let edited = format!("{NETWORK}\toption metric '5'\n");
        // One that is there already, and one that both create.
        for (revision, name) in [(1, "network"), (2, "dhcp")] {
            let mut before = router.files();
            let result = store.begin(&change(revision, "10.0.0.1"), |files| {
                assert_eq!(files, ["dhcp", "network"]);
                fs::write(path(name), &edited).unwrap();
            });
            let failure = result.unwrap().unwrap_err();
            assert_eq!(failure.kind(), FailureKind::LocalChanges);
            assert!(failure.reason.starts_with(name), "{failure:?}");
            before.insert(name.into(), edited.clone());
            assert_eq!(router.files(), before);
            let (_, recovered) = router.copy().open();
            assert_eq!(recovered, Recovered::Nothing);
            assert_eq!(store.last_failure(), Some(&failure));
        }
        assert!(!router.0.path().join("state/edited").exists());
        // Files that come before it are not even touched.
        fs::write(path("dhcp"), "").unwrap();
        let inode = || fs::metadata(path("dhcp")).unwrap().ino();
        let before = inode();
        let edited = edited + "\toption mtu '1400'\n";
        let result = store.begin(&change(3, "10.0.0.1"), |_| {
            fs::write(path("network"), &edited).unwrap();
        });
        assert!(result.unwrap().is_err());
        assert_eq!(inode(), before);
        // The next one takes them into account.
        store
            .begin(&change(4, "10.0.0.1"), |_| {})
            .unwrap()
            .unwrap();
        assert!(router.files()["network"].starts_with(&edited));
    }

    #[test]
    fn edits_during_the_test_are_kept_apart() {
        let begun = Router::new();
        let before = begun.files();
        let (mut store, _) = begun.open();
        store
            .begin(&change(1, "10.0.0.1"), |_| {})
            .unwrap()
            .unwrap();
        let mut edited = begun.files();
        for (name, content) in &mut edited {
            content.push_str("# mine\n");
            fs::write(begun.0.path().join("config").join(name), content).unwrap();
        }
        let kept = |router: &Router| -> BTreeMap<String, String> {
            let entries = fs::read_dir(router.0.path().join("state/edited")).unwrap();
            entries
                .map(|e| e.unwrap())
                .map(|e| (e.file_name().into_string().unwrap(), e.path()))
                .map(|(name, path)| (name, fs::read_to_string(path).unwrap()))
                .collect()
        };
        // Also if power is lost, and again while recovering from that.
        for first in 0.. {
            let router = begun.copy();
            crash_after(Some(first));
            let recovered = router.try_open().is_ok();
            crash_after(None);
            router.open();
            assert_eq!(router.files(), before, "crash at {first}");
            assert_eq!(kept(&router), edited, "crash at {first}");
            if recovered {
                assert!(first > 10);
                break;
            }
        }
        // Without room for them, the rollback works all the same.
        fs::write(begun.0.path().join("state/edited"), "").unwrap();
        assert_eq!(store.recover().unwrap(), Recovered::RolledBack);
        assert_eq!(begun.files(), before);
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
            store.begin(&apply, |_| {}).unwrap()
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
