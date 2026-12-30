//! P67 MP4 多进程下载 worker：
//! 主进程按 `download.processes` 启动若干子进程，子进程通过 stdin/stdout 的 JSON Lines
//! 协议接收 Range 下载请求并写临时分片文件；调度、健康度、SQLite 索引仍由主进程独占，
//! 避免多进程写同一缓存索引的竞争。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex as TokioMutex};

/// 子进程单次 Range 下载请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerRequest {
    pub id: u64,
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub len: Option<u64>,
    #[serde(default)]
    pub out: String,
}

/// 子进程响应（成功写临时文件后返回字节数）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerReply {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub error: Option<String>,
}

/// 子进程入口：`pf-core --download-worker`（stdout 只输出协议行）
pub async fn run_download_worker() -> std::io::Result<()> {
    let mode = std::env::var("PF_DOWNLOAD_WORKER_PROXY").unwrap_or_else(|_| "system".into());
    let parsed = if mode == "direct" {
        pf_parser::ProxyMode::Direct
    } else {
        pf_parser::ProxyMode::System
    };
    pf_parser::set_proxy_mode(parsed);

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let out = Arc::new(TokioMutex::new(tokio::io::stdout()));
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let req: WorkerRequest = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[pf-download-worker] 请求解析失败: {e}");
                continue;
            }
        };
        if req.cmd == "shutdown" {
            break;
        }
        let out = out.clone();
        tokio::spawn(async move {
            let result = handle_fetch(&req).await;
            let reply = match result {
                Ok(bytes) => WorkerReply {
                    id: req.id,
                    ok: true,
                    bytes,
                    error: None,
                },
                Err(error) => WorkerReply {
                    id: req.id,
                    ok: false,
                    bytes: 0,
                    error: Some(error),
                },
            };
            if let Ok(mut text) = serde_json::to_string(&reply) {
                text.push('\n');
                let mut guard = out.lock().await;
                let _ = guard.write_all(text.as_bytes()).await;
                let _ = guard.flush().await;
            }
        });
    }
    Ok(())
}

async fn handle_fetch(req: &WorkerRequest) -> Result<u64, String> {
    if req.url.is_empty() {
        return Err("缺少 url".into());
    }
    let range = match (req.offset, req.len) {
        (Some(off), Some(len)) => Some((off, len)),
        _ => None,
    };
    let bytes = crate::fetch_range(crate::http_client(), &req.url, range).await?;
    let out = Path::new(&req.out);
    if let Some(parent) = out.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建临时目录失败: {e}"))?;
    }
    if let Err(e) = tokio::fs::write(out, &bytes).await {
        let _ = tokio::fs::remove_file(out).await;
        return Err(format!("写临时分片失败: {e}"));
    }
    Ok(bytes.len() as u64)
}

type PendingMap = Arc<Mutex<HashMap<u64, (oneshot::Sender<WorkerReply>, PathBuf)>>>;

struct WorkerProc {
    index: usize,
    child: Mutex<Child>,
    stdin: TokioMutex<ChildStdin>,
    pending: PendingMap,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
}

impl WorkerProc {
    /// 请求子进程下载一个 Range 到临时文件；返回（字节数, 临时文件路径）。
    async fn fetch(
        &self,
        url: &str,
        range: (u64, u64),
        dir: &Path,
        seq: u64,
    ) -> Result<(u64, PathBuf), String> {
        if !self.alive.load(Ordering::Relaxed) {
            return Err("下载子进程已退出".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let out = dir.join(format!("{seq:08}.mp{}.{id}.part", self.index));
        let req = WorkerRequest {
            id,
            cmd: "fetch".into(),
            url: url.to_string(),
            offset: Some(range.0),
            len: Some(range.1),
            out: out.to_string_lossy().to_string(),
        };
        let line = serde_json::to_string(&req).map_err(|e| format!("编码下载请求失败: {e}"))?;
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, (tx, out.clone()));
        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = async {
                stdin.write_all(line.as_bytes()).await?;
                stdin.write_all(b"\n").await?;
                stdin.flush().await
            }
            .await
            {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                let _ = std::fs::remove_file(&out);
                return Err(format!("写下载子进程失败: {e}"));
            }
        }
        let reply = match tokio::time::timeout(Duration::from_secs(90), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => {
                let _ = std::fs::remove_file(&out);
                return Err("下载子进程连接断开".into());
            }
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                self.alive.store(false, Ordering::Relaxed);
                if let Ok(mut child) = self.child.lock() {
                    let _ = child.start_kill();
                }
                let _ = std::fs::remove_file(&out);
                return Err("下载子进程响应超时".into());
            }
        };
        if !reply.ok {
            let _ = std::fs::remove_file(&out);
            return Err(reply.error.unwrap_or_else(|| "下载子进程失败".into()));
        }
        let actual = match std::fs::metadata(&out) {
            Ok(m) => m.len(),
            Err(e) => return Err(format!("子进程临时分片不可读: {e}")),
        };
        if actual != range.1 || (reply.bytes != 0 && reply.bytes != actual) {
            let _ = std::fs::remove_file(&out);
            return Err(format!(
                "子进程分片长度不符: 期望 {} 实际 {actual}",
                range.1
            ));
        }
        Ok((actual, out))
    }
}

/// 主进程侧子进程池：多个子进程轮转分摊 Range 下载请求。
pub struct WorkerPool {
    workers: Vec<Arc<WorkerProc>>,
    next: AtomicUsize,
    processes: usize,
    per_process: usize,
}

impl WorkerPool {
    /// 启动 `processes` 个下载子进程；`per_process` 为每进程目标并发（用于日志/限流说明）。
    pub fn spawn(processes: usize, per_process: usize, proxy_mode: &str) -> Result<Self, String> {
        if processes == 0 {
            return Err("processes 不能为 0".into());
        }
        let exe = std::env::var_os("PF_DOWNLOAD_WORKER_BIN")
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .ok_or_else(|| "无法定位下载子进程可执行文件".to_string())?;
        let mut workers = Vec::with_capacity(processes);
        for index in 0..processes {
            let mut cmd = Command::new(&exe);
            cmd.arg("--download-worker")
                .env("PF_DOWNLOAD_WORKER_PROXY", proxy_mode)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            #[cfg(windows)]
            {
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("启动下载子进程失败（{}）: {e}", exe.display()))?;
            let stdin = child.stdin.take().ok_or("下载子进程 stdin 不可用")?;
            let stdout = child.stdout.take().ok_or("下载子进程 stdout 不可用")?;
            let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
            let alive = Arc::new(AtomicBool::new(true));
            let reader_pending = pending.clone();
            let reader_alive = alive.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(reply) = serde_json::from_str::<WorkerReply>(line) else {
                        continue;
                    };
                    if let Some((tx, out)) = reader_pending
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&reply.id)
                    {
                        // 等待方已被 seek 取消（receiver drop）→ 清理子进程写出的临时分片
                        if tx.send(reply).is_err() {
                            let _ = std::fs::remove_file(&out);
                        }
                    }
                }
                reader_alive.store(false, Ordering::Relaxed);
                let mut map = reader_pending.lock().unwrap_or_else(|p| p.into_inner());
                for (_, (tx, out)) in map.drain() {
                    let _ = tx.send(WorkerReply {
                        id: 0,
                        ok: false,
                        bytes: 0,
                        error: Some("下载子进程已退出".into()),
                    });
                    let _ = std::fs::remove_file(&out);
                }
            });
            workers.push(Arc::new(WorkerProc {
                index,
                child: Mutex::new(child),
                stdin: TokioMutex::new(stdin),
                pending,
                next_id: AtomicU64::new(1),
                alive,
            }));
        }
        Ok(Self {
            workers,
            next: AtomicUsize::new(0),
            processes,
            per_process,
        })
    }

    pub fn processes(&self) -> usize {
        self.processes
    }

    pub fn per_process(&self) -> usize {
        self.per_process
    }

    /// 至少还有一个子进程存活
    pub fn healthy(&self) -> bool {
        self.workers
            .iter()
            .any(|w| w.alive.load(Ordering::Relaxed))
    }

    /// 轮转选一个存活子进程下载 Range；失败返回错误由上层换源/重试或回退单进程
    pub async fn fetch(
        &self,
        url: &str,
        range: (u64, u64),
        dir: &Path,
        seq: u64,
    ) -> Result<(u64, PathBuf), String> {
        let n = self.workers.len();
        if n == 0 {
            return Err("无可用下载子进程".into());
        }
        let start = self.next.fetch_add(1, Ordering::Relaxed) % n;
        for k in 0..n {
            let w = &self.workers[(start + k) % n];
            if w.alive.load(Ordering::Relaxed) {
                return w.fetch(url, range, dir, seq).await;
            }
        }
        Err("所有下载子进程已退出".into())
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        for w in &self.workers {
            w.alive.store(false, Ordering::Relaxed);
            if let Ok(mut child) = w.child.lock() {
                let _ = child.start_kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_request_roundtrip() {
        let req = WorkerRequest {
            id: 7,
            cmd: "fetch".into(),
            url: "http://127.0.0.1/a.mp4".into(),
            offset: Some(0),
            len: Some(4096),
            out: "C:\\tmp\\0.part".into(),
        };
        let line = serde_json::to_string(&req).unwrap();
        let back: WorkerRequest = serde_json::from_str(&line).unwrap();
        assert_eq!(back.id, 7);
        assert_eq!(back.offset, Some(0));
        assert_eq!(back.len, Some(4096));
        assert_eq!(back.out, "C:\\tmp\\0.part");
    }
}
