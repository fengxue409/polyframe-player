use reqwest::{
    header::{ACCEPT, CONTENT_RANGE, RANGE},
    Client, Response, StatusCode, Url,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use futures_util::{stream::FuturesUnordered, StreamExt};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{
    fs,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{Mutex as AsyncMutex, Notify},
    time::{sleep, timeout},
};

const REPO: &str = "fengxue409/polyframe-player";
/// 内置 GitHub 代理候选：启动下载前会并发实测吞吐与断点续传能力，自动选用最快通道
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

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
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
            repo: std::env::var("PF_UPDATE_REPO").unwrap_or_else(|_| REPO.to_string()),
            extra_channels: vec![],
            disabled_channels: vec![],
            last_good_channel: String::new(),
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Release {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
    html_url: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

#[derive(Clone)]
struct Package {
    path: PathBuf,
    tag: String,
    name: String,
    digest: String,
    repo: String,
}

/// 已下载并校验完成、等待重启生效的升级包元数据（跨启动保留，下次打开自动应用）
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    tag: String,
    name: String,
    file: String,
    digest: String,
    repo: String,
    size: u64,
    release: Release,
}

struct State {
    config: Config,
    phase: &'static str,
    error: String,
    latest: Option<Release>,
    history: Vec<Value>,
    progress: Option<Value>,
    package: Option<Package>,
    channel: String,
}

pub struct Updater {
    data: Mutex<State>,
    operation: AsyncMutex<()>,
    reschedule: Notify,
    cancel: AtomicBool,
    client: Client,
    version: Version,
    form: &'static str,
    target: Option<PathBuf>,
    dir: PathBuf,
    config_path: PathBuf,
    pending_path: PathBuf,
}

type Result<T> = std::result::Result<T, String>;

/// 单次传输失败：区分可自动重试（网络抖动/5xx/断流）、应换通道（过慢）与不可重试（4xx/磁盘/校验类）
struct TransferError {
    message: String,
    retryable: bool,
    switch: bool,
}

const TRANSFER_MAX_ATTEMPTS: u32 = 20;
const TRANSFER_MAX_NO_PROGRESS: u32 = 3;
/// 连续 15 秒平均速度低于 16KB/s 或不足最快通道测速的 1/4，视为该通道过慢，自动切换并继续断点续传
const SLOW_WINDOW: Duration = Duration::from_secs(15);
const SLOW_MIN_BYTES: u64 = 240 * 1024;
/// 通道测速：并发拉取安装包中段真实数据，按实测吞吐排序（响应快不代表下载快）
const PROBE_SAMPLE_BYTES: u64 = 256 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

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

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn version(tag: &str) -> Option<Version> {
    Version::parse(tag.trim_start_matches(['v', 'V'])).ok()
}

fn digest(value: &str) -> Option<String> {
    (value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn repo_valid(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        [owner, name].iter().all(|part| {
            !part.is_empty()
                && !matches!(*part, "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
    })
}

fn suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut path = file.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

impl Release {
    fn info(&self) -> Value {
        json!({ "tag": self.tag_name, "name": self.name.as_deref().unwrap_or(&self.tag_name),
            "notes": self.body.as_deref().unwrap_or_default().chars().take(4000).collect::<String>(),
            "publishedAt": self.published_at.as_deref().unwrap_or_default(), "url": self.html_url.as_deref().unwrap_or_default() })
    }

    fn asset(&self, repo: &str, portable: bool) -> Option<(&Asset, String)> {
        if self.draft || self.prerelease {
            return None;
        }
        let version = version(&self.tag_name)?;
        let expected = if portable {
            format!("polyframe.player.{version}.exe")
        } else {
            format!("polyframe.player.{version}.setup.exe")
        };
        let legacy_installer = format!("polyframe.player.setup.{version}.exe");
        let prefix = format!("https://github.com/{repo}/releases/download/");
        let usable = |asset: &Asset| {
            asset.size > 0
                && asset.browser_download_url.starts_with(&prefix)
                && asset
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        };
        let matching = |name: &str| {
            self.assets
                .iter()
                .filter(|asset| usable(asset))
                .find(|asset| asset.name.replace(' ', ".").eq_ignore_ascii_case(name))
        };
        let asset = matching(&expected)
            .or_else(|| (!portable).then(|| matching(&legacy_installer)).flatten())?;
        let checksum = asset
            .digest
            .as_deref()
            .and_then(|value| value.strip_prefix("sha256:"))
            .and_then(digest)?;
        Some((asset, checksum))
    }
}

impl Updater {
    pub fn new(app: &AppHandle, root: &Path) -> Self {
        let config_path = root.join("update-config.json");
        let old_config = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|dir| dir.join("PolyFrame Player/update-config.json"));
        let config = std::fs::read(&config_path)
            .ok()
            .or_else(|| old_config.and_then(|path| std::fs::read(path).ok()))
            .and_then(|bytes| serde_json::from_slice::<Config>(&bytes).ok())
            .unwrap_or_default();
        let portable = std::env::var_os("PORTABLE_EXECUTABLE_FILE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file());
        let form = if cfg!(debug_assertions) {
            "dev"
        } else if portable.is_some() {
            "portable"
        } else {
            "installer"
        };
        let target = (form != "dev")
            .then(|| portable.or_else(|| std::env::current_exe().ok()))
            .flatten();
        let failure = target.as_deref().and_then(|exe| {
            let path = suffix(exe, ".pfupdate-error");
            let message = std::fs::read_to_string(&path).ok()?;
            let _ = std::fs::remove_file(path);
            Some(format!(
                "更新失败：{}",
                message.chars().take(500).collect::<String>()
            ))
        });
        let version = app.package_info().version.clone();
        let dir = root.join("updates");
        let pending_path = dir.join("pending.json");
        // 上次已下载并校验完成、但用户选择稍后：恢复为就绪态，启动后自动应用更新
        let restored = if failure.is_none() && form != "dev" {
            Self::read_pending(&dir, &pending_path, &version)
        } else {
            None
        };
        if failure.is_some() {
            // 上次安装失败：不再自动重试，避免每次启动循环失败
            let _ = std::fs::remove_file(&pending_path);
        }
        let (package, latest, phase) = match restored {
            Some(pending) => (
                Some(Package {
                    path: dir.join(&pending.file),
                    tag: pending.tag,
                    name: pending.name,
                    digest: pending.digest,
                    repo: pending.repo,
                }),
                Some(pending.release),
                "restart-required",
            ),
            None => (None, None, if failure.is_some() { "error" } else { "idle" }),
        };
        Self {
            data: Mutex::new(State {
                config,
                phase,
                error: failure.unwrap_or_default(),
                latest,
                history: vec![],
                progress: None,
                package,
                channel: String::new(),
            }),
            operation: AsyncMutex::new(()),
            reschedule: Notify::new(),
            cancel: AtomicBool::new(false),
            client: Client::builder()
                .user_agent("PolyFrame-Player")
                .https_only(true)
                .connect_timeout(Duration::from_secs(12))
                .read_timeout(Duration::from_secs(45))
                .build()
                .expect("update HTTP client"),
            version,
            form,
            target,
            dir,
            config_path,
            pending_path,
        }
    }

    fn read_pending(dir: &Path, pending_path: &Path, current: &Version) -> Option<Pending> {
        let bytes = std::fs::read(pending_path).ok()?;
        let pending: Pending = match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(_) => {
                let _ = std::fs::remove_file(pending_path);
                return None;
            }
        };
        let path = dir.join(&pending.file);
        let valid = version(&pending.tag).is_some_and(|v| v > current.clone())
            && digest(&pending.digest).is_some()
            && std::fs::metadata(&path).is_ok_and(|m| pending.size == 0 || m.len() == pending.size);
        if !valid {
            let _ = std::fs::remove_file(pending_path);
            return None;
        }
        Some(pending)
    }

    fn save_pending(&self, pending: &Pending) {
        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let temp = suffix(&self.pending_path, ".tmp");
        let Ok(bytes) = serde_json::to_vec_pretty(pending) else {
            return;
        };
        if std::fs::write(&temp, bytes).is_ok() {
            let _ = std::fs::rename(&temp, &self.pending_path);
        }
    }

    fn clear_pending(&self) {
        let _ = std::fs::remove_file(&self.pending_path);
    }

    /// 启动时检测到上次已就绪的升级包：由壳层自动应用更新，实现「暂不重启，下次打开自动生效」
    pub fn should_auto_install(&self) -> bool {
        let state = self.state();
        state.phase == "restart-required" && state.package.is_some()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.data.lock().unwrap()
    }

    fn snapshot_of(&self, data: &State) -> Value {
        json!({ "phase": data.phase, "form": self.form, "currentVersion": self.version.to_string(),
            "config": data.config, "latest": data.latest.as_ref().map(Release::info), "history": data.history,
            "progress": data.progress, "pkg": data.package.as_ref().map(|p| json!({ "path": p.path, "tag": p.tag,
                "name": p.name, "shaVerified": true, "verifiedRepo": p.repo })),
            "backupAvailable": self.form == "portable" && self.target.as_deref().is_some_and(|p| suffix(p, ".pfold").is_file()),
            "replaceOnExit": self.form == "portable", "channel": data.channel, "error": data.error })
    }

    pub fn snapshot(&self) -> Value {
        self.snapshot_of(&self.state())
    }

    /// 暂停下载：保留 .part 断点，状态切到 paused，可再次 download 续传
    pub fn pause(&self, app: &AppHandle) -> Value {
        let mut state = self.state();
        if state.phase == "downloading" {
            self.cancel.store(true, Ordering::SeqCst);
            state.phase = "paused";
            state.error.clear();
        }
        let result = self.snapshot_of(&state);
        drop(state);
        let _ = app.emit_to("main", "pf-update-state", &result);
        result
    }

    #[cfg(windows)]
    pub fn portable_target(&self) -> Option<PathBuf> {
        if self.form == "portable" {
            self.target.clone()
        } else {
            None
        }
    }

    fn change(&self, app: &AppHandle, f: impl FnOnce(&mut State)) {
        let mut state = self.state();
        f(&mut state);
        let _ = app.emit_to("main", "pf-update-state", self.snapshot_of(&state));
    }

    fn phase(&self, app: &AppHandle, phase: &'static str, message: String) {
        self.change(app, |data| {
            data.phase = phase;
            data.error = message;
        });
    }

    fn save_config(&self, config: &Config) -> Result<()> {
        std::fs::create_dir_all(&self.dir).map_err(error)?;
        let temp = suffix(&self.config_path, ".tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(config).map_err(error)?).map_err(error)?;
        std::fs::rename(&temp, &self.config_path).map_err(error)
    }

    pub fn configure(&self, app: &AppHandle, patch: Value) -> Result<Value> {
        let patch = patch.as_object().ok_or("无效的更新配置")?;
        let mut state = self.state();
        let old = &state.config;
        let mut config_value = serde_json::to_value(old).map_err(error)?;
        let fields = config_value.as_object_mut().unwrap();
        for (key, value) in patch {
            if fields.contains_key(key) {
                fields.insert(key.to_owned(), value.clone());
            }
        }
        let mut config: Config = serde_json::from_value(config_value).map_err(error)?;
        config.repo = config.repo.trim().to_string();
        if !repo_valid(&config.repo) {
            return Err("更新源需要使用 owner/repo 格式".into());
        }
        config.interval_hours = config.interval_hours.clamp(1, 72);
        let source_changed = old.repo != config.repo;
        let schedule_changed = source_changed
            || old.enabled != config.enabled
            || old.interval_hours != config.interval_hours
            || old.auto_download != config.auto_download;
        if source_changed && self.operation.try_lock().is_err() {
            return Err("更新进行中，请稍后修改更新源".into());
        }
        if source_changed {
            config.last_good_channel.clear();
            self.clear_pending();
        }
        self.save_config(&config)?;
        state.config = config;
        if source_changed {
            state.latest = None;
            state.history.clear();
            state.package = None;
            state.progress = None;
            state.phase = "idle";
            state.error.clear();
            state.channel.clear();
        }
        let result = self.snapshot_of(&state);
        let _ = app.emit_to("main", "pf-update-state", &result);
        if schedule_changed {
            self.reschedule.notify_one();
        }
        Ok(result)
    }

    pub async fn auto_check(&self, app: &AppHandle) {
        if self.form == "dev" {
            return;
        }
        let mut delay = Duration::from_secs(10);
        let mut retries = 0u32;
        loop {
            tokio::select! {
                _ = self.reschedule.notified() => delay = Duration::from_secs(2),
                _ = sleep(delay) => {
                    let config = self.state().config.clone();
                    if config.enabled { self.check(app).await; }
                    let mut next = config.interval_hours.clamp(1, 72) * 3600;
                    // 检查/下载失败：按 5s→10s→20s→40s→60s 退避自动重试；
                    // 已有 .part 断点时一直保持 60 秒内自动续传，直到成功或被用户暂停。
                    if config.enabled {
                        let (failed, partial) = {
                            let state = self.state();
                            (
                                state.phase == "error",
                                state
                                    .latest
                                    .clone()
                                    .is_some_and(|latest| self.has_partial(&config, &latest)),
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
        }
    }

    fn channels(config: &Config) -> Vec<(String, String)> {
        let mut list = vec![("direct".to_string(), String::new())];
        list.extend(MIRRORS.map(|host| (host.to_string(), format!("https://{host}/"))));
        list.extend(
            config
                .extra_channels
                .iter()
                .map(|prefix| prefix.trim())
                .filter(|prefix| prefix.starts_with("https://"))
                .enumerate()
                .map(|(i, prefix)| {
                    (
                        format!("custom-{}", i + 1),
                        format!("{}/", prefix.trim_end_matches('/')),
                    )
                }),
        );
        list.retain(|(id, _)| !config.disabled_channels.contains(id));
        list.sort_by_key(|(id, _)| id != &config.last_good_channel);
        list
    }

    fn api_url(repo: &str) -> Result<Url> {
        if !repo_valid(repo) {
            return Err("更新源需要使用 owner/repo 格式".into());
        }
        Url::parse(&format!("https://api.github.com/repos/{repo}/releases")).map_err(error)
    }

    /// 元数据请求：直连 + 内置/自定义代理并发竞速，谁先返回有效 JSON 用谁（官方 API 慢或被墙时自动走代理）
    async fn fetch_json<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        url: Url,
        config: &Config,
    ) -> Result<T> {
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
                    .header(ACCEPT, "application/vnd.github+json")
                    .timeout(Duration::from_secs(8))
                    .send()
                    .await
                    .map_err(|e| format!("{id}：{e}"))?;
                let status = resp.status();
                if !status.is_success() {
                    return Err(format!("{id}：HTTP {}", status.as_u16()));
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

    async fn release(&self, repo: &str, tag: Option<&str>) -> Result<Release> {
        let mut url = Self::api_url(repo)?;
        if let Some(tag) = tag {
            url.path_segments_mut().unwrap().extend(["tags", tag]);
        } else {
            url.path_segments_mut().unwrap().push("latest");
        }
        let config = self.state().config.clone();
        let release: Release = self.fetch_json(url, &config).await?;
        if tag.is_some_and(|tag| tag != release.tag_name) {
            return Err("更新源返回了不同的版本".into());
        }
        Ok(release)
    }

    /// 并发测速：向每个通道请求安装包中段的一段真实数据（开放 Range，同时验证断点续传能力），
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
                        .map_err(error)?;
                    let status = resp.status();
                    if status == StatusCode::PARTIAL_CONTENT {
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
                                    return Err(error(err));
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

    pub async fn check(&self, app: &AppHandle) -> Value {
        let Ok(_lock) = self.operation.try_lock() else {
            return self.snapshot();
        };
        if self.state().package.is_some() {
            return self.snapshot();
        }
        self.phase(app, "checking", String::new());
        let config = self.state().config.clone();
        let result = async {
            let release = self.release(&config.repo, None).await?;
            let ver = version(&release.tag_name).ok_or("发布版本号无效")?;
            self.change(app, |state| {
                state.latest = Some(release.clone());
                state.channel = String::new();
            });
            if ver <= self.version {
                self.phase(app, "uptodate", String::new());
            } else {
                release
                    .asset(&config.repo, self.form == "portable")
                    .ok_or("未找到带官方 SHA256 摘要的适用安装包")?;
                self.phase(app, "available", String::new());
                // 存在未完成的 .part 断点时，即使关闭了自动下载也自动续传（覆盖应用重启/上次失败）
                let resume = self.has_partial(&config, &release);
                if (self.state().config.auto_download || resume) && self.form != "dev" {
                    self.cancel.store(false, Ordering::SeqCst);
                    if let Err(err) = self.prepare(app, &config, &release).await {
                        if self.cancel.load(Ordering::SeqCst) {
                            self.phase(app, "paused", String::new());
                        } else {
                            self.phase(app, "error", format!("下载更新失败：{err}"));
                        }
                    }
                }
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(err) = result {
            self.phase(app, "error", format!("检查更新失败：{err}"));
        }
        self.snapshot()
    }

    pub async fn download(&self, app: &AppHandle, tag: Option<&str>) -> Value {
        let _lock = match self.operation.try_lock() {
            Ok(lock) => lock,
            Err(_) => {
                // 暂停后旧下载任务可能正在收尾：等待其释放后再续传
                if self.state().phase == "paused" {
                    self.operation.lock().await
                } else {
                    return self.snapshot();
                }
            }
        };
        self.cancel.store(false, Ordering::SeqCst);
        let config = self.state().config.clone();
        let latest = self.state().latest.clone();
        let result = async {
            if self.form == "dev" {
                return Err("开发模式下请使用安装包测试更新".into());
            }
            self.change(app, |state| {
                state.package = None;
                state.phase = "downloading";
                state.error.clear();
                state.progress = None;
            });
            let release = match (tag, latest) {
                (None, Some(release)) => release,
                _ => self.release(&config.repo, tag).await?,
            };
            if self.state().latest.is_none() {
                self.change(app, |state| state.latest = Some(release.clone()));
            }
            self.prepare(app, &config, &release).await
        }
        .await;
        if let Err(err) = result {
            if self.cancel.load(Ordering::SeqCst) {
                self.phase(app, "paused", String::new());
            } else {
                let resume = {
                    let state = self.state();
                    state
                        .latest
                        .clone()
                        .is_some_and(|latest| self.has_partial(&config, &latest))
                };
                let msg = if resume {
                    format!("下载更新失败：{err}（已保留断点，将自动续传）")
                } else {
                    format!("下载更新失败：{err}")
                };
                self.phase(app, "error", msg);
                // 唤醒自动检查循环，尽快进入退避重试/断点续传
                self.reschedule.notify_one();
            }
        }
        self.snapshot()
    }

    fn partial_paths(&self, config: &Config, release: &Release) -> Option<(PathBuf, PathBuf, u64)> {
        let (asset, expected) = release.asset(&config.repo, self.form == "portable")?;
        let file = self.dir.join(format!("{}-{}", &expected[..16], asset.name));
        let part = suffix(&file, ".part");
        Some((file, part, asset.size))
    }

    /// 是否存在可续传的未完成下载（.part 非空且不超过目标大小）
    fn has_partial(&self, config: &Config, release: &Release) -> bool {
        let Some((file, part, size)) = self.partial_paths(config, release) else {
            return false;
        };
        if std::fs::metadata(&file).is_ok_and(|m| m.len() == size) {
            return false;
        }
        std::fs::metadata(&part).is_ok_and(|m| m.len() > 0 && m.len() <= size)
    }

    async fn prepare(&self, app: &AppHandle, config: &Config, release: &Release) -> Result<()> {
        let (asset, expected) = release
            .asset(&config.repo, self.form == "portable")
            .ok_or("未找到已校验的适用安装包")?;
        fs::create_dir_all(&self.dir).await.map_err(error)?;
        let file = self.dir.join(format!("{}-{}", &expected[..16], asset.name));
        let part = suffix(&file, ".part");
        // 断点续传：初始进度直接显示已有 .part 大小，探测通道期间也不会掉回 0
        let mut existing = fs::metadata(&part).await.map_or(0, |m| m.len());
        if existing > asset.size {
            let _ = fs::remove_file(&part).await;
            existing = 0;
        }
        self.change(app, |data| {
            data.phase = "downloading";
            data.channel = String::new();
            data.progress = Some(json!({ "received": existing, "total": asset.size, "speed": 0 }));
        });
        if !fs::metadata(&file)
            .await
            .is_ok_and(|m| m.len() == asset.size)
            || hash_file(&file).await? != expected
        {
            if file.exists() {
                fs::remove_file(&file).await.map_err(error)?;
            }
            let mut last = "所有下载通道均不可用".to_string();
            let mut downloaded = false;
            'attempts: for round in 0..3 {
                if round > 0 {
                    // 多轮通道尝试之间留出退避，覆盖瞬时断网；每轮都会从当前 .part 断点续传
                    sleep(Duration::from_secs(1u64 << round)).await;
                }
                // 每轮重新测速，自动挑选当前最快且支持断点续传的通道（官方直连慢时自动走更快的镜像）
                let ranked = self
                    .ranked_channels(config, &asset.browser_download_url, asset.size)
                    .await;
                let best_speed = ranked.iter().map(|c| c.speed).max().unwrap_or(0);
                for channel in ranked {
                    if self.cancel.load(Ordering::SeqCst) {
                        return Err("已暂停下载".into());
                    }
                    match self
                        .transfer(
                            app,
                            &channel.id,
                            &format!("{}{}", channel.prefix, asset.browser_download_url),
                            asset.size,
                            &part,
                            best_speed,
                        )
                        .await
                    {
                        Ok(()) => {
                            if hash_file(&part).await? == expected {
                                fs::rename(&part, &file).await.map_err(error)?;
                                self.change(app, |data| {
                                    data.config.last_good_channel = channel.id;
                                    let _ = self.save_config(&data.config);
                                });
                                downloaded = true;
                                break 'attempts;
                            }
                            fs::remove_file(&part).await.map_err(error)?;
                            last = "安装包 SHA256 校验失败".into();
                        }
                        Err(err) => {
                            if self.cancel.load(Ordering::SeqCst) {
                                return Err("已暂停下载".into());
                            }
                            last = format!("{}：{err}", channel.id);
                        }
                    }
                }
            }
            if !downloaded {
                return Err(last);
            }
        }
        let pending = Pending {
            tag: release.tag_name.clone(),
            name: asset.name.clone(),
            file: file
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            digest: expected.clone(),
            repo: config.repo.clone(),
            size: asset.size,
            release: release.clone(),
        };
        self.save_pending(&pending);
        self.change(app, |data| {
            data.package = Some(Package {
                path: file,
                tag: release.tag_name.clone(),
                name: asset.name.clone(),
                digest: expected,
                repo: config.repo.clone(),
            });
            data.phase = "restart-required";
            data.progress = None;
        });
        Ok(())
    }

    /// 自动断点恢复：单次请求中断/断流后按当前 .part 长度带 Range 重试，
    /// 有进度时重置失败计数；连续无进度或不可重试错误才把错误交给上层换通道。
    async fn transfer(
        &self,
        app: &AppHandle,
        channel: &str,
        url: &str,
        total: u64,
        file: &Path,
        best_speed: u64,
    ) -> Result<()> {
        let mut attempts = 0u32;
        let mut no_progress = 0u32;
        loop {
            if self.cancel.load(Ordering::SeqCst) {
                return Err("已暂停下载".into());
            }
            attempts += 1;
            let before = fs::metadata(file).await.map_or(0, |m| m.len());
            match self.transfer_once(app, channel, url, total, file, best_speed).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    if self.cancel.load(Ordering::SeqCst) {
                        return Err("已暂停下载".into());
                    }
                    let after = fs::metadata(file).await.map_or(0, |m| m.len());
                    if after >= total && total > 0 {
                        return Ok(());
                    }
                    let progressed = after > before;
                    if progressed {
                        no_progress = 0;
                    } else {
                        no_progress += 1;
                    }
                    if err.switch
                        || !err.retryable
                        || no_progress >= TRANSFER_MAX_NO_PROGRESS
                        || attempts >= TRANSFER_MAX_ATTEMPTS
                    {
                        return Err(err.message);
                    }
                    let delay = if progressed {
                        Duration::from_millis(300)
                    } else {
                        match no_progress {
                            1 => Duration::from_millis(500),
                            2 => Duration::from_millis(1000),
                            _ => Duration::from_millis(2000),
                        }
                    };
                    let mut waited = Duration::ZERO;
                    while waited < delay {
                        if self.cancel.load(Ordering::SeqCst) {
                            return Err("已暂停下载".into());
                        }
                        let step = Duration::from_millis(200).min(delay - waited);
                        sleep(step).await;
                        waited += step;
                    }
                }
            }
        }
    }

    async fn transfer_once(
        &self,
        app: &AppHandle,
        channel: &str,
        url: &str,
        total: u64,
        file: &Path,
        best_speed: u64,
    ) -> std::result::Result<(), TransferError> {
        let fatal = |message: String| TransferError {
            message,
            retryable: false,
            switch: false,
        };
        let retry = |message: String| TransferError {
            message,
            retryable: true,
            switch: false,
        };
        let mut offset = fs::metadata(file).await.map_or(0, |m| m.len());
        if offset == total {
            return Ok(());
        }
        if offset > total {
            offset = 0;
        }
        let mut request = self.client.get(url);
        if offset > 0 {
            request = request.header(RANGE, format!("bytes={offset}-"));
        }
        let mut resp: Response = request.send().await.map_err(|e| retry(error(e)))?;
        let status = resp.status();
        // 断点续传：支持 Range 的通道直接 206 追加；不支持 Range 返回 200 时跳过已下载前缀再追加，
        // 避免每次断线都从头重下。
        let mut skip = 0u64;
        if status == StatusCode::PARTIAL_CONTENT {
            let valid = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|range| range == format!("bytes {offset}-{}/{total}", total - 1));
            if !valid {
                return Err(fatal("服务器返回了无效的断点范围".into()));
            }
        } else if status == StatusCode::RANGE_NOT_SATISFIABLE {
            // 断点与服务器不一致：清掉断点，下一次尝试从头下载
            let _ = fs::remove_file(file).await;
            return Err(retry("服务器拒绝断点范围，已清空断点重下".into()));
        } else if status.is_success() {
            if offset > 0 {
                skip = offset;
            } else {
                offset = 0;
            }
        } else {
            let retryable =
                status.as_u16() == 408 || status.as_u16() == 429 || status.is_server_error();
            return Err(TransferError {
                message: format!("下载失败：HTTP {}", status.as_u16()),
                retryable,
                switch: false,
            });
        }
        let mut output = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(offset > 0)
            .truncate(offset == 0)
            .open(file)
            .await
            .map_err(|e| fatal(error(e)))?;
        let mut received = offset;
        let mut last = Instant::now();
        let mut last_bytes = offset;
        let mut window_start = Instant::now();
        let mut window_bytes = offset;
        loop {
            let mut chunk = match resp.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(err) => {
                    let _ = output.flush().await;
                    return Err(retry(format!("下载中断：{}", error(err))));
                }
            };
            if self.cancel.load(Ordering::SeqCst) {
                let _ = output.flush().await;
                return Err(fatal("已暂停下载".into()));
            }
            if skip > 0 {
                let cut = skip.min(chunk.len() as u64) as usize;
                skip -= cut as u64;
                if cut == chunk.len() {
                    continue;
                }
                chunk = chunk.slice(cut..);
                if skip == 0 {
                    window_start = Instant::now();
                    window_bytes = received;
                }
            }
            received += chunk.len() as u64;
            if received > total {
                let _ = output.flush().await;
                return Err(fatal("安装包大小超过发布清单中的值".into()));
            }
            if let Err(err) = output.write_all(&chunk).await {
                let _ = output.flush().await;
                return Err(fatal(error(err)));
            }
            let elapsed = last.elapsed();
            if elapsed >= Duration::from_millis(300) || received == total {
                let speed =
                    ((received - last_bytes) as f64 / elapsed.as_secs_f64().max(0.001)) as u64;
                self.change(app, |data| {
                    data.channel = channel.to_string();
                    data.progress =
                        Some(json!({ "received": received, "total": total, "speed": speed }));
                });
                last = Instant::now();
                last_bytes = received;
            }
            if received < total
                && skip == 0
                && window_start.elapsed() >= SLOW_WINDOW
            {
                let min_bytes = SLOW_MIN_BYTES.max(
                    (best_speed / 4).saturating_mul(SLOW_WINDOW.as_secs()),
                );
                if received.saturating_sub(window_bytes) < min_bytes {
                    let _ = output.flush().await;
                    return Err(TransferError {
                        message: format!(
                            "通道速度过慢（{} KB/s），已切换",
                            (received.saturating_sub(window_bytes) / 1024)
                                .max(1)
                        ),
                        retryable: true,
                        switch: true,
                    });
                }
                window_start = Instant::now();
                window_bytes = received;
            }
        }
        if let Err(err) = output.sync_all().await {
            return Err(fatal(error(err)));
        }
        if received == total {
            Ok(())
        } else {
            Err(retry("安装包下载不完整，已保留断点".into()))
        }
    }

    pub async fn history(&self, app: &AppHandle) -> Result<Vec<Value>> {
        let config = self.state().config.clone();
        let mut url = Self::api_url(&config.repo)?;
        url.query_pairs_mut().append_pair("per_page", "25");
        let releases: Vec<Release> = self.fetch_json(url, &config).await?;
        let history: Vec<_> = releases
            .iter()
            .filter(|r| r.asset(&config.repo, self.form == "portable").is_some())
            .take(5)
            .map(Release::info)
            .collect();
        self.change(app, |state| {
            if state.config.repo == config.repo {
                state.history = history.clone();
            }
        });
        Ok(history)
    }

    /// 手动测试通道：拉取最新安装包并对各通道做真实测速与断点续传能力探测
    pub async fn probe(&self) -> Result<Vec<Value>> {
        let config = self.state().config.clone();
        let release = self.release(&config.repo, None).await?;
        let (asset, _) = release
            .asset(&config.repo, self.form == "portable")
            .ok_or("未找到带官方 SHA256 摘要的适用安装包")?;
        let mut probes = self
            .probe_channels(&config, &asset.browser_download_url, asset.size)
            .await;
        Self::sort_probes(&mut probes, &config.last_good_channel);
        Ok(probes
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
            .collect())
    }

    pub fn open_dir(&self) -> bool {
        std::fs::create_dir_all(&self.dir).is_ok()
            && std::process::Command::new("explorer.exe")
                .arg(&self.dir)
                .spawn()
                .is_ok()
    }

    pub async fn install(&self, app: &AppHandle, restore: bool) -> Value {
        let Ok(_lock) = self.operation.try_lock() else {
            return self.snapshot();
        };
        if restore {
            // 回退上一版时清掉待生效升级包，避免下次启动又自动升级回去
            self.clear_pending();
        }
        self.phase(app, "applying", String::new());
        if let Err(err) = self.launch_helper(app, restore).await {
            self.phase(app, "error", format!("无法重启安装：{err}"));
        } else if app
            .get_webview_window("main")
            .is_none_or(|window| window.close().is_err())
        {
            app.state::<super::core::Core>().shutdown().await;
            app.exit(0);
        }
        self.snapshot()
    }

    async fn launch_helper(&self, app: &AppHandle, restore: bool) -> Result<()> {
        let target = self.target.as_deref().ok_or("当前运行状态不可安装更新")?;
        let package = self.state().package.clone();
        let backup = suffix(target, ".pfold");
        let (source, expected) = if restore && self.form == "portable" {
            (backup.as_path(), hash_file(&backup).await?)
        } else {
            let package = package.as_ref().ok_or("更新包尚未下载")?;
            (package.path.as_path(), package.digest.clone())
        };
        let helper = self
            .dir
            .join(format!("pf-update-helper-{}.exe", std::process::id()));
        fs::create_dir_all(&self.dir).await.map_err(error)?;
        fs::copy(
            app.path()
                .resource_dir()
                .map_err(error)?
                .join("pf-core/pf-update-helper.exe"),
            &helper,
        )
        .await
        .map_err(error)?;
        let mut args = Vec::new();
        if self.form == "portable" {
            let stage = suffix(target, ".pfnew");
            fs::copy(source, stage).await.map_err(error)?;
        } else {
            args.extend(["--install".into(), source.as_os_str().to_owned()]);
        }
        args.extend([
            target.as_os_str().to_owned(),
            std::process::id().to_string().into(),
            expected.into(),
        ]);
        let mut cmd = Command::new(helper);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x08000000 | 0x00000200);
        let mut process = cmd.spawn().map_err(error)?;
        let mut stdout = BufReader::new(process.stdout.take().unwrap()).lines();
        let ready = matches!(timeout(Duration::from_secs(8), stdout.next_line()).await, Ok(Ok(Some(line))) if line == "ready");
        if !ready {
            let _ = process.kill().await;
            return Err("更新辅助进程未就绪".into());
        }
        if self.form == "portable" {
            let marker = suffix(target, &format!(".pfrestart-{}", std::process::id()));
            if let Err(err) = fs::write(&marker, b"").await {
                let _ = process.kill().await;
                return Err(error(err));
            }
        }
        if restore
            || package
                .as_ref()
                .and_then(|p| version(&p.tag))
                .is_some_and(|v| v < self.version)
        {
            let result = (|| {
                let mut state = self.state();
                let mut config = state.config.clone();
                config.auto_download = false;
                self.save_config(&config)?;
                state.config = config;
                Ok::<(), String>(())
            })();
            if let Err(err) = result {
                let _ = process.kill().await;
                return Err(err);
            }
        }
        Ok(())
    }
}

async fn hash_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).await.map_err(error)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let count = file.read(&mut buffer).await.map_err(error)?;
        if count == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&buffer[..count]);
    }
}
