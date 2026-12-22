//! Wire messages, generated from `proto/`.

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/openwrt_mgmt.agent.v1.rs"));
}

pub use prost::Message;

pub const PROTOCOL_VERSION: u32 = 1;
