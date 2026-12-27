use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, EventTarget, Manager};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
    sync::{mpsc, oneshot, watch},
    time::{sleep, timeout},
};

type Reply = Result<Value, String>;

#[derive(Clone)]
struct Connection {
    writer: mpsc::Sender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Reply>>>>,
}

pub struct Core {
    state: Mutex<Value>,
    connection: Mutex<Option<Connection>>,
    next_id: AtomicU64,
    stop: watch::Sender<bool>,
    finished: watch::Sender<bool>,
}

impl Default for Core {
    fn default() -> Self {
        Self {
            state: Mutex::new(json!({ "status": "idle" })),
            connection: Mutex::new(None),
            next_id: AtomicU64::new(1),
            stop: watch::channel(false).0,
            finished: watch::channel(false).0,
        }
    }
}

pub fn locate(app: &AppHandle) -> Option<PathBuf> {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../core/target");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PF_CORE_BIN") {
        candidates.push(PathBuf::from(path));
    }
    // 开发态优先用工作区刚编出来的内核；资源目录里的副本只在打包/首次复制时更新，
    // 放在前面会导致改了 core 但 dev 仍在跑旧内核（表现为新 RPC 不存在）。
    if cfg!(debug_assertions) {
        candidates.push(workspace.join("release/pf-core.exe"));
        candidates.push(workspace.join("debug/pf-core.exe"));
    }
    if let Ok(dir) = app.path().resource_dir() {
        candidates.push(dir.join("pf-core/pf-core.exe"));
    }
    if !cfg!(debug_assertions) {
        candidates.push(workspace.join("release/pf-core.exe"));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

impl Core {
    pub fn snapshot(&self) -> Value {
        self.state.lock().unwrap().clone()
    }

    fn publish(&self, app: &AppHandle, status: Value) {
        if let Some(phase) = status["status"].as_str() {
            app.state::<super::Diagnostics>()
                .write("core-status", phase);
        }
        *self.state.lock().unwrap() = status.clone();
        let _ = app.emit_to("main", "pf-status", status);
    }

    pub async fn shutdown(&self) {
        self.stop.send_replace(true);
        let mut finished = self.finished.subscribe();
        let _ = timeout(Duration::from_secs(2), finished.wait_for(|done| *done)).await;
    }

    fn disconnect(&self) {
        if let Some(connection) = self.connection.lock().unwrap().take() {
            connection.pending.lock().unwrap().clear();
        }
    }

    pub async fn run(&self, app: &AppHandle) {
        let mut stop = self.stop.subscribe();
        if let Some(bin) = locate(app) {
            for attempt in 0..=5 {
                self.publish(app, json!({"status": "starting", "binPath": bin }));
                let result = tokio::select! {
                    error = self.session(app, &bin) => error,
                    _ = stop.wait_for(|stopped| *stopped) => break,
                };
                self.disconnect();
                let error = result.err().unwrap_or_else(|| "与内核的连接已断开".into());
                app.state::<super::Diagnostics>()
                    .write("core-status", &error);
                self.publish(
                    app,
                    json!({"status": "error", "error": error, "binPath": bin }),
                );
                if attempt < 5 {
                    tokio::select! {
                        _ = sleep(Duration::from_secs(1)) => (),
                        _ = stop.wait_for(|stopped| *stopped) => break,
                    }
                }
            }
        } else {
            self.publish(app, json!({"status": "unavailable", "error": "未找到 pf-core.exe，请先运行 pnpm core:build"}));
        }
        self.disconnect();
        self.finished.send_replace(true);
    }

    async fn session(&self, app: &AppHandle, bin: &PathBuf) -> Result<(), String> {
        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("内核进程启动失败：{err}"))?;
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut stderr = BufReader::new(child.stderr.take().unwrap()).lines();
        let logger = app.clone();
        tauri::async_runtime::spawn(async move {
            while let Ok(Some(line)) = stderr.next_line().await {
                logger.state::<super::Diagnostics>().write("core", &line);
            }
        });
        let (port, token) = timeout(Duration::from_secs(15), async {
            let mut port = None;
            while let Some(line) = stdout.next_line().await.map_err(|err| err.to_string())? {
                if let Some(number) = line.strip_prefix("PF_CORE_PORT=") {
                    port = number.parse::<u16>().ok();
                }
                if let (Some(port), Some(token)) = (port, line.strip_prefix("PF_CORE_TOKEN=")) {
                    return Ok((port, token.to_owned()));
                }
            }
            Err("内核启动时提前退出".to_string())
        })
        .await
        .map_err(|_| "等待内核端口超时".to_string())??;
        tauri::async_runtime::spawn(
            async move { while let Ok(Some(_)) = stdout.next_line().await {} },
        );

        self.serve(app, port, token, async move {
            match child.wait().await {
                Ok(status) => Err(format!("内核进程退出：{status}")),
                Err(err) => Err(format!("内核进程退出：{err}")),
            }
        })
        .await
    }

    /// 连接内核 RPC 端口并桥接事件；`terminate` 先返回（或返回错误）即结束本次会话。
    async fn serve<F>(
        &self,
        app: &AppHandle,
        port: u16,
        token: String,
        terminate: F,
    ) -> Result<(), String>
    where
        F: std::future::Future<Output = Result<(), String>>,
    {
        let mut socket = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|err| err.to_string())?;
        socket.set_nodelay(true).map_err(|err| err.to_string())?;
        socket
            .write_all(format!("PF_AUTH {token}\n").as_bytes())
            .await
            .map_err(|err| err.to_string())?;
        let (read, mut write) = socket.into_split();
        let mut incoming = BufReader::new(read).lines();
        let (writer, mut outgoing) = mpsc::channel::<String>(128);
        let pending = Arc::new(Mutex::new(HashMap::<u64, oneshot::Sender<Reply>>::new()));
        *self.connection.lock().unwrap() = Some(Connection {
            writer,
            pending: pending.clone(),
        });

        let handshake = async {
            let info = self
                .request("core.hello", None, Duration::from_secs(10))
                .await?;
            self.publish(app, json!({"status": "online", "port": port, "proxyPort": info["proxyPort"], "info": info }));
            Ok::<(), String>(())
        };
        let transport = async {
            loop {
                tokio::select! {
                    line = incoming.next_line() => {
                        let Some(line) = line.map_err(|err| err.to_string())? else { return Err("与内核的连接已断开".to_string()) };
                        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                        if let Some(id) = message["id"].as_u64() {
                            if let Some(reply) = pending.lock().unwrap().remove(&id) {
                                let value = if message["error"].is_null() { Ok(message["result"].clone()) }
                                    else { Err(message["error"]["message"].as_str().unwrap_or("RPC error").into()) };
                                let _ = reply.send(value);
                            }
                        } else if let Some(method) = message["method"].as_str() {
                            let _ = app.emit_to("main", "pf-event", &message);
                            if method == "mpv.state" {
                                let _ = app.emit_to(EventTarget::webview_window("danmaku"), "pf-event", &message);
                            }
                        }
                    }
                    Some(frame) = outgoing.recv() => write.write_all(frame.as_bytes()).await.map_err(|err| err.to_string())?,
                }
            }
        };
        tokio::select! {
            result = transport => result,
            error = async { handshake.await?; std::future::pending::<Result<(), String>>().await } => error,
            result = terminate => result,
        }
    }

    /// P60 Android：在宿主进程内启动 pf-core（lib），连接本地 RPC 并桥接事件；断线自动重启（最多 5 次）。
    #[cfg(not(windows))]
    pub async fn run_embedded(&self, app: &AppHandle, data_root: PathBuf, cache_root: PathBuf) {
        let mut stop = self.stop.subscribe();
        for attempt in 0..=5 {
            self.publish(app, json!({"status": "starting", "binPath": "embedded"}));
            let config = pf_core::CoreConfig::with_cache_root(data_root.clone(), cache_root.clone());
            let handle = match pf_core::start(config).await {
                Ok(handle) => handle,
                Err(error) => {
                    app.state::<super::Diagnostics>()
                        .write("core-status", &error);
                    self.publish(app, json!({"status": "error", "error": error}));
                    if attempt < 5 {
                        tokio::select! {
                            _ = sleep(Duration::from_secs(1)) => (),
                            _ = stop.wait_for(|stopped| *stopped) => break,
                        }
                    }
                    continue;
                }
            };
            let result = tokio::select! {
                error = self.serve(app, handle.rpc_port, handle.rpc_token.clone(), std::future::pending::<Result<(), String>>()) => error,
                _ = stop.wait_for(|stopped| *stopped) => {
                    handle.shutdown();
                    break;
                }
            };
            handle.shutdown();
            self.disconnect();
            let error = result.err().unwrap_or_else(|| "与内核的连接已断开".into());
            app.state::<super::Diagnostics>()
                .write("core-status", &error);
            self.publish(app, json!({"status": "error", "error": error}));
            if attempt < 5 {
                tokio::select! {
                    _ = sleep(Duration::from_secs(1)) => (),
                    _ = stop.wait_for(|stopped| *stopped) => break,
                }
            }
        }
        self.disconnect();
        self.finished.send_replace(true);
    }

    pub async fn request(&self, method: &str, params: Option<Value>, limit: Duration) -> Reply {
        let connection = self
            .connection
            .lock()
            .unwrap()
            .clone()
            .ok_or("内核未连接")?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, wait) = oneshot::channel();
        connection.pending.lock().unwrap().insert(id, reply);
        // Omit params when absent, matching the established JSON-RPC wire format.
        let mut message = json!({"jsonrpc":"2.0", "id":id, "method":method});
        if let Some(params) = params {
            message["params"] = params;
        }
        let result = timeout(limit, async {
            connection
                .writer
                .send(format!("{message}\n"))
                .await
                .map_err(|_| "内核连接已关闭")?;
            wait.await.map_err(|_| "内核连接已关闭")?
        })
        .await;
        connection.pending.lock().unwrap().remove(&id);
        result.unwrap_or_else(|_| Err(format!("RPC 超时：{method}")))
    }
}

pub fn rpc_timeout(method: &str) -> Duration {
    Duration::from_secs(match method {
        "catalog.source.import"
        | "catalog.source.probe_all"
        | "netdisk.share.add"
        | "netdisk.play" => 60,
        // 弱网下全站扇出 + 填页循环耗时较长；内核 25s 预算会先返回部分结果，这里留足余量
        "catalog.category" | "catalog.search" => 60,
        // 逐源探测要拉详情 + 首次分片，片源多时可达数十秒
        "catalog.source.probe" => 180,
        "netdisk.list" | "netdisk.account.add" => 45,
        "parse.resolve" | "danmaku.open" => 30,
        "task.create" | "task.prepare_playback" | "task.resume" | "task.set_cache_mode" => 75,
        _ => 35,
    })
}
