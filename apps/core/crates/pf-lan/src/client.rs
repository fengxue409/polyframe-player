//! P61 局域网 Client（手机端）：发现/配对、观看记录双向同步、Peer 取片与播放头 hint

use std::collections::HashSet;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use pf_engine::{HistoryChange, LanPeerRow, PeerSegmentResult, PeerSegmentSource};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::http::{build_client, insecure_client, pinned_client};
use crate::identity::{hex_decode, load_peer_secret, peer_has_pull_secret, save_peer_secret, PeerSecret};
use crate::service::{now_ms, ClientPending, LanService, PEER_ONLINE_MS};

fn wake_notify(svc: &LanService) -> Arc<Notify> {
    svc.client.lock().unwrap_or_else(|p| p.into_inner()).sync_wake.clone()
}

pub fn wake(svc: &LanService) {
    wake_notify(svc).notify_waiters();
}

/// P62：可作为加速来源的对端——本机持有其 token（canPull），在线优先、其次最近见到
fn pull_peers(svc: &LanService) -> Vec<LanPeerRow> {
    let mut peers: Vec<LanPeerRow> = svc
        .engine
        .store()
        .lan_list_peers()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| peer_has_pull_secret(&svc.data_root, &p.id))
        .collect();
    let now = now_ms();
    peers.sort_by_key(|p| {
        let online = p
            .last_seen_at
            .is_some_and(|t| now.saturating_sub(t) < PEER_ONLINE_MS);
        (!online, std::cmp::Reverse(p.last_seen_at.unwrap_or(0)))
    });
    peers
}

/// P63：取片候选来源——持有 secret、非失效、非失联、未熔断；
/// 在线优先；在线来源中已知延迟的按平均延迟升序（未知排后）；其余按最近见到。
fn candidate_peers(svc: &LanService) -> Vec<LanPeerRow> {
    let now = now_ms();
    let (offline, auth_failed, open_breakers, latency) = {
        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
        let now_i = Instant::now();
        c.breaker_until.retain(|_, until| *until > now_i);
        let open: HashSet<String> = c.breaker_until.keys().cloned().collect();
        (
            c.offline_peers.clone(),
            c.auth_failed.clone(),
            open,
            c.peer_latency.clone(),
        )
    };
    let mut peers: Vec<LanPeerRow> = pull_peers(svc)
        .into_iter()
        .filter(|p| !offline.contains(&p.id))
        .filter(|p| !auth_failed.contains_key(&p.id))
        .filter(|p| !open_breakers.contains(&p.id))
        .collect();
    peers.sort_by_key(|p| {
        let online = p
            .last_seen_at
            .is_some_and(|t| now.saturating_sub(t) < PEER_ONLINE_MS);
        let lat_key = match latency.get(&p.id) {
            Some(l) => (0u8, l.avg_ms),
            None => (1u8, 0),
        };
        (!online, lat_key, std::cmp::Reverse(p.last_seen_at.unwrap_or(0)))
    });
    peers
}

fn choose_peer(svc: &LanService) -> Option<LanPeerRow> {
    if !svc.config_snapshot().auto_cache_accel {
        return None;
    }
    candidate_peers(svc).into_iter().next()
}

/// P63：当前生效的加速来源 id（供设置页「当前生效」与多来源展示）
pub fn choose_peer_id(svc: &LanService) -> Option<String> {
    choose_peer(svc).map(|p| p.id)
}

fn peer_base_url(peer: &LanPeerRow) -> Option<String> {
    let addr = peer
        .addresses
        .first()
        .cloned()
        .or_else(|| peer.last_address.clone())?;
    let addr = addr.trim().trim_start_matches("https://").trim_start_matches("http://");
    let addr = addr.trim_end_matches('/');
    if addr.is_empty() {
        None
    } else if addr.contains(':') {
        Some(format!("https://{addr}"))
    } else {
        Some(format!("https://{addr}:{}", crate::service::DEFAULT_HOST_PORT))
    }
}

/// 取（并缓存）固定证书的客户端 + token
fn peer_http(svc: &LanService, peer: &LanPeerRow) -> Option<(reqwest::Client, PeerSecret, String)> {
    let secret = load_peer_secret(&svc.data_root, &peer.id)?;
    let cert_hex = if !secret.cert_hex.is_empty() {
        secret.cert_hex.clone()
    } else {
        peer.cert_hex.clone()
    };
    let key = format!("{}|{}", peer.id, cert_hex);
    let client = {
        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
        match c.http_cache.get(&peer.id) {
            Some((k, cli)) if k == &key => cli.clone(),
            _ => {
                let cli = if cert_hex.is_empty() {
                    insecure_client().ok()?
                } else {
                    let der = hex_decode(&cert_hex)?;
                    pinned_client(&der).ok()?
                };
                c.http_cache.insert(peer.id.clone(), (key, cli.clone()));
                cli
            }
        }
    };
    let base = peer_base_url(peer)?;
    Some((client, secret, base))
}

/// 启动后台同步循环（持有 Weak，避免与 LanService 形成引用环）
pub fn spawn_loops(svc: &Arc<LanService>) {
    let weak = Arc::downgrade(svc);
    tokio::spawn(push_loop(weak));
    let weak = Arc::downgrade(svc);
    tokio::spawn(pull_loop(weak));
}

async fn push_loop(weak: Weak<LanService>) {
    loop {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let Some(svc) = weak.upgrade() else { break };
        let cfg = svc.config_snapshot();
        for peer in pull_peers(&svc) {
            let Some((client, secret, base)) = peer_http(&svc, &peer) else {
                continue;
            };
            let auth = format!("Bearer {}", secret.token);
            // 心跳 + 刷新在线状态（P62：区分 401/403 鉴权失败与网络失联）
            let ping = client
                .get(format!("{base}/lan/v1/ping"))
                .header("authorization", &auth)
                .timeout(Duration::from_millis(1500))
                .send()
                .await;
            let ping_status = ping.as_ref().ok().map(|r| r.status().as_u16());
            let ping_ok = ping_status.is_some_and(|s| (200..300).contains(&s));
            if ping_ok {
                let addr = peer.addresses.first().cloned();
                let _ = svc.engine.store().lan_touch_peer(&peer.id, addr.as_deref());
                let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                c.clear_peer_problem(&peer.id);
                c.online_peer = Some(peer.id.clone());
            } else {
                let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                match ping_status {
                    Some(401) => {
                        c.mark_peer_auth_failed(&peer.id, "对端已解除关联（401），请解除关联后重新配对");
                    }
                    Some(403) => c.mark_peer_auth_failed(&peer.id, "对端拒绝访问（403）"),
                    _ => c.mark_peer_unreachable(&peer.id),
                }
            }
            if !cfg.auto_sync {
                continue;
            }
            // 推送本地积压变更（按批 100）
            for _ in 0..20 {
                let pending = svc.engine.store().history_changes_pending(100).unwrap_or_default();
                if pending.is_empty() {
                    break;
                }
                let seqs: Vec<i64> = pending.iter().map(|c| c.seq).collect();
                let body = json!({ "changes": pending });
                match client
                    .post(format!("{base}/lan/v1/history/push"))
                    .header("authorization", &auth)
                    .json(&body)
                    .timeout(Duration::from_secs(8))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        let _ = svc.engine.store().mark_history_changes_synced(&seqs);
                        if pending.len() < 100 {
                            break;
                        }
                    }
                    Ok(resp) => {
                        let st = resp.status().as_u16();
                        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                        match st {
                            401 => c.mark_peer_auth_failed(
                                &peer.id,
                                "对端已解除关联（401），请解除关联后重新配对",
                            ),
                            403 => c.sync_error =
                                Some("对端拒绝同步（403），请检查对端授权".to_string()),
                            _ => c.sync_error = Some(format!("对端拒绝同步：HTTP {st}")),
                        }
                        break;
                    }
                    Err(e) => {
                        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                        c.mark_peer_unreachable(&peer.id);
                        c.sync_error = Some(format!("无法连接对端：{e}"));
                        break;
                    }
                }
            }
        }
    }
}

async fn pull_loop(weak: Weak<LanService>) {
    loop {
        let Some(svc) = weak.upgrade() else { break };
        let cfg = svc.config_snapshot();
        if !cfg.auto_sync {
            drop(svc);
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        let peers = pull_peers(&svc);
        if peers.is_empty() {
            drop(svc);
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        let notify = {
            let c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
            c.sync_wake.clone()
        };
        let mut any_success = false;
        for peer in peers {
            let Some((client, secret, base)) = peer_http(&svc, &peer) else {
                continue;
            };
            let auth = format!("Bearer {}", secret.token);
            let cursor_key = format!("lan.cursor.{}", peer.id);
            let cursor = svc
                .engine
                .store()
                .setting_get(&cursor_key)
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            let url = format!(
                "{base}/lan/v1/history/changes?since={cursor}&limit=100&waitMs=15000"
            );
            let result = client
                .get(&url)
                .header("authorization", &auth)
                .timeout(Duration::from_secs(20))
                .send()
                .await;
            match result {
                Ok(resp) if resp.status().is_success() => {
                    let Ok(value) = resp.json::<Value>().await else { continue };
                    let changes: Vec<HistoryChange> = value
                        .get("changes")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    let mut applied = 0usize;
                    // reset=true 时 changes 为服务端当前全量快照，仍按 HLC 幂等合并
                    for change in &changes {
                        if svc
                            .engine
                            .store()
                            .apply_remote_history_change(change)
                            .unwrap_or(false)
                        {
                            applied += 1;
                        }
                    }
                    let next = value
                        .get("nextCursor")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(cursor);
                    let _ = svc.engine.store().setting_set(&cursor_key, &next.to_string());
                    let addr = peer.addresses.first().cloned();
                    let _ = svc.engine.store().lan_touch_peer(&peer.id, addr.as_deref());
                    {
                        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                        c.clear_peer_problem(&peer.id);
                        c.last_sync_at = Some(now_ms());
                        c.sync_error = None;
                        c.online_peer = Some(peer.id.clone());
                    }
                    any_success = true;
                    if applied > 0 {
                        svc.emit(
                            "lan.history.updated",
                            json!({ "source": "peer", "count": applied }),
                        );
                    }
                    // 有新变更时立刻继续拉取；否则长轮询本身已等待
                    if applied > 0 || changes.len() >= 100 {
                        continue;
                    }
                }
                Ok(resp) => {
                    let st = resp.status().as_u16();
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    match st {
                        401 => c.mark_peer_auth_failed(
                            &peer.id,
                            "对端已解除关联（401），请解除关联后重新配对",
                        ),
                        // 403 仅表示「同步记录」权限被拒绝，缓存加速仍可用，不标离线
                        403 => {
                            c.sync_error = Some("对端拒绝同步（403），请检查对端授权".to_string())
                        }
                        _ => {
                            c.sync_error = Some(format!("对端拒绝同步：HTTP {st}"));
                            if c.online_peer.as_deref() == Some(peer.id.as_str()) {
                                c.online_peer = None;
                            }
                        }
                    }
                }
                Err(e) => {
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    c.sync_error = Some(format!("无法连接对端：{e}"));
                    c.mark_peer_unreachable(&peer.id);
                    // P63：仅对该来源做 3s 退避，不阻塞其它在线来源取片
                    c.open_peer_breaker(&peer.id, 3);
                }
            }
        }
        if !any_success {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(600)) => {}
                _ = notify.notified() => {}
            }
        }
    }
}

/// 手机发起配对（仅建立请求；结果通过后台轮询写入名册并广播状态）
pub async fn start_pair(
    svc: &Arc<LanService>,
    host: &str,
    port: u16,
    code: &str,
    cert_hex: Option<String>,
) -> Result<Value, (i64, String)> {
    let host_clean = host.trim().trim_start_matches("https://").trim_start_matches("http://");
    let host_clean = host_clean.trim_end_matches('/');
    let (host_ip, port) = if let Some((h, p)) = host_clean.rsplit_once(':') {
        if let Ok(parsed) = p.parse::<u16>() {
            (h.to_string(), parsed)
        } else {
            (host_clean.to_string(), port)
        }
    } else {
        (host_clean.to_string(), port)
    };
    if host_ip.is_empty() {
        return Err((-32602, "对端地址无效".to_string()));
    }
    let client = build_client(cert_hex.as_deref()).map_err(|e| (-32000, e))?;
    let base = format!("https://{}:{}", host_ip, port);
    let cfg = svc.config_snapshot();
    let body = json!({
        "code": code.trim(),
        "device": {
            "id": svc.identity.device_id,
            "name": cfg.device_name,
            "platform": svc.platform,
        }
    });
    let resp = client
        .post(format!("{base}/lan/v1/pair/request"))
        .json(&body)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| {
            let msg = format!("无法连接对端 {host_ip}:{port}：{e}");
            set_pair_error(svc, &msg);
            (-32000, msg)
        })?;
    let status = resp.status();
    let value: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let reason = match status.as_u16() {
            403 => "配对码错误或已过期",
            429 => "配对码尝试次数过多，请在对方设备上重新生成",
            _ => "对端拒绝配对请求",
        };
        set_pair_error(svc, reason);
        return Err((-32000, format!("{reason}：{}", value.get("error").and_then(|v| v.as_str()).unwrap_or(""))));
    }
    let request_id = value
        .get("requestId")
        .and_then(|v| v.as_str())
        .ok_or((-32000, "对端未返回配对请求编号".to_string()))?
        .to_string();
    let expires_at = value.get("expiresAt").and_then(|v| v.as_i64()).unwrap_or(now_ms() + 120_000);
    {
        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
        c.pending_pair = Some(ClientPending {
            request_id: request_id.clone(),
            host: host_ip.clone(),
            port,
            expires_at,
        });
        c.pairing_error = None;
    }
    svc.emit_status();
    let weak = Arc::downgrade(svc);
    let request_id2 = request_id.clone();
    tokio::spawn(async move {
        poll_pair(weak, request_id2, host_ip, port, expires_at, client).await;
    });
    Ok(json!({ "requestId": request_id, "expiresAt": expires_at }))
}

fn set_pair_error(svc: &LanService, msg: &str) {
    {
        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
        c.pairing_error = Some(msg.to_string());
    }
    svc.emit_status();
}

async fn poll_pair(
    weak: Weak<LanService>,
    request_id: String,
    host: String,
    port: u16,
    expires_at: i64,
    client: reqwest::Client,
) {
    let base = format!("https://{host}:{port}");
    loop {
        if now_ms() >= expires_at {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let Some(svc) = weak.upgrade() else { return };
        let resp = client
            .get(format!("{base}/lan/v1/pair/status/{request_id}"))
            .timeout(Duration::from_secs(3))
            .send()
            .await;
        let Ok(resp) = resp else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(value) = resp.json::<Value>().await else { continue };
        if value.get("completed").and_then(|v| v.as_bool()) == Some(true) {
            let token = value.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let cert_hex = value.get("certHex").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let fingerprint = value
                .get("fingerprint")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let peer = value.get("peer").cloned().unwrap_or_default();
            let peer_id = peer.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = peer.get("name").and_then(|v| v.as_str()).unwrap_or("对端").to_string();
            let platform = peer.get("platform").and_then(|v| v.as_str()).unwrap_or("windows").to_string();
            if peer_id.is_empty() || token.is_empty() {
                set_pair_error(&svc, "对端返回的配对信息不完整");
                break;
            }
            let secret = PeerSecret { token, cert_hex: cert_hex.clone() };
            if let Err(e) = save_peer_secret(&svc.data_root, &peer_id, &secret) {
                set_pair_error(&svc, &e);
                break;
            }
            let addr = format!("{host}:{port}");
            let _ = svc.engine.store().lan_upsert_pull_peer(
                &peer_id,
                &name,
                &platform,
                &fingerprint,
                &cert_hex,
                &[addr.clone()],
            );
            let _ = svc.engine.store().lan_touch_peer(&peer_id, Some(&addr));
            {
                let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                c.clear_peer_problem(&peer_id);
                c.note_peer_success(&peer_id);
                c.pending_pair = None;
                c.pairing_error = None;
                c.online_peer = Some(peer_id);
                c.last_sync_at = Some(now_ms());
                c.http_cache.clear();
            }
            wake(&svc);
            svc.emit_status();
            return;
        }
        if value.get("completed").and_then(|v| v.as_bool()) == Some(false)
            && value.get("reason").is_some()
        {
            let reason = match value.get("reason").and_then(|v| v.as_str()).unwrap_or("") {
                "denied" => "对端拒绝了配对请求",
                "expired" => "配对请求已过期，请重新生成配对码",
                _ => "配对失败",
            };
            {
                let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                c.pending_pair = None;
                c.pairing_error = Some(reason.to_string());
            }
            svc.emit_status();
            return;
        }
    }
    if let Some(svc) = weak.upgrade() {
        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
        if c.pending_pair.is_some() {
            c.pending_pair = None;
            c.pairing_error = Some("配对超时，请重试".to_string());
            drop(c);
            svc.emit_status();
        }
    }
}

// ---------- Peer 取片客户端（注入 pf-engine） ----------

pub struct PeerClient {
    pub svc: Weak<LanService>,
}

async fn ensure_session(
    svc: &LanService,
    peer: &LanPeerRow,
    client: &reqwest::Client,
    base: &str,
    secret: &PeerSecret,
    url: &str,
    title: Option<&str>,
    force_new: bool,
    playhead_seq: Option<u64>,
) -> Result<String, u16> {
    let key = (peer.id.clone(), url.to_string());
    if !force_new {
        let existing = {
            let c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
            c.sessions.get(&key).cloned()
        };
        if let Some(sid) = existing {
            return Ok(sid);
        }
    }
    // P61-D：并发取片/播放头提示只允许一个请求创建会话，其余复用结果
    let _creating = svc.session_lock.lock().await;
    if !force_new {
        let existing = {
            let c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
            c.sessions.get(&key).cloned()
        };
        if let Some(sid) = existing {
            return Ok(sid);
        }
    }
    let mut body = json!({
        "url": url,
        "title": title,
        "protocol": "",
    });
    if let Some(seq) = playhead_seq {
        // 首建会话即携带播放头，电脑端辅助任务起播/续播可直接围绕该位置预热
        body["playheadSeq"] = json!(seq);
    }
    // P63：区分网络错误(0) / HTTP 状态（401/403 便于多来源切换时标记失效或跳过）
    let resp = match client
        .post(format!("{base}/lan/v1/peer/session"))
        .header("authorization", format!("Bearer {}", secret.token))
        .json(&body)
        .timeout(Duration::from_millis(6000))
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Err(0),
    };
    if !resp.status().is_success() {
        return Err(resp.status().as_u16());
    }
    let value: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return Err(0),
    };
    let sid = value.get("sessionId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if sid.is_empty() {
        return Err(0);
    }
    {
        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
        c.sessions.insert(key, sid.clone());
    }
    Ok(sid)
}

/// P63：单来源取片结果（用于多来源顺序尝试与按 peer 熔断/切换）
enum PeerFetchOutcome {
    Hit { bytes: Vec<u8>, latency_ms: u64 },
    Miss,
    AuthFailed,
    Forbidden,
    Transport,
    Unavailable,
}

async fn fetch_from_peer(
    svc: &LanService,
    peer: &LanPeerRow,
    url: &str,
    title: Option<&str>,
    seq: u64,
    base_wait: u64,
    probe: bool,
) -> PeerFetchOutcome {
    let Some((client, secret, base)) = peer_http(svc, peer) else {
        return PeerFetchOutcome::Unavailable;
    };
    let auth = format!("Bearer {}", secret.token);
    let key = (peer.id.clone(), url.to_string());
    // P62 后台预取加固 + P63 多来源快速探测：
    //  - 首发来源沿用原等待（代理 600ms / 预取 3000ms；预取最近 5s 被 425 时降到 150ms）
    //  - 后备来源只做短探测（≤200ms；最近 425 则 150ms），命中即返回，未命中快速切换/回退
    let mut req_wait = if probe { base_wait.min(200) } else { base_wait };
    {
        let c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
        if c.last_425
            .get(&key)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
            && (probe || base_wait > 600)
        {
            req_wait = req_wait.min(150);
        }
    }
    for attempt in 0..2 {
        let sid = match ensure_session(
            svc,
            peer,
            &client,
            &base,
            &secret,
            url,
            title,
            attempt > 0,
            Some(seq),
        )
        .await
        {
            Ok(sid) => sid,
            Err(0) => return PeerFetchOutcome::Transport,
            Err(401) => return PeerFetchOutcome::AuthFailed,
            Err(403) => return PeerFetchOutcome::Forbidden,
            Err(_) => return PeerFetchOutcome::Unavailable,
        };
        let target = format!("{base}/lan/v1/peer/session/{sid}/seg/{seq}?waitMs={req_wait}");
        let t0 = Instant::now();
        let resp = client
            .get(&target)
            .header("authorization", &auth)
            .timeout(Duration::from_millis(req_wait + 1200))
            .send()
            .await;
        match resp {
            Ok(resp) if resp.status().is_success() => {
                let Ok(body) = resp.bytes().await else {
                    return PeerFetchOutcome::Transport;
                };
                if body.is_empty() {
                    return PeerFetchOutcome::Miss;
                }
                let latency_ms = ((t0.elapsed().as_micros() as u64 + 999) / 1000).max(1);
                return PeerFetchOutcome::Hit {
                    bytes: body.to_vec(),
                    latency_ms,
                };
            }
            Ok(resp) if resp.status().as_u16() == 410 => {
                // 会话过期/任务被删：清缓存映射后重建一次
                let _ = resp.bytes().await;
                {
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    c.sessions.remove(&key);
                    c.last_425.remove(&key);
                }
                continue;
            }
            Ok(resp) => {
                let status = resp.status().as_u16();
                let _ = resp.bytes().await;
                return match status {
                    401 => PeerFetchOutcome::AuthFailed,
                    403 => PeerFetchOutcome::Forbidden,
                    425 => {
                        let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                        if c.last_425.len() > 64 {
                            c.last_425.clear();
                        }
                        c.last_425.insert(key.clone(), Instant::now());
                        PeerFetchOutcome::Miss
                    }
                    404 => PeerFetchOutcome::Miss,
                    _ if status >= 500 => PeerFetchOutcome::Transport,
                    _ => PeerFetchOutcome::Miss,
                };
            }
            Err(_) => return PeerFetchOutcome::Transport,
        }
    }
    PeerFetchOutcome::Miss
}

#[async_trait::async_trait]
impl PeerSegmentSource for PeerClient {
    async fn fetch_segment(
        &self,
        url: &str,
        title: Option<&str>,
        seq: u64,
        wait_ms: u64,
    ) -> Option<PeerSegmentResult> {
        let svc = self.svc.upgrade()?;
        if !svc.config_snapshot().auto_cache_accel {
            return None;
        }
        let peers = candidate_peers(&svc);
        if peers.is_empty() {
            return None;
        }
        for (idx, peer) in peers.into_iter().enumerate() {
            // 并发请求可能刚给该来源开了熔断：跳过，继续其它来源
            {
                let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                if c.peer_breaker_open(&peer.id) {
                    continue;
                }
            }
            match fetch_from_peer(&svc, &peer, url, title, seq, wait_ms, idx > 0).await {
                PeerFetchOutcome::Hit { bytes, latency_ms } => {
                    let key = (peer.id.clone(), url.to_string());
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    c.note_peer_success(&peer.id);
                    c.record_peer_latency(&peer.id, latency_ms);
                    c.last_425.remove(&key);
                    return Some(PeerSegmentResult { bytes, latency_ms });
                }
                PeerFetchOutcome::Miss => {
                    // 425/404：该来源未命中，继续尝试其它在线来源
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    c.note_peer_success(&peer.id);
                    continue;
                }
                PeerFetchOutcome::AuthFailed => {
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    c.mark_peer_auth_failed(
                        &peer.id,
                        "对端已解除关联（401），请解除关联后重新配对",
                    );
                    continue;
                }
                PeerFetchOutcome::Forbidden => {
                    // 对端未授予缓存加速权限：仅短熔断该来源，不影响其它来源
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    c.open_peer_breaker(&peer.id, 5);
                    continue;
                }
                PeerFetchOutcome::Transport => {
                    let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
                    c.mark_peer_unreachable(&peer.id);
                    c.note_peer_failure(&peer.id);
                    continue;
                }
                // 会话创建失败：尝试下一个来源，不记熔断（可能仅对端任务创建失败）
                PeerFetchOutcome::Unavailable => continue,
            }
        }
        None
    }

    fn hint_playhead(&self, url: &str, title: Option<&str>, seq: u64, total: Option<u64>) {
        let Some(svc) = self.svc.upgrade() else { return };
        if !svc.config_snapshot().auto_cache_accel {
            return;
        }
        // P63：提示发送给当前选中的来源；节流键带 peerId，来源切换后新来源可立即收到提示
        let Some(peer) = choose_peer(&svc) else { return };
        let hint_key = (peer.id.clone(), url.to_string());
        {
            let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            if let Some((last_t, last_seq)) = c.last_hint.get(&hint_key) {
                if *last_seq == seq && now.duration_since(*last_t) < Duration::from_secs(5) {
                    return;
                }
                if now.duration_since(*last_t) < Duration::from_millis(400) {
                    return;
                }
            }
            c.last_hint.insert(hint_key.clone(), (now, seq));
            if c.last_hint.len() > 16 {
                c.last_hint.clear();
                c.last_hint.insert(hint_key, (now, seq));
            }
        }
        let weak = self.svc.clone();
        let url = url.to_string();
        let title = title.map(str::to_string);
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        tokio::spawn(async move {
            let Some(svc) = weak.upgrade() else { return };
            let Some((client, secret, base)) = peer_http(&svc, &peer) else { return };
            let auth = format!("Bearer {}", secret.token);
            let Ok(sid) = ensure_session(
                &svc,
                &peer,
                &client,
                &base,
                &secret,
                &url,
                title.as_deref(),
                false,
                Some(seq),
            )
            .await
            else {
                return;
            };
            let body = json!({ "seq": seq, "total": total });
            let _ = client
                .put(format!("{base}/lan/v1/peer/session/{sid}/playhead"))
                .header("authorization", &auth)
                .json(&body)
                .timeout(Duration::from_millis(1800))
                .send()
                .await;
        });
    }

    fn close_task(&self, url: &str) {
        let Some(svc) = self.svc.upgrade() else { return };
        let removed: Vec<(String, String)> = {
            let mut c = svc.client.lock().unwrap_or_else(|p| p.into_inner());
            let keys: Vec<(String, String)> = c
                .sessions
                .keys()
                .filter(|(_, u)| u == url)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|k| c.sessions.remove(&k).map(|sid| (k.0, sid)))
                .collect()
        };
        if removed.is_empty() {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        tokio::spawn(async move {
            for (peer_id, sid) in removed {
                let peer = match svc.engine.store().lan_get_peer(&peer_id) {
                    Ok(Some(p)) => p,
                    _ => continue,
                };
                let Some((client, secret, base)) = peer_http(&svc, &peer) else {
                    continue;
                };
                let _ = client
                    .delete(format!("{base}/lan/v1/peer/session/{sid}"))
                    .header("authorization", format!("Bearer {}", secret.token))
                    .timeout(Duration::from_millis(1200))
                    .send()
                    .await;
            }
        });
    }
}
