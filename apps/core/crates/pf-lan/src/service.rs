//! P61 局域网运行时：配置、状态、RPC 编排与 Hub/Client 生命周期

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use rand::Rng;
use pf_engine::{CacheStore, EngineEvent, LanPermissions, PeerStats, ProxyInfo, TaskManager};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::identity::{self, Identity};
use crate::{client, discovery, hub};

pub const DEFAULT_HOST_PORT: u16 = 47890;
pub const DEFAULT_DISCOVERY_PORT: u16 = 47891;
pub const PEER_ONLINE_MS: i64 = 45_000;
pub const SESSION_IDLE_SECS: u64 = 600;

pub const URI_PREFIX: &str = "/lan/v1";

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// 本机局域网地址（默认路由出口 IP + 回环，供 UI 展示与手动填地址）
pub fn address_list(port: u16) -> Vec<String> {
    let mut ips: Vec<String> = Vec::new();
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip().to_string();
                if !ip.is_empty() && ip != "0.0.0.0" && !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
    }
    if !ips.iter().any(|ip| ip == "127.0.0.1") {
        ips.push("127.0.0.1".to_string());
    }
    ips.into_iter().map(|ip| format!("{ip}:{port}")).collect()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanConfig {
    pub host_enabled: bool,
    pub host_port: u16,
    pub discovery_port: u16,
    pub assist_enabled: bool,
    /// stream | precache
    pub assist_mode: String,
    pub auto_sync: bool,
    pub auto_cache_accel: bool,
    pub device_name: String,
}

fn setting_bool(store: &CacheStore, key: &str, default: bool) -> bool {
    match store.setting_get(key).as_deref() {
        Some("1" | "true") => true,
        Some("0" | "false") => false,
        _ => default,
    }
}

fn default_device_name(platform: &str) -> String {
    if platform == "android" {
        "Android 手机".to_string()
    } else if let Ok(name) = std::env::var("COMPUTERNAME") {
        if !name.trim().is_empty() {
            return name;
        }
        "聚影电脑".to_string()
    } else {
        "聚影电脑".to_string()
    }
}

impl LanConfig {
    fn load(store: &CacheStore, platform: &str) -> Self {
        let device_name = {
            let saved = store.local_device_name();
            if saved.trim().is_empty() {
                let name = default_device_name(platform);
                let _ = store.set_local_device_name(&name);
                name
            } else {
                saved
            }
        };
        let assist_mode = match store.setting_get("lan.assist_mode").as_deref() {
            Some("precache") => "precache".to_string(),
            _ => "stream".to_string(),
        };
        Self {
            host_enabled: setting_bool(store, "lan.host_enabled", false),
            host_port: store
                .setting_get("lan.host_port")
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|p| *p >= 1024)
                .unwrap_or(DEFAULT_HOST_PORT),
            discovery_port: store
                .setting_get("lan.discovery_port")
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|p| *p >= 1024)
                .unwrap_or(DEFAULT_DISCOVERY_PORT),
            assist_enabled: setting_bool(store, "lan.assist_enabled", true),
            assist_mode,
            auto_sync: setting_bool(store, "lan.auto_sync", true),
            auto_cache_accel: setting_bool(store, "lan.auto_cache_accel", true),
            device_name,
        }
    }

    fn save(&self, store: &CacheStore) {
        let _ = store.setting_set("lan.host_enabled", if self.host_enabled { "1" } else { "0" });
        let _ = store.setting_set("lan.host_port", &self.host_port.to_string());
        let _ = store.setting_set("lan.discovery_port", &self.discovery_port.to_string());
        let _ = store.setting_set("lan.assist_enabled", if self.assist_enabled { "1" } else { "0" });
        let _ = store.setting_set("lan.assist_mode", &self.assist_mode);
        let _ = store.setting_set("lan.auto_sync", if self.auto_sync { "1" } else { "0" });
        let _ = store.setting_set(
            "lan.auto_cache_accel",
            if self.auto_cache_accel { "1" } else { "0" },
        );
        let _ = store.set_local_device_name(&self.device_name);
    }
}

#[derive(Debug, Clone)]
pub struct PairCode {
    pub code: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub enum PairState {
    Pending,
    Approved { token: String },
    Denied,
}

#[derive(Debug, Clone)]
pub struct PendingPair {
    pub request_id: String,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub address: String,
    pub expires_at: i64,
    pub state: PairState,
}

#[derive(Debug, Clone)]
pub struct PeerSession {
    pub id: String,
    pub device_id: String,
    pub url: String,
    pub title: Option<String>,
    pub protocol: String,
    pub task_id: Option<String>,
    pub creating: bool,
    pub playhead: Option<u64>,
    pub created_at: Instant,
    pub last_active: Instant,
}

pub struct HubState {
    pub running: bool,
    pub listen_error: Option<String>,
    pub shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    pub responder_tx: Option<tokio::sync::watch::Sender<bool>>,
    pub accept_task: Option<tokio::task::JoinHandle<()>>,
    pub responder_task: Option<tokio::task::JoinHandle<()>>,
    pub pair_code: Option<PairCode>,
    pub pair_failures: u32,
    pub pending: HashMap<String, PendingPair>,
    pub sessions: HashMap<String, PeerSession>,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            running: false,
            listen_error: None,
            shutdown_tx: None,
            responder_tx: None,
            accept_task: None,
            responder_task: None,
            pair_code: None,
            pair_failures: 0,
            pending: HashMap::new(),
            sessions: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClientPending {
    pub request_id: String,
    pub host: String,
    pub port: u16,
    pub expires_at: i64,
}

/// P62：本机作为服务端（Hub）向对端供片的运行期统计
#[derive(Default)]
pub struct ServeState {
    pub total_hits: u64,
    pub total_bytes: u64,
    /// session_id -> (hits, bytes)
    pub sessions: HashMap<String, (u64, u64)>,
}

/// P63：按 peer 实测的取片延迟（成功命中才采样，平均为 EWMA 0.8/0.2）
#[derive(Debug, Clone, Copy, Default)]
pub struct PeerLatency {
    pub avg_ms: u64,
    pub last_ms: u64,
}

pub struct ClientState {
    pub pending_pair: Option<ClientPending>,
    pub pairing_error: Option<String>,
    pub last_sync_at: Option<i64>,
    pub sync_error: Option<String>,
    pub online_peer: Option<String>,
    pub sync_wake: Arc<Notify>,
    /// (peer_id -> (cert_hex, client))
    pub http_cache: HashMap<String, (String, reqwest::Client)>,
    /// (peer_id, url) -> session id（P62：避免多对端/切换时把 A 的会话发给 B）
    pub sessions: HashMap<(String, String), String>,
    /// P63：(peer_id, url) -> 最近一次播放头 hint（按来源分别节流，切换来源后可立即提示）
    pub last_hint: HashMap<(String, String), (Instant, u64)>,
    /// (peer_id, url) -> 最近一次 425 未命中时间（P62 后台预取负缓存）
    pub last_425: HashMap<(String, String), Instant>,
    /// P62：心跳/同步失联的对端（立即影响 UI 在线状态，心跳恢复清除）
    pub offline_peers: HashSet<String>,
    /// P62：鉴权失败（401/403）的对端 id → 提示文案（需重新配对）
    pub auth_failed: HashMap<String, String>,
    /// P63：按 peer 维度的连续失败计数与熔断截止时间（单个来源故障不影响其他来源）
    pub peer_failures: HashMap<String, u32>,
    pub breaker_until: HashMap<String, Instant>,
    /// P63：按 peer 维度的实测延迟（用于多来源按速度排序）
    pub peer_latency: HashMap<String, PeerLatency>,
}

impl Default for ClientState {
    fn default() -> Self {
        Self {
            pending_pair: None,
            pairing_error: None,
            last_sync_at: None,
            sync_error: None,
            online_peer: None,
            sync_wake: Arc::new(Notify::new()),
            http_cache: HashMap::new(),
            sessions: HashMap::new(),
            last_hint: HashMap::new(),
            last_425: HashMap::new(),
            offline_peers: HashSet::new(),
            auth_failed: HashMap::new(),
            peer_failures: HashMap::new(),
            breaker_until: HashMap::new(),
            peer_latency: HashMap::new(),
        }
    }
}

impl ClientState {
    /// 心跳/同步恢复正常：清除失联与鉴权失败标记（若错误仅来自鉴权失败则一并清除）
    pub fn clear_peer_problem(&mut self, peer_id: &str) {
        let had_auth = self.auth_failed.remove(peer_id).is_some();
        self.offline_peers.remove(peer_id);
        if had_auth
            && self
                .sync_error
                .as_deref()
                .is_some_and(|m| m.contains("解除关联") || m.contains("拒绝访问"))
        {
            self.sync_error = None;
        }
    }

    /// 网络失败/心跳失败：立即标记离线（UI 不再等 45s TTL）
    pub fn mark_peer_unreachable(&mut self, peer_id: &str) {
        self.offline_peers.insert(peer_id.to_string());
        if self.online_peer.as_deref() == Some(peer_id) {
            self.online_peer = None;
        }
    }

    /// 401/403：对端已解除关联或拒绝访问，标记失效并给出提示
    pub fn mark_peer_auth_failed(&mut self, peer_id: &str, msg: &str) {
        self.mark_peer_unreachable(peer_id);
        self.sync_error = Some(msg.to_string());
        self.auth_failed.insert(peer_id.to_string(), msg.to_string());
    }

    pub fn is_peer_offline(&self, peer_id: &str) -> bool {
        self.offline_peers.contains(peer_id)
    }

    pub fn peer_auth_error(&self, peer_id: &str) -> Option<String> {
        self.auth_failed.get(peer_id).cloned()
    }

    /// P63：该 peer 是否处于熔断期（到期的熔断会被清理）
    pub fn peer_breaker_open(&mut self, peer_id: &str) -> bool {
        match self.breaker_until.get(peer_id).copied() {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                self.breaker_until.remove(peer_id);
                false
            }
            None => false,
        }
    }

    /// P63：记录一次传输失败；连续 3 次则仅熔断该 peer 15s（返回是否触发熔断）
    pub fn note_peer_failure(&mut self, peer_id: &str) -> bool {
        let count = self.peer_failures.entry(peer_id.to_string()).or_insert(0);
        *count = count.saturating_add(1);
        if *count >= 3 {
            self.breaker_until
                .insert(peer_id.to_string(), Instant::now() + Duration::from_secs(15));
            self.peer_failures.insert(peer_id.to_string(), 0);
            return true;
        }
        false
    }

    /// P63：该 peer 取片/心跳成功，清零失败计数并解除熔断
    pub fn note_peer_success(&mut self, peer_id: &str) {
        self.peer_failures.remove(peer_id);
        self.breaker_until.remove(peer_id);
    }

    /// P63：给单个 peer 开一个短熔断（同步失联退避 / 403 权限拒绝）
    pub fn open_peer_breaker(&mut self, peer_id: &str, secs: u64) {
        self.breaker_until
            .insert(peer_id.to_string(), Instant::now() + Duration::from_secs(secs));
    }

    /// P63：记录该 peer 一次成功取片延迟（EWMA 0.8/0.2）
    pub fn record_peer_latency(&mut self, peer_id: &str, latency_ms: u64) {
        let avg = match self.peer_latency.get(peer_id) {
            Some(prev) => (prev.avg_ms * 4 + latency_ms + 2) / 5,
            None => latency_ms,
        };
        self.peer_latency.insert(
            peer_id.to_string(),
            PeerLatency { avg_ms: avg, last_ms: latency_ms },
        );
    }

    pub fn peer_latency(&self, peer_id: &str) -> Option<PeerLatency> {
        self.peer_latency.get(peer_id).copied()
    }
}

pub struct LanService {
    pub data_root: PathBuf,
    pub engine: Arc<TaskManager>,
    pub proxy: ProxyInfo,
    pub platform: String,
    pub identity: Identity,
    pub config: RwLock<LanConfig>,
    pub hub: Mutex<HubState>,
    pub client: Mutex<ClientState>,
    /// P62：供片统计（总量 + 每会话），总量保留到进程结束
    pub serve: Mutex<ServeState>,
    /// P61-D：手机端 `/peer/session` 创建单飞，避免预取/提示并发时重复建会话
    pub session_lock: tokio::sync::Mutex<()>,
}

impl LanService {
    pub async fn start(
        data_root: PathBuf,
        engine: Arc<TaskManager>,
        proxy: ProxyInfo,
        platform: &str,
    ) -> Result<Arc<Self>, String> {
        let device_id = engine.store().local_device_id();
        let config = LanConfig::load(engine.store(), platform);
        let identity = Identity::load_or_create(&data_root, device_id)?;
        let svc = Arc::new(Self {
            data_root,
            engine,
            proxy,
            platform: platform.to_string(),
            identity,
            config: RwLock::new(config),
            hub: Mutex::new(HubState::default()),
            client: Mutex::new(ClientState::default()),
            serve: Mutex::new(ServeState::default()),
            session_lock: tokio::sync::Mutex::new(()),
        });
        // 注入手机侧 Peer 取片客户端（弱引用，避免 engine -> client -> service -> engine 循环）
        svc.engine
            .set_peer_source(Some(Arc::new(client::PeerClient { svc: Arc::downgrade(&svc) })));
        let enabled = svc.config.read().unwrap_or_else(|p| p.into_inner()).host_enabled;
        if enabled {
            if let Err(e) = hub::start(&svc).await {
                eprintln!("[pf-lan] 局域网服务启动失败: {e}");
                svc.hub.lock().unwrap_or_else(|p| p.into_inner()).listen_error = Some(e);
            }
        }
        client::spawn_loops(&svc);
        Ok(svc)
    }

    pub fn shutdown(&self) {
        hub::stop(self);
        self.engine.set_peer_source(None);
    }

    pub fn config_snapshot(&self) -> LanConfig {
        self.config.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn emit(&self, method: &str, params: Value) {
        self.engine.broadcast_event(EngineEvent::Lan {
            method: method.to_string(),
            params,
        });
    }

    /// P62：Hub 供片命中累计（总累计 + 当前会话）
    pub fn serve_record(&self, sid: &str, bytes: usize) {
        let mut s = self.serve.lock().unwrap_or_else(|p| p.into_inner());
        s.total_hits += 1;
        s.total_bytes += bytes as u64;
        let e = s.sessions.entry(sid.to_string()).or_insert((0, 0));
        e.0 += 1;
        e.1 += bytes as u64;
    }

    /// P62：会话结束/过期时清理 per-session 供片计数（总累计保留）
    pub fn serve_drop_sessions(&self, sids: &[String]) {
        if sids.is_empty() {
            return;
        }
        let mut s = self.serve.lock().unwrap_or_else(|p| p.into_inner());
        for sid in sids {
            s.sessions.remove(sid);
        }
    }

    pub fn status_json(&self) -> Value {
        let cfg = self.config_snapshot();
        let (hosting, listen_error) = {
            let hub = self.hub.lock().unwrap_or_else(|p| p.into_inner());
            (hub.running, hub.listen_error.clone())
        };
        let peers = self.peers_json();
        let pairing = {
            let hub = self.hub.lock().unwrap_or_else(|p| p.into_inner());
            let now = now_ms();
            let incoming: Vec<Value> = hub
                .pending
                .values()
                .filter(|p| p.expires_at > now && matches!(p.state, PairState::Pending))
                .map(|p| {
                    json!({
                        "requestId": p.request_id,
                        "deviceId": p.device_id,
                        "deviceName": p.device_name,
                        "platform": p.platform,
                        "address": p.address,
                        "expiresAt": p.expires_at,
                    })
                })
                .collect();
            let code = hub
                .pair_code
                .as_ref()
                .filter(|c| c.expires_at > now)
                .map(|c| json!({ "code": c.code, "expiresAt": c.expires_at }));
            json!({ "code": code, "incoming": incoming })
        };
        let client_pair = {
            let c = self.client.lock().unwrap_or_else(|p| p.into_inner());
            json!({
                "clientPending": c.pending_pair.as_ref().map(|p| json!({
                    "requestId": p.request_id, "host": p.host, "port": p.port, "expiresAt": p.expires_at
                })),
                "error": c.pairing_error,
                "lastSyncAt": c.last_sync_at,
                "syncError": c.sync_error,
                "onlinePeer": c.online_peer,
            })
        };
        let (serve_total, serve_sessions) = {
            let s = self.serve.lock().unwrap_or_else(|p| p.into_inner());
            ((s.total_hits, s.total_bytes), s.sessions.clone())
        };
        // P63：当前生效的加速来源（多来源时按在线 / 延迟 / 最近见到排序后的首选）
        let active_peer_id = if cfg.auto_cache_accel {
            client::choose_peer_id(self)
        } else {
            None
        };
        let sessions: Vec<Value> = {
            let hub = self.hub.lock().unwrap_or_else(|p| p.into_inner());
            hub.sessions
                .values()
                .map(|s| {
                    let (done, total) = s
                        .task_id
                        .as_deref()
                        .map(|id| {
                            let (d, t, _) = self.engine.store().progress(id);
                            (d, t)
                        })
                        .unwrap_or((0, 0));
                    let (served_hits, served_bytes) =
                        serve_sessions.get(&s.id).copied().unwrap_or((0, 0));
                    json!({
                        "sessionId": s.id,
                        "deviceId": s.device_id,
                        "title": s.title,
                        "url": s.url,
                        "protocol": s.protocol,
                        "taskId": s.task_id,
                        "creating": s.creating,
                        "playhead": s.playhead,
                        "done": done,
                        "total": total,
                        "servedHits": served_hits,
                        "servedBytes": served_bytes,
                    })
                })
                .collect()
        };
        let stats: PeerStats = self.engine.peer_stats();
        let pending = self.engine.store().history_pending_count();
        json!({
            "deviceId": self.identity.device_id,
            "deviceName": cfg.device_name,
            "platform": self.platform,
            "hostEnabled": cfg.host_enabled,
            "hosting": hosting,
            "listenError": listen_error,
            "port": cfg.host_port,
            "discoveryPort": cfg.discovery_port,
            "addresses": address_list(cfg.host_port),
            "fingerprint": self.identity.fingerprint,
            "certHex": self.identity.cert_hex,
            "peers": peers,
            "pairing": pairing,
            "sync": {
                "lastSyncAt": client_pair["lastSyncAt"],
                "pending": pending,
                "error": client_pair["syncError"],
                "clientPending": client_pair["clientPending"],
                "pairingError": client_pair["error"],
                "onlinePeer": client_pair["onlinePeer"],
                "activePeerId": active_peer_id,
            },
            "cache": {
                "hits": stats.hits,
                "misses": stats.misses,
                "bytesSaved": stats.bytes,
                "avgLatencyMs": stats.avg_latency_ms,
                "lastLatencyMs": stats.last_latency_ms,
                "assistEnabled": cfg.assist_enabled,
                "assistMode": cfg.assist_mode,
                "serve": { "hits": serve_total.0, "bytes": serve_total.1 },
                "sessions": sessions,
            },
            "config": cfg,
        })
    }

    pub fn peers_json(&self) -> Vec<Value> {
        let now = now_ms();
        let (offline, auth_failed, latency) = {
            let c = self.client.lock().unwrap_or_else(|p| p.into_inner());
            (c.offline_peers.clone(), c.auth_failed.clone(), c.peer_latency.clone())
        };
        self.engine
            .store()
            .lan_list_peers()
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                // P62：45s TTL 之外的即时失联由客户端心跳状态覆盖
                let online = p
                    .last_seen_at
                    .is_some_and(|ts| now.saturating_sub(ts) < PEER_ONLINE_MS)
                    && !offline.contains(&p.id);
                // P62：能力按凭据派生（secret 文件 = 可取片；token_hash = 可供片）
                let can_pull = identity::peer_has_pull_secret(&self.data_root, &p.id);
                let can_serve = self
                    .engine
                    .store()
                    .lan_peer_token_hash(&p.id)
                    .ok()
                    .flatten()
                    .is_some_and(|h| !h.trim().is_empty());
                json!({
                    "id": p.id,
                    "name": p.name,
                    "platform": p.platform,
                    "role": p.role,
                    "online": online,
                    "lastSeenAt": p.last_seen_at,
                    "address": p.last_address.or_else(|| p.addresses.first().cloned()),
                    "addresses": p.addresses,
                    "permissions": p.permissions,
                    "certFp": p.cert_fp,
                    "createdAt": p.created_at,
                    "canPull": can_pull,
                    "canServe": can_serve,
                    "authError": auth_failed.get(&p.id),
                    "avgLatencyMs": latency.get(&p.id).map(|l| l.avg_ms),
                    "lastLatencyMs": latency.get(&p.id).map(|l| l.last_ms),
                })
            })
            .collect()
    }

    pub fn emit_status(&self) {
        self.emit("lan.status.changed", self.status_json());
    }

    /// `lan.*` RPC 分发（method 去掉 `lan.` 前缀）
    pub async fn handle_rpc(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
    ) -> Result<Value, (i64, String)> {
        match method {
            "status" => Ok(self.status_json()),
            "config.get" => Ok(json!({ "config": self.config_snapshot() })),
            "config.set" => self.rpc_config_set(params).await,
            "pair.start" => self.rpc_pair_start().await,
            "pair.cancel" => {
                self.hub.lock().unwrap_or_else(|p| p.into_inner()).pair_code = None;
                self.emit_status();
                Ok(json!({ "ok": true }))
            }
            "pair.approve" => {
                let request_id = params
                    .get("requestId")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let accept = params.get("accept").and_then(|v| v.as_bool()).unwrap_or(false);
                let permissions = params
                    .get("permissions")
                    .and_then(|v| serde_json::from_value::<LanPermissions>(v.clone()).ok());
                hub::approve_pair(self, &request_id, accept, permissions).await?;
                self.emit_status();
                Ok(json!({ "ok": true }))
            }
            "discover" => {
                let timeout_ms = params
                    .get("timeoutMs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1200)
                    .clamp(200, 5000);
                let port = params
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u16)
                    .filter(|p| *p >= 1024)
                    .unwrap_or_else(|| self.config_snapshot().discovery_port);
                let mut hosts = discovery::probe(
                    std::time::Duration::from_millis(timeout_ms),
                    port,
                    &self.identity.device_id,
                )
                .await;
                // 双角色 PC 会收到自己的发现应答：按 deviceId 过滤自身
                hosts.retain(|h| h.host_id != self.identity.device_id);
                Ok(json!({ "hosts": hosts }))
            }
            "pair.connect" => {
                let host = params
                    .get("host")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or((-32602, "缺少电脑地址 host".to_string()))?
                    .to_string();
                let port = params
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u16)
                    .filter(|p| *p >= 1024)
                    .unwrap_or(DEFAULT_HOST_PORT);
                let code = params
                    .get("code")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or((-32602, "缺少 6 位配对码".to_string()))?
                    .to_string();
                let cert_hex = params.get("certHex").and_then(|v| v.as_str()).map(str::to_string);
                client::start_pair(self, &host, port, &code, cert_hex).await
            }
            "peer.list" => Ok(json!({ "peers": self.peers_json() })),
            "peer.update" => {
                let peer_id = params
                    .get("peerId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or((-32602, "缺少 peerId".to_string()))?;
                let name = params.get("name").and_then(|v| v.as_str());
                let perms = params
                    .get("permissions")
                    .and_then(|v| serde_json::from_value::<LanPermissions>(v.clone()).ok());
                let updated = self
                    .engine
                    .store()
                    .lan_update_peer(peer_id, name, perms.as_ref(), None)
                    .map_err(|e| (-32000, e))?;
                if updated.is_none() {
                    return Err((-32000, "关联设备不存在".to_string()));
                }
                self.emit_status();
                Ok(json!({ "peers": self.peers_json() }))
            }
            "peer.remove" => {
                let peer_id = params
                    .get("peerId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or((-32602, "缺少 peerId".to_string()))?;
                let _ = self.engine.store().lan_remove_peer(peer_id);
                identity::remove_peer_secret(&self.data_root, peer_id);
                let dropped: Vec<String> = {
                    let mut hub = self.hub.lock().unwrap_or_else(|p| p.into_inner());
                    let ids: Vec<String> = hub
                        .sessions
                        .iter()
                        .filter(|(_, s)| s.device_id == peer_id)
                        .map(|(sid, _)| sid.clone())
                        .collect();
                    hub.sessions.retain(|_, s| s.device_id != peer_id);
                    ids
                };
                self.serve_drop_sessions(&dropped);
                {
                    let mut c = self.client.lock().unwrap_or_else(|p| p.into_inner());
                    // P63：只清理被删除对端的会话/缓存/熔断/延迟，不影响其它来源
                    c.http_cache.remove(peer_id);
                    c.sessions.retain(|(pid, _), _| pid != peer_id);
                    c.last_425.retain(|(pid, _), _| pid != peer_id);
                    c.last_hint.retain(|(pid, _), _| pid != peer_id);
                    c.offline_peers.remove(peer_id);
                    c.auth_failed.remove(peer_id);
                    c.peer_failures.remove(peer_id);
                    c.breaker_until.remove(peer_id);
                    c.peer_latency.remove(peer_id);
                    if c.online_peer.as_deref() == Some(peer_id) {
                        c.online_peer = None;
                    }
                }
                self.emit_status();
                Ok(json!({ "ok": true }))
            }
            "sync.now" => {
                client::wake(self);
                Ok(json!({ "ok": true }))
            }
            _ => Err((-32601, format!("method not found: lan.{method}"))),
        }
    }

    async fn rpc_config_set(
        self: &Arc<Self>,
        params: &Value,
    ) -> Result<Value, (i64, String)> {
        let mut cfg = self.config_snapshot();
        let before_running = self.hub.lock().unwrap_or_else(|p| p.into_inner()).running;
        let before_port = cfg.host_port;
        if let Some(v) = params.get("hostEnabled").and_then(|v| v.as_bool()) {
            cfg.host_enabled = v;
        }
        if let Some(v) = params.get("hostPort").and_then(|v| v.as_u64()) {
            if !(1024..=65535).contains(&v) {
                return Err((-32602, "hostPort 需在 1024..=65535".to_string()));
            }
            cfg.host_port = v as u16;
        }
        if let Some(v) = params.get("discoveryPort").and_then(|v| v.as_u64()) {
            if !(1024..=65535).contains(&v) {
                return Err((-32602, "discoveryPort 需在 1024..=65535".to_string()));
            }
            cfg.discovery_port = v as u16;
        }
        if let Some(v) = params.get("assistEnabled").and_then(|v| v.as_bool()) {
            cfg.assist_enabled = v;
        }
        if let Some(v) = params.get("assistMode").and_then(|v| v.as_str()) {
            cfg.assist_mode = if v == "precache" { "precache".into() } else { "stream".into() };
        }
        if let Some(v) = params.get("autoSync").and_then(|v| v.as_bool()) {
            cfg.auto_sync = v;
        }
        if let Some(v) = params.get("autoCacheAccel").and_then(|v| v.as_bool()) {
            cfg.auto_cache_accel = v;
        }
        if let Some(v) = params.get("deviceName").and_then(|v| v.as_str()) {
            let name = v.trim();
            if !name.is_empty() {
                cfg.device_name = name.chars().take(48).collect();
            }
        }
        cfg.save(self.engine.store());
        *self.config.write().unwrap_or_else(|p| p.into_inner()) = cfg.clone();

        let need_restart = cfg.host_port != before_port;
        if need_restart {
            hub::stop(self);
        }
        if cfg.host_enabled && (!before_running || need_restart) {
            if let Err(e) = hub::start(self).await {
                let mut cfg = cfg;
                cfg.host_enabled = false;
                cfg.save(self.engine.store());
                *self.config.write().unwrap_or_else(|p| p.into_inner()) = cfg;
                self.hub.lock().unwrap_or_else(|p| p.into_inner()).listen_error = Some(e.clone());
                self.emit_status();
                return Err((-32000, format!("局域网服务启动失败：{e}")));
            }
        } else if !cfg.host_enabled {
            hub::stop(self);
        }
        client::wake(self);
        self.emit_status();
        Ok(json!({ "config": cfg, "status": self.status_json() }))
    }

    async fn rpc_pair_start(self: &Arc<Self>) -> Result<Value, (i64, String)> {
        let mut cfg = self.config_snapshot();
        if !cfg.host_enabled {
            cfg.host_enabled = true;
            cfg.save(self.engine.store());
            *self.config.write().unwrap_or_else(|p| p.into_inner()) = cfg.clone();
            if let Err(e) = hub::start(self).await {
                cfg.host_enabled = false;
                cfg.save(self.engine.store());
                *self.config.write().unwrap_or_else(|p| p.into_inner()) = cfg;
                self.hub.lock().unwrap_or_else(|p| p.into_inner()).listen_error = Some(e.clone());
                self.emit_status();
                return Err((-32000, format!("局域网服务启动失败：{e}")));
            }
        }
        if !self.hub.lock().unwrap_or_else(|p| p.into_inner()).running {
            let err = self
                .hub
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .listen_error
                .clone()
                .unwrap_or_else(|| "局域网服务未启动".to_string());
            return Err((-32000, err));
        }
        let code = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000));
        let expires_at = now_ms() + 120_000;
        {
            let mut hub = self.hub.lock().unwrap_or_else(|p| p.into_inner());
            hub.pair_failures = 0;
            hub.pair_code = Some(PairCode { code: code.clone(), expires_at });
            // 清掉过期挂起请求
            let now = now_ms();
            hub.pending.retain(|_, p| p.expires_at > now);
        }
        self.emit_status();
        Ok(json!({
            "code": code,
            "expiresAt": expires_at,
            "addresses": address_list(cfg.host_port),
            "port": cfg.host_port,
            "fingerprint": self.identity.fingerprint,
            "certHex": self.identity.cert_hex,
        }))
    }
}

/// 测试/内部使用：升级 Weak<LanService>
pub fn upgrade(weak: &Weak<LanService>) -> Option<Arc<LanService>> {
    weak.upgrade()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{remove_peer_secret, save_peer_secret, PeerSecret};

    fn temp_store(tag: &str) -> (CacheStore, PathBuf) {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pf-lan-svc-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = CacheStore::open(&dir.join("core.db"), dir.join("cache")).unwrap();
        (store, dir)
    }

    #[test]
    fn capability_derived_from_credentials() {
        let (store, dir) = temp_store("cap");
        let perms = LanPermissions::default();
        // 仅本机持有对端 token → canPull
        save_peer_secret(
            &dir,
            "pull-only",
            &PeerSecret { token: "tok1".into(), cert_hex: String::new() },
        )
        .unwrap();
        assert!(identity::peer_has_pull_secret(&dir, "pull-only"));
        assert!(store.lan_peer_token_hash("pull-only").unwrap().is_none());
        // 空 token 不算可拉取
        save_peer_secret(
            &dir,
            "empty-token",
            &PeerSecret { token: " ".into(), cert_hex: String::new() },
        )
        .unwrap();
        assert!(!identity::peer_has_pull_secret(&dir, "empty-token"));
        // 仅对端持有本机 token → canServe
        store
            .lan_upsert_peer(
                "serve-only",
                "Phone",
                "android",
                "client",
                Some("hash1"),
                "",
                "",
                &perms,
                &[],
            )
            .unwrap();
        assert!(!identity::peer_has_pull_secret(&dir, "serve-only"));
        assert_eq!(
            store.lan_peer_token_hash("serve-only").unwrap().as_deref(),
            Some("hash1")
        );
        // 双向：两种凭据齐备
        save_peer_secret(
            &dir,
            "both",
            &PeerSecret { token: "tok2".into(), cert_hex: String::new() },
        )
        .unwrap();
        store
            .lan_upsert_peer("both", "PC2", "windows", "client", Some("hash2"), "", "", &perms, &[])
            .unwrap();
        assert!(identity::peer_has_pull_secret(&dir, "both"));
        assert_eq!(store.lan_peer_token_hash("both").unwrap().as_deref(), Some("hash2"));
        // 解绑移除 secret 后 canPull 归零
        remove_peer_secret(&dir, "pull-only");
        assert!(!identity::peer_has_pull_secret(&dir, "pull-only"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn client_peer_problem_state_marks_and_recovers() {
        let mut c = ClientState::default();
        c.online_peer = Some("p1".into());
        c.mark_peer_unreachable("p1");
        assert!(c.is_peer_offline("p1"));
        assert!(c.online_peer.is_none());
        assert!(c.peer_auth_error("p1").is_none());
        // 401/403：标记失效并写提示
        c.mark_peer_auth_failed("p1", "对端已解除关联（401），请解除关联后重新配对");
        assert!(c.is_peer_offline("p1"));
        assert!(c.peer_auth_error("p1").unwrap().contains("重新配对"));
        assert!(c.sync_error.as_deref().unwrap().contains("401"));
        // 恢复：清失联与鉴权失败，联动清掉鉴权类错误文案
        c.clear_peer_problem("p1");
        assert!(!c.is_peer_offline("p1"));
        assert!(c.peer_auth_error("p1").is_none());
        assert!(c.sync_error.is_none());
        // 非鉴权类错误（如 403 拒绝同步）不被“恢复在线”误清
        let mut c2 = ClientState::default();
        c2.sync_error = Some("对端拒绝同步（403），请检查对端授权".into());
        c2.clear_peer_problem("p2");
        assert!(c2.sync_error.as_deref().unwrap().contains("403"));
    }

    #[test]
    fn peer_breaker_and_latency_are_per_peer() {
        let mut c = ClientState::default();
        // 连续 3 次失败只熔断该 peer
        assert!(!c.note_peer_failure("a"));
        assert!(!c.note_peer_failure("a"));
        assert!(c.note_peer_failure("a"));
        assert!(c.peer_breaker_open("a"));
        assert!(!c.peer_breaker_open("b"));
        // 成功后解除熔断与失败计数
        c.note_peer_success("a");
        assert!(!c.peer_breaker_open("a"));
        // 短熔断也只影响指定 peer（同步失联 3s / 403 权限拒绝 5s）
        c.open_peer_breaker("b", 5);
        assert!(c.peer_breaker_open("b"));
        assert!(!c.peer_breaker_open("a"));
        // 延迟 EWMA：首次取首值，之后 (prev*4 + new + 2)/5
        c.record_peer_latency("a", 100);
        assert_eq!(c.peer_latency("a").unwrap().avg_ms, 100);
        assert_eq!(c.peer_latency("a").unwrap().last_ms, 100);
        c.record_peer_latency("a", 50);
        let l = c.peer_latency("a").unwrap();
        assert_eq!((l.avg_ms, l.last_ms), (90, 50));
        assert!(c.peer_latency("b").is_none());
    }
}
