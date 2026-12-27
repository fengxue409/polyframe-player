//! P61 局域网 Hub（电脑端）：TLS HTTP 服务、配对、历史同步接口、Peer 供片会话

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rand::Rng;
use pf_engine::{CacheMode, HistoryChange, LanPermissions, LanPeerRow};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use crate::http::{
    bearer_token, boxed_full, bytes_response, error_json, json_response, text_response, BoxBody,
};
use crate::service::{
    address_list, now_ms, PairState, PeerSession, PendingPair, LanService, SESSION_IDLE_SECS, URI_PREFIX,
};
use crate::identity::sha256_hex;

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// 启动 Hub 监听（0.0.0.0，TLS + UDP 发现应答）
pub async fn start(svc: &Arc<LanService>) -> Result<(), String> {
    {
        let hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        if hub.running {
            return Ok(());
        }
    }
    let cfg = svc.config_snapshot();
    let listener = TcpListener::bind(("0.0.0.0", cfg.host_port))
        .await
        .map_err(|e| format!("绑定端口 {} 失败: {e}（可能被占用或被防火墙拦截）", cfg.host_port))?;
    let server_config = svc.identity.server_config()?;
    let acceptor = TlsAcceptor::from(server_config);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (responder_tx, responder_rx) = watch::channel(false);

    let responder_task = crate::discovery::spawn_responder(
        cfg.discovery_port,
        cfg.host_port,
        svc.identity.clone(),
        cfg.device_name.clone(),
        svc.platform.clone(),
        responder_rx,
    );

    let svc_clone = svc.clone();
    let accept_task = tokio::spawn(async move {
        let mut rx = shutdown_rx;
        loop {
            tokio::select! {
                _ = rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((tcp, addr)) = accepted else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let svc = svc_clone.clone();
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        let tls = match tokio::time::timeout(Duration::from_secs(8), acceptor.accept(tcp)).await {
                            Ok(Ok(tls)) => tls,
                            _ => return,
                        };
                        let io = TokioIo::new(tls);
                        let svc2 = svc.clone();
                        let service = service_fn(move |req: Request<Incoming>| {
                            let svc = svc2.clone();
                            async move { Ok::<_, std::convert::Infallible>(handle_request(req, svc, addr).await) }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, service)
                            .await;
                    });
                }
            }
        }
    });

    let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
    hub.running = true;
    hub.listen_error = None;
    hub.shutdown_tx = Some(shutdown_tx);
    hub.responder_tx = Some(responder_tx);
    hub.accept_task = Some(accept_task);
    hub.responder_task = Some(responder_task);
    eprintln!(
        "[pf-lan] hub listening on 0.0.0.0:{} ({})",
        cfg.host_port,
        address_list(cfg.host_port).join(", ")
    );
    Ok(())
}

pub fn stop(svc: &LanService) {
    let tasks = {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(tx) = hub.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = hub.responder_tx.take() {
            let _ = tx.send(true);
        }
        hub.running = false;
        hub.pair_code = None;
        hub.pending.clear();
        hub.sessions.clear();
        (
            hub.accept_task.take(),
            hub.responder_task.take(),
        )
    };
    if let Some(t) = tasks.0 {
        t.abort();
    }
    if let Some(t) = tasks.1 {
        t.abort();
    }
    // P62：停止监听后清理 per-session 供片计数（总累计保留）
    svc.serve.lock().unwrap_or_else(|p| p.into_inner()).sessions.clear();
}

/// 配对确认（PC UI 调用）
pub async fn approve_pair(
    svc: &Arc<LanService>,
    request_id: &str,
    accept: bool,
    permissions: Option<LanPermissions>,
) -> Result<(), (i64, String)> {
    let now = now_ms();
    let approved = {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        let Some(req) = hub.pending.get_mut(request_id) else {
            return Err((-32000, "配对请求不存在或已过期".to_string()));
        };
        if req.expires_at <= now || !matches!(req.state, PairState::Pending) {
            return Err((-32000, "配对请求已失效".to_string()));
        }
        if !accept {
            req.state = PairState::Denied;
            None
        } else {
            let token = format!(
                "{:032x}{:032x}",
                rand::thread_rng().gen::<u128>(),
                rand::thread_rng().gen::<u128>()
            );
            let hash = sha256_hex(token.as_bytes());
            let perms = permissions.unwrap_or_default();
            let (device_id, device_name, platform, address) = (
                req.device_id.clone(),
                req.device_name.clone(),
                req.platform.clone(),
                req.address.clone(),
            );
            req.state = PairState::Approved { token: token.clone() };
            hub.pair_code = None;
            hub.pair_failures = 0;
            Some((device_id, device_name, platform, address, token, hash, perms))
        }
    };
    if let Some((device_id, device_name, platform, address, _token, hash, perms)) = approved {
        let addrs = if address.is_empty() { Vec::new() } else { vec![address.clone()] };
        svc.engine
            .store()
            .lan_upsert_peer(
                &device_id,
                &device_name,
                &platform,
                "client",
                Some(&hash),
                "",
                "",
                &perms,
                &addrs,
            )
            .map_err(|e| (-32000, e))?;
        svc.emit_status();
    }
    Ok(())
}

/// 处理单个 TLS HTTP 请求
pub async fn handle_request(
    req: Request<Incoming>,
    svc: Arc<LanService>,
    remote: SocketAddr,
) -> Response<BoxBody> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let headers = req.headers().clone();
    let remote_ip = remote.ip().to_string();
    let body_bytes = if method == Method::POST || method == Method::PUT {
        match req.into_body().collect().await {
            Ok(collected) => {
                let bytes = collected.to_bytes();
                if bytes.len() > MAX_BODY_BYTES {
                    return error_json(StatusCode::PAYLOAD_TOO_LARGE, "payload too large");
                }
                bytes
            }
            Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid body"),
        }
    } else {
        // 未读取 body 的 GET/DELETE：丢弃 Request（读取信息已完成）
        drop(req);
        hyper::body::Bytes::new()
    };

    let Some(rest) = path.strip_prefix(URI_PREFIX) else {
        return text_response(StatusCode::NOT_FOUND, "not found");
    };
    let parts: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    match (method.clone(), parts.as_slice()) {
        (Method::GET, ["info"]) => info_response(&svc),
        (Method::POST, ["pair", "request"]) => pair_request(&svc, &body_bytes, &remote_ip).await,
        (Method::GET, ["pair", "status", rid]) => pair_status(&svc, rid),
        _ => {
            // 以下全部需要设备 token
            let Some(peer) = auth_peer(&svc, &headers) else {
                return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
            };
            match (method, parts.as_slice()) {
                (Method::GET, ["ping"]) => {
                    let _ = svc.engine.store().lan_touch_peer(&peer.id, Some(&remote_ip));
                    json_response(StatusCode::OK, &json!({ "ok": true, "ts": now_ms() }))
                }
                (Method::GET, ["history", "changes"]) => {
                    if !peer.permissions.sync_history {
                        return error_json(StatusCode::FORBIDDEN, "history sync not permitted");
                    }
                    history_changes(&svc, &query).await
                }
                (Method::POST, ["history", "push"]) => {
                    if !peer.permissions.sync_history {
                        return error_json(StatusCode::FORBIDDEN, "history sync not permitted");
                    }
                    history_push(&svc, &peer, &body_bytes).await
                }
                (Method::POST, ["peer", "session"]) => {
                    if !peer.permissions.use_cache {
                        return error_json(StatusCode::FORBIDDEN, "cache accel not permitted");
                    }
                    peer_session_create(&svc, &peer, &body_bytes).await
                }
                (Method::PUT, ["peer", "session", sid, "playhead"]) => {
                    if !peer.permissions.use_cache {
                        return error_json(StatusCode::FORBIDDEN, "cache accel not permitted");
                    }
                    peer_session_playhead(&svc, &peer, sid, &body_bytes).await
                }
                (Method::GET, ["peer", "session", sid, "seg", seq]) => {
                    if !peer.permissions.use_cache {
                        return error_json(StatusCode::FORBIDDEN, "cache accel not permitted");
                    }
                    peer_session_seg(&svc, &peer, sid, seq, &query).await
                }
                (Method::GET, ["peer", "session", sid, "status"]) => {
                    peer_session_status(&svc, &peer, sid).await
                }
                (Method::DELETE, ["peer", "session", sid]) => {
                    peer_session_delete(&svc, &peer, sid)
                }
                _ => text_response(StatusCode::NOT_FOUND, "not found"),
            }
        }
    }
}

fn info_response(svc: &LanService) -> Response<BoxBody> {
    let cfg = svc.config_snapshot();
    json_response(
        StatusCode::OK,
        &json!({
            "service": "polyframe-lan",
            "proto": 1,
            "hostId": svc.identity.device_id,
            "name": cfg.device_name,
            "platform": svc.platform,
            "version": env!("CARGO_PKG_VERSION"),
            "fingerprint": svc.identity.fingerprint,
            "certHex": svc.identity.cert_hex,
            "tcpPort": cfg.host_port,
        }),
    )
}

fn auth_peer(svc: &LanService, headers: &hyper::HeaderMap) -> Option<LanPeerRow> {
    let token = bearer_token(headers)?;
    let hash = sha256_hex(token.as_bytes());
    svc.engine
        .store()
        .lan_peer_by_token_hash(&hash)
        .ok()
        .flatten()
}

async fn pair_request(
    svc: &Arc<LanService>,
    body: &[u8],
    remote_ip: &str,
) -> Response<BoxBody> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid json"),
    };
    let code = value.get("code").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let device = value.get("device").cloned().unwrap_or_default();
    let device_id = device.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let device_name = device.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let platform = device.get("platform").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if device_id.is_empty() || code.is_empty() {
        return error_json(StatusCode::BAD_REQUEST, "missing code/device");
    }
    let now = now_ms();
    let created = {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pair) = hub.pair_code.as_ref() else {
            return error_json(StatusCode::FORBIDDEN, "pairing not started");
        };
        if pair.expires_at <= now {
            hub.pair_code = None;
            return error_json(StatusCode::FORBIDDEN, "pairing code expired");
        }
        if pair.code != code {
            hub.pair_failures += 1;
            if hub.pair_failures >= 5 {
                hub.pair_code = None;
                return error_json(StatusCode::TOO_MANY_REQUESTS, "too many attempts");
            }
            return error_json(StatusCode::FORBIDDEN, "invalid pairing code");
        }
        let request_id = format!("{:032x}", rand::thread_rng().gen::<u128>());
        let expires_at = now + 120_000;
        let pending = PendingPair {
            request_id: request_id.clone(),
            device_id,
            device_name: device_name.clone(),
            platform: platform.clone(),
            address: remote_ip.to_string(),
            expires_at,
            state: PairState::Pending,
        };
        hub.pending.insert(request_id.clone(), pending);
        (request_id, expires_at, device_name)
    };
    svc.emit(
        "lan.pair.incoming",
        json!({
            "requestId": created.0,
            "deviceId": device.get("id").and_then(|v| v.as_str()),
            "deviceName": created.2,
            "platform": platform,
            "address": remote_ip,
            "expiresAt": created.1,
        }),
    );
    svc.emit_status();
    json_response(
        StatusCode::OK,
        &json!({ "requestId": created.0, "expiresAt": created.1 }),
    )
}

fn pair_status(svc: &LanService, request_id: &str) -> Response<BoxBody> {
    let now = now_ms();
    let cfg = svc.config_snapshot();
    let state = {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        hub.pending.retain(|_, p| p.expires_at > now);
        hub.pending.get(request_id).map(|p| p.state.clone())
    };
    match state {
        None => json_response(
            StatusCode::OK,
            &json!({ "completed": false, "reason": "expired" }),
        ),
        Some(PairState::Pending) => {
            json_response(StatusCode::OK, &json!({ "completed": false, "pending": true }))
        }
        Some(PairState::Denied) => {
            json_response(StatusCode::OK, &json!({ "completed": false, "reason": "denied" }))
        }
        Some(PairState::Approved { token }) => json_response(
            StatusCode::OK,
            &json!({
                "completed": true,
                "token": token,
                "peer": {
                    "id": svc.identity.device_id,
                    "name": cfg.device_name,
                    "platform": svc.platform,
                },
                "fingerprint": svc.identity.fingerprint,
                "certHex": svc.identity.cert_hex,
            }),
        ),
    }
}

async fn history_changes(svc: &Arc<LanService>, query: &str) -> Response<BoxBody> {
    let since = query_param(query, "since").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let limit = query_param(query, "limit")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(100)
        .clamp(1, 200);
    let wait_ms = query_param(query, "waitMs")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(25_000);
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        match svc.engine.store().history_changes_since(since, limit) {
            Ok(feed) => {
                if !feed.changes.is_empty() || feed.reset || Instant::now() >= deadline {
                    return json_response(
                        StatusCode::OK,
                        &serde_json::to_value(&feed).unwrap_or_else(|_| json!({})),
                    );
                }
            }
            Err(e) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn history_push(svc: &Arc<LanService>, _peer: &LanPeerRow, body: &[u8]) -> Response<BoxBody> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid json"),
    };
    let changes: Vec<HistoryChange> = match value
        .get("changes")
        .cloned()
        .map(serde_json::from_value)
    {
        Some(Ok(list)) => list,
        _ => return error_json(StatusCode::BAD_REQUEST, "invalid changes"),
    };
    let mut applied = 0usize;
    for change in &changes {
        match svc.engine.store().apply_remote_history_change(change) {
            Ok(true) => applied += 1,
            Ok(false) => {}
            Err(e) => return error_json(StatusCode::BAD_REQUEST, &e),
        }
    }
    if applied > 0 {
        svc.emit(
            "lan.history.updated",
            json!({ "source": "peer", "count": applied }),
        );
    }
    json_response(
        StatusCode::OK,
        &json!({ "accepted": changes.len(), "applied": applied }),
    )
}

fn cache_mode_str(mode: CacheMode) -> &'static str {
    match mode {
        CacheMode::Online => "online",
        CacheMode::Stream => "stream",
        CacheMode::Precache => "precache",
    }
}

fn cleanup_sessions(svc: &LanService, hub: &mut crate::service::HubState) {
    let idle = Duration::from_secs(SESSION_IDLE_SECS);
    let expired: Vec<String> = hub
        .sessions
        .iter()
        .filter(|(_, s)| s.last_active.elapsed() >= idle)
        .map(|(sid, _)| sid.clone())
        .collect();
    if expired.is_empty() {
        return;
    }
    hub.sessions.retain(|_, s| s.last_active.elapsed() < idle);
    svc.serve_drop_sessions(&expired);
}

async fn peer_session_create(
    svc: &Arc<LanService>,
    peer: &LanPeerRow,
    body: &[u8],
) -> Response<BoxBody> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid json"),
    };
    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return error_json(StatusCode::BAD_REQUEST, "invalid url");
    }
    // 直链按扩展/内容判协议；解析页（如站点播放页 /play/xxx）判为 Unknown 也放行，
    // 交给任务探测/页面提取拿到真实分片列表（与手机端 create_task 路径一致）。
    let protocol = match pf_parser::detect(&url) {
        pf_parser::Protocol::Hls => "hls",
        pf_parser::Protocol::Mp4 => "mp4",
        _ => "auto",
    };
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let playhead = value.get("playheadSeq").and_then(|v| v.as_u64());
    let cfg = svc.config_snapshot();
    let existing = svc.engine.store().find_task_id_by_url(&url).ok().flatten();

    if let Some(task_id) = existing {
        if let Some(seq) = playhead {
            svc.engine.note_playhead(&task_id, seq).await;
        }
        let mode = svc.engine.cache_mode_of(&task_id).await;
        let (done, total, _) = svc.engine.store().progress(&task_id);
        let sid = format!("s-{}", uuid::Uuid::new_v4().simple());
        {
            let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
            cleanup_sessions(svc, &mut hub);
            hub.sessions.insert(
                sid.clone(),
                PeerSession {
                    id: sid.clone(),
                    device_id: peer.id.clone(),
                    url: url.clone(),
                    title: title.clone(),
                    protocol: protocol.to_string(),
                    task_id: Some(task_id.clone()),
                    creating: false,
                    playhead,
                    created_at: Instant::now(),
                    last_active: Instant::now(),
                },
            );
        }
        svc.emit_status();
        return json_response(
            StatusCode::OK,
            &json!({
                "sessionId": sid,
                "taskId": task_id,
                "source": "existing",
                "cacheMode": cache_mode_str(mode),
                "total": total,
                "done": done,
            }),
        );
    }

    if !cfg.assist_enabled || !peer.permissions.use_cache {
        return json_response(
            StatusCode::OK,
            &json!({
                "sessionId": "",
                "taskId": Value::Null,
                "source": "none",
                "cacheMode": Value::Null,
                "total": 0,
                "done": 0,
            }),
        );
    }

    let sid = format!("s-{}", uuid::Uuid::new_v4().simple());
    {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        cleanup_sessions(svc, &mut hub);
        hub.sessions.insert(
            sid.clone(),
            PeerSession {
                id: sid.clone(),
                device_id: peer.id.clone(),
                url: url.clone(),
                title: title.clone(),
                protocol: protocol.to_string(),
                task_id: None,
                creating: true,
                playhead,
                created_at: Instant::now(),
                last_active: Instant::now(),
            },
        );
    }
    // 异步创建辅助任务（探测可能耗时，不能阻塞手机端会话返回）
    let engine = svc.engine.clone();
    let proxy = svc.proxy.clone();
    let svc2 = svc.clone();
    let url2 = url.clone();
    let title2 = title.clone();
    let sid2 = sid.clone();
    let mode = if cfg.assist_mode == "precache" { CacheMode::Precache } else { CacheMode::Stream };
    tokio::spawn(async move {
        let result = engine
            .clone()
            .create_task(&url2, title2.clone(), vec![], mode, &proxy)
            .await;
        let apply_playhead = {
            let mut hub = svc2.hub.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(session) = hub.sessions.get_mut(&sid2) {
                session.creating = false;
                match result {
                    Ok(task) => {
                        session.task_id = Some(task.id.clone());
                        session.playhead.map(|seq| (task.id, seq))
                    }
                    Err(e) => {
                        eprintln!("[pf-lan] 辅助任务创建失败: {e}");
                        session.task_id = None;
                        None
                    }
                }
            } else {
                None
            }
        };
        if let Some((task_id, seq)) = apply_playhead {
            svc2.engine.note_playhead(&task_id, seq).await;
        }
        svc2.emit_status();
    });

    svc.emit_status();
    json_response(
        StatusCode::OK,
        &json!({
            "sessionId": sid,
            "taskId": Value::Null,
            "source": "created",
            "cacheMode": cfg.assist_mode,
            "total": 0,
            "done": 0,
        }),
    )
}

fn find_session(
    svc: &LanService,
    peer: &LanPeerRow,
    sid: &str,
) -> Option<PeerSession> {
    let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
    cleanup_sessions(svc, &mut hub);
    let session = hub.sessions.get_mut(sid)?;
    if session.device_id != peer.id {
        return None;
    }
    session.last_active = Instant::now();
    Some(session.clone())
}

async fn peer_session_playhead(
    svc: &Arc<LanService>,
    peer: &LanPeerRow,
    sid: &str,
    body: &[u8],
) -> Response<BoxBody> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid json"),
    };
    let Some(seq) = value.get("seq").and_then(|v| v.as_u64()) else {
        return error_json(StatusCode::BAD_REQUEST, "missing seq");
    };
    let Some(session) = find_session(svc, peer, sid) else {
        return error_json(StatusCode::GONE, "session expired");
    };
    let (task_id, playhead_result) = {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        let Some(s) = hub.sessions.get_mut(sid) else {
            return error_json(StatusCode::GONE, "session expired");
        };
        s.playhead = Some(seq);
        s.last_active = Instant::now();
        (s.task_id.clone(), s.task_id.clone())
    };
    let _ = session.url;
    let mut done = 0;
    let mut total = 0;
    if let Some(task_id) = playhead_result {
        svc.engine.note_playhead(&task_id, seq).await;
        let (d, t, _) = svc.engine.store().progress(&task_id);
        done = d;
        total = t;
    }
    json_response(
        StatusCode::OK,
        &json!({ "ok": true, "taskId": task_id, "done": done, "total": total }),
    )
}

async fn peer_session_seg(
    svc: &Arc<LanService>,
    peer: &LanPeerRow,
    sid: &str,
    seq_raw: &str,
    query: &str,
) -> Response<BoxBody> {
    let Ok(seq) = seq_raw.strip_suffix(".m4s").unwrap_or(seq_raw).parse::<u64>() else {
        return error_json(StatusCode::BAD_REQUEST, "invalid seq");
    };
    let wait_ms = query_param(query, "waitMs")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(600)
        .min(5000);
    let Some(session) = find_session(svc, peer, sid) else {
        return error_json(StatusCode::GONE, "session expired");
    };
    let Some(task_id) = session.task_id.clone() else {
        let pending = session.creating;
        let mut builder = Response::builder()
            .status(if pending { StatusCode::TOO_EARLY } else { StatusCode::NOT_FOUND })
            .header("x-pf-pending", if pending { "1" } else { "0" })
            .header("retry-after", "1")
            .header("content-type", "application/json");
        let body = json!({ "error": if pending { "task probing" } else { "task unavailable" } }).to_string();
        return builder
            .body(boxed_full(hyper::body::Bytes::from(body)))
            .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response error"));
    };
    if !svc.engine.store().task_exists(&task_id) {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        hub.sessions.remove(sid);
        drop(hub);
        svc.serve_drop_sessions(&[sid.to_string()]);
        return error_json(StatusCode::GONE, "task removed");
    }
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        if let Some(bytes) = svc.engine.read_segment(&task_id, seq) {
            // P62：供片命中累计（总量 + 当前会话）
            svc.serve_record(sid, bytes.len());
            return bytes_response(
                bytes,
                &[
                    ("x-pf-source", "cache".to_string()),
                    ("x-pf-task", task_id.clone()),
                ],
            );
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let mut builder = Response::builder()
        .status(StatusCode::TOO_EARLY)
        .header("x-pf-pending", "1")
        .header("retry-after", "1")
        .header("content-type", "application/json");
    builder
        .body(boxed_full(hyper::body::Bytes::from(
            json!({ "error": "segment not cached yet" }).to_string(),
        )))
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}

async fn peer_session_status(svc: &Arc<LanService>, peer: &LanPeerRow, sid: &str) -> Response<BoxBody> {
    let Some(session) = find_session(svc, peer, sid) else {
        return error_json(StatusCode::GONE, "session expired");
    };
    let (done, total, mode) = if let Some(id) = session.task_id.as_deref() {
        let (d, t, _) = svc.engine.store().progress(id);
        let mode = cache_mode_str(svc.engine.cache_mode_of(id).await);
        (d, t, mode)
    } else {
        (0, 0, "pending")
    };
    json_response(
        StatusCode::OK,
        &json!({
            "sessionId": session.id,
            "taskId": session.task_id,
            "protocol": session.protocol,
            "creating": session.creating,
            "playhead": session.playhead,
            "done": done,
            "total": total,
            "cacheMode": mode,
        }),
    )
}

fn peer_session_delete(svc: &Arc<LanService>, peer: &LanPeerRow, sid: &str) -> Response<BoxBody> {
    let removed = {
        let mut hub = svc.hub.lock().unwrap_or_else(|p| p.into_inner());
        match hub.sessions.get(sid) {
            Some(s) if s.device_id == peer.id => {
                hub.sessions.remove(sid);
                true
            }
            _ => false,
        }
    };
    if removed {
        svc.serve_drop_sessions(&[sid.to_string()]);
        svc.emit_status();
    }
    json_response(StatusCode::OK, &json!({ "ok": true }))
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k == key {
            return Some(v.to_string());
        }
    }
    None
}
