//! Finds names while an upgrade of OpenWrt is not over. Until its packages are back, the
//! config may send all questions to a program that is not there, such as an ad blocker.

use std::fs;
use std::net::ToSocketAddrs;
use std::path::Path;

/// Where OpenWrt's programs look, in memory. `dnsmasq` writes it at each start.
const IN_USE: &str = "/tmp/resolv.conf";
/// What the internet provider said.
const PROVIDED: &str = "/tmp/resolv.conf.d/resolv.conf.auto";

/// Has the router itself, but not its clients, ask the servers of the internet provider if it
/// cannot find this name. Whether it changed something, which ends with a restart of `dnsmasq`.
pub fn repair(name: &str) -> bool {
    if (name, 443).to_socket_addrs().is_ok() {
        return false;
    }
    let done = replace(Path::new(IN_USE), Path::new(PROVIDED));
    if done {
        eprintln!("cannot find {name}, asking the DNS servers of the internet provider");
    }
    done
}

fn replace(in_use: &Path, provided: &Path) -> bool {
    let Ok(new) = fs::read_to_string(provided) else {
        return false;
    };
    let is_server = |line: &str| line.starts_with("nameserver ");
    if !new.lines().any(is_server) || fs::read_to_string(in_use).is_ok_and(|old| old == new) {
        return false;
    }
    // It may be a link to the other one.
    let tmp = in_use.with_extension("openwrt-mgmt");
    fs::write(&tmp, new).is_ok() && fs::rename(&tmp, in_use).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_provider_only_if_it_has_servers() {
        let dir = tempfile::tempdir().unwrap();
        let [in_use, provided] = ["resolv.conf", "auto"].map(|n| dir.path().join(n));
        fs::write(&in_use, "nameserver 127.0.0.1\n").unwrap();
        assert!(!replace(&in_use, &provided));
        fs::write(&provided, "# Interface wan\n").unwrap();
        assert!(!replace(&in_use, &provided));
        let servers = "# Interface wan\nnameserver 192.0.2.53\n";
        fs::write(&provided, servers).unwrap();
        assert!(replace(&in_use, &provided) && !replace(&in_use, &provided));
        assert_eq!(fs::read_to_string(&in_use).unwrap(), servers);
    }
}
