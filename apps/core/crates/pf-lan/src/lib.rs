//! P61 局域网互联：设备发现/配对、观看记录同步、预缓存 Peer 加速

pub mod client;
pub mod discovery;
pub mod http;
pub mod hub;
pub mod identity;
pub mod service;

pub use discovery::DiscoveryReply;
pub use service::{LanConfig, LanService};
