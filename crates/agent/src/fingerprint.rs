//! Tells the server whether a section is still the one it saw, also about the parts it must
//! not see. A plain hash of those would allow it to try passwords until one fits, so this
//! takes a key that never leaves the router.
//!
//! Nothing depends on the key for long: the server only compares what one router says. With
//! another key, a change that was made before is refused as if someone had edited the router,
//! and has to be made again. So a key that is damaged or cannot be read is replaced, and one
//! that cannot be stored is only kept in memory.

use crate::fsops;
use crate::uci::Section;
use openwrt_mgmt_proto::v1::Apply;
use ring::digest::{SHA256, digest};
use ring::hmac::{HMAC_SHA256, Key, sign};
use ring::rand::{SecureRandom, SystemRandom};
use std::fs;
use std::path::Path;

/// The key, and then `plain_until`, from the highest byte to the lowest.
const FILE: &str = "fingerprint.key";
const KEY: usize = 32;
/// Revisions from before there was a key have a plain hash. Whoever has the server could still
/// use these to try passwords, but each try takes a new number, so this is how many it gets.
const PLAIN_REVISIONS: u64 = 16;
/// And in each of those. More than any real change has.
const PLAIN_SECTIONS: usize = 64;

pub struct Fingerprints {
    /// `None` if the router cannot make one, and then it says nothing.
    key: Option<Key>,
    plain_until: u64,
}

impl Fingerprints {
    /// `revision` is the highest one that the router has seen. May wait until the system has
    /// randomness, so this must not happen before the network starts.
    pub fn open(state: &Path, revision: u64) -> Self {
        let path = state.join(FILE);
        if let Some(known) = fs::read(&path).ok().and_then(|bytes| Self::parse(&bytes)) {
            return known;
        }
        let mut key = [0; KEY];
        if SystemRandom::new().fill(&mut key).is_err() {
            eprintln!("no randomness for the fingerprints of sections");
            return Self {
                key: None,
                plain_until: 0,
            };
        }
        let plain_until = revision.saturating_add(PLAIN_REVISIONS);
        let tmp = state.join("fingerprint.key.tmp");
        let bytes = [&key[..], &plain_until.to_be_bytes()].concat();
        let saved = fsops::write(&tmp, &bytes).and_then(|()| fsops::rename(&tmp, &path));
        if let Err(e) = saved {
            eprintln!("cannot store the key for the fingerprints of sections: {e}");
            let _ = fsops::remove_file(&tmp);
        }
        Self {
            key: Some(Key::new(HMAC_SHA256, &key)),
            plain_until,
        }
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let (key, plain_until) = bytes.split_at_checked(KEY)?;
        let plain_until = u64::from_be_bytes(plain_until.try_into().ok()?);
        // Some file systems leave zeros after a loss of power.
        key.iter().any(|b| *b != 0).then(|| Self {
            key: Some(Key::new(HMAC_SHA256, key)),
            plain_until,
        })
    }

    /// The name is empty for a section without one. It is part of this, or the server could
    /// create sections with passwords to try, and see which one looks the same.
    pub fn of(&self, name: &str, section: &Section) -> Vec<u8> {
        let content = format!("{name:?} {}", content(section));
        let tag = self.key.as_ref().map(|key| sign(key, content.as_bytes()));
        tag.map(|tag| tag.as_ref().into()).unwrap_or_default()
    }

    /// Whether plain hashes count in a revision.
    pub fn takes_plain(&self, apply: &Apply) -> bool {
        let sections = apply.packages.iter().flat_map(|p| &p.sections);
        apply.revision <= self.plain_until
            && sections.filter(|s| !s.fingerprint.is_empty()).count() <= PLAIN_SECTIONS
    }

    /// Whether this is the content that the server knew.
    pub fn fits(&self, name: &str, section: &Section, expected: &[u8], takes_plain: bool) -> bool {
        !expected.is_empty()
            && (expected == self.of(name, section) || takes_plain && expected == plain(section))
    }
}

fn content(section: &Section) -> String {
    format!("{} {:?}", section.kind, section.options)
}

/// What agents reported before.
pub fn plain(section: &Section) -> Vec<u8> {
    digest(&SHA256, content(section).as_bytes()).as_ref().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uci::Value;
    use openwrt_mgmt_proto::v1::{Package, Section as PbSection};

    fn section(password: &str) -> Section {
        Section {
            kind: "interface".into(),
            options: [("password".into(), Value::Scalar(password.into()))].into(),
        }
    }

    #[test]
    fn nobody_else_can_make_them() {
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let [one, other] = dirs.each_ref().map(|d| Fingerprints::open(d.path(), 0));
        let wan = section("secret");
        assert_eq!(one.of("wan", &wan).len(), 32);
        assert_ne!(one.of("wan", &wan), one.of("wan", &section("Secret")));
        assert_ne!(one.of("wan", &wan), other.of("wan", &wan));
        assert_ne!(one.of("wan", &wan), plain(&wan));
        // It stays, also after a restart.
        assert_eq!(
            Fingerprints::open(dirs[0].path(), 9).of("wan", &wan),
            one.of("wan", &wan)
        );
    }

    /// It may set any option, and choose the name of what it creates.
    #[test]
    fn the_server_cannot_have_guesses_hashed() {
        let dir = tempfile::tempdir().unwrap();
        let known = Fingerprints::open(dir.path(), 0);
        let same = section("secret");
        for name in ["wan", ""] {
            assert_ne!(known.of("mgx1", &same), known.of(name, &same), "{name}");
        }
    }

    #[test]
    fn guesses_run_out() {
        let dir = tempfile::tempdir().unwrap();
        let wan = section("secret");
        Fingerprints::open(dir.path(), 7);
        // Revisions that were seen since do not make it more.
        let known = Fingerprints::open(dir.path(), 20);
        let apply = |revision, sections| Apply {
            revision,
            packages: vec![Package {
                sections: vec![
                    PbSection {
                        fingerprint: plain(&wan),
                        ..Default::default()
                    };
                    sections
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(known.takes_plain(&apply(8, 1)) && known.takes_plain(&apply(23, 64)));
        assert!(!known.takes_plain(&apply(24, 1)) && !known.takes_plain(&apply(8, 65)));
        assert!(known.fits("wan", &wan, &plain(&wan), true));
        assert!(!known.fits("wan", &wan, &plain(&wan), false));
        assert!(known.fits("wan", &wan, &known.of("wan", &wan), false));
        assert!(!known.fits("wan", &wan, &plain(&section("guess")), true));
        assert!(!known.fits("wan", &wan, &[], true));
    }

    #[test]
    fn a_damaged_key_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let wan = section("secret");
        let good = Fingerprints::open(dir.path(), 0).of("wan", &wan);
        let bytes = fs::read(&path).unwrap();
        for bad in [&bytes[..0], &bytes[..20], &bytes[..39], &[0; 40]] {
            fs::write(&path, bad).unwrap();
            let new = Fingerprints::open(dir.path(), 0).of("wan", &wan);
            assert_ne!(new, good);
            assert_eq!(Fingerprints::open(dir.path(), 0).of("wan", &wan), new);
        }
    }

    #[test]
    fn works_without_a_place_for_the_key() {
        let dir = tempfile::tempdir().unwrap();
        // It can neither be read nor replaced.
        fs::create_dir(dir.path().join(FILE)).unwrap();
        fs::write(dir.path().join(FILE).join("x"), "").unwrap();
        for state in [dir.path(), Path::new("/nonexistent")] {
            let known = Fingerprints::open(state, 3);
            let wan = section("secret");
            assert!(known.fits("wan", &wan, &known.of("wan", &wan), false));
        }
        assert!(!dir.path().join("fingerprint.key.tmp").exists());
    }
}
