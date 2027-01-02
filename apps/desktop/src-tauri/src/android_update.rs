//! P60 Android 应用内更新（GitHub Release APK）：
//! 检查最新 Release → 选择 arm64/universal APK → 流式下载并校验 SHA256 →
//! 调起系统安装器（Kotlin PolyframePlugin.installApk）。
use futures_util::{stream::FuturesUnordered, StreamExt};
use reqwest::header::{ACCEPT, CONTENT_RANGE, RANGE};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DEFAULT_REPO: &str = "fengxue409/polyframe-player";

#[derive(Clone)]
struct Config {
    enabled: bool,
    auto_download: bool,
    interval_hours: u64,
    repo: String,
    extra_channels: Vec<String>,
    disabled_channels: Vec<String>,
    last_good_channel: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_download: true,
            interval_hours: 6,
            repo: std::env::var("PF_UPDATE_REPO").unwrap_or_else(|_| DEFAULT_REPO.into()),
            extra_channels: vec![],
            disabled_channels: vec![],
            last_good_channel: String::new(),
        }
    }
}

/// 内置 GitHub 代理候选：下载前会并发实测吞吐与断点续传能力，自动选用最快通道
const MIRRORS: [&str; 10] = [
    "edgeone.gh-proxy.org",
    "cdn.gh-proxy.org",
    "gh-proxy.org",
    "gh-proxy.com",
    "wget.la",
    "ghm.078465.xyz",
    "fastgit.cc",
    "gh.nxnow.top",
    "tvv.tw",
    "ghproxy.monkeyray.net",
];
/// 连续 15 秒平均速度低于 16KB/s 或不足最快通道测速的 1/4，视为该通道过慢，自动切换并继续断点续传
const SLOW_WINDOW: Duration = Duration::from_secs(15);
const SLOW_MIN_BYTES: u64 = 240 * 1024;
/// 通道测速：并发拉取安装包中段真实数据，按实测吞吐排序（响应快不代表下载快）
const PROBE_SAMPLE_BYTES: u64 = 256 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone)]
struct Asset {
    name: String,
    size: u64,
    url: String,
    digest: Option<String>,
}

#[derive(Clone)]
struct Release {
    tag: String,
    name: String,
    notes: String,
    published_at: String,
    url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

impl Release {
    fn info(&self) -> Value {
        json!({
            "tag": self.tag,
            "name": self.name,
            "notes": self.notes,
            "publishedAt": self.published_at,
            "url": self.url
        })
    }

    /// 选择 Android 安装包：优先 arm64/universal，排除 x86 模拟器包与签名调试包
    fn apk_asset(&self) -> Option<&Asset> {
        let apks: Vec<&Asset> = self
            .assets
            .iter()
            .filter(|a| {
                let n = a.name.to_ascii_lowercase();
                n.ends_with(".apk") && a.size > 0 && a.url.starts_with("https://")
            })
            .collect();
        if apks.is_empty() {
            return None;
        }
        let score = |a: &Asset| -> u8 {
            let n = a.name.to_ascii_lowercase();
            if n.contains("arm64") || n.contains("aarch64") {
                0
            } else if n.contains("universal") {
                1
            } else if n.contains("x86") || n.contains("emulator") || n.contains("debug") {
                3
            } else {
                2
            }
        };
        apks.into_iter().min_by_key(|a| score(a))
    }

    fn checksum_asset(&self, apk: &Asset) -> Option<&Asset> {
        let target = format!("{}.sha256", apk.name);
        self.assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(&target))
    }
}

#[derive(Clone)]
struct Pkg {
    path: PathBuf,
    tag: String,
    name: String,
    sha_verified: bool,
    verified_repo: Option<String>,
}

/// 已下载并校验完成、等待安装的 APK 元数据（跨启动保留，下次打开自动调起安装）
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    tag: String,
    name: String,
    file: String,
    repo: String,
    release: Value,
}

struct Inner {
    config: Config,
    phase: &'static str,
    error: String,
    need_permission: bool,
    latest: Option<Value>,
    history: Vec<Value>,
    progress: Option<Value>,
    pkg: Option<Pkg>,
    channel: String,
    release: Option<Release>,
}

pub struct AndroidUpdate {
    inner: Mutex<Inner>,
    client: reqwest::Client,
    current: String,
    dir: PathBuf,
    config_path: PathBuf,
    pending_path: PathBuf,
    lock: tokio::sync::Mutex<()>,
    reschedule: tokio::sync::Notify,
    cancel: AtomicBool,
}

fn now_iso() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn parse_version(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.trim_start_matches(['v', 'V'])).ok()
}

fn hex_digest(value: &str) -> Option<String> {
    let v = value
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or(value.trim())
        .to_ascii_lowercase();
    (v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())).then_some(v)
}

fn safe_file_part(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect::<String>()
        .trim_matches('.')
        .to_string()
}

/// 单次下载尝试失败：区分可重试、本通道不可用（换通道）、本地错误（终止）
enum AttemptError {
    Retry(String),
    Fatal(String),
    Abort(String),
}

/// 单个下载通道的测速与断点续传能力探测结果
#[derive(Clone)]
struct ChannelProbe {
    id: String,
    prefix: String,
    ok: bool,
    range: bool,
    speed: u64,
    ms: u128,
    error: String,
}

impl ChannelProbe {
    fn direct() -> Self {
        Self {
            id: "direct".into(),
            prefix: String::new(),
            ok: true,
            range: true,
            speed: 0,
            ms: 0,
            error: String::new(),
        }
    }
}

impl AndroidUpdate {
    pub fn new(app: &AppHandle, root: &Path, cache_root: &Path) -> Self {
        let config_path = root.join("update-config.json");
        let mut config = Config::default();
        if let Ok(bytes) = std::fs::read(&config_path) {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(b) = v["enabled"].as_bool() {
                    config.enabled = b;
                }
                if let Some(b) = v["autoDownload"].as_bool() {
                    config.auto_download = b;
                }
                if let Some(n) = v["intervalHours"].as_u64() {
                    config.interval_hours = n;
                }
                if let Some(s) = v["repo"].as_str() {
                    if !s.trim().is_empty() {
                        config.repo = s.trim().to_string();
                    }
                }
                if let Some(arr) = v["extraChannels"].as_array() {
                    config.extra_channels = arr
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| s.starts_with("https://"))
                        .collect();
                }
                if let Some(arr) = v["disabledChannels"].as_array() {
                    config.disabled_channels = arr
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect();
                }
                if let Some(s) = v["lastGoodChannel"].as_str() {
                    config.last_good_channel = s.to_string();
                }
            }
        }
        let dir = cache_root.join("updates");
        let _ = std::fs::create_dir_all(&dir);
        let pending_path = dir.join("pending.json");
        let current = app.package_info().version.to_string();
        // 上次已下载并校验完成、但用户选择稍后安装的包：恢复为就绪态，启动后自动调起安装
        let (pkg, latest, phase) = match Self::read_pending(&dir, &pending_path, &current) {
            Some((pkg, release)) => (Some(pkg), Some(release), "downloaded"),
            None => (None, None, "idle"),
        };
        Self {
            inner: Mutex::new(Inner {
                config,
                phase,
                error: String::new(),
                need_permission: false,
                latest,
                history: Vec::new(),
                progress: None,
                pkg,
                channel: String::new(),
                release: None,
            }),
            client: reqwest::Client::builder()
                // 总超时会误杀慢速大包下载；改用连接/读超时，断流由下载循环自动续传
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(45))
                .user_agent(format!("PolyFrame-Player/{} (Android)", app.package_info().version))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            current,
            dir,
            config_path,
            pending_path,
            lock: tokio::sync::Mutex::new(()),
            reschedule: tokio::sync::Notify::new(),
            cancel: AtomicBool::new(false),
        }
    }

    fn read_pending(dir: &Path, pending_path: &Path, current: &str) -> Option<(Pkg, Value)> {
        let bytes = std::fs::read(pending_path).ok()?;
        let pending: Pending = match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(_) => {
                let _ = std::fs::remove_file(pending_path);
                return None;
            }
        };
        let path = dir.join(&pending.file);
        let current_version =
            semver::Version::parse(current).unwrap_or_else(|_| semver::Version::new(0, 0, 0));
        let valid = path.is_file()
            && parse_version(&pending.tag).is_some_and(|v| v > current_version)
            && !pending.name.trim().is_empty();
        if !valid {
            let _ = std::fs::remove_file(pending_path);
            return None;
        }
        Some((
            Pkg {
                path,
                tag: pending.tag,
                name: pending.name,
                sha_verified: true,
                verified_repo: Some(pending.repo),
            },
            pending.release,
        ))
    }

    fn save_pending(&self, pending: &Pending) {
        let temp = self.pending_path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec_pretty(pending) {
            if std::fs::write(&temp, bytes).is_ok() {
                let _ = std::fs::rename(&temp, &self.pending_path);
            }
        }
    }

    fn clear_pending(&self) {
        let _ = std::fs::remove_file(&self.pending_path);
    }

    /// 启动时检测到上次已就绪的安装包：由壳层自动调起安装，实现「暂不重启，下次打开自动生效」
    pub fn should_auto_install(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.phase == "downloaded" && inner.pkg.as_ref().is_some_and(|p| p.path.is_file())
    }

    pub fn snapshot(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        self.snapshot_inner(&inner)
    }

    /// 暂停下载：保留 .part 断点，状态切到 paused，可再次 download 续传
    pub fn pause(&self, app: &AppHandle) -> Value {
        let mut inner = self.inner.lock().unwrap();
        if inner.phase == "downloading" {
            self.cancel.store(true, Ordering::SeqCst);
            inner.phase = "paused";
            inner.error.clear();
            inner.need_permission = false;
        }
        let snap = self.snapshot_inner(&inner);
        drop(inner);
        self.emit(app);
        snap
    }

    fn snapshot_inner(&self, inner: &Inner) -> Value {
        json!({
            "phase": inner.phase,
            "form": "installer",
            "currentVersion": self.current,
            "config": {
                "enabled": inner.config.enabled,
                "autoDownload": inner.config.auto_download,
                "intervalHours": inner.config.interval_hours,
                "repo": inner.config.repo,
                "extraChannels": inner.config.extra_channels,
                "disabledChannels": inner.config.disabled_channels,
                "lastGoodChannel": inner.config.last_good_channel
            },
            "latest": inner.latest.clone().unwrap_or(Value::Null),
            "history": inner.history.clone(),
            "progress": inner.progress.clone().unwrap_or(Value::Null),
            "pkg": inner.pkg.as_ref().map(|p| json!({
                "path": p.path.to_string_lossy(),
                "tag": p.tag,
                "name": p.name,
                "shaVerified": p.sha_verified,
                "verifiedRepo": p.verified_repo
            })).unwrap_or(Value::Null),
            "backupAvailable": false,
            "replaceOnExit": false,
            "channel": inner.channel,
            "error": inner.error,
            "needPermission": inner.need_permission
        })
    }

    fn emit(&self, app: &AppHandle) {
        let _ = app.emit("pf-update-state", self.snapshot());
    }

    fn set_phase(&self, phase: &'static str, error: Option<String>) -> Value {
        let mut inner = self.inner.lock().unwrap();
        inner.phase = phase;
        if let Some(err) = error {
            inner.error = err;
        } else if phase != "error" {
            inner.error.clear();
        }
        if phase != "error" {
            inner.need_permission = false;
        }
        self.snapshot_inner(&inner)
    }

    /// 判断错误是否属于权限/只读类问题（需要引导用户去系统设置授权）
    fn is_permission_error(message: &str) -> bool {
        let lower = message.to_ascii_lowercase();
        message.contains("权限")
            || lower.contains("permission denied")
            || lower.contains("eacces")
            || lower.contains("operation not permitted")
            || lower.contains("read-only file system")
    }

    pub fn configure(&self, app: &AppHandle, patch: &Value) -> Value {
        let mut inner = self.inner.lock().unwrap();
        let mut source_changed = false;
        if let Some(v) = patch["enabled"].as_bool() {
            inner.config.enabled = v;
        }
        if let Some(v) = patch["autoDownload"].as_bool() {
            inner.config.auto_download = v;
        }
        if let Some(v) = patch["intervalHours"].as_u64() {
            inner.config.interval_hours = v.max(1);
        }
        if let Some(v) = patch["repo"].as_str() {
            let repo = v.trim();
            if repo.is_empty() || repo.split_once('/').is_some_and(|(o, n)| !o.is_empty() && !n.is_empty()) {
                let next = if repo.is_empty() { DEFAULT_REPO.to_string() } else { repo.to_string() };
                if next != inner.config.repo {
                    inner.config.last_good_channel.clear();
                    inner.pkg = None;
                    inner.latest = None;
                    inner.phase = "idle";
                    inner.error.clear();
                    inner.need_permission = false;
                    source_changed = true;
                }
                inner.config.repo = next;
            }
        }
        if let Some(arr) = patch["extraChannels"].as_array() {
            inner.config.extra_channels = arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                .filter(|s| s.starts_with("https://"))
                .collect();
        }
        if let Some(arr) = patch["disabledChannels"].as_array() {
            inner.config.disabled_channels = arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect();
        }
        let cfg = inner.config.clone();
        drop(inner);
        if source_changed {
            self.clear_pending();
        }
        self.save_config_file(&cfg);
        self.emit(app);
        self.snapshot()
    }

    fn save_config_file(&self, cfg: &Config) {
        let saved = json!({
            "enabled": cfg.enabled,
            "autoDownload": cfg.auto_download,
            "intervalHours": cfg.interval_hours,
            "repo": cfg.repo,
            "extraChannels": cfg.extra_channels,
            "disabledChannels": cfg.disabled_channels,
            "lastGoodChannel": cfg.last_good_channel
        });
        let _ = std::fs::write(self.config_path.clone(), serde_json::to_vec_pretty(&saved).unwrap_or_default());
    }

    /// 下载通道：直连 + 内置镜像 + 自定义镜像；上次成功通道优先，已禁用通道跳过
    fn channels(config: &Config) -> Vec<(String, String)> {
        let mut list = vec![("direct".to_string(), String::new())];
        list.extend(MIRRORS.map(|host| (host.to_string(), format!("https://{host}/"))));
        list.extend(
            config
                .extra_channels
                .iter()
                .map(|p| p.trim())
                .filter(|p| p.starts_with("https://"))
                .enumerate()
                .map(|(i, p)| {
                    (
                        format!("custom-{}", i + 1),
                        format!("{}/", p.trim_end_matches('/')),
                    )
                }),
        );
        list.retain(|(id, _)| !config.disabled_channels.contains(id));
        list.sort_by_key(|(id, _)| id != &config.last_good_channel);
        list
    }

    /// 元数据请求：直连 + 内置/自定义代理并发竞速，谁先返回有效 JSON 用谁（官方 API 慢或被墙时自动走代理）
    async fn fetch_json<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        url: &str,
        config: &Config,
    ) -> Result<T, String> {
        let mut tasks = FuturesUnordered::new();
        for (id, prefix) in Self::channels(config) {
            let client = self.client.clone();
            let target = if prefix.is_empty() {
                url.to_string()
            } else {
                format!("{prefix}{url}")
            };
            tasks.push(async move {
                let resp = client
                    .get(&target)
                    .header("Accept", "application/vnd.github+json")
                    .timeout(Duration::from_secs(8))
                    .send()
                    .await
                    .map_err(|e| format!("{id}：{e}"))?;
                if !resp.status().is_success() {
                    return Err(format!("{id}：HTTP {}", resp.status().as_u16()));
                }
                let value = resp
                    .json::<T>()
                    .await
                    .map_err(|e| format!("{id}：解析失败 {e}"))?;
                Ok((id, value))
            });
        }
        let mut last = String::new();
        while let Some(result) = tasks.next().await {
            match result {
                Ok((_id, value)) => return Ok(value),
                Err(err) => last = err,
            }
        }
        Err(if last.is_empty() {
            "更新源不可用".into()
        } else {
            format!("更新源不可用（{last}）")
        })
    }

    /// 小文本资源（如 .sha256）同样支持代理并发回退
    async fn fetch_text(&self, url: &str, config: &Config) -> Option<String> {
        let mut tasks = FuturesUnordered::new();
        for (_id, prefix) in Self::channels(config) {
            let client = self.client.clone();
            let target = if prefix.is_empty() {
                url.to_string()
            } else {
                format!("{prefix}{url}")
            };
            tasks.push(async move {
                let resp = client
                    .get(&target)
                    .timeout(Duration::from_secs(8))
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                resp.text().await.ok()
            });
        }
        while let Some(result) = tasks.next().await {
            if let Some(text) = result {
                return Some(text);
            }
        }
        None
    }

    /// 并发测速：向每个通道请求 APK 中段的一段真实数据（开放 Range，同时验证断点续传能力），
    /// 按实测吞吐排序；优先只保留支持断点续传的可用通道，全部不支持时才降级。
    async fn probe_channels(&self, config: &Config, asset_url: &str, total: u64) -> Vec<ChannelProbe> {
        let list = Self::channels(config);
        let mut tasks = FuturesUnordered::new();
        for (id, prefix) in list {
            let client = self.client.clone();
            let target = format!("{prefix}{asset_url}");
            tasks.push(async move {
                let started = Instant::now();
                let sample = PROBE_SAMPLE_BYTES.min(total.max(1));
                // 从文件中间发起开放 Range 请求，验证服务器确实支持任意偏移续传
                let start = if total > sample * 2 { total / 3 } else { 0 };
                let target_bytes = sample.min(total.saturating_sub(start));
                let expected_range = format!("bytes {start}-{}/{total}", total.saturating_sub(1));
                let deadline = tokio::time::Instant::now() + PROBE_TIMEOUT;
                let mut range_ok = false;
                let mut bytes = 0u64;
                let mut body_started = started;
                let result: std::result::Result<(), String> = async {
                    let request = client
                        .get(&target)
                        .header(RANGE, format!("bytes={start}-"))
                        .header(ACCEPT, "application/octet-stream");
                    let resp = tokio::time::timeout_at(deadline, request.send())
                        .await
                        .map_err(|_| "连接超时".to_string())?
                        .map_err(|e| e.to_string())?;
                    let status = resp.status();
                    if status == reqwest::StatusCode::PARTIAL_CONTENT {
                        let content_range = resp
                            .headers()
                            .get(CONTENT_RANGE)
                            .and_then(|v| v.to_str().ok());
                        if content_range != Some(expected_range.as_str()) {
                            return Err(format!(
                                "断点范围无效（{}）",
                                content_range.unwrap_or_default()
                            ));
                        }
                        range_ok = true;
                    } else if status.is_success() {
                        // 服务器忽略 Range：仍可用，但不支持断点续传
                        range_ok = false;
                    } else {
                        return Err(format!("HTTP {}", status.as_u16()));
                    }
                    body_started = Instant::now();
                    let mut resp = resp;
                    while bytes < target_bytes {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        match tokio::time::timeout(remaining, resp.chunk()).await {
                            Ok(Ok(Some(chunk))) => bytes += chunk.len() as u64,
                            Ok(Ok(None)) => break,
                            Ok(Err(err)) => {
                                if bytes == 0 {
                                    return Err(err.to_string());
                                }
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    if bytes == 0 {
                        return Err("未收到数据".into());
                    }
                    Ok(())
                }
                .await;
                let elapsed = started.elapsed();
                let body_elapsed = body_started.elapsed();
                let speed = if result.is_ok() {
                    (bytes as f64 / body_elapsed.as_secs_f64().max(0.001)) as u64
                } else {
                    0
                };
                ChannelProbe {
                    id,
                    prefix,
                    ok: result.is_ok(),
                    range: range_ok,
                    speed,
                    ms: elapsed.as_millis(),
                    error: result.err().unwrap_or_default(),
                }
            });
        }
        let mut probes = Vec::new();
        while let Some(probe) = tasks.next().await {
            probes.push(probe);
        }
        probes
    }

    fn sort_probes(probes: &mut [ChannelProbe], last_good: &str) {
        probes.sort_by(|a, b| {
            let rank = |p: &ChannelProbe| {
                if p.ok && p.range {
                    0u8
                } else if p.ok {
                    1
                } else {
                    2
                }
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| b.speed.cmp(&a.speed))
                .then_with(|| (a.id != last_good).cmp(&(b.id != last_good)))
                .then_with(|| a.ms.cmp(&b.ms))
        });
    }

    /// 按实测吞吐选源：只返回支持断点续传的可用通道（按速度降序）；
    /// 若没有任何通道支持 Range，再降级返回普通可用通道，最后才尝试失败通道。
    async fn ranked_channels(&self, config: &Config, asset_url: &str, total: u64) -> Vec<ChannelProbe> {
        let list = Self::channels(config);
        if list.len() <= 1 {
            return list
                .into_iter()
                .map(|(id, prefix)| ChannelProbe {
                    id,
                    prefix,
                    ok: true,
                    range: true,
                    speed: 0,
                    ms: 0,
                    error: String::new(),
                })
                .collect();
        }
        let mut probes = self.probe_channels(config, asset_url, total).await;
        Self::sort_probes(&mut probes, &config.last_good_channel);
        let resumable: Vec<_> = probes.iter().filter(|p| p.ok && p.range).cloned().collect();
        if !resumable.is_empty() {
            return resumable;
        }
        let fallback: Vec<_> = probes.iter().filter(|p| p.ok).cloned().collect();
        if !fallback.is_empty() {
            return fallback;
        }
        probes
    }

    /// 近 5 期带 APK 的正式版本（含各版本更新说明）
    pub async fn history(&self, app: &AppHandle) -> Result<Value, String> {
        let config = self.inner.lock().unwrap().config.clone();
        let repo = config.repo.clone();
        let url = format!("https://api.github.com/repos/{repo}/releases?per_page=25");
        let list: Vec<Value> = self.fetch_json(&url, &config).await?;
        let history: Vec<Value> = list
            .iter()
            .map(Self::parse_release)
            .filter(|r| !r.draft && !r.prerelease && r.apk_asset().is_some())
            .take(5)
            .map(|r| r.info())
            .collect();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.history = history.clone();
        }
        self.emit(app);
        Ok(Value::Array(history))
    }

    fn parse_release(v: &Value) -> Release {
        let assets = v["assets"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|a| {
                        Some(Asset {
                            name: a["name"].as_str()?.to_string(),
                            size: a["size"].as_u64().unwrap_or(0),
                            url: a["browser_download_url"].as_str()?.to_string(),
                            digest: a["digest"].as_str().map(|s| s.to_string()),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Release {
            tag: v["tag_name"].as_str().unwrap_or_default().to_string(),
            name: v["name"].as_str().unwrap_or_default().to_string(),
            notes: v["body"].as_str().unwrap_or_default().chars().take(4000).collect(),
            published_at: v["published_at"].as_str().unwrap_or_default().to_string(),
            url: v["html_url"].as_str().unwrap_or_default().to_string(),
            draft: v["draft"].as_bool().unwrap_or(false),
            prerelease: v["prerelease"].as_bool().unwrap_or(false),
            assets,
        }
    }

    async fn fetch_release(&self, repo: &str, tag: Option<&str>) -> Result<Release, String> {
        let url = match tag {
            Some(tag) => format!("https://api.github.com/repos/{repo}/releases/tags/{tag}"),
            None => format!("https://api.github.com/repos/{repo}/releases/latest"),
        };
        let config = self.inner.lock().unwrap().config.clone();
        let v: Value = self.fetch_json(&url, &config).await?;
        Ok(Self::parse_release(&v))
    }

    fn partial_paths(&self, release: &Release) -> Option<(PathBuf, PathBuf, u64)> {
        let asset = release.apk_asset()?;
        let file = self.dir.join(format!(
            "{}-{}.apk",
            safe_file_part(&release.tag),
            safe_file_part(&asset.name)
        ));
        let part = file.with_extension("apk.part");
        Some((file, part, asset.size))
    }

    /// 是否存在可续传的未完成下载（.part 非空且不超过目标大小）
    fn has_partial(&self, release: &Release) -> bool {
        let Some((file, part, size)) = self.partial_paths(release) else {
            return false;
        };
        if std::fs::metadata(&file).is_ok_and(|m| m.len() == size) {
            return false;
        }
        std::fs::metadata(&part).is_ok_and(|m| m.len() > 0 && m.len() <= size)
    }

    pub async fn check(&self, app: &AppHandle) -> Value {
        let _guard = self.lock.lock().await;
        // 已有更高版本的就绪包：保持 downloaded 状态，避免周期检查把它打回 available
        {
            let inner = self.inner.lock().unwrap();
            if let Some(pkg) = &inner.pkg {
                let current = semver::Version::parse(&self.current)
                    .unwrap_or_else(|_| semver::Version::new(0, 0, 0));
                if pkg.path.is_file() && parse_version(&pkg.tag).is_some_and(|v| v > current) {
                    return self.snapshot_inner(&inner);
                }
            }
        }
        let _ = self.set_phase("checking", None);
        self.emit(app);
        let repo = self.inner.lock().unwrap().config.repo.clone();
        let release = match self.fetch_release(&repo, None).await {
            Ok(r) => r,
            Err(err) => {
                let snap = self.set_phase("error", Some(err));
                self.emit(app);
                return snap;
            }
        };
        if release.draft || release.prerelease {
            let snap = self.set_phase("error", Some("最新版本为草稿/预发布，暂不提供更新".into()));
            self.emit(app);
            return snap;
        }
        let latest_version = match parse_version(&release.tag) {
            Some(v) => v,
            None => {
                let snap = self.set_phase("error", Some(format!("发布版本号无效：{}", release.tag)));
                self.emit(app);
                return snap;
            }
        };
        let current_version = semver::Version::parse(&self.current).unwrap_or_else(|_| semver::Version::new(0, 0, 0));
        let info = release.info();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.latest = Some(info);
            inner.channel = if release.assets.iter().any(|a| a.name.to_ascii_lowercase().contains("arm64")) {
                "arm64".into()
            } else {
                "universal".into()
            };
            inner.release = Some(release.clone());
        }

        if latest_version <= current_version {
            let snap = self.set_phase("uptodate", None);
            self.emit(app);
            return snap;
        }
        if release.apk_asset().is_none() {
            let snap = self.set_phase("error", Some(format!("{} 未提供 Android APK 安装包", release.tag)));
            self.emit(app);
            return snap;
        }
        let auto_download = {
            let inner = self.inner.lock().unwrap();
            inner.config.auto_download
        };
        // 存在未完成断点时，即使关闭自动下载也在检查到新版后自动续传（应用重启/上次失败）
        let resume = self.has_partial(&release);
        let snap = self.set_phase("available", None);
        self.emit(app);
        drop(_guard);
        if auto_download || resume {
            return self.run_download(app, None, true).await;
        }
        snap
    }

    /// 启动后自动检查 + 周期检查（与桌面端一致，默认开启）
    pub async fn auto_check(&self, app: &AppHandle) {
        let mut delay = Duration::from_secs(10);
        let mut retries = 0u32;
        loop {
            tokio::select! {
                _ = self.reschedule.notified() => {
                    delay = Duration::from_secs(2);
                    continue;
                }
                _ = tokio::time::sleep(delay) => {}
            }
            let (enabled, interval) = {
                let inner = self.inner.lock().unwrap();
                (inner.config.enabled, inner.config.interval_hours.clamp(1, 72))
            };
            if enabled {
                self.check(app).await;
            }
            let mut next = interval * 3600;
            // 检查/下载失败：按 5s→10s→20s→40s→60s 退避自动重试；
            // 已有 .part 断点时一直保持 60 秒内自动续传，直到成功或被用户暂停。
            if enabled {
                let (failed, partial) = {
                    let inner = self.inner.lock().unwrap();
                    (
                        inner.phase == "error",
                        inner.release.as_ref().is_some_and(|r| self.has_partial(r)),
                    )
                };
                if failed && (partial || retries < 10) {
                    retries = retries.saturating_add(1);
                    next = (5u64 << (retries - 1).min(4)).min(60);
                } else {
                    retries = 0;
                }
            } else {
                retries = 0;
            }
            delay = Duration::from_secs(next);
        }
    }

    pub async fn download(&self, app: &AppHandle, tag: Option<String>) -> Value {
        self.run_download(app, tag, false).await
    }

    async fn run_download(&self, app: &AppHandle, tag: Option<String>, from_check: bool) -> Value {
        let _guard = self.lock.lock().await;
        self.cancel.store(false, Ordering::SeqCst);
        let config = self.inner.lock().unwrap().config.clone();
        let repo = config.repo.clone();
        // 复用已下载的包（需与目标版本一致，避免新版本发布后误用旧包）
        {
            let inner = self.inner.lock().unwrap();
            let target = tag.clone().or_else(|| {
                inner.latest.as_ref().and_then(|v| v["tag"].as_str()).map(|s| s.to_string())
            });
            if let Some(pkg) = &inner.pkg {
                if pkg.path.is_file() && target.as_deref().is_none_or(|t| t == pkg.tag) {
                    return self.snapshot_inner(&inner);
                }
            }
        }
        let release = {
            let cached = self.inner.lock().unwrap().release.clone();
            match (cached, tag.as_deref()) {
                (Some(r), None) => Ok(r),
                (Some(r), Some(t)) if r.tag == t => Ok(r),
                (_, t) => self.fetch_release(&repo, t).await,
            }
        };
        let release = match release {
            Ok(r) => r,
            Err(err) => {
                let snap = self.set_phase("error", Some(err));
                self.emit(app);
                if !from_check {
                    self.reschedule.notify_one();
                }
                return snap;
            }
        };
        let Some(asset) = release.apk_asset().cloned() else {
            let snap = self.set_phase("error", Some(format!("{} 未提供 Android APK 安装包", release.tag)));
            self.emit(app);
            return snap;
        };
        // 校验值：优先 GitHub Release asset digest，其次同名 .sha256 资源
        let mut expected = asset.digest.as_deref().and_then(hex_digest);
        if expected.is_none() {
            if let Some(side) = release.checksum_asset(&asset) {
                if let Some(text) = self.fetch_text(&side.url, &config).await {
                    expected = text.split_whitespace().next().and_then(hex_digest);
                }
            }
        }
        let Some(expected) = expected else {
            let snap = self.set_phase("error", Some("发布资源缺少 SHA256 校验值，已中止下载".into()));
            self.emit(app);
            return snap;
        };

        let file_path = self.dir.join(format!("{}-{}.apk", safe_file_part(&release.tag), safe_file_part(&asset.name)));
        let part_path = file_path.with_extension("apk.part");
        let resume_from = tokio::fs::metadata(&part_path)
            .await
            .map(|m| m.len())
            .ok()
            .filter(|&n| n <= asset.size)
            .unwrap_or(0);
        {
            let mut inner = self.inner.lock().unwrap();
            inner.phase = "downloading";
            inner.error.clear();
            inner.need_permission = false;
            inner.progress = Some(json!({"received": resume_from, "total": asset.size, "speed": 0u64}));
            inner.latest = Some(release.info());
        }
        self.emit(app);

        let result: Result<bool, String> = async {
            let _ = tokio::fs::create_dir_all(&self.dir).await;
            // 自动测速：并发实测各通道吞吐与断点续传能力，优先使用最快且支持续传的镜像
            let mut channels = self.ranked_channels(&config, &asset.url, asset.size).await;
            if channels.is_empty() {
                channels = vec![ChannelProbe::direct()];
            }
            let mut best_speed = channels.iter().map(|c| c.speed).max().unwrap_or(0);
            let existing = tokio::fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0);
            let total = asset.size;
            let mut received = if existing > 0 && existing <= total { existing } else { 0 };
            let mut hasher = Sha256::new();
            let mut file: Option<tokio::fs::File>;
            if received > 0 {
                // 续传：先回算已有 .part 的 SHA256，再以 Range 追加
                let mut old = tokio::fs::File::open(&part_path)
                    .await
                    .map_err(|e| format!("读取断点文件失败：{e}"))?;
                let mut buf = vec![0u8; 128 * 1024];
                loop {
                    let n = old
                        .read(&mut buf)
                        .await
                        .map_err(|e| format!("读取断点文件失败：{e}"))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                }
                drop(old);
                file = Some(
                    tokio::fs::OpenOptions::new()
                        .append(true)
                        .open(&part_path)
                        .await
                        .map_err(|e| format!("打开断点文件失败：{e}"))?,
                );
            } else {
                if existing > 0 {
                    let _ = tokio::fs::remove_file(&part_path).await;
                }
                file = Some(
                    tokio::fs::File::create(&part_path)
                        .await
                        .map_err(|e| format!("创建临时文件失败：{e}"))?,
                );
            }
            let mut last_emit = Instant::now();
            let mut last_bytes = received;
            // 已有完整 .part：校验通过直接完成，损坏则清空重下
            if received >= total {
                if let Some(f) = file.as_mut() {
                    let _ = f.flush().await;
                }
                let actual =
                    format!("{:x}", std::mem::replace(&mut hasher, Sha256::new()).finalize());
                if actual == expected {
                    if let Some(mut f) = file.take() {
                        f.flush().await.map_err(|e| format!("刷新文件失败：{e}"))?;
                    }
                    tokio::fs::rename(&part_path, &file_path)
                        .await
                        .map_err(|e| format!("保存安装包失败：{e}"))?;
                    return Ok(true);
                }
                drop(file.take());
                let _ = tokio::fs::remove_file(&part_path).await;
                received = 0;
                last_bytes = 0;
                file = Some(
                    tokio::fs::File::create(&part_path)
                        .await
                        .map_err(|e| format!("创建临时文件失败：{e}"))?,
                );
            }
            let mut last_error = String::new();
            let mut channel_idx = 0usize;
            let mut round = 0u32;
            const MAX_ROUNDS: u32 = 3;
            // 自动切换通道 + 多次重试：
            // 单通道内断流按 .part 长度带 Range 续传；通道失败（4xx/无效断点/SHA 不符/连续无进度）
            // 立即换下一个镜像（从当前断点继续），所有通道跑完后退避再跑下一轮。
            'download: while received < total {
                if self.cancel.load(Ordering::SeqCst) {
                    if let Some(f) = file.as_mut() {
                        let _ = f.flush().await;
                    }
                    return Err("已暂停下载".into());
                }
                if channel_idx >= channels.len() {
                    round += 1;
                    if round >= MAX_ROUNDS {
                        if let Some(f) = file.as_mut() {
                            let _ = f.flush().await;
                        }
                        return Err(if last_error.is_empty() {
                            "所有下载通道均不可用".into()
                        } else {
                            last_error
                        });
                    }
                    let delay_ms = match round {
                        1 => 1000u64,
                        2 => 2000,
                        _ => 4000,
                    };
                    let mut waited = 0u64;
                    while waited < delay_ms {
                        if self.cancel.load(Ordering::SeqCst) {
                            if let Some(f) = file.as_mut() {
                                let _ = f.flush().await;
                            }
                            return Err("已暂停下载".into());
                        }
                        let step = 200u64.min(delay_ms - waited);
                        tokio::time::sleep(Duration::from_millis(step)).await;
                        waited += step;
                    }
                    channel_idx = 0;
                    // 每轮重试前重新测速，网络恢复/镜像变化后自动切到最快且支持续传的通道
                    channels = self.ranked_channels(&config, &asset.url, asset.size).await;
                    if channels.is_empty() {
                        channels = vec![ChannelProbe::direct()];
                    }
                    best_speed = channels.iter().map(|c| c.speed).max().unwrap_or(0);
                    continue 'download;
                }
                let channel = channels[channel_idx].clone();
                let channel_id = channel.id.clone();
                let prefix = channel.prefix.clone();
                let url = format!("{prefix}{}", asset.url);
                {
                    let mut inner = self.inner.lock().unwrap();
                    inner.channel = channel_id.clone();
                }
                self.emit(app);
                let mut attempts = 0u32;
                let mut no_progress = 0u32;
                while received < total {
                    if self.cancel.load(Ordering::SeqCst) {
                        if let Some(f) = file.as_mut() {
                            let _ = f.flush().await;
                        }
                        return Err("已暂停下载".into());
                    }
                    attempts += 1;
                    let before = received;
                    let attempt: std::result::Result<(), AttemptError> = async {
                        let mut request = self
                            .client
                            .get(&url)
                            .header("Accept", "application/octet-stream");
                        if received > 0 {
                            request = request.header("Range", format!("bytes={received}-"));
                        }
                        let resp = request
                            .send()
                            .await
                            .map_err(|e| AttemptError::Retry(format!("下载失败：{e}")))?;
                        let status = resp.status();
                        // 断点续传：支持 Range 的通道直接 206 追加；不支持 Range 返回 200 时跳过已下载前缀再追加，
                        // 避免每次断线都从头重下。
                        let mut skip = 0u64;
                        if received > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT {
                            let expected_range =
                                format!("bytes {received}-{}/{}", total - 1, total);
                            let valid = resp
                                .headers()
                                .get("Content-Range")
                                .and_then(|v| v.to_str().ok())
                                .is_some_and(|r| r == expected_range);
                            if !valid {
                                return Err(AttemptError::Fatal("服务器返回了无效的断点范围".into()));
                            }
                        } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                            // 断点与服务器不一致：清空重下
                            file = Some(
                                tokio::fs::File::create(&part_path).await.map_err(|e| {
                                    AttemptError::Abort(format!("创建临时文件失败：{e}"))
                                })?,
                            );
                            hasher = Sha256::new();
                            received = 0;
                            last_bytes = 0;
                            return Err(AttemptError::Retry(
                                "服务器拒绝断点范围，已清空断点重下".into(),
                            ));
                        } else if status.is_success() {
                            if received > 0 {
                                skip = received;
                            }
                        } else {
                            let code = status.as_u16();
                            let msg = format!("下载失败：HTTP {code}");
                            return Err(if code == 408 || code == 429 || status.is_server_error() {
                                AttemptError::Retry(msg)
                            } else {
                                AttemptError::Fatal(msg)
                            });
                        }
                        let mut window_start = Instant::now();
                        let mut window_bytes = received;
                        let mut stream = resp.bytes_stream();
                        while let Some(chunk) = stream.next().await {
                            if self.cancel.load(Ordering::SeqCst) {
                                if let Some(f) = file.as_mut() {
                                    let _ = f.flush().await;
                                }
                                return Err(AttemptError::Retry("已暂停下载".into()));
                            }
                            let mut bytes = chunk
                                .map_err(|e| AttemptError::Retry(format!("下载中断：{e}")))?;
                            if skip > 0 {
                                let cut = skip.min(bytes.len() as u64) as usize;
                                skip -= cut as u64;
                                if cut == bytes.len() {
                                    continue;
                                }
                                bytes = bytes.slice(cut..);
                                if skip == 0 {
                                    window_start = Instant::now();
                                    window_bytes = received;
                                }
                            }
                            if received + bytes.len() as u64 > total {
                                return Err(AttemptError::Fatal(
                                    "安装包大小超过发布清单中的值".into(),
                                ));
                            }
                            if let Some(f) = file.as_mut() {
                                f.write_all(&bytes).await.map_err(|e| {
                                    AttemptError::Abort(format!("写入失败：{e}"))
                                })?;
                            }
                            hasher.update(&bytes);
                            received += bytes.len() as u64;
                            if last_emit.elapsed() >= Duration::from_millis(240) {
                                let speed = ((received - last_bytes) as f64
                                    / last_emit.elapsed().as_secs_f64().max(0.001))
                                    as u64;
                                last_bytes = received;
                                last_emit = Instant::now();
                                {
                                    let mut inner = self.inner.lock().unwrap();
                                    inner.progress = Some(json!({
                                        "received": received,
                                        "total": total,
                                        "speed": speed,
                                        "channel": channel_id
                                    }));
                                }
                                self.emit(app);
                            }
                            if received < total
                                && skip == 0
                                && window_start.elapsed() >= SLOW_WINDOW
                            {
                                let min_bytes = SLOW_MIN_BYTES.max(
                                    (best_speed / 4).saturating_mul(SLOW_WINDOW.as_secs()),
                                );
                                if received.saturating_sub(window_bytes) < min_bytes {
                                    if let Some(f) = file.as_mut() {
                                        let _ = f.flush().await;
                                    }
                                    return Err(AttemptError::Fatal(format!(
                                        "通道速度过慢（{} KB/s），已切换",
                                        (received.saturating_sub(window_bytes) / 1024).max(1)
                                    )));
                                }
                                window_start = Instant::now();
                                window_bytes = received;
                            }
                        }
                        if received >= total {
                            Ok(())
                        } else {
                            Err(AttemptError::Retry("安装包下载不完整，已保留断点".into()))
                        }
                    }
                    .await;
                    match attempt {
                        Ok(()) => {
                            if let Some(f) = file.as_mut() {
                                let _ = f.flush().await;
                            }
                            let actual = format!(
                                "{:x}",
                                std::mem::replace(&mut hasher, Sha256::new()).finalize()
                            );
                            if actual == expected {
                                if let Some(mut f) = file.take() {
                                    f.flush()
                                        .await
                                        .map_err(|e| format!("刷新文件失败：{e}"))?;
                                }
                                tokio::fs::rename(&part_path, &file_path)
                                    .await
                                    .map_err(|e| format!("保存安装包失败：{e}"))?;
                                let cfg = {
                                    let mut inner = self.inner.lock().unwrap();
                                    inner.channel = channel_id.clone();
                                    if inner.config.last_good_channel != channel_id {
                                        inner.config.last_good_channel = channel_id.clone();
                                    }
                                    inner.config.clone()
                                };
                                self.save_config_file(&cfg);
                                return Ok(true);
                            }
                            // 该通道返回了损坏数据：删除断点并切换下一通道重下
                            drop(file.take());
                            let _ = tokio::fs::remove_file(&part_path).await;
                            received = 0;
                            last_bytes = 0;
                            last_emit = Instant::now();
                            file = Some(
                                tokio::fs::File::create(&part_path)
                                    .await
                                    .map_err(|e| format!("创建临时文件失败：{e}"))?,
                            );
                            last_error = format!("{channel_id}：安装包 SHA256 校验失败");
                            channel_idx += 1;
                            continue 'download;
                        }
                        Err(err) => {
                            if self.cancel.load(Ordering::SeqCst) {
                                if let Some(f) = file.as_mut() {
                                    let _ = f.flush().await;
                                }
                                return Err("已暂停下载".into());
                            }
                            if let Some(f) = file.as_mut() {
                                let _ = f.flush().await;
                            }
                            match err {
                                AttemptError::Abort(m) => return Err(m),
                                AttemptError::Fatal(m) => {
                                    last_error = format!("{channel_id}：{m}");
                                    channel_idx += 1;
                                    continue 'download;
                                }
                                AttemptError::Retry(m) => {
                                    let progressed = received > before;
                                    if progressed {
                                        no_progress = 0;
                                    } else {
                                        no_progress += 1;
                                    }
                                    last_error = format!("{channel_id}：{m}");
                                    if no_progress >= 3 || attempts >= 12 {
                                        channel_idx += 1;
                                        continue 'download;
                                    }
                                    let delay_ms = if progressed {
                                        300u64
                                    } else {
                                        match no_progress {
                                            1 => 500,
                                            2 => 1000,
                                            _ => 2000,
                                        }
                                    };
                                    let mut waited = 0u64;
                                    while waited < delay_ms {
                                        if self.cancel.load(Ordering::SeqCst) {
                                            return Err("已暂停下载".into());
                                        }
                                        let step = 200u64.min(delay_ms - waited);
                                        tokio::time::sleep(Duration::from_millis(step)).await;
                                        waited += step;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(mut f) = file.take() {
                f.flush().await.map_err(|e| format!("刷新文件失败：{e}"))?;
            }
            Err(if last_error.is_empty() {
                "安装包下载未完成".into()
            } else {
                last_error
            })
        }
        .await;

        match result {
            Ok(_) => {
                self.cancel.store(false, Ordering::SeqCst);
                let file_name = file_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let mut inner = self.inner.lock().unwrap();
                inner.pkg = Some(Pkg {
                    path: file_path,
                    tag: release.tag.clone(),
                    name: asset.name.clone(),
                    sha_verified: true,
                    verified_repo: Some(repo.clone()),
                });
                inner.progress = None;
                inner.phase = "downloaded";
                inner.error.clear();
                inner.need_permission = false;
                let snap = self.snapshot_inner(&inner);
                drop(inner);
                self.save_pending(&Pending {
                    tag: release.tag.clone(),
                    name: asset.name.clone(),
                    file: file_name,
                    repo,
                    release: release.info(),
                });
                self.emit(app);
                snap
            }
            Err(err) => {
                let mut inner = self.inner.lock().unwrap();
                if self.cancel.load(Ordering::SeqCst) {
                    inner.phase = "paused";
                    inner.error.clear();
                    inner.need_permission = false;
                    let snap = self.snapshot_inner(&inner);
                    drop(inner);
                    self.emit(app);
                    snap
                } else {
                    inner.progress = None;
                    drop(inner);
                    let resume = self.has_partial(&release);
                    let lower = err.to_ascii_lowercase();
                    let need_permission = Self::is_permission_error(&err);
                    let msg = if need_permission {
                        format!(
                            "保存升级包失败：应用缺少写入权限，请在系统设置中允许本应用访问存储后重试。\n{err}"
                        )
                    } else if lower.contains("no space left") || err.contains("空间不足") {
                        format!("保存升级包失败：设备存储空间不足，请清理空间后重试。\n{err}")
                    } else if resume {
                        format!("{err}（已保留断点，将自动续传）")
                    } else {
                        err
                    };
                    let snap = {
                        let mut inner = self.inner.lock().unwrap();
                        inner.phase = "error";
                        inner.error = msg;
                        inner.need_permission = need_permission;
                        self.snapshot_inner(&inner)
                    };
                    self.emit(app);
                    // 手动下载失败时唤醒自动检查循环，尽快进入退避重试/断点续传
                    if !from_check && !need_permission {
                        self.reschedule.notify_one();
                    }
                    snap
                }
            }
        }
    }

    pub async fn install(&self, app: &AppHandle) -> Value {
        self.install_with(app, true).await
    }

    /// 启动时静默尝试安装：缺少权限时只给出提示状态，不自动跳转系统设置页
    pub async fn install_silent(&self, app: &AppHandle) -> Value {
        self.install_with(app, false).await
    }

    async fn install_with(&self, app: &AppHandle, open_settings: bool) -> Value {
        let pkg = self.inner.lock().unwrap().pkg.clone();
        let Some(pkg) = pkg else {
            let snap = self.set_phase("error", Some("尚未下载可安装的 APK".into()));
            self.emit(app);
            return snap;
        };
        if !pkg.path.is_file() {
            let snap = self.set_phase("error", Some("安装包文件已不存在，请重新下载".into()));
            self.emit(app);
            return snap;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.phase = "applying";
            inner.error.clear();
            inner.need_permission = false;
        }
        self.emit(app);
        let result = crate::mobile_plugin::call_async(
            app.clone(),
            "installApk".into(),
            json!({ "path": pkg.path.to_string_lossy(), "openSettings": open_settings }),
        )
        .await;
        let snap = match result {
            Ok(_) => self.set_phase("downloaded", None),
            Err(err) => {
                let need_permission = Self::is_permission_error(&err);
                let msg = if need_permission {
                    format!("需要开启安装权限：{err}")
                } else {
                    format!("调起系统安装器失败：{err}")
                };
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    inner.phase = "error";
                    inner.error = msg;
                    inner.need_permission = need_permission;
                    self.snapshot_inner(&inner)
                };
                snap
            }
        };
        self.emit(app);
        snap
    }

    /// 引导用户到系统设置页开启升级所需权限（安装未知应用 / 应用详情）
    pub async fn open_permission(&self, app: &AppHandle) -> Value {
        let result = crate::mobile_plugin::call_async(
            app.clone(),
            "openUpdatePermission".into(),
            json!({}),
        )
        .await;
        if let Err(err) = result {
            let snap = {
                let mut inner = self.inner.lock().unwrap();
                inner.error = format!("打开权限设置失败：{err}");
                self.snapshot_inner(&inner)
            };
            self.emit(app);
            return snap;
        }
        self.snapshot()
    }

    /// 手动测试通道：拉取最新 APK 并对各通道做真实测速与断点续传能力探测
    pub async fn probe(&self) -> Value {
        let config = self.inner.lock().unwrap().config.clone();
        let repo = config.repo.clone();
        let release = match self.fetch_release(&repo, None).await {
            Ok(r) => r,
            Err(err) => {
                return json!([{
                    "id": "github", "prefix": "https://api.github.com", "ok": false, "ms": 0,
                    "error": err
                }])
            }
        };
        let Some(asset) = release.apk_asset() else {
            return json!([{
                "id": "github", "prefix": "https://api.github.com", "ok": false, "ms": 0,
                "error": "未找到 Android APK 资源"
            }]);
        };
        let mut probes = self.probe_channels(&config, &asset.url, asset.size).await;
        Self::sort_probes(&mut probes, &config.last_good_channel);
        Value::Array(
            probes
                .into_iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "prefix": p.prefix,
                        "ok": p.ok,
                        "ms": p.ms,
                        "speed": p.speed,
                        "range": p.range,
                        "error": if p.error.is_empty() { None } else { Some(p.error) }
                    })
                })
                .collect(),
        )
    }

    pub fn last_check_iso(&self) -> String {
        now_iso()
    }
}
