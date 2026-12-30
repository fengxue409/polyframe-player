//! P60 Android 应用内更新（GitHub Release APK）：
//! 检查最新 Release → 选择 arm64/universal APK → 流式下载并校验 SHA256 →
//! 调起系统安装器（Kotlin PolyframePlugin.installApk）。
use futures_util::StreamExt;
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
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_download: false,
            interval_hours: 6,
            repo: std::env::var("PF_UPDATE_REPO").unwrap_or_else(|_| DEFAULT_REPO.into()),
        }
    }
}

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

struct Inner {
    config: Config,
    phase: &'static str,
    error: String,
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
    lock: tokio::sync::Mutex<()>,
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
            }
        }
        let dir = cache_root.join("updates");
        let _ = std::fs::create_dir_all(&dir);
        Self {
            inner: Mutex::new(Inner {
                config,
                phase: "idle",
                error: String::new(),
                latest: None,
                history: Vec::new(),
                progress: None,
                pkg: None,
                channel: String::new(),
                release: None,
            }),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .user_agent(format!("PolyFrame-Player/{} (Android)", app.package_info().version))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            current: app.package_info().version.to_string(),
            dir,
            config_path,
            lock: tokio::sync::Mutex::new(()),
            cancel: AtomicBool::new(false),
        }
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
                "extraChannels": [],
                "disabledChannels": [],
                "lastGoodChannel": ""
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
            "error": inner.error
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
        self.snapshot_inner(&inner)
    }

    pub fn configure(&self, app: &AppHandle, patch: &Value) -> Value {
        let mut inner = self.inner.lock().unwrap();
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
                inner.config.repo = if repo.is_empty() { DEFAULT_REPO.into() } else { repo.into() };
            }
        }
        let cfg = inner.config.clone();
        let saved = json!({
            "enabled": cfg.enabled,
            "autoDownload": cfg.auto_download,
            "intervalHours": cfg.interval_hours,
            "repo": cfg.repo
        });
        drop(inner);
        let _ = std::fs::write(self.config_path.clone(), serde_json::to_vec_pretty(&saved).unwrap_or_default());
        self.emit(app);
        self.snapshot()
    }

    /// 近 5 期带 APK 的正式版本（含各版本更新说明）
    pub async fn history(&self, app: &AppHandle) -> Result<Value, String> {
        let repo = self.inner.lock().unwrap().config.repo.clone();
        let url = format!("https://api.github.com/repos/{repo}/releases?per_page=25");
        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| format!("请求版本记录失败：{e}"))?;
        if !resp.status().is_success() {
            return Err(format!("版本记录返回 HTTP {}", resp.status().as_u16()));
        }
        let list: Vec<Value> = resp
            .json()
            .await
            .map_err(|e| format!("解析版本记录失败：{e}"))?;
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
        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| format!("请求更新源失败：{e}"))?;
        if !resp.status().is_success() {
            return Err(format!("更新源返回 HTTP {}", resp.status().as_u16()));
        }
        let v: Value = resp.json().await.map_err(|e| format!("解析发布信息失败：{e}"))?;
        Ok(Self::parse_release(&v))
    }

    pub async fn check(&self, app: &AppHandle) -> Value {
        let _guard = self.lock.lock().await;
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
        let snap = self.set_phase("available", None);
        self.emit(app);
        drop(_guard);
        if auto_download {
            return self.download(app, None).await;
        }
        snap
    }

    /// 启动后自动检查 + 周期检查（与桌面端一致，默认开启）
    pub async fn auto_check(&self, app: &AppHandle) {
        let mut delay = Duration::from_secs(10);
        loop {
            tokio::time::sleep(delay).await;
            let (enabled, interval) = {
                let inner = self.inner.lock().unwrap();
                (inner.config.enabled, inner.config.interval_hours.clamp(1, 72))
            };
            if enabled {
                self.check(app).await;
            }
            delay = Duration::from_secs(interval * 3600);
        }
    }

    pub async fn download(&self, app: &AppHandle, tag: Option<String>) -> Value {
        let _guard = self.lock.lock().await;
        self.cancel.store(false, Ordering::SeqCst);
        let repo = self.inner.lock().unwrap().config.repo.clone();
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
                if let Ok(resp) = self
                    .client
                    .get(&side.url)
                    .header("Accept", "application/octet-stream")
                    .send()
                    .await
                {
                    if let Ok(text) = resp.text().await {
                        expected = text.split_whitespace().next().and_then(hex_digest);
                    }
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
            inner.progress = Some(json!({"received": resume_from, "total": asset.size, "speed": 0u64}));
            inner.latest = Some(release.info());
        }
        self.emit(app);

        let result: Result<bool, String> = async {
            let _ = tokio::fs::create_dir_all(&self.dir).await;
            let existing = tokio::fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0);
            let total = asset.size;
            let mut received = if existing > 0 && existing <= total { existing } else { 0 };
            let mut hasher = Sha256::new();
            let mut file;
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
                file = tokio::fs::OpenOptions::new()
                    .append(true)
                    .open(&part_path)
                    .await
                    .map_err(|e| format!("打开断点文件失败：{e}"))?;
            } else {
                if existing > 0 {
                    let _ = tokio::fs::remove_file(&part_path).await;
                }
                file = tokio::fs::File::create(&part_path)
                    .await
                    .map_err(|e| format!("创建临时文件失败：{e}"))?;
            }
            let mut last_emit = Instant::now();
            let mut last_bytes = received;
            if received < total {
                let mut request = self
                    .client
                    .get(&asset.url)
                    .header("Accept", "application/octet-stream");
                if received > 0 {
                    request = request.header("Range", format!("bytes={received}-"));
                }
                let resp = request
                    .send()
                    .await
                    .map_err(|e| format!("下载失败：{e}"))?;
                let status = resp.status();
                if received > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT {
                    // 服务端支持断点续传
                } else if status.is_success() {
                    if received > 0 {
                        // 服务端忽略 Range：从头重新下载
                        drop(file);
                        file = tokio::fs::File::create(&part_path)
                            .await
                            .map_err(|e| format!("创建临时文件失败：{e}"))?;
                        hasher = Sha256::new();
                        received = 0;
                        last_bytes = 0;
                    }
                } else {
                    return Err(format!("下载失败：HTTP {}", status.as_u16()));
                }
                let mut stream = resp.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    if self.cancel.load(Ordering::SeqCst) {
                        let _ = file.flush().await;
                        return Err("已暂停下载".into());
                    }
                    let bytes = chunk.map_err(|e| format!("下载中断：{e}"))?;
                    hasher.update(&bytes);
                    file.write_all(&bytes).await.map_err(|e| format!("写入失败：{e}"))?;
                    received += bytes.len() as u64;
                    if received > total {
                        return Err("安装包大小超过发布清单中的值".into());
                    }
                    if last_emit.elapsed() >= Duration::from_millis(240) {
                        let speed =
                            ((received - last_bytes) as f64 / last_emit.elapsed().as_secs_f64().max(0.001)) as u64;
                        last_bytes = received;
                        last_emit = Instant::now();
                        {
                            let mut inner = self.inner.lock().unwrap();
                            inner.progress = Some(json!({"received": received, "total": total, "speed": speed}));
                        }
                        self.emit(app);
                    }
                }
            }
            file.flush().await.map_err(|e| format!("刷新文件失败：{e}"))?;
            drop(file);
            if received != total {
                return Err("安装包下载不完整，已保留断点".into());
            }
            let actual = format!("{:x}", hasher.finalize());
            if actual != expected {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err("安装包 SHA256 校验失败，已删除下载文件".into());
            }
            tokio::fs::rename(&part_path, &file_path)
                .await
                .map_err(|e| format!("保存安装包失败：{e}"))?;
            Ok(true)
        }
        .await;

        match result {
            Ok(_) => {
                self.cancel.store(false, Ordering::SeqCst);
                let mut inner = self.inner.lock().unwrap();
                inner.pkg = Some(Pkg {
                    path: file_path,
                    tag: release.tag.clone(),
                    name: asset.name.clone(),
                    sha_verified: true,
                    verified_repo: Some(repo),
                });
                inner.progress = None;
                inner.phase = "downloaded";
                inner.error.clear();
                let snap = self.snapshot_inner(&inner);
                drop(inner);
                self.emit(app);
                snap
            }
            Err(err) => {
                let mut inner = self.inner.lock().unwrap();
                if self.cancel.load(Ordering::SeqCst) {
                    inner.phase = "paused";
                    inner.error.clear();
                    let snap = self.snapshot_inner(&inner);
                    drop(inner);
                    self.emit(app);
                    snap
                } else {
                    inner.progress = None;
                    drop(inner);
                    let snap = self.set_phase("error", Some(err));
                    self.emit(app);
                    snap
                }
            }
        }
    }

    pub async fn install(&self, app: &AppHandle) -> Value {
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
        }
        self.emit(app);
        let result = crate::mobile_plugin::call_async(
            app.clone(),
            "installApk".into(),
            json!({ "path": pkg.path.to_string_lossy() }),
        )
        .await;
        let snap = match result {
            Ok(_) => self.set_phase("downloaded", None),
            Err(err) => self.set_phase("error", Some(format!("调起系统安装器失败：{err}"))),
        };
        self.emit(app);
        snap
    }

    pub async fn probe(&self) -> Value {
        let repo = self.inner.lock().unwrap().config.repo.clone();
        let url = format!("https://api.github.com/repos/{repo}/releases/latest");
        let begin = Instant::now();
        let result = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await;
        let ms = begin.elapsed().as_millis() as u64;
        match result {
            Ok(resp) if resp.status().is_success() => json!([{
                "id": "github", "prefix": url, "ok": true, "ms": ms
            }]),
            Ok(resp) => json!([{
                "id": "github", "prefix": url, "ok": false, "ms": ms,
                "error": format!("HTTP {}", resp.status().as_u16())
            }]),
            Err(err) => json!([{
                "id": "github", "prefix": url, "ok": false, "ms": ms,
                "error": err.to_string()
            }]),
        }
    }

    pub fn last_check_iso(&self) -> String {
        now_iso()
    }
}
