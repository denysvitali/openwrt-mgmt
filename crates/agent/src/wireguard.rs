//! The router's end of a tunnel. Its key is made here and never leaves the router. It
//! stays when the tunnel goes, as whoever is on the other side knows its public half,
//! and an admin may want to go back.

use crate::fsops;
use crate::report::run;
use crate::store::Store;
use openwrt_mgmt_proto::policy::{WIREGUARD, is_wireguard, is_wireguard_key};
use openwrt_mgmt_proto::v1::{
    Apply, Option as PbOption, WireGuardPeerStatus, WireGuardStatus, option::Value,
};
use ring::rand::{SecureRandom, SystemRandom};
use std::fs;
use std::io;
use std::path::Path;

const MAX_PEERS: usize = 300;

/// Adds the key to a config with a tunnel.
pub fn with_key(apply: &Apply, state: &Path) -> io::Result<Apply> {
    let mut apply = apply.clone();
    let sections = apply.packages.iter_mut().flat_map(|p| &mut p.sections);
    for section in sections.filter(|s| is_wireguard(s)) {
        section.options.push(PbOption {
            name: "private_key".into(),
            value: Some(Value::Scalar(private_key(state)?)),
            ..Default::default()
        });
    }
    Ok(apply)
}

fn private_key(state: &Path) -> io::Result<String> {
    let path = state.join("wireguard.key");
    match fs::read_to_string(&path) {
        Ok(key) if is_wireguard_key(&key) => return Ok(key),
        // A new one for a damaged one: nobody could use that.
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut key = [0; 32];
    let random = SystemRandom::new().fill(&mut key);
    random.map_err(|_| io::Error::other("no randomness"))?;
    // As `wg genkey` does it.
    key[0] &= 248;
    key[31] = key[31] & 127 | 64;
    let key = base64(&key);
    let tmp = state.join("wireguard.key.tmp");
    fsops::write(&tmp, key.as_bytes())?;
    fsops::rename(&tmp, &path)?;
    Ok(key)
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let encode = |chunk: &[u8]| {
        let byte = |i| u32::from(*chunk.get(i).unwrap_or(&0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        [18, 12, 6, 0]
            .into_iter()
            .enumerate()
            .map(move |(i, shift)| match i <= chunk.len() {
                true => char::from(ALPHABET[(bits >> shift & 63) as usize]),
                false => '=',
            })
            .collect::<String>()
    };
    bytes.chunks(3).map(encode).collect()
}

pub fn status(store: &Store) -> Option<WireGuardStatus> {
    (store.owns("network", WIREGUARD)).then(|| parse(&run("wg", &["show", WIREGUARD, "dump"])))
}

/// The first line has the private key, too. The others are the other ends.
fn parse(dump: &str) -> WireGuardStatus {
    let mut lines = dump.lines().map(|l| l.split('\t').collect::<Vec<_>>());
    let public_key = lines
        .next()
        .and_then(|own| own.get(1).map(|k| k.to_string()));
    let peer = |fields: Vec<&str>| match fields[..] {
        [key, _, _, _, handshake, rx, tx, ..] => Some(WireGuardPeerStatus {
            public_key: key.into(),
            last_handshake: handshake.parse().unwrap_or_default(),
            rx_bytes: rx.parse().unwrap_or_default(),
            tx_bytes: tx.parse().unwrap_or_default(),
        }),
        _ => None,
    };
    WireGuardStatus {
        public_key: public_key.unwrap_or_default(),
        peers: lines.filter_map(peer).take(MAX_PEERS).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_one_key_and_keeps_it() {
        assert_eq!(base64(b"any carnal"), "YW55IGNhcm5hbA==");
        assert_eq!(base64(b"any carna"), "YW55IGNhcm5h");
        let dir = tempfile::tempdir().unwrap();
        let key = private_key(dir.path()).unwrap();
        assert!(is_wireguard_key(&key), "{key}");
        assert_eq!(private_key(dir.path()).unwrap(), key);
        fs::write(dir.path().join("wireguard.key"), "").unwrap();
        assert_ne!(private_key(dir.path()).unwrap(), key);
    }

    #[test]
    fn tells_all_but_the_private_key() {
        let status = parse(
            "PRIVATE\tPUBLIC\t51820\toff\n\
             ONE\t(none)\t192.0.2.1:5000\t10.9.0.2/32\t1700000000\t10\t20\toff\n\
             TWO\t(none)\t(none)\t10.9.0.3/32\t0\t0\t0\t25\n",
        );
        assert!(!format!("{status:?}").contains("PRIVATE"));
        assert_eq!(status.public_key, "PUBLIC");
        assert_eq!(status.peers.len(), 2);
        assert_eq!(status.peers[0].last_handshake, 1_700_000_000);
        assert_eq!(
            (status.peers[0].rx_bytes, status.peers[0].tx_bytes),
            (10, 20)
        );
        assert_eq!(parse(""), WireGuardStatus::default());
    }
}
