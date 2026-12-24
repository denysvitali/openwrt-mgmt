//! The router's key pair, and what it tells the server about itself.

use crate::fsops;
use openwrt_mgmt_proto::signed_content;
use openwrt_mgmt_proto::v1::{DeviceInfo, Hello, Status};
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub struct Identity {
    key: Ed25519KeyPair,
    enrollment_token: String,
}

impl Identity {
    /// Loads the key, or creates it on the first start. A key that cannot be
    /// read is an error: replacing it would make this an unknown router.
    pub fn open(state: &Path, enrollment_token: String) -> Result<Self, Box<dyn Error>> {
        let path = state.join("device.key");
        let pkcs8 = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let new = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                    .map_err(|_| "no randomness")?;
                let tmp = state.join("device.key.tmp");
                fsops::write(&tmp, new.as_ref())?;
                fsops::rename(&tmp, &path)?;
                new.as_ref().to_vec()
            }
            Err(e) => return Err(e.into()),
        };
        let key = Ed25519KeyPair::from_pkcs8(&pkcs8)
            .map_err(|e| format!("{} is damaged: {e}", path.display()))?;
        Ok(Self {
            key,
            enrollment_token,
        })
    }

    /// What the portal shows as the key, so that an admin can compare them.
    pub fn fingerprint(&self) -> String {
        let hash = digest(&SHA256, self.key.public_key().as_ref());
        let groups = hash.as_ref()[..8].chunks(2);
        let groups: Vec<_> = groups
            .map(|g| format!("{:02x}{:02x}", g[0], g[1]))
            .collect();
        groups.join(" ")
    }

    pub fn hello(&self, host: &str, nonce: &[u8], status: Status) -> Hello {
        let signature = self.key.sign(&signed_content(host, nonce));
        Hello {
            public_key: self.key.public_key().as_ref().to_vec(),
            signature: signature.as_ref().to_vec(),
            enrollment_token: self.enrollment_token.clone(),
            device: Some(device_info()),
            status: Some(status),
        }
    }
}

/// A line of /etc/openwrt_release.
pub fn release_field(release: &str, name: &str) -> String {
    let mut lines = release.lines();
    let value = lines.find_map(|l| l.strip_prefix(name)?.strip_prefix('='));
    let value = value.map(|v| v.trim_matches(['\'', '"']));
    value.unwrap_or_default().into()
}

fn device_info() -> DeviceInfo {
    let read = |path| fs::read_to_string(path).unwrap_or_default();
    let release = read("/etc/openwrt_release");
    let field = |name: &str| release_field(&release, name);
    DeviceInfo {
        hostname: read("/proc/sys/kernel/hostname").trim().into(),
        model: read("/tmp/sysinfo/model").trim().into(),
        openwrt_release: field("DISTRIB_RELEASE"),
        openwrt_target: field("DISTRIB_TARGET"),
    }
}
