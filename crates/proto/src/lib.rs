//! Wire messages, generated from `proto/`.

// prost refers from one package to another by its full path.
mod generated {
    pub mod agent {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/openwrt_mgmt.agent.v1.rs"));
        }
    }
    pub mod common {
        pub mod v1 {
            include!(concat!(
                env!("OUT_DIR"),
                "/opentelemetry.proto.common.v1.rs"
            ));
        }
    }
    pub mod metrics {
        pub mod v1 {
            include!(concat!(
                env!("OUT_DIR"),
                "/opentelemetry.proto.metrics.v1.rs"
            ));
        }
    }
    pub mod resource {
        pub mod v1 {
            include!(concat!(
                env!("OUT_DIR"),
                "/opentelemetry.proto.resource.v1.rs"
            ));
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

pub mod policy;

pub use generated::agent::v1;
/// Between the browser and the server.
pub use generated::portal::v1 as portal;
/// What the server stores. Additive only.
pub use generated::settings::v1 as settings;

/// OpenTelemetry.
pub mod otel {
    pub use crate::generated::common::v1::{AnyValue, KeyValue, any_value};
    pub use crate::generated::metrics::v1::{
        AggregationTemporality, Gauge, Metric, MetricsData, NumberDataPoint, ResourceMetrics,
        ScopeMetrics, Sum, metric, number_data_point,
    };
}

pub use prost::{Message, Name};

/// All messages, to convert them to JSON.
pub static DESCRIPTORS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/descriptors.bin"));

/// 2 added `Report`, without which the server cannot configure a router, and
/// `Upgrade`. 3 added `Section.patch` and `remove`, Tailscale, `ReadWifi` and
/// versions such as 1.2.3.4. Older agents would misunderstand these, so they
/// must not get them. 4 added `ScanWifi`, which older ones do not answer. 5
/// reports all options of the router's own Wi-Fi, and allows `bridge_isolate`. 6
/// added `Restart` and `ReadLog`. 7 added upgrades of OpenWrt,
/// and reports the channels of radios. 8 added `Limits` and
/// `DisconnectClient`, and allows `macfilter`. 9 installs what some config needs, see
/// `policy::Feature`, and allows traffic shaping with `sqm`, and WireGuard. 10
/// allows times in rules of the firewall, and several passwords on one Wi-Fi. 11
/// allows a network for each of them, and reports which radios can do that. 12 also
/// allows what the full `wpad` needs for it. 13 reads switches with SwOS.
pub const PROTOCOL_VERSION: u32 = 13;

/// What OpenWrt's package of Tailscale needs on flash. It takes about half of
/// this, but a full flash breaks more than Tailscale.
pub const TAILSCALE_STORAGE: u64 = 24 * 1024 * 1024;

/// An update of the agent needs flash for a while, for the new program next to the old one.
/// Measured on JFFS2, that is 1.48 MB with a program of 2.5 MB for MIPS, with what JFFS2
/// keeps for itself. So this stays free. It has to grow with the agent, see `upgrade.rs`.
pub const STORAGE_FOR_UPDATES: u64 = 13 * 1024 * 1024 / 8;
/// What the small one of this project has to find in memory before the first start.
pub const TAILSCALE_MEMORY: u64 = 26 * 1024 * 1024;
/// What it needs there on top if its image does not fit on the flash either.
pub const TAILSCALE_IMAGE: u64 = 5 * 1024 * 1024;

/// The numbers of a version: 1.2.3 is a release, and 1.2.3.4 the fourth change to
/// the agent since then. `None` for anything else, so that a version is safe to
/// use in a URL.
pub fn parse_version(version: &str) -> Option<[u32; 4]> {
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    let parts: Option<Vec<u32>> = (version.split('.'))
        .map(|p| p.parse().ok().filter(|_| digits(p)))
        .collect();
    let mut parts = parts?;
    if parts.len() == 3 {
        parts.push(0);
    }
    parts.try_into().ok()
}

/// What `Hello.signature` signs.
pub fn signed_content(host: &str, nonce: &[u8]) -> Vec<u8> {
    let host = host.to_ascii_lowercase();
    [b"openwrt-mgmt agent v1".as_slice(), host.as_bytes(), nonce].join(&0)
}
