//! Wire messages, generated from `proto/`.

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/openwrt_mgmt.agent.v1.rs"));
}

/// Between the browser and the server.
pub mod portal {
    include!(concat!(env!("OUT_DIR"), "/openwrt_mgmt.portal.v1.rs"));
}

pub use prost::Message;

pub const PROTOCOL_VERSION: u32 = 1;

/// What `Hello.signature` signs.
pub fn signed_content(host: &str, nonce: &[u8]) -> Vec<u8> {
    let host = host.to_ascii_lowercase();
    [b"openwrt-mgmt agent v1".as_slice(), host.as_bytes(), nonce].join(&0)
}
