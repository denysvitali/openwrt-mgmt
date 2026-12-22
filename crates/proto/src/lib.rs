//! Wire messages, generated from `proto/`.

// prost refers from one package to another by its full path.
mod generated {
    pub mod agent {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/openwrt_mgmt.agent.v1.rs"));
        }
    }
    pub mod portal {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/openwrt_mgmt.portal.v1.rs"));
        }
    }
    pub mod settings {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/openwrt_mgmt.settings.v1.rs"));
        }
    }
}

pub use generated::agent::v1;
/// Between the browser and the server.
pub use generated::portal::v1 as portal;
/// What the server stores. Additive only.
pub use generated::settings::v1 as settings;

pub use prost::Message;

/// 2 added `Report`, without which the server cannot configure a router.
pub const PROTOCOL_VERSION: u32 = 2;

/// What `Hello.signature` signs.
pub fn signed_content(host: &str, nonce: &[u8]) -> Vec<u8> {
    let host = host.to_ascii_lowercase();
    [b"openwrt-mgmt agent v1".as_slice(), host.as_bytes(), nonce].join(&0)
}
