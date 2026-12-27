//! UDP 广播发现（手机探测 → 电脑应答）

use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

const PROBE: &str = "pf.discover";
const ANNOUNCE: &str = "pf.announce";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryReply {
    #[serde(rename = "t")]
    pub kind: String,
    pub proto: u8,
    pub host_id: String,
    pub name: String,
    pub platform: String,
    pub tcp_port: u16,
    pub fingerprint: String,
    pub cert_hex: String,
    pub version: String,
    /// 由探测方根据应答来源 IP + tcpPort 回填（announce 报文本身不带）
    #[serde(default)]
    pub address: String,
}

/// 向局域网广播探测并收集应答（同时探测本机回环便于同机测试）
pub async fn probe(timeout: Duration, discover_port: u16, device_id: &str) -> Vec<DiscoveryReply> {
    let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0)).await else {
        return Vec::new();
    };
    let _ = socket.set_broadcast(true);
    let probe = serde_json::json!({
        "t": PROBE, "proto": 1, "deviceId": device_id,
    })
    .to_string();
    let port = discover_port;
    let _ = socket.send_to(probe.as_bytes(), SocketAddr::from((Ipv4Addr::BROADCAST, port))).await;
    let _ = socket.send_to(probe.as_bytes(), SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await;
    let mut found: Vec<DiscoveryReply> = Vec::new();
    let deadline = Instant::now() + timeout;
    let mut buf = vec![0u8; 4096];
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remain = deadline - now;
        match tokio::time::timeout(remain, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, src))) => {
                if let Ok(mut reply) = serde_json::from_slice::<DiscoveryReply>(&buf[..n]) {
                    if reply.kind == ANNOUNCE
                        && reply.proto == 1
                        && !reply.host_id.is_empty()
                        && reply.host_id != device_id
                        && !found.iter().any(|h| h.host_id == reply.host_id)
                    {
                        let port = if reply.tcp_port > 0 { reply.tcp_port } else { crate::service::DEFAULT_HOST_PORT };
                        reply.address = format!("{}:{}", src.ip(), port);
                        found.push(reply);
                    }
                }
            }
            _ => break,
        }
    }
    found
}

/// 电脑端发现应答器：收到 `pf.discover` 单播回复自己的 announce
pub fn spawn_responder(
    discover_port: u16,
    tcp_port: u16,
    identity: crate::identity::Identity,
    name: String,
    platform: String,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let bind = format!("0.0.0.0:{discover_port}");
        let socket = match UdpSocket::bind(&bind).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[pf-lan] 发现端口 {bind} 绑定失败: {e}");
                return;
            }
        };
        let _ = socket.set_broadcast(true);
        let reply = DiscoveryReply {
            kind: ANNOUNCE.to_string(),
            proto: 1,
            host_id: identity.device_id.clone(),
            name,
            platform,
            tcp_port,
            fingerprint: identity.fingerprint.clone(),
            cert_hex: identity.cert_hex.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            address: String::new(),
        };
        let mut buf = vec![0u8; 2048];
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                got = socket.recv_from(&mut buf) => {
                    let Ok((n, src)) = got else { continue };
                    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&buf[..n]) else { continue };
                    if value.get("t").and_then(|v| v.as_str()) != Some(PROBE) {
                        continue;
                    }
                    let body = serde_json::to_vec(&reply).unwrap_or_default();
                    let _ = socket.send_to(&body, src).await;
                }
            }
        }
    })
}
