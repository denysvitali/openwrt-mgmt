//! HTTPS for LuCI, the web interface of the router. OpenWrt only offers it with a
//! certificate, and custom images often lack the tool that makes one.

use crate::fsops;
use crate::report::read;
use crate::store::Store;
use crate::system::{items, ubus};
use crate::uci::{Section, Value};
use openwrt_mgmt_proto::v1::Https;
use rcgen::{
    CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, PKCS_ECDSA_P256_SHA256,
    date_time_ymd,
};
use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What it takes besides a certificate.
const LIBRARY: &str = "/lib/libustream-ssl.so";
/// The same as in the certificates that OpenWrt makes.
const NAME: &str = "OpenWrt";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Some browsers refuse certificates that are valid for longer.
const LIFETIME: Duration = DAY.saturating_mul(397);

/// Its section in the config of OpenWrt's web server.
fn config(store: &Store) -> Option<Section> {
    let config = store.read("uhttpd").ok()?;
    config.get("main").ok()?.cloned()
}

/// Whether it has HTTPS, with the services as ubus lists them.
pub fn https(store: &Store, services: &serde_json::Value) -> Https {
    let is_taken = || config(store).is_some_and(|luci| is_port_taken(&luci, &sockets()));
    state(services, Path::new(LIBRARY).exists(), is_taken)
}

fn state(
    services: &serde_json::Value,
    has_library: bool,
    is_taken: impl FnOnce() -> bool,
) -> Https {
    let servers = services["uhttpd"]["instances"].as_object();
    let mut servers = servers.into_iter().flat_map(|all| all.values()).peekable();
    if servers.peek().is_none() {
        return Https::Unspecified;
    }
    // OpenWrt only tells it the port if all that it takes is there.
    if servers.any(|server| items(&server["command"]).any(|argument| argument == "-s")) {
        Https::On
    } else if is_taken() {
        // First, as the library would only make them compete for it.
        Https::PortTaken
    } else if !has_library {
        Https::Unsupported
    } else {
        Https::Off
    }
}

fn sockets() -> String {
    read("/proc/net/tcp") + &read("/proc/net/tcp6")
}

/// Whether another program waits for connections on the port that LuCI would get.
/// Linux lists sockets as `<number>: <address>:<port> <other side> <state>`, in hex.
fn is_port_taken(luci: &Section, sockets: &str) -> bool {
    let addresses = match luci.options.get("listen_https") {
        Some(Value::List(addresses)) => addresses.join(" "),
        Some(Value::Scalar(addresses)) => addresses.clone(),
        None => return false,
    };
    let port = |address: &str, radix| {
        let port = address.rsplit(':').next()?;
        u16::from_str_radix(port, radix).ok()
    };
    let wanted: Vec<u16> = (addresses.split_whitespace())
        .filter_map(|address| port(address, 10))
        .collect();
    sockets.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        matches!(fields[..], [_, own, _, "0A", ..]
            if port(own, 16).is_some_and(|port| wanted.contains(&port)))
    })
}

/// Makes a certificate if LuCI is told to insist on HTTPS, but does not have it.
/// Returns whether it has to start again for that.
pub fn prepare_https(store: &Store) -> bool {
    let Some(luci) = config(store).filter(|luci| has(luci, "redirect_https", "1")) else {
        return false;
    };
    // Not if another program has the port, as LuCI could take it at the next start
    // of the router. Without the library, the certificate is of use later.
    let state = https(store, &ubus("service", "list"));
    if !matches!(state, Https::Off | Https::Unsupported) {
        return false;
    }
    if let Err(e) = ensure_certificate(store, &luci) {
        eprintln!("no certificate for the web interface: {e}");
    }
    true
}

fn has(luci: &Section, option: &str, value: &str) -> bool {
    luci.options.get(option) == Some(&Value::Scalar(value.into()))
}

/// Never replaces what someone put there.
fn ensure_certificate(store: &Store, luci: &Section) -> Result<(), Box<dyn Error>> {
    let etc = store.config().parent().ok_or("no /etc")?;
    let (key, certificate) = (etc.join("uhttpd.key"), etc.join("uhttpd.crt"));
    let is_free = |path: &Path| !fs::metadata(path).is_ok_and(|file| file.len() > 0);
    let are_usual = has(luci, "key", "/etc/uhttpd.key") && has(luci, "cert", "/etc/uhttpd.crt");
    if !are_usual || !is_free(&key) || !is_free(&certificate) {
        return Ok(());
    }
    let made = make(SystemTime::now())?;
    let new = |path: &Path| path.with_added_extension("new");
    fsops::write(&new(&key), &made.0)?;
    fsops::write(&new(&certificate), &made.1)?;
    // With only a certificate, the web server would not start.
    fsops::rename(&new(&key), &key)?;
    fsops::rename(&new(&certificate), &certificate)?;
    Ok(())
}

/// A key and its certificate.
fn make(now: SystemTime) -> Result<(Vec<u8>, Vec<u8>), Box<dyn Error>> {
    // Of those that every browser takes, the fastest for a small router.
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let mut params = CertificateParams::new([NAME.to_string()])?;
    // Firefox gets slow when it knows many that only have the same name.
    let id = key.public_key_raw()[1..5].iter();
    let id: String = id.map(|byte| format!("{byte:02x}")).collect();
    let name = &mut params.distinguished_name;
    name.push(DnType::OrganizationName, format!("{NAME}{id}"));
    name.push(DnType::CommonName, NAME);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let now = date_time_ymd(1970, 1, 1) + now.duration_since(UNIX_EPOCH)?;
    params.not_before = now - DAY;
    params.not_after = params.not_before + LIFETIME;
    let certificate = params.self_signed(&key)?;
    Ok((key.serialize_der(), certificate.der().to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conn::crypto_provider;
    use crate::fsops::crash_after;
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use tempfile::TempDir;

    const USUAL: &str = "config uhttpd 'main'\n\tlist listen_https '0.0.0.0:443'\n\tlist listen_https '[::]:443'\n\toption redirect_https '1'\n\toption cert '/etc/uhttpd.crt'\n\toption key '/etc/uhttpd.key'\n";

    /// LuCI itself, and someone who is connected to it, but no HTTPS.
    const SOCKETS: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1234 1 81a2b3c4 100 0 0 10 0\n   1: 0101A8C0:01BB 6401A8C0:C350 06 00000000:00000000 03:00000DA2 00000000     0        0 0 3 81a2b3c8\n";
    const NGINX: &str = "   0: 00000000000000000000000000000000:01BB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 5678 1 81a2b3cc 100 0 0 10 0\n";

    /// The directory stands for `/etc`.
    fn router(config: &str) -> (TempDir, Store) {
        let etc = tempfile::tempdir().unwrap();
        fs::create_dir(etc.path().join("config")).unwrap();
        fs::write(etc.path().join("config/uhttpd"), config).unwrap();
        let (store, _) =
            Store::open(&etc.path().join("state"), &etc.path().join("config")).unwrap();
        (etc, store)
    }

    fn files(etc: &TempDir) -> [Option<Vec<u8>>; 2] {
        ["uhttpd.key", "uhttpd.crt"].map(|name| fs::read(etc.path().join(name)).ok())
    }

    fn ensure(store: &Store) -> Result<(), Box<dyn Error>> {
        ensure_certificate(store, &config(store).unwrap())
    }

    #[test]
    fn notices_that_https_is_missing() {
        let with = |command: serde_json::Value, has_library, is_taken| {
            let server = json!({ "running": true, "command": command });
            let list = json!({ "uhttpd": { "instances": { "instance1": server } } });
            state(&list, has_library, || is_taken)
        };
        let all = json!(["uhttpd", "-p", "[::]:80", "-s", "[::]:443", "-q"]);
        assert_eq!(with(all, true, true), Https::On);
        // Without a certificate, it is still told to redirect.
        let some = json!(["uhttpd", "-p", "[::]:80", "-q"]);
        assert_eq!(with(some.clone(), true, false), Https::Off);
        assert_eq!(with(some.clone(), false, false), Https::Unsupported);
        assert_eq!(with(some, false, true), Https::PortTaken);
        // Turned off, or not there.
        for list in [json!({ "uhttpd": { "instances": {} } }), json!({})] {
            assert_eq!(state(&list, true, || false), Https::Unspecified);
        }
    }

    #[test]
    fn notices_who_has_the_port() {
        let (_etc, store) = router(USUAL);
        let mut luci = config(&store).unwrap();
        assert!(!is_port_taken(&luci, SOCKETS));
        assert!(is_port_taken(&luci, &format!("{SOCKETS}{NGINX}")));
        luci.options.remove("listen_https");
        assert!(!is_port_taken(&luci, NGINX));
    }

    #[test]
    fn makes_a_certificate_that_works() {
        let (etc, store) = router(USUAL);
        ensure(&store).unwrap();
        let made = files(&etc);
        let [Some(key), Some(certificate)] = made.clone() else {
            panic!("nothing there");
        };
        let mode = fs::metadata(etc.path().join("uhttpd.key")).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);

        let certificate = CertificateDer::from(certificate);
        let provider = crypto_provider();
        let server = ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.clone()],
                PrivatePkcs8KeyDer::from(key).into(),
            );
        let mut server = ServerConnection::new(Arc::new(server.unwrap())).unwrap();
        let mut known = RootCertStore::empty();
        known.add(certificate).unwrap();
        let client = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(known)
            .with_no_client_auth();
        let name = NAME.try_into().unwrap();
        let mut client = ClientConnection::new(Arc::new(client), name).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let (mut out, mut back) = (Vec::new(), Vec::new());
            client.write_tls(&mut out).unwrap();
            server.read_tls(&mut &*out).unwrap();
            server.process_new_packets().unwrap();
            server.write_tls(&mut back).unwrap();
            client.read_tls(&mut &*back).unwrap();
            client.process_new_packets().unwrap();
        }

        ensure(&store).unwrap();
        assert_eq!(files(&etc), made);
    }

    #[test]
    fn leaves_what_is_there() {
        let (etc, store) = router(&USUAL.replace("/etc/uhttpd.crt", "/etc/ssl/own.crt"));
        ensure(&store).unwrap();
        assert_eq!(files(&etc), [None, None]);
        // Someone may be waiting for a certificate for this key.
        let (etc, store) = router(USUAL);
        fs::write(etc.path().join("uhttpd.key"), "own").unwrap();
        ensure(&store).unwrap();
        assert_eq!(files(&etc), [Some(b"own".to_vec()), None]);
    }

    #[test]
    fn losing_power_leaves_no_certificate_without_a_key() {
        for operations in 0.. {
            let (etc, store) = router(USUAL);
            crash_after(Some(operations));
            let result = ensure(&store);
            crash_after(None);
            let [key, certificate] = files(&etc);
            assert!(key.is_some() || certificate.is_none());
            if result.is_ok() {
                return assert!(certificate.is_some());
            }
        }
    }
}
