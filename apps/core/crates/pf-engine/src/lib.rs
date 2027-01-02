//! pf-engine：下载调度引擎
//!
//! P0：内存任务表 + 事件广播（task.updated / log）。
//! P1：分片清单 + 并发下载 + SQLite 断点续存 + 进度事件（DESIGN.md §4.2 / §4.6）。
//! P2：多镜像注册 + 源健康度（EWMA/熔断，DESIGN §4.2）+ 逐片换源 +
//!     播放头水位驱动调度 + AES-128 本地解密（DESIGN §4.1/§4.3）。
//! P2.5：缓存三档模式（online/stream/precache，DESIGN §4.6）+ 播完 TTL/
//!     未播完 LRU/容量 LRU/孤儿清扫（cleanup.rs）；series 剧集表先落库，
//!     剧集级预缓存队列调度留待 P3；MP4 P2SP 字节级聚合留待 P4。
//! P6：MP4 任务 IDM 动态分段（空闲 worker 对半分认领最大剩余连续块 +
//!     在途大块剩余段窃取，DESIGN §4.2）+ task.export 合并导出（TS/fMP4
//!     二进制 concat）。

mod catalog_store;
mod cleanup;
use pf_parser::crypto;
mod danmaku_store;
mod health;
mod lan_store;
mod magnet_store;
mod netdisk;
mod netdisk_store;
mod parse_store;
pub mod series;
mod srccache;
mod watch_progress;
mod worker;
pub use worker::run_download_worker;

pub use catalog_store::{
    CatalogSourceRow, FavoriteRow, FavoriteSourceRow, PlayHistoryRecord, PlayHistoryRow,
    WatchProgressRow, CATALOG_SCHEMA,
};
pub use danmaku_store::{DanmakuChannelRow, DANMAKU_SCHEMA};
pub use lan_store::{HistoryChange, HistoryFeed, LanPeerRow, LanPermissions};
pub use magnet_store::{MagnetTaskRow, MAGNET_SCHEMA};
pub use netdisk::NetdiskService;
pub use netdisk_store::{NetdiskAccountRow, NetdiskShareRow, NETDISK_SCHEMA};
pub use parse_store::{ParseServiceRow, PARSE_SCHEMA};
pub use srccache::{
    now_ms_i64, SrcCacheHit, SrcCacheKindStat, SrcCachePolicy, SrcCacheStats, KIND_CATEGORY,
    KIND_DETAIL, KIND_PARSE_LINK, KIND_POSTER, KIND_SEARCH, KIND_TMDB, MAX_ENTRY_BYTES,
    SRC_CACHE_SCHEMA,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use pf_parser::{KeyInfo, MediaIR, Protocol, Segment};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch, Mutex as TokioMutex};

pub use health::SourceStat;
use worker::WorkerPool;

/// 代理信息（引擎用它生成 playUrl）
#[derive(Debug, Clone)]
pub struct ProxyInfo {
    pub port: u16,
    /// 路径内随机 token（防局域网直访）
    pub token: String,
}

/// P46 剧集集序行（series_episodes）
#[derive(Debug, Clone)]
pub struct SeriesEpisode {
    pub idx: i64,
    pub name: Option<String>,
    pub url: String,
    /// 预缓存失败次数（≥3 不再自动重试）
    pub attempts: i64,
    pub last_error: Option<String>,
    /// 退避到期时刻（毫秒；0 = 可立即尝试）
    pub next_try_at: i64,
}

/// 任务行快照（库里有、内存还没有时用它补建 Task）
#[derive(Debug, Clone)]
pub struct TaskBrief {
    pub url: String,
    pub title: Option<String>,
    pub protocol: String,
    pub status: String,
    pub cache_mode: String,
}

/// P46 预缓存策略（settings 表持久化）
#[derive(Debug, Clone, Copy)]
pub struct PrefetchConfig {
    pub mode: series::PrefetchMode,
    pub count: u32,
}

/// 缓存三档模式（DESIGN §4.6，与 packages/shared 的 CacheMode 同构）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheMode {
    /// 纯在线：引擎不预取不落盘，proxy 纯实时回源，退出即弃
    Online,
    /// 边下边播：播放头 ±60s 高优 + 前向水位窗口，不预取窗口外内容
    Stream,
    /// 预缓存（默认，P29）：播放头窗口优先之外，低优持续预取全部剩余分片
    Precache,
}

impl Default for CacheMode {
    /// P29：默认播放策略由 stream（边下边播）改为 precache（预缓存）。
    /// `task.create` 缺省值、DB 列缺省值、读库失败兜底全部走这里，
    /// 保证「前端没传 / 参数不认识 / 库值异常」三种情况落在同一个档位上。
    fn default() -> Self {
        CacheMode::Precache
    }
}

impl CacheMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            CacheMode::Online => "online",
            CacheMode::Stream => "stream",
            CacheMode::Precache => "precache",
        }
    }
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "online" => Some(CacheMode::Online),
            "stream" => Some(CacheMode::Stream),
            "precache" => Some(CacheMode::Precache),
            _ => None,
        }
    }
}

/// 播放任务（与 packages/shared 的 Task 同构，camelCase 序列化）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub url: String,
    pub protocol: Protocol,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<TaskSeries>,
    pub status: TaskStatus,
    /// ISO8601 时间戳
    pub created_at: String,
    /// 本地代理播放地址（pf-proxy 生成的重写 playlist）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_url: Option<String>,
    /// master playlist 重写地址（P3：mpv 轨道选择用，含全部 variant + EXT-X-MEDIA 归并）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub master_url: Option<String>,
    /// 缓存三档模式（P2.5）
    pub cache_mode: CacheMode,
    /// 按当前任务清理策略计算的保留截止时间（ISO8601）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retain_until: Option<String>,
    // ---- 进度（由 segments 表实时聚合，不在库中存列） ----
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seg_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seg_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_bps: Option<u64>,
    /// 播放头所在分片（proxy /seg 请求驱动，水位调度锚点）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playhead_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSeries {
    pub id: String,
    pub title: Option<String>,
    pub year: Option<String>,
    pub type_name: Option<String>,
    pub poster: Option<String>,
    pub episode_name: Option<String>,
    pub episode_index: i64,
}

/// 任务状态（与 packages/shared 的 TaskStatus 同构）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Pending,
    Probing,
    Ready,
    Downloading,
    /// P5 用户暂停下载（播放不受影响；重启后保持暂停）
    Paused,
    Failed,
}

impl TaskStatus {
    fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Probing => "probing",
            TaskStatus::Ready => "ready",
            TaskStatus::Downloading => "downloading",
            TaskStatus::Paused => "paused",
            TaskStatus::Failed => "failed",
        }
    }
    fn from_str(s: &str) -> Self {
        match s {
            "pending" => TaskStatus::Pending,
            "probing" => TaskStatus::Probing,
            "ready" => TaskStatus::Ready,
            "downloading" => TaskStatus::Downloading,
            "paused" => TaskStatus::Paused,
            _ => TaskStatus::Failed,
        }
    }
}

/// proxy 实时统计（与 packages/shared 的 ProxyStat 同构）
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyStat {
    pub cache_hits: u64,
    pub origin_fetches: u64,
    pub bytes_served: u64,
    /// P62：其中来自局域网 Peer 的命中次数 / 字节数
    pub peer_hits: u64,
    pub peer_bytes: u64,
    /// P63：Peer 取片最近 / 平均延迟（毫秒，仅成功命中累计）
    pub peer_last_latency_ms: u64,
    pub peer_avg_latency_ms: u64,
    /// P68：seek 抢占取消的在途回源次数
    pub seek_preempts: u64,
    /// P68：加入已有单飞回源的次数（避免重复回源）
    pub single_flight_hits: u64,
    /// P68：最近一次流式回源首字节耗时（毫秒，仅源站回源路径）
    pub stream_first_byte_ms: u64,
    /// P68：部分缓存续传命中字节数累计
    pub stream_resume_bytes: u64,
}

/// P68：字节级流式回源结果（pf-proxy /file 虚拟文件用）
#[derive(Debug, Clone, Copy, Default)]
pub struct StreamReport {
    /// 本次推送给客户端的字节数（含部分缓存命中）
    pub sent: u64,
    /// 本次从源站新拉取的字节数（0 = 全部来自缓存/部分缓存）
    pub origin_bytes: u64,
}

/// 合并导出探测（与 packages/shared 的 ExportInfo 同构）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportInfo {
    /// 建议扩展名（ts / mp4）
    pub ext: String,
    /// 已缓存分片数
    pub done: u64,
    /// 分片总数
    pub total: u64,
}

/// 合并导出结果（与 packages/shared 的 ExportResult 同构）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub path: String,
    pub bytes: u64,
    pub segments: u64,
}

/// 缓存清理策略（P3 设置页可配；settings 表持久化，缺省回落常量）
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CachePolicy {
    /// 播完 TTL 保留天数（负数 = 永久）
    pub retain_days: f64,
    /// 未播完 LRU 天数
    pub unfinished_days: f64,
    /// 容量上限（GB）
    pub capacity_gb: f64,
}

/// P59 下载并发配置（设置页可配；settings 表持久化，缺省回落常量）
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadConfig {
    /// 单个任务的最大下载连接数（1..=16）
    pub connections: u32,
    /// 播放任务还在出网时，预取任务保留的并发分片数（1..=4）
    pub prefetch_slots: u32,
    /// MP4 多进程下载子进程数（0 = 关闭；1..=8；每进程按 connections 路并发，总并发上限 64）
    pub processes: u32,
}

/// 引擎事件：经 pf-core 转发为 JSON-RPC 通知
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    TaskUpdated { task: Task },
    TasksRemoved { task_ids: Vec<String> },
    Log { level: String, message: String },
    /// 源健康度快照（调试面板，下载/播放过程周期推送）
    SourcesUpdated { task_id: String, sources: Vec<SourceStat> },
    /// 代理命中/回源计数（调试面板）
    ProxyStats { task_id: String, stats: ProxyStat },
    /// libmpv 播放状态快照（P3；payload 与 packages/shared 的 MpvState 同构）
    MpvState { state: serde_json::Value },
    /// P61 局域网事件：method = 通知名（lan.status.changed / lan.pair.incoming / lan.history.updated ...）
    Lan { method: String, params: serde_json::Value },
}

/// P63：Peer 取片命中结果（携带客户端实测的取片网络耗时）
#[derive(Debug, Clone)]
pub struct PeerSegmentResult {
    pub bytes: Vec<u8>,
    /// 单次成功取片的网络耗时（毫秒，至少 1）
    pub latency_ms: u64,
}

/// P61 局域网 Peer 取片来源（pf-lan 客户端实现并注入；引擎不反向依赖 pf-lan）
#[async_trait::async_trait]
pub trait PeerSegmentSource: Send + Sync {
    /// 按任务原始 URL + 分片序号向已配对电脑取分片；None = 未命中/不可用（调用方回退源站）
    async fn fetch_segment(
        &self,
        url: &str,
        title: Option<&str>,
        seq: u64,
        wait_ms: u64,
    ) -> Option<PeerSegmentResult>;
    /// 播放头变化（调用方已节流；实现方异步发送 hint，不阻塞）
    fn hint_playhead(&self, url: &str, title: Option<&str>, seq: u64, total: Option<u64>);
    /// 任务删除/结束
    fn close_task(&self, url: &str);
}

/// P61 局域网加速统计（全局累计）
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerStats {
    pub hits: u64,
    pub misses: u64,
    pub bytes: u64,
    /// P63：取片延迟（毫秒，成功命中才采样；平均为 EWMA 0.8/0.2）
    pub avg_latency_ms: u64,
    pub last_latency_ms: u64,
}

// ---------- 存储层（SQLite + 分片文件，DESIGN §4.6 的 P1/P2/P2.5 子集） ----------

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS series(
  id TEXT PRIMARY KEY,
  title TEXT,
  playback_origin TEXT,
  created_at INTEGER NOT NULL
);
-- P46 剧集集序表：前端起播时把整组剧集的 url/集名同步进来，
-- 预缓存窗口靠它把「后面第 N 集」变成可建任务的 URL（内核自己没有片源详情）
CREATE TABLE IF NOT EXISTS series_episodes(
  series_id TEXT NOT NULL,
  idx INTEGER NOT NULL,
  name TEXT,
  url TEXT NOT NULL,
  -- 失败重试：attempts 累计、next_try_at 退避时刻（毫秒），超过上限不再自动重试
  attempts INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  next_try_at INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(series_id, idx)
);
CREATE TABLE IF NOT EXISTS settings(
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tasks(
  id TEXT PRIMARY KEY,
  url TEXT NOT NULL UNIQUE,
  title TEXT,
  protocol TEXT NOT NULL,
  status TEXT NOT NULL,
  live INTEGER NOT NULL DEFAULT 0,
  total_duration REAL,
  cache_mode TEXT NOT NULL DEFAULT 'precache',
  -- P29：1 = 用户在任务页显式改过该任务的缓存档，此后 task.create 复用任务时不再用默认值覆盖
  cache_mode_explicit INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  retain_until INTEGER,
  finished_at INTEGER,
  watched_at INTEGER,
  watch_coverage TEXT,
  last_played_at INTEGER,
  prefetch_managed INTEGER NOT NULL DEFAULT 0,
  cached_media TEXT,
  series_id TEXT,
  episode_index INTEGER
);
CREATE TABLE IF NOT EXISTS sources(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id TEXT NOT NULL,
  url TEXT NOT NULL,
  score REAL NOT NULL DEFAULT 0,
  state TEXT NOT NULL DEFAULT 'active'
);
CREATE INDEX IF NOT EXISTS idx_sources_task ON sources(task_id);
CREATE TABLE IF NOT EXISTS segments(
  task_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  bytes INTEGER,
  state TEXT NOT NULL DEFAULT 'pending',
  source_id INTEGER,
  path TEXT,
  tries INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(task_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_segments_task ON segments(task_id, state);
";

/// 旧库兼容迁移：缺列补列（重复执行报 duplicate column，忽略）
const MIGRATIONS: &[&str] = &[
    "ALTER TABLE series ADD COLUMN playback_origin TEXT",
    "ALTER TABLE tasks ADD COLUMN retain_until INTEGER",
    "ALTER TABLE tasks ADD COLUMN finished_at INTEGER",
    "ALTER TABLE tasks ADD COLUMN watched_at INTEGER",
    "ALTER TABLE tasks ADD COLUMN watch_coverage TEXT",
    "ALTER TABLE tasks ADD COLUMN last_played_at INTEGER",
    "ALTER TABLE tasks ADD COLUMN prefetch_managed INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE tasks ADD COLUMN cached_media TEXT",
    "ALTER TABLE tasks ADD COLUMN series_id TEXT",
    "ALTER TABLE tasks ADD COLUMN episode_index INTEGER",
    // P17 弹幕特效：'glow' | 'gradient' | NULL（NULL = 普通样式）
    "ALTER TABLE danmaku ADD COLUMN fx TEXT",
    // P29：旧库补缓存档来源标记（0 = 默认值，1 = 用户显式设置）
    "ALTER TABLE tasks ADD COLUMN cache_mode_explicit INTEGER NOT NULL DEFAULT 0",
    // P33：片源自带封面。同一部影片在不同站的海报不同，是「一个视频多张缩略图」的真实来源
    "ALTER TABLE favorite_sources ADD COLUMN poster TEXT",
    // P61 历史同步元数据
    "ALTER TABLE play_history ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE play_history ADD COLUMN hlc TEXT",
    "ALTER TABLE play_history ADD COLUMN origin_device TEXT",
    "ALTER TABLE play_history ADD COLUMN deleted_at INTEGER",
    // 源站影片总数（CMS ac=list 返回的 total；用于内容源列表展示视频数量）
    "ALTER TABLE catalog_sources ADD COLUMN video_count INTEGER",
];

/// 分片缓存存储：SQLite 索引 + 幂等文件命名 `{task_id}/{seq:08}.bin`
pub struct CacheStore {
    conn: Mutex<Connection>,
    cache_dir: PathBuf,
}

impl CacheStore {
    pub fn open(db_path: &Path, cache_dir: PathBuf) -> Result<Self, String> {
        if let Some(p) = db_path.parent() {
            std::fs::create_dir_all(p).map_err(|e| format!("创建数据目录失败: {e}"))?;
        }
        std::fs::create_dir_all(&cache_dir).map_err(|e| format!("创建缓存目录失败: {e}"))?;
        let conn = Connection::open(db_path).map_err(|e| format!("打开 SQLite 失败: {e}"))?;
        // WAL + busy_timeout：内核被 kill 后重启时，跨进程写不互斥阻塞
        let _ = conn.busy_timeout(Duration::from_secs(5));
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("初始化表结构失败: {e}"))?;
        // P7 目录表（catalog_sources / favorites / favorite_sources）
        conn.execute_batch(crate::CATALOG_SCHEMA)
            .map_err(|e| format!("初始化目录表失败: {e}"))?;
        // P9b 网盘表（netdisk_accounts / netdisk_shares）
        conn.execute_batch(crate::NETDISK_SCHEMA)
            .map_err(|e| format!("初始化网盘表失败: {e}"))?;
        // P10 解析接口表（parse_services）
        conn.execute_batch(crate::PARSE_SCHEMA)
            .map_err(|e| format!("初始化解析接口表失败: {e}"))?;
        // P14 弹幕表（danmaku / danmaku_channels）
        conn.execute_batch(crate::DANMAKU_SCHEMA)
            .map_err(|e| format!("初始化弹幕表失败: {e}"))?;
        // P12 磁力任务表（magnet_tasks）
        conn.execute_batch(crate::MAGNET_SCHEMA)
            .map_err(|e| format!("初始化磁力任务表失败: {e}"))?;
        // P19 片源内容缓存表（src_cache / src_cache_stat）
        conn.execute_batch(crate::SRC_CACHE_SCHEMA)
            .map_err(|e| format!("初始化片源缓存表失败: {e}"))?;
        // 旧库缺列补列（新库建表已含，ALTER 报 duplicate column 忽略）
        for m in MIGRATIONS {
            let _ = conn.execute_batch(m);
        }
        // P61：局域网名册 / 历史同步变更日志 / 旧历史回填
        crate::lan_store::init(&conn).map_err(|e| format!("初始化局域网同步失败: {e}"))?;
        Ok(Self {
            conn: Mutex::new(conn),
            cache_dir,
        })
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// 分片最终落盘路径（幂等命名）
    pub fn segment_path(&self, task_id: &str, seq: u64) -> PathBuf {
        self.cache_dir.join(task_id).join(format!("{seq:08}.bin"))
    }

    pub fn upsert_task(
        &self,
        id: &str,
        url: &str,
        title: Option<&str>,
        protocol: &str,
        status: &str,
        live: bool,
        total_duration: Option<f64>,
        cache_mode: &str,
        created_at: &str,
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "INSERT INTO tasks(id,url,title,protocol,status,live,total_duration,cache_mode,created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(id) DO UPDATE SET
               title=excluded.title, protocol=excluded.protocol, status=excluded.status,
               live=excluded.live, total_duration=excluded.total_duration,
               cache_mode=excluded.cache_mode",
            rusqlite::params![id, url, title, protocol, status, live, total_duration, cache_mode, created_at],
        )
        .map_err(|e| format!("upsert task 失败: {e}"))?;
        Ok(())
    }

    pub fn find_task_id_by_url(&self, url: &str) -> Result<Option<String>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = conn
            .prepare("SELECT id FROM tasks WHERE url=?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query(rusqlite::params![url]).map_err(|e| e.to_string())?;
        if let Some(r) = rows.next().map_err(|e| e.to_string())? {
            Ok(r.get::<_, String>(0).ok())
        } else {
            Ok(None)
        }
    }

    /// 未完结任务（启动时恢复下载），返回 (id, url, cache_mode)
    pub fn unfinished_tasks(&self) -> Result<Vec<(String, String, String)>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = conn
            .prepare(
                "SELECT id,url,cache_mode FROM tasks
                 WHERE status IN ('pending','probing','downloading') AND cache_mode != 'online'",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    /// 全量任务行（P5 启动恢复/媒体库用）：(id, url, cache_mode, status, title)
    /// 已完结（ready）与已暂停（paused）任务也恢复到内存任务表，媒体库跨重启保留
    pub fn all_tasks(&self) -> Vec<(String, String, String, String, Option<String>, String)> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = match conn.prepare("SELECT id,url,cache_mode,status,title,created_at FROM tasks") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    pub fn set_task_status(&self, id: &str, status: &str) {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "UPDATE tasks SET status=?2 WHERE id=?1",
            rusqlite::params![id, status],
        );
    }

    fn set_prefetch_managed(&self, id: &str, managed: bool) {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute("UPDATE tasks SET prefetch_managed=?2 WHERE id=?1", rusqlite::params![id, managed]);
    }

    fn is_prefetch_managed(&self, id: &str) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row("SELECT prefetch_managed FROM tasks WHERE id=?1", [id], |row| row.get(0))
            .unwrap_or(false)
    }

    fn allow_paused_prefetch(&self, id: &str) {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "UPDATE tasks SET prefetch_managed=1 WHERE id=?1 AND status='paused' AND cache_mode!='online'",
            [id],
        );
    }

    // ---------- P2.5 缓存三档模式（DESIGN §4.6） ----------

    /// 用户显式切换（RPC task.set_cache_mode）→ 打来源标记，
    /// 此后 task.create 复用该任务时不再用「默认档」覆盖用户的选择。
    pub fn set_cache_mode(&self, id: &str, mode: &str) -> Result<(), String> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "UPDATE tasks SET cache_mode=?2, cache_mode_explicit=1 WHERE id=?1",
            rusqlite::params![id, mode],
        )
        .map_err(|e| format!("set cache_mode 失败: {e}"))?;
        Ok(())
    }

    /// 任务既有缓存档 + 是否用户显式设置（P29 复用时决定要不要套用默认档）
    pub fn task_cache_mode_meta(&self, id: &str) -> Result<Option<(String, bool)>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = conn
            .prepare("SELECT cache_mode, cache_mode_explicit FROM tasks WHERE id=?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query(rusqlite::params![id]).map_err(|e| e.to_string())?;
        match rows.next().map_err(|e| e.to_string())? {
            Some(r) => Ok(Some((
                r.get::<_, String>(0).map_err(|e| e.to_string())?,
                r.get::<_, i64>(1).unwrap_or(0) != 0,
            ))),
            None => Ok(None),
        }
    }

    /// 记录缓存完成时间，供容量清理的活动排序使用。
    fn mark_cache_finished(&self, id: &str, now_ms: i64) {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "UPDATE tasks SET finished_at=?2 WHERE id=?1",
            rusqlite::params![id, now_ms],
        );
    }

    #[cfg(test)]
    fn mark_watched(&self, id: &str, now_ms: i64) -> Result<(), String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "UPDATE tasks SET watched_at=?2, last_played_at=?2 WHERE id=?1",
            rusqlite::params![id, now_ms],
        )
        .map(|_| ())
        .map_err(|err| err.to_string())
    }

    /// 播放活跃记账（容量 LRU 的「最久未播放」依据；note_playhead 节流调用）
    pub fn touch_played(&self, id: &str, now_ms: i64) {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "UPDATE tasks SET last_played_at=?2 WHERE id=?1",
            rusqlite::params![id, now_ms],
        );
    }

    /// 清空任务分片索引（模式转 online / 级联删除前的文件清理由调用方负责）
    pub fn clear_segments(&self, task_id: &str) {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "DELETE FROM segments WHERE task_id=?1",
            rusqlite::params![task_id],
        );
    }

    /// 任务存在性（孤儿清扫后判空目录用）
    pub fn task_exists(&self, id: &str) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row("SELECT 1 FROM tasks WHERE id=?1", rusqlite::params![id], |_| Ok(()))
            .is_ok()
    }

    /// P68：读取任务上次探测缓存的 MediaIR（仅用于分块几何兼容校验）
    pub fn cached_media_raw(&self, id: &str) -> Option<String> {
        self.conn
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .query_row("SELECT cached_media FROM tasks WHERE id=?1", [id], |row| row.get(0))
            .ok()
    }

    fn cached_playback_media(&self, id: &str) -> Option<MediaIR> {
        let (done, total, _) = self.progress(id);
        if total == 0 || done != total {
            return None;
        }
        let raw: String = self.conn.lock().unwrap_or_else(|p| p.into_inner())
            .query_row("SELECT cached_media FROM tasks WHERE id=?1", [id], |row| row.get(0))
            .ok()?;
        let media: MediaIR = serde_json::from_str(&raw).ok()?;
        let segments = &media.tracks.first()?.segments;
        if segments.len() as u64 != total || !segments.iter().all(|seg| {
            self.segment_path(id, seg.seq).metadata().is_ok_and(|file| {
                file.is_file() && file.len() > 0
                    && seg.byterange.is_none_or(|(_, len)| file.len() == len)
            })
        }) {
            return None;
        }
        Some(media)
    }

    /// 未播完 LRU：长期未动的半截任务（DESIGN §4.6：14 天）
    pub fn stale_unfinished_tasks(&self, now_ms: i64, ttl_ms: i64) -> Vec<String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let cutoff = now_ms - ttl_ms;
        let mut stmt = match conn.prepare(
            "SELECT id FROM tasks
             WHERE status IN ('pending','probing','downloading')
               AND COALESCE(last_played_at, CAST(strftime('%s', created_at) AS INTEGER) * 1000) <= ?1",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(rusqlite::params![cutoff], |r| r.get::<_, String>(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    /// 容量 LRU 候选：各任务已落盘字节 + 活跃时间（最久未播放优先）
    /// 返回 (task_id, bytes, activity_ms)；activity = COALESCE(last_played_at, finished_at, created_at_ms)
    pub fn task_bytes_by_activity(&self) -> Vec<(String, u64, i64)> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = match conn.prepare(
            "SELECT t.id,
                    COALESCE(SUM(CASE WHEN s.state='done' THEN s.bytes ELSE 0 END),0),
                    COALESCE(t.last_played_at, t.finished_at,
                             CAST(strftime('%s', t.created_at) AS INTEGER) * 1000)
             FROM tasks t LEFT JOIN segments s ON s.task_id = t.id
             GROUP BY t.id",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            ))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    /// 任务级联删除：缓存目录 + segments/sources/tasks 行（清理器与 online 切换共用）
    pub fn delete_task_cascade(&self, task_id: &str) {
        let dir = self.cache_dir.join(task_id);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute("DELETE FROM segments WHERE task_id=?1", rusqlite::params![task_id]);
        let _ = conn.execute("DELETE FROM sources WHERE task_id=?1", rusqlite::params![task_id]);
        let _ = conn.execute("DELETE FROM tasks WHERE id=?1", rusqlite::params![task_id]);
    }

    /// 已完成分片集合（孤儿清扫对比用）
    pub fn done_pairs(&self) -> HashSet<(String, u64)> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = match conn.prepare("SELECT task_id, seq FROM segments WHERE state='done'") {
            Ok(s) => s,
            Err(_) => return HashSet::new(),
        };
        stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    // ---------- series 剧集（P2.5 落库骨架；队列调度 P3） ----------

    pub fn upsert_series(&self, id: &str, title: Option<&str>) -> Result<(), String> {
        self.upsert_series_origin(id, title, None)
    }

    fn upsert_series_origin(
        &self,
        id: &str,
        title: Option<&str>,
        origin: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "INSERT INTO series(id,title,created_at,playback_origin) VALUES(?1,?2,?3,?4)
             ON CONFLICT(id) DO UPDATE SET title=COALESCE(excluded.title, title),
                 playback_origin=COALESCE(excluded.playback_origin, playback_origin)",
            rusqlite::params![id, title, now_ms() as i64, origin.map(ToString::to_string)],
        )
        .map_err(|e| format!("upsert series 失败: {e}"))?;
        Ok(())
    }

    /// 任务挂到剧集（episode_index 为集序，从 0 起）
    pub fn attach_task_series(
        &self,
        task_id: &str,
        series_id: &str,
        episode_index: i64,
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "UPDATE tasks SET series_id=?2, episode_index=?3 WHERE id=?1",
            rusqlite::params![task_id, series_id, episode_index],
        )
        .map_err(|e| format!("attach series 失败: {e}"))?;
        Ok(())
    }

    /// 任务所属剧集：(series_id, episode_index)
    pub fn series_episode_of(&self, task_id: &str) -> Option<(String, i64)> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT series_id, episode_index FROM tasks WHERE id=?1 AND series_id IS NOT NULL",
            rusqlite::params![task_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .ok()
    }

    pub fn series_title(&self, series_id: &str) -> Option<String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row("SELECT title FROM series WHERE id=?1", [series_id], |row| row.get(0))
            .ok()
            .flatten()
    }

    fn task_series(&self, task_id: Option<&str>) -> HashMap<String, TaskSeries> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let Ok(mut statement) = conn.prepare_cached(
            "SELECT t.id, s.id, s.title, t.episode_index, e.name,
                    CASE WHEN json_valid(s.playback_origin) THEN CAST(json_extract(s.playback_origin, '$.metadata.year') AS TEXT) END,
                    CASE WHEN json_valid(s.playback_origin) THEN json_extract(s.playback_origin, '$.metadata.typeName') END,
                    CASE WHEN json_valid(s.playback_origin) THEN json_extract(s.playback_origin, '$.metadata.poster') END
             FROM tasks t JOIN series s ON s.id=t.series_id
             LEFT JOIN series_episodes e ON e.series_id=t.series_id AND e.idx=t.episode_index
             WHERE t.episode_index IS NOT NULL AND (?1 IS NULL OR t.id=?1)",
        ) else { return HashMap::new() };
        statement.query_map([task_id], |row| Ok((row.get(0)?, TaskSeries {
            id: row.get(1)?,
            title: row.get(2)?,
            episode_index: row.get(3)?,
            episode_name: row.get(4)?,
            year: row.get(5)?,
            type_name: row.get(6)?,
            poster: row.get(7)?,
        }))).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    pub fn series_playback_origin(&self, series_id: &str) -> Option<serde_json::Value> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let raw: Option<String> = conn
            .query_row("SELECT playback_origin FROM series WHERE id=?1", [series_id], |row| row.get(0))
            .ok()
            .flatten();
        serde_json::from_str(raw.as_deref()?).ok()
    }

    fn restore_task_title(&self, task_id: &str, title: Option<String>) -> Option<String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let Ok((series, episode, index)) = conn.query_row(
            "SELECT s.title, e.name, t.episode_index FROM tasks t
             JOIN series s ON s.id=t.series_id
             LEFT JOIN series_episodes e ON e.series_id=t.series_id AND e.idx=t.episode_index
             WHERE t.id=?1",
            [task_id],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, i64>(2)?)),
        ) else { return title };
        let fallback = format!("第{}集", index + 1);
        let episode = episode.as_deref().filter(|name| !name.trim().is_empty()).unwrap_or(&fallback);
        match title.as_deref().map(str::trim) {
            None | Some("") => Some(series::episode_task_title(series.as_deref(), episode)),
            Some(name) if name == episode.trim() || name == fallback => {
                Some(series::episode_task_title(series.as_deref(), name))
            }
            _ => title,
        }
    }

    // ---------- series 队列 RPC 入口（TaskManager 透传） ----------

    /// 剧集全部任务：(task_id, episode_index, cache_mode, status, live)
    pub fn series_episodes(&self, series_id: &str) -> Vec<(String, i64, String, String, bool)> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = match conn.prepare(
            "SELECT id, episode_index, cache_mode, status, live FROM tasks
             WHERE series_id=?1 AND episode_index IS NOT NULL ORDER BY episode_index",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(rusqlite::params![series_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)? != 0,
            ))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    // ---------- P46 剧集集序（预缓存窗口的数据源） ----------

    /// 整组剧集同步。已存在的集**保留**重试计数（用户重播同一部片不该清掉退避），
    /// 只更新集名/URL —— 换线路时 URL 会变，必须覆盖。
    pub fn series_upsert_episodes(
        &self,
        series_id: &str,
        eps: &[(i64, Option<String>, String)],
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
        for (idx, name, url) in eps {
            tx.execute(
                "INSERT INTO series_episodes(series_id,idx,name,url) VALUES(?1,?2,?3,?4)
                 ON CONFLICT(series_id,idx) DO UPDATE SET name=excluded.name, url=excluded.url",
                rusqlite::params![series_id, idx, name, url],
            )
            .map_err(|e| format!("写入剧集失败: {e}"))?;
        }
        tx.commit().map_err(|e| format!("提交剧集失败: {e}"))?;
        Ok(())
    }

    pub fn series_episode_list(&self, series_id: &str) -> Vec<SeriesEpisode> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = match conn.prepare(
            "SELECT idx, name, url, attempts, last_error, next_try_at FROM series_episodes
             WHERE series_id=?1 ORDER BY idx",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(rusqlite::params![series_id], |r| {
            Ok(SeriesEpisode {
                idx: r.get(0)?,
                name: r.get(1)?,
                url: r.get(2)?,
                attempts: r.get(3)?,
                last_error: r.get(4)?,
                next_try_at: r.get(5)?,
            })
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    /// 记一次预缓存失败：累加 attempts 并写入退避时刻
    pub fn series_episode_error(
        &self,
        series_id: &str,
        idx: i64,
        err: &str,
        next_try_at: i64,
    ) -> Result<(), String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "UPDATE series_episodes SET attempts=attempts+1, last_error=?3, next_try_at=?4
             WHERE series_id=?1 AND idx=?2",
            rusqlite::params![series_id, idx, err, next_try_at],
        )
        .map_err(|e| format!("记录预缓存失败: {e}"))?;
        Ok(())
    }

    /// 该集已经下起来（或已完成）：清掉失败痕迹，窗口下次滚动时可重新纳入
    pub fn series_episode_clear_error(&self, series_id: &str, idx: i64) {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "UPDATE series_episodes SET attempts=0, last_error=NULL, next_try_at=0
             WHERE series_id=?1 AND idx=?2",
            rusqlite::params![series_id, idx],
        );
    }

    /// 单行任务快照（库里有、内存还没有的任务：重启后未被恢复的集）
    pub fn task_brief(&self, id: &str) -> Option<TaskBrief> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT url, title, protocol, status, cache_mode FROM tasks WHERE id=?1",
            rusqlite::params![id],
            |r| {
                Ok(TaskBrief {
                    url: r.get(0)?,
                    title: r.get(1)?,
                    protocol: r.get(2)?,
                    status: r.get(3)?,
                    cache_mode: r.get(4)?,
                })
            },
        )
        .ok()
    }

    // ---------- settings KV（P3 设置页可配：清理策略等） ----------

    pub fn setting_get(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row("SELECT value FROM settings WHERE key=?1", rusqlite::params![key], |r| {
            r.get::<_, String>(0)
        })
        .ok()
    }

    pub fn setting_set(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            rusqlite::params![key, value],
        )
        .map_err(|e| format!("写设置失败: {e}"))?;
        Ok(())
    }

    /// 多镜像登记（全量重建；主源 URL 在 tasks.url，此处仅镜像）
    pub fn set_sources(&self, task_id: &str, urls: &[String]) -> Result<(), String> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute("DELETE FROM sources WHERE task_id=?1", rusqlite::params![task_id])
            .map_err(|e| format!("清理 sources 失败: {e}"))?;
        for u in urls {
            conn.execute(
                "INSERT INTO sources(task_id,url) VALUES(?1,?2)",
                rusqlite::params![task_id, u],
            )
            .map_err(|e| format!("登记 source 失败: {e}"))?;
        }
        Ok(())
    }

    /// 镜像 URL 列表（启动恢复用）
    pub fn sources_of(&self, task_id: &str) -> Vec<String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = match conn.prepare("SELECT url FROM sources WHERE task_id=?1 ORDER BY id") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map(rusqlite::params![task_id], |r| r.get::<_, String>(0)) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.filter_map(|r| r.ok()).collect()
    }

    /// 登记分片清单（INSERT OR IGNORE：已完成的记录保留，实现断点续传）
    pub fn upsert_segments(&self, task_id: &str, segs: &[Segment]) -> Result<(), String> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        for s in segs {
            conn.execute(
                "INSERT OR IGNORE INTO segments(task_id,seq,state) VALUES(?1,?2,'pending')",
                rusqlite::params![task_id, s.seq as i64],
            )
            .map_err(|e| format!("upsert segment 失败: {e}"))?;
        }
        Ok(())
    }

    /// 已完成分片序号集合
    pub fn done_seqs(&self, task_id: &str) -> Result<HashSet<u64>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = conn
            .prepare("SELECT seq FROM segments WHERE task_id=?1 AND state='done'")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![task_id], |r| {
                r.get::<_, i64>(0).map(|v| v as u64)
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashSet<_>, _>>().map_err(|e| e.to_string())
    }

    /// 登记分片状态；bytes 落盘成功后传 Some
    pub fn mark_segment(
        &self,
        task_id: &str,
        seq: u64,
        state: &str,
        bytes: Option<u64>,
        path: Option<&str>,
        tries: i64,
    ) {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "INSERT INTO segments(task_id,seq,bytes,state,path,tries) VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(task_id,seq) DO UPDATE SET
               bytes=COALESCE(?3,bytes), state=?4, path=COALESCE(?5,path), tries=?6",
            rusqlite::params![task_id, seq as i64, bytes.map(|b| b as i64), state, path, tries],
        );
    }

    /// 进度聚合：(done, total, bytes)
    pub fn progress(&self, task_id: &str) -> (u64, u64, u64) {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let r = conn.query_row(
            "SELECT
               COALESCE(SUM(CASE WHEN state='done' THEN 1 ELSE 0 END),0),
               COUNT(*),
               COALESCE(SUM(CASE WHEN state='done' THEN bytes ELSE 0 END),0)
             FROM segments WHERE task_id=?1",
            rusqlite::params![task_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64,
                ))
            },
        );
        match r {
            Ok((d, t, b)) => (d, t, b),
            Err(_) => (0, 0, 0),
        }
    }

    pub fn count_failed(&self, task_id: &str) -> u64 {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT COUNT(*) FROM segments WHERE task_id=?1 AND state='failed'",
            rusqlite::params![task_id],
            |r| r.get::<_, i64>(0).map(|v| v as u64),
        )
        .unwrap_or(0)
    }
}

// ---------- 任务管理器 ----------

/// 每任务源集合：主源 + 镜像（各源独立 MediaIR，分片按 seq 对齐；禁止跨源混拼）
#[derive(Debug, Clone)]
pub struct SourceSet {
    /// 主源 MediaIR（播放/重写 playlist 用）
    pub primary: MediaIR,
    /// 镜像 MediaIR（与 healths[1..] 一一对应）
    pub mirrors: Vec<MediaIR>,
}

/// P46 预缓存窗口里的一集（RPC 输出）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefetchItem {
    pub index: i64,
    pub name: Option<String>,
    pub task_id: Option<String>,
    /// queued | caching | ready | paused | failed
    pub state: &'static str,
    pub attempts: i64,
    pub error: Option<String>,
}

/// P46 预缓存窗口状态
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefetchStatus {
    pub series_id: String,
    pub mode: &'static str,
    pub count: u32,
    pub current: i64,
    /// 该剧已知总集数
    pub total: usize,
    /// 当前集之后的剩余集数
    pub remaining: usize,
    /// 剩余集数少于策略要求（数量不足时如实标记，而不是静默少缓）
    pub truncated: bool,
    pub items: Vec<PrefetchItem>,
}

#[derive(Default)]
struct PlaybackSelection {
    /// None leaves series scheduling driven by proxy traffic for standalone clients.
    /// An empty selection means the desktop player has stopped.
    task_id: Option<String>,
    started: bool,
    resume_prefetch: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DownloadState {
    Running,
    Stopping,
    Finished,
}

/// P68：同任务同分片的共享回源（proxy 与下载调度共用一次回源，避免重复拉同块）。
/// 等待方全部断开（客户端 seek/断连）且回源未完成时，最后一个等待者负责 abort 回源任务。
struct FetchFlight {
    state: Mutex<Option<Result<Vec<u8>, String>>>,
    done: watch::Sender<bool>,
    waiters: AtomicUsize,
    abort: Mutex<Option<tokio::task::AbortHandle>>,
}

impl FetchFlight {
    fn new() -> Self {
        let (done, _) = watch::channel(false);
        Self {
            state: Mutex::new(None),
            done,
            waiters: AtomicUsize::new(0),
            abort: Mutex::new(None),
        }
    }

    fn result(&self) -> Option<Result<Vec<u8>, String>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn complete(&self, result: Result<Vec<u8>, String>) {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
        let _ = self.done.send(true);
    }
}

/// P68：下载 worker 单次取片结果（Done = 完成；Preempted = seek 抢占取消；Stopped = job 停止）
enum WorkerFetch {
    Done(Result<Vec<u8>, String>),
    Preempted,
    Stopped,
}

/// 单飞等待计数：future 被 drop（客户端断开）时递减；归零即取消回源并摘除条目
struct FlightWaitGuard<'a> {
    flight: Arc<FetchFlight>,
    flights: &'a Mutex<HashMap<(String, u64), Arc<FetchFlight>>>,
    key: (String, u64),
}

impl Drop for FlightWaitGuard<'_> {
    fn drop(&mut self) {
        if self.flight.waiters.fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        let pending = self
            .flight
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none();
        if pending {
            if let Some(handle) = self
                .flight
                .abort
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                handle.abort();
            }
        }
        let mut map = self.flights.lock().unwrap_or_else(|p| p.into_inner());
        if map
            .get(&self.key)
            .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
        {
            map.remove(&self.key);
        }
    }
}

struct DownloadJob(watch::Sender<DownloadState>);

impl DownloadJob {
    fn new() -> Self {
        Self(watch::channel(DownloadState::Running).0)
    }

    fn running(&self) -> bool {
        *self.0.borrow() == DownloadState::Running
    }

    fn stop(&self) {
        self.0.send_if_modified(|state| {
            if *state != DownloadState::Running { return false; }
            *state = DownloadState::Stopping;
            true
        });
    }

    async fn cancelled(&self) {
        let _ = self.0.subscribe().wait_for(|state| *state != DownloadState::Running).await;
    }

    async fn finished(&self) {
        let _ = self.0.subscribe().wait_for(|state| *state == DownloadState::Finished).await;
    }
}

pub struct TaskManager {
    store: CacheStore,
    tasks: TokioMutex<BTreeMap<String, Task>>,
    media: TokioMutex<BTreeMap<String, SourceSet>>,
    /// 源健康度（index 0 = 主源）
    healths: TokioMutex<BTreeMap<String, Vec<health::SourceHealth>>>,
    /// 播放头锚点（proxy /seg 请求驱动）
    playheads: TokioMutex<BTreeMap<String, u64>>,
    /// P68：seek 抢占信号（task_id → epoch watch；播放头跳变时递增，取消在途旧回源）
    seek_txs: TokioMutex<HashMap<String, watch::Sender<u64>>>,
    /// P68：同分片单飞回源（(task_id, seq) → 共享在途回源）
    flights: Mutex<HashMap<(String, u64), Arc<FetchFlight>>>,
    /// P68：moov 在文件尾部的 MP4 任务 → 覆盖 moov 的分片序号闭区间（起播后台预取）
    moov_prefetch: Mutex<HashMap<String, (u64, u64)>>,
    /// P68：分片级互斥锁（流式回源写部分缓存 vs 下载 worker 整片回源，同片串行避免重复拉取）
    segment_locks: Mutex<HashMap<(String, u64), Arc<TokioMutex<()>>>>,
    /// 解密 key 缓存：(task_id, key_uri) → 16B（yt-dlp 式按 URI 缓存）
    keys_cache: TokioMutex<HashMap<(String, String), [u8; 16]>>,
    /// proxy 实时统计
    pstats: Mutex<HashMap<String, ProxyStat>>,
    /// P62：代理路径 ProxyStats 事件频控（task_id → 上次推送时间）
    proxy_push: Mutex<HashMap<String, Instant>>,
    /// 探测/解析中的任务 id（并发去重）
    probing: Mutex<HashSet<String>>,
    /// 探测/解析最终失败的错误（id → 错误消息）。探测被去重时，
    /// create_task 的等待循环凭此立即拿到真实失败原因，而非空转至超时
    probe_errors: TokioMutex<HashMap<String, String>>,
    playback: TokioMutex<PlaybackSelection>,
    /// 在途下载任务停止标志（P2.5：转 online 时协同停止预取）
    job_stops: TokioMutex<HashMap<String, Arc<DownloadJob>>>,
    /// 播放活跃节流（last_played_at 落库限频）
    last_touch: Mutex<HashMap<String, Instant>>,
    events: broadcast::Sender<EngineEvent>,
    seq: AtomicU64,
    /// P59 下载并发上限（设置项 download.connections，起 job 时读取）
    connections: AtomicUsize,
    /// P59 播放让路时预取 job 保留的并发分片数（设置项 download.prefetch_slots，逐轮读取）
    prefetch_slots: AtomicUsize,
    /// P67 MP4 多进程下载子进程数（设置项 download.processes，起 job 时读取）
    processes: AtomicUsize,
    /// P9b 网盘播放直链缓存（core 解析 / proxy 取用共享同一份，403 时强制失效）
    links: pf_netdisk::LinkCache,
    /// P46 预缓存窗口的在途集（同一时刻只推进一集：抢播放带宽比「多存几集」代价高）
    prefetch_inflight: TokioMutex<HashSet<String>>,
    prefetch_schedule: TokioMutex<()>,
    /// P46 预缓存是定时循环驱动的，没有 RPC 的 proxy 入参 —— 启动时注入一份
    proxy_slot: Mutex<Option<ProxyInfo>>,
    /// P61 局域网 Peer 取片来源（手机端由 pf-lan 注入；桌面未配对时为 None）
    peer: Mutex<Option<Arc<dyn PeerSegmentSource>>>,
    peer_stats: Mutex<PeerStats>,
}

// ---------- 网络出口（设置项 network.proxy） ----------

/// 设置键：`system`（跟随系统代理，默认）| `direct`（忽略系统/环境代理直连）
pub const NET_PROXY_KEY: &str = "network.proxy";

fn parse_proxy_mode(raw: Option<&str>) -> pf_parser::ProxyMode {
    match raw {
        Some("direct") => pf_parser::ProxyMode::Direct,
        _ => pf_parser::ProxyMode::System,
    }
}

fn proxy_mode_str(mode: pf_parser::ProxyMode) -> &'static str {
    match mode {
        pf_parser::ProxyMode::Direct => "direct",
        pf_parser::ProxyMode::System => "system",
    }
}

/// 内核回源 client（解析 / 分片 / 页面抓取共用，pf-proxy 也经 `http()` 复用）。
///
/// 两种出口策略各缓存一份静态 client：OnceLock 不能重建，切换设置后
/// 下一次请求自然拿到另一份，无需重启进程。
pub(crate) fn http_client() -> &'static reqwest::Client {
    fn build() -> reqwest::Client {
        pf_parser::with_proxy(reqwest::Client::builder())
            // 浏览器 UA：部分片源 CDN（如非凡 ffzy）WAF 会拦非浏览器 UA，
            // 与 pf-parser::fetch_text 重试伪装口径一致。
            .user_agent(pf_parser::BROWSER_UA)
            // 强制 HTTP/1.1：部分 CDN 的 h2 连接在多路复用大响应时会停摆（playlist 正常、
            // 分片挂死）。aria2/N_m3u8DL-RE 亦默认 1.1。
            .http1_only()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default()
    }
    static SYSTEM: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    static DIRECT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    match pf_parser::proxy_mode() {
        pf_parser::ProxyMode::Direct => DIRECT.get_or_init(build),
        pf_parser::ProxyMode::System => SYSTEM.get_or_init(build),
    }
}

/// 源站/页面抓取失败时追加的出口提示：只有「跟随系统代理」时才值得一提。
///
/// 实测系统代理（海外出口）会被部分采集站直接回 444，用户看到的却是「页面里没有流」，
/// 这里给一句能立刻动手的处置建议。
fn net_proxy_hint() -> &'static str {
    match pf_parser::proxy_mode() {
        pf_parser::ProxyMode::System => {
            "（当前网络出口跟随系统代理；若源站拦截代理出口 IP，可在设置页把网络出口切为「直连」）"
        }
        pf_parser::ProxyMode::Direct => "",
    }
}

/// 分片下载重试（DESIGN §4.2：同源最多 2 次，其余换源，分片级）
const RETRY_PER_SEGMENT: usize = 6;
const SAME_SOURCE_TRIES: usize = 2;
/// 重试基础退避（指数：300ms * 2^n）
const RETRY_BACKOFF_MS: u64 = 300;
/// 一轮内所有源都被排除后再解冻重试的轮数（源站/本地代理整体抖动时，
/// 不换源、不换集就能自愈；仍失败才判定这一片真拿不到）
const SOURCE_ROUNDS: usize = 2;
/// 进度/健康度心跳间隔
const PROGRESS_TICK_MS: u64 = 600;
/// 镜像对齐容差：时长差 ≤ max(10%, 1s)
const ALIGN_TOLERANCE: f64 = 0.1;
/// 播完 TTL 默认保留天数（DESIGN §4.6：播完 1 天后清理；可 0/7/30，永久 = 负数）
const RETAIN_DAYS_DEFAULT: f64 = 1.0;
/// 未播完 LRU 天数（DESIGN §4.6：14 天）
const UNFINISHED_TTL_DAYS: f64 = 14.0;
/// 容量上限默认 20GB（DESIGN §4.6，P2.5 为常量；设置页可配留待后续）
const CAPACITY_BYTES_DEFAULT: u64 = 20 * 1024 * 1024 * 1024;
/// 「正在播放」保护窗口：10 分钟内有播放头活动不受清理
const PLAYING_WINDOW_MS: i64 = 10 * 60 * 1000;
/// P46 预缓存失败重试上限（超过后不再自动重试，等用户自己播或点重试）
const PREFETCH_MAX_ATTEMPTS: i64 = 3;
/// P46 退避（秒）：60s / 5min / 15min
const PREFETCH_BACKOFF_SECS: [i64; 3] = [60, 300, 900];
/// P59 单任务下载并发：默认 4 路，上限 16（设置项 download.connections）
const DOWNLOAD_CONNECTIONS_DEFAULT: usize = 4;
const DOWNLOAD_CONNECTIONS_MAX: usize = 16;
/// P59 播放优先：播放任务还在出网时，预取 job 最多保留的并发分片数（默认 1 路，可配到 4）
const PREFETCH_SLOTS_DEFAULT: usize = 1;
const PREFETCH_SLOTS_MAX: usize = 4;
/// P67 MP4 多进程下载：默认关闭，最多 8 个子进程；总并发上限 64（防源站限流/本机过载）
const DOWNLOAD_PROCESSES_DEFAULT: usize = 0;
const DOWNLOAD_PROCESSES_MAX: usize = 8;
const DOWNLOAD_TOTAL_CONNECTIONS_MAX: usize = 64;
/// P59 自适应上限恢复节奏：连续成功这么多次才把并发 +1
const ADAPTIVE_RECOVER_STREAK: usize = 8;
/// last_played_at 落库限频
const TOUCH_THROTTLE: Duration = Duration::from_secs(30);
/// stream 模式窗口未开时 worker 等待间隔（等播放头推进）
const WINDOW_WAIT_MS: u64 = 400;
/// P68：流式回源单次推送给客户端的切片上限（避免大块响应体长期占内存）
const STREAM_PUSH_BYTES: usize = 64 * 1024;
/// P68：首段回源切片上限（seek 首块先拉 256KiB 让首帧尽快出，再续拉剩余；避免源站/CDN
/// 对整块大 Range 做缓冲导致首字节被推迟）
const STREAM_FIRST_SPAN: u64 = 256 * 1024;

/// IDM 窃取门槛：在途块剩余 ≥4 片（16MiB）才值得对半分接管
const IDM_STEAL_MIN: u64 = 4;
/// P61-D：precache 有播放头锚点时，认领小块上限（让多个 worker 都贴近播放头顺序补齐）
const FOCUS_CLAIM_SEGS: u64 = 24;
/// P61-D：播放头跳变超过该分片数视为 seek/起播落点，需要重排既有认领块（围绕新锚点）
const SEEK_REBALANCE_SEGS: u64 = 24;

/// P67：认领块切分点。按「当前空闲 worker 数」均分剩余连续 run（而非固定对半分），
/// 避免 8 片小文件被切成 4/2/1/1 导致首个 worker 独扛 4 片、多进程/多连接吃不满。
/// precache 且已有播放头锚点时仍保留焦点块上限 24 片，使空闲 worker 依次贴近播放头。
fn claim_split_mid(
    a: u64,
    b: u64,
    anchor: Option<u64>,
    mode: CacheMode,
    slots_left: usize,
) -> u64 {
    if b <= a {
        return b;
    }
    let len = b - a;
    if len == 1 {
        return b;
    }
    let slots = slots_left.max(1) as u64;
    // 向上取整均分，保证每个空闲 worker 至少分到 1 片
    let even = a + (len + slots - 1) / slots;
    if anchor.is_some() && mode == CacheMode::Precache {
        // 保留 P61-D 焦点块上限：锚点存在时单块最多 24 片
        let focus = a + ((len + 1) / 2).min(FOCUS_CLAIM_SEGS);
        even.min(focus)
    } else {
        even
    }
}

/// P61-D：播放头锚点状态（代际用于让旧认领块在起播/seek 后主动归还重排）。
#[derive(Default)]
struct AnchorState {
    last: Option<u64>,
    gen: u64,
}

fn sync_anchor_state(state: &mut AnchorState, anchor: Option<u64>, mode: CacheMode) -> (Option<u64>, u64) {
    if mode == CacheMode::Precache {
        if let Some(a) = anchor {
            let jump = match state.last {
                None => true,
                Some(prev) => a.abs_diff(prev) > SEEK_REBALANCE_SEGS,
            };
            if jump {
                state.gen = state.gen.wrapping_add(1);
            }
            state.last = Some(a);
        }
    }
    (anchor, state.gen)
}

/// P6 IDM 动态分段认领块（DESIGN §4.2，仅 MP4 任务）：
/// worker 认领一段连续 seq（块）后原子游标逐片取件；空闲 worker 可把
/// 最大在途块的剩余段对半分接管（原块 stop_at 前移至切分点），即
/// IDM「空闲连接把最大剩余块对半分」。块只是调度范围，逐片仍走既有
/// fetch_on_sources（换源/重试/健康度记账不变），存储与断点续存不变。
struct Claim {
    /// 下一个待下载 seq（CAS 游标）
    next: AtomicU64,
    /// 本 worker 负责终点（不含；被窃取后前移）
    stop_at: AtomicU64,
    /// P61-D：创建该块时的播放头代际；代际变化说明起播/seek 需要重排
    gen: u64,
}

impl Claim {
    fn new(next: u64, stop_at: u64, gen: u64) -> Arc<Self> {
        Arc::new(Self {
            next: AtomicU64::new(next),
            stop_at: AtomicU64::new(stop_at),
            gen,
        })
    }

    /// 取下一个待下载 seq；块耗尽返回 None
    fn take_next(&self) -> Option<u64> {
        loop {
            let n = self.next.load(Ordering::Relaxed);
            if n >= self.stop_at.load(Ordering::Relaxed) {
                return None;
            }
            if self
                .next
                .compare_exchange(n, n + 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return Some(n);
            }
        }
    }

    /// 剩余未取件片数
    fn remaining(&self) -> u64 {
        self.stop_at
            .load(Ordering::Relaxed)
            .saturating_sub(self.next.load(Ordering::Relaxed))
    }
}

/// todo 集合在调度窗口内的最大连续 run（返回 [a, b) 半开区间）；
/// IDM 认领源：无可认领返回 None。
/// P70：`extra_from` 为附加轨（DASH 音频）起始 seq，附加轨不受主轨播放头窗口限制。
fn largest_window_run(
    todo: &BTreeSet<u64>,
    anchor: Option<u64>,
    mode: CacheMode,
    live: bool,
    extra_from: Option<u64>,
) -> Option<(u64, u64)> {
    fn max_run(a: Option<(u64, u64)>, b: Option<(u64, u64)>) -> Option<(u64, u64)> {
        match (a, b) {
            (None, r) => r,
            (l, None) => l,
            (Some(x), Some(y)) => Some(if x.1 >= y.1 { x } else { y }),
        }
    }
    let mut best: Option<(u64, u64)> = None; // (start, len)
    let mut run: Option<(u64, u64)> = None;
    for &s in todo {
        let extra = extra_from.is_some_and(|from| s >= from);
        if !extra && !in_schedule_window(s, anchor, mode, live) {
            continue;
        }
        match run {
            Some((a, len)) if a + len == s => run = Some((a, len + 1)),
            other => {
                best = max_run(best, other);
                run = Some((s, 1));
            }
        }
    }
    max_run(best, run).map(|(a, len)| (a, a + len))
}

/// P59 认领区间：优先「播放头之后的最早连续 run」，其次回落到窗口内最大 run。
/// 否则 stream 档会从回看窗口最左端开始顺序下，把马上要播的 anchor 附近分片
/// 推到 7 片之后才轮到。
fn claim_range(
    todo: &BTreeSet<u64>,
    anchor: Option<u64>,
    mode: CacheMode,
    live: bool,
    extra_from: Option<u64>,
) -> Option<(u64, u64)> {
    let in_win = |s: u64| {
        in_schedule_window(s, anchor, mode, live) || extra_from.is_some_and(|from| s >= from)
    };
    if let Some(a) = anchor {
        if let Some(&start) = todo.iter().find(|&&s| s >= a && in_win(s)) {
            let mut end = start;
            while todo.contains(&(end + 1)) && in_win(end + 1) {
                end += 1;
            }
            return Some((start, end + 1));
        }
    }
    largest_window_run(todo, anchor, mode, live, extra_from)
}

/// IDM 空闲窃取：把剩余量最大的在途块的剩余段对半分，返回接管后半段的
/// 新认领块（原块 stop_at 前移至切分点）。剩余 < min_rem 不切分。
fn try_steal_claim(claims: &[Arc<Claim>], min_rem: u64, gen: u64) -> Option<Arc<Claim>> {
    let mut best: Option<(u64, usize)> = None; // (remaining, idx)
    for (i, c) in claims.iter().enumerate() {
        let rem = c.remaining();
        if rem >= min_rem && best.map_or(true, |(r, _)| rem > r) {
            best = Some((rem, i));
        }
    }
    let (_, i) = best?;
    let c = &claims[i];
    let mid = c.next.load(Ordering::Relaxed) + c.remaining() / 2;
    let stop = c.stop_at.swap(mid, Ordering::Relaxed);
    Some(Claim::new(mid, stop, gen))
}

/// P59 自适应并发上限（AIMD）：源站限连接/风控导致分片失败时上限减半，
/// 连续成功再逐步恢复。只控制「能否再开一条新区间」，已开的区间不硬杀。
struct AdaptiveSlots {
    cap: usize,
    limit: AtomicUsize,
    streak: AtomicUsize,
}

impl AdaptiveSlots {
    fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            limit: AtomicUsize::new(cap),
            streak: AtomicUsize::new(0),
        }
    }

    fn limit(&self) -> usize {
        self.limit.load(Ordering::Relaxed).max(1)
    }

    fn on_success(&self) {
        if self.streak.fetch_add(1, Ordering::Relaxed) + 1 < ADAPTIVE_RECOVER_STREAK {
            return;
        }
        self.streak.store(0, Ordering::Relaxed);
        let cur = self.limit();
        if cur < self.cap {
            self.limit.store(cur + 1, Ordering::Relaxed);
        }
    }

    fn on_failure(&self) {
        self.streak.store(0, Ordering::Relaxed);
        let cur = self.limit();
        self.limit.store((cur / 2).max(1), Ordering::Relaxed);
    }
}

/// 设置读取：单任务下载并发（缺失/非法/越界一律回落默认并夹到范围内）
fn load_connections(store: &CacheStore) -> usize {
    store
        .setting_get("download.connections")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DOWNLOAD_CONNECTIONS_DEFAULT)
        .clamp(1, DOWNLOAD_CONNECTIONS_MAX)
}

/// 设置读取：播放让路时预取的并发分片数
fn load_prefetch_slots(store: &CacheStore) -> usize {
    store
        .setting_get("download.prefetch_slots")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(PREFETCH_SLOTS_DEFAULT)
        .clamp(1, PREFETCH_SLOTS_MAX)
}

/// 设置读取：MP4 多进程下载子进程数（0 = 关闭）
fn load_processes(store: &CacheStore) -> usize {
    store
        .setting_get("download.processes")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DOWNLOAD_PROCESSES_DEFAULT)
        .min(DOWNLOAD_PROCESSES_MAX)
}


// ---------- P6 站点提取兜底（DESIGN §4.1） ----------

/// P71：站点提取（yt-dlp）开关设置键；缺省开启
const EXTRACT_YTDLP_KEY: &str = "extract.ytdlp_enabled";

/// P71：yt-dlp 查找顺序 —— 显式环境变量 `PF_YTDLP` → 安装包随附（pf-core.exe 同目录）
/// → 开发态 vendor（target/release ../../vendor/ytdlp）→ PATH。
fn find_ytdlp() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("PF_YTDLP") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("yt-dlp.exe");
            if p.is_file() {
                return Some(p);
            }
            // 开发态：apps/core/target/{release,debug}/pf-core.exe → apps/core/vendor/ytdlp/yt-dlp.exe
            if let Some(vendor) = dir.parent().and_then(|p| p.parent()).map(|p| p.join("vendor/ytdlp/yt-dlp.exe")) {
                if vendor.is_file() {
                    return Some(vendor);
                }
            }
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("yt-dlp.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// P71：yt-dlp 版本探测（`--version`，3s 超时；失败返回 None 不阻塞设置页）
async fn ytdlp_version(ytdlp: &Path) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new(ytdlp).arg("--version").output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// yt-dlp 直链提取：`yt-dlp -g --no-playlist URL` → stdout URL 行（90s 超时）
async fn ytdlp_extract(ytdlp: &Path, url: &str) -> Result<Vec<String>, String> {
    let out = tokio::time::timeout(
        Duration::from_secs(90),
        tokio::process::Command::new(ytdlp)
            .args(["-g", "--no-playlist", url])
            .output(),
    )
    .await
    .map_err(|_| "yt-dlp 提取超时（90s）".to_string())?
    .map_err(|e| format!("运行 yt-dlp 失败: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: String = stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
        return Err(format!("yt-dlp 退出码 {:?}: {}", out.status.code(), tail));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("http"))
        .map(String::from)
        .collect())
}

impl TaskManager {
    // ---------- series 队列 RPC 入口（P3，store 透传） ----------

    pub fn upsert_series(&self, id: &str) -> Result<(), String> {
        self.store.upsert_series(id, None)
    }

    pub async fn attach_series(&self, task_id: &str, series_id: &str, episode_index: i64) -> Result<(), String> {
        let mut tasks = self.tasks.lock().await;
        self.store.attach_task_series(task_id, series_id, episode_index)?;
        if let Some(task) = tasks.get_mut(task_id) {
            let series = self.store.task_series(Some(task_id)).remove(task_id);
            if task.series != series {
                task.series = series;
                let _ = self.events.send(EngineEvent::TaskUpdated { task: task.clone() });
            }
        }
        Ok(())
    }

    // ---------- P46 剧集预缓存（窗口化） ----------

    /// 当前预缓存策略（settings 覆盖默认：后续 3 集）
    pub fn prefetch_config(&self) -> PrefetchConfig {
        let mode = self
            .store
            .setting_get("series.prefetch_mode")
            .and_then(|v| series::PrefetchMode::from_str(&v))
            .unwrap_or(series::PrefetchMode::Ahead);
        let count = self
            .store
            .setting_get("series.prefetch_count")
            .and_then(|v| v.parse::<u32>().ok())
            .map(|v| v.clamp(1, series::PREFETCH_COUNT_MAX))
            .unwrap_or(series::PREFETCH_COUNT_DEFAULT);
        PrefetchConfig { mode, count }
    }

    /// 更新预缓存策略（只写传入字段）；立即对下一次 tick 生效，无需重启
    pub fn set_prefetch_config(
        &self,
        mode: Option<&str>,
        count: Option<u32>,
    ) -> Result<PrefetchConfig, String> {
        if let Some(m) = mode {
            let parsed = series::PrefetchMode::from_str(m)
                .ok_or("mode 必须是 off | ahead | all")?;
            self.store.setting_set("series.prefetch_mode", parsed.as_str())?;
        }
        if let Some(c) = count {
            if c == 0 || c > series::PREFETCH_COUNT_MAX {
                return Err(format!("count 需在 1..={}", series::PREFETCH_COUNT_MAX));
            }
            self.store.setting_set("series.prefetch_count", &c.to_string())?;
        }
        Ok(self.prefetch_config())
    }

    /// 起播时同步整组剧集 + 挂接当前集，并立刻 kick 一轮窗口调度。
    ///
    /// 触发时机由前端决定：起播成功（任务已建、播放器已起）后调用一次；
    /// 换集/换线路会再次调用（集序与 URL 一起刷新）。
    pub async fn series_attach(
        self: &Arc<Self>,
        series_id: &str,
        title: Option<&str>,
        task_id: Option<&str>,
        current: i64,
        episodes: &[(i64, Option<String>, String)],
        origin: Option<&serde_json::Value>,
    ) -> Result<PrefetchStatus, String> {
        if series_id.trim().is_empty() {
            return Err("seriesId 不能为空".into());
        }
        self.store.upsert_series_origin(series_id, title, origin)?;
        if !episodes.is_empty() {
            self.store.series_upsert_episodes(series_id, episodes)?;
        }
        if let Some(tid) = task_id {
            self.attach_series(tid, series_id, current).await?;
        }
        // 立即调度一次（不等 5s 轮询）；探测/下载在后台跑，不阻塞 RPC
        let this = self.clone();
        let sid = series_id.to_string();
        tokio::spawn(async move { this.dispatch_window(&sid, current).await });
        Ok(self.prefetch_status(series_id, current).await)
    }

    /// 预缓存窗口状态（UI / 探针用）
    pub async fn prefetch_status(&self, series_id: &str, current: i64) -> PrefetchStatus {
        let cfg = self.prefetch_config();
        let eps = self.store.series_episode_list(series_id);
        let avail: Vec<i64> = eps.iter().map(|e| e.idx).collect();
        let window = series::pick_window(cfg.mode, cfg.count, current, &avail);
        let remaining = avail.iter().filter(|i| **i > current).count();
        let truncated = cfg.mode == series::PrefetchMode::Ahead
            && remaining > 0
            && remaining < cfg.count as usize;
        let mut items = Vec::with_capacity(window.len());
        for idx in &window {
            let Some(ep) = eps.iter().find(|e| e.idx == *idx) else { continue };
            let tid = self.store.find_task_id_by_url(&ep.url).ok().flatten();
            let state = match &tid {
                Some(t) => self.episode_state(t).await,
                None => {
                    if ep.attempts >= PREFETCH_MAX_ATTEMPTS {
                        "failed"
                    } else {
                        "queued"
                    }
                }
            };
            items.push(PrefetchItem {
                index: *idx,
                name: ep.name.clone(),
                task_id: tid,
                state,
                attempts: ep.attempts,
                error: ep.last_error.clone(),
            });
        }
        PrefetchStatus {
            series_id: series_id.to_string(),
            mode: cfg.mode.as_str(),
            count: cfg.count,
            current,
            total: eps.len(),
            remaining,
            truncated,
            items,
        }
    }

    /// 按 taskId 查窗口状态（播放页侧栏只需要当前任务）
    pub async fn series_status_of_task(&self, task_id: &str) -> Result<PrefetchStatus, String> {
        let (sid, idx) = self
            .store
            .series_episode_of(task_id)
            .ok_or("该任务没有挂接剧集（不是从剧集列表起播的）")?;
        Ok(self.prefetch_status(&sid, idx).await)
    }

    /// 单集状态：caching 表示「正在解析或下载」，队列据此串行推进
    async fn episode_state(&self, task_id: &str) -> &'static str {
        if self.job_running(task_id).await {
            return "caching";
        }
        let (done, total, _) = self.store.progress(task_id);
        if total > 0 && done == total {
            return "ready";
        }
        let status = self.tasks.lock().await.get(task_id).map(|t| t.status);
        match status {
            Some(TaskStatus::Paused) => "paused",
            Some(TaskStatus::Failed) => "failed",
            Some(TaskStatus::Downloading) | Some(TaskStatus::Probing) => "caching",
            Some(TaskStatus::Pending | TaskStatus::Ready) => "queued",
            None => match self.store.task_brief(task_id).map(|b| b.status) {
                Some(s) if s == "paused" => "paused",
                Some(s) if s == "failed" => "failed",
                Some(s) if s == "downloading" || s == "probing" => "caching",
                _ => "queued",
            },
        }
    }

    /// 窗口调度：只推进「窗口内最早一个未完成」的集（并发 1）。
    ///
    /// 串行而不是一次拉起 N 集，是因为下载 job 与播放共用同一条出网带宽：
    /// 并发预取会把正在播的那一集拖成卡顿，而这恰恰是本功能最该避免的事。
    async fn dispatch_window(self: &Arc<Self>, series_id: &str, current: i64) {
        let _schedule = self.prefetch_schedule.lock().await;
        if !self.prefetch_matches_playback(series_id, current).await { return; }
        let cfg = self.prefetch_config();
        if cfg.mode == series::PrefetchMode::Off {
            return;
        }
        let eps = self.store.series_episode_list(series_id);
        if eps.is_empty() {
            return;
        }
        let avail: Vec<i64> = eps.iter().map(|e| e.idx).collect();
        let window = series::pick_window(cfg.mode, cfg.count, current, &avail);
        self.drop_out_of_window(&window, &eps).await;
        if window.is_empty() {
            return;
        }

        if std::mem::take(&mut self.playback.lock().await.resume_prefetch) {
            for ep in eps.iter().filter(|ep| window.contains(&ep.idx)) {
                if let Ok(Some(id)) = self.store.find_task_id_by_url(&ep.url) {
                    self.store.allow_paused_prefetch(&id);
                }
            }
        }

        let now = now_ms() as i64;
        for idx in &window {
            let Some(ep) = eps.iter().find(|e| e.idx == *idx) else { continue };
            if let Ok(Some(tid)) = self.store.find_task_id_by_url(&ep.url) {
                match self.episode_state(&tid).await {
                    // 已好：清掉历史失败痕迹，继续看下一集
                    "ready" => {
                        self.store.series_episode_clear_error(series_id, ep.idx);
                        continue;
                    }
                    // 串行：这一集还在解析/下载，后面的排队等着
                    "caching" => return,
                    // 本轮起播后手动暂停的任务等下一次起播，期间后续剧集保持排队。
                    "paused" if !self.store.is_prefetch_managed(&tid) => return,
                    _ => {}
                }
                if self.prefetch_inflight.lock().await.contains(&tid)
                    || self.job_stops.lock().await.contains_key(&tid)
                    || self.cache_mode_of(&tid).await == CacheMode::Online {
                    return;
                }
            }
            // 当前集在等待重试或需要手动处理时，后续剧集继续排队。
            if ep.attempts >= PREFETCH_MAX_ATTEMPTS || ep.next_try_at > now {
                return;
            }
            self.start_prefetch(series_id.to_string(), current, ep.clone()).await;
            return;
        }
    }

    /// 窗口滑动后，已滑出窗口的在途预取一律停掉（别继续抢带宽）
    async fn drop_out_of_window(self: &Arc<Self>, window: &[i64], eps: &[SeriesEpisode]) {
        let mut keep: HashSet<String> = eps
            .iter()
            .filter(|e| window.contains(&e.idx))
            .filter_map(|e| self.store.find_task_id_by_url(&e.url).ok().flatten())
            .collect();
        if let Some(active) = self.playback.lock().await.task_id.as_ref() {
            keep.insert(active.clone());
        }
        let stale: Vec<String> = self
            .prefetch_inflight
            .lock()
            .await
            .iter()
            .filter(|t| !keep.contains(*t))
            .cloned()
            .collect();
        for tid in stale {
            self.prefetch_inflight.lock().await.remove(&tid);
            let _ = self.pause_task(&tid, true).await;
        }
    }

    /// 起一集预缓存：建任务（不探测）→ 后台探测+下载 → 失败记退避
    async fn start_prefetch(self: &Arc<Self>, series_id: String, current: i64, ep: SeriesEpisode) {
        let tid = match self.ensure_episode_task(&series_id, &ep).await {
            Ok(t) => t,
            Err(e) => {
                self.note_prefetch_error(&series_id, ep.idx, &ep.url, &e).await;
                return;
            }
        };
        {
            let mut tasks = self.tasks.lock().await;
            let Some(task) = tasks.get_mut(&tid) else { return };
            if task.cache_mode == CacheMode::Online { return; }
            if task.status == TaskStatus::Paused {
                if !self.store.is_prefetch_managed(&tid) { return; }
                task.status = TaskStatus::Pending;
                self.store.set_task_status(&tid, TaskStatus::Pending.as_str());
            }
            self.store.set_prefetch_managed(&tid, true);
        }
        self.prefetch_inflight.lock().await.insert(tid.clone());
        let this = self.clone();
        let sid = series_id.clone();
        let idx = ep.idx;
        let url = ep.url.clone();
        let label = ep
            .name
            .clone()
            .map(|n| format!(" · {n}"))
            .unwrap_or_default();
        tokio::spawn(async move {
            if !this.prefetch_matches_playback(&sid, current).await {
                this.prefetch_inflight.lock().await.remove(&tid);
                return;
            }
            match this.activate_task(&tid).await {
                Ok(true) => {
                    this.log(
                        "info",
                        format!("剧集预缓存：开始缓存第 {} 集{label}（{tid}）", idx + 1),
                    )
                    .await;
                    if this.job_running(&tid).await { return; }
                }
                Ok(false) => {}
                Err(e) => this.note_prefetch_error(&sid, idx, &url, &e).await,
            }
            this.prefetch_inflight.lock().await.remove(&tid);
        });
    }

    /// 建/复用一集的任务行。**不探测**：把探测留给后台 job，
    /// 否则 5s 的调度循环会被一次慢探测堵住（task.create 的同步探测是起播才需要的）。
    async fn ensure_episode_task(
        &self,
        series_id: &str,
        ep: &SeriesEpisode,
    ) -> Result<String, String> {
        if let Ok(Some(tid)) = self.store.find_task_id_by_url(&ep.url) {
            self.attach_series(&tid, series_id, ep.idx).await?;
            // 库里有、内存没有（重启后未恢复 / 被清理过）：补建内存 Task，否则 activate_task 报不存在
            let known = self.tasks.lock().await.contains_key(&tid);
            if !known {
                if let Some(b) = self.store.task_brief(&tid) {
                    let proxy = self.proxy().ok_or("内核缺少 proxy 信息，无法建任务")?;
                    let status = match b.status.as_str() {
                        "paused" => TaskStatus::Paused,
                        "ready" => TaskStatus::Ready,
                        "downloading" => TaskStatus::Downloading,
                        "failed" => TaskStatus::Failed,
                        _ => TaskStatus::Pending,
                    };
                    let mode = CacheMode::from_str(&b.cache_mode).unwrap_or_default();
                    let proto = pf_parser::detect(&ep.url);
                    let title = self.store.restore_task_title(&tid, b.title);
                    self.upsert_task_row(&tid, &ep.url, title, mode, &iso_now(), proto, status, &proxy)
                        .await?;
                }
            }
            return Ok(tid);
        }
        let proxy = self.proxy().ok_or("内核缺少 proxy 信息，无法建任务")?;
        let id = format!(
            "task-{}-{}",
            now_ms(),
            self.seq.fetch_add(1, Ordering::Relaxed)
        );
        let proto = pf_parser::detect(&ep.url);
        // 预缓存任务固定按 precache 建（否则「预缓存」与 online/stream 语义冲突）；
        // 用户之后亲自播放这一集时，仍按他自己的默认档覆盖（P29 规则不变）
        let series_title = self.store.series_title(series_id);
        let fallback = format!("第{}集", ep.idx + 1);
        let name = ep.name.as_deref().filter(|name| !name.trim().is_empty()).unwrap_or(&fallback);
        let title = series::episode_task_title(series_title.as_deref(), name);
        self.upsert_task_row(
            &id,
            &ep.url,
            Some(title),
            CacheMode::Precache,
            &iso_now(),
            proto,
            TaskStatus::Pending,
            &proxy,
        )
        .await?;
        self.attach_series(&id, series_id, ep.idx).await?;
        Ok(id)
    }

    /// 记一次预缓存失败并写入指数退避（60s / 5min / 15min，第 3 次后不再自动重试）。
    ///
    /// 同时把任务状态对齐成「看得见的真相」：
    /// 可重试 → `pending`（任务页显示准备中，下一拍会再来）；达上限 → `failed`。
    /// 不这么做的话，探测失败只留在 `probe_errors` 里，任务行永远停在 pending，
    /// 侧栏会一直显示「排队中」而窗口其实已经放弃。
    async fn note_prefetch_error(&self, series_id: &str, idx: i64, url: &str, err: &str) {
        let tid = self.store.find_task_id_by_url(url).ok().flatten();
        let mut tasks = self.tasks.lock().await;
        let task = tid.as_ref().and_then(|id| tasks.get_mut(id));
        if task.as_ref().is_some_and(|task| task.status == TaskStatus::Paused) { return; }
        let attempts = self
            .store
            .series_episode_list(series_id)
            .iter()
            .find(|e| e.idx == idx)
            .map(|e| e.attempts)
            .unwrap_or(0)
            + 1;
        let secs = PREFETCH_BACKOFF_SECS[(attempts as usize - 1).min(PREFETCH_BACKOFF_SECS.len() - 1)];
        let _ = self
            .store
            .series_episode_error(series_id, idx, err, now_ms() as i64 + secs * 1000);
        let exhausted = attempts >= PREFETCH_MAX_ATTEMPTS;
        let next = if exhausted { TaskStatus::Failed } else { TaskStatus::Pending };
        if let Some(task) = task {
            task.status = next;
        }
        if let Some(tid) = &tid {
            let _ = self.store.set_task_status(&tid, next.as_str());
        }
        drop(tasks);
        if let Some(tid) = tid {
            self.emit(&tid, next, None).await;
        }
        let tail = if exhausted {
            "，已达上限，不再自动重试"
        } else {
            ""
        };
        self.log(
            "warn",
            format!(
                "剧集预缓存：第 {} 集失败（{attempts}/{PREFETCH_MAX_ATTEMPTS}）：{err}{tail}",
                idx + 1
            ),
        )
        .await;
    }

    // ---------- 缓存策略（P3 设置页可配） ----------

    /// 当前清理策略（settings 表覆盖默认常量）
    pub fn cache_policy(&self) -> CachePolicy {
        let g = |k: &str| self.store.setting_get(k);
        CachePolicy {
            retain_days: g("cache.retain_days")
                .and_then(|v| v.parse().ok())
                .unwrap_or(RETAIN_DAYS_DEFAULT),
            unfinished_days: g("cache.unfinished_days")
                .and_then(|v| v.parse().ok())
                .unwrap_or(UNFINISHED_TTL_DAYS),
            capacity_gb: g("cache.capacity_gb")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(CAPACITY_BYTES_DEFAULT as f64 / 1073741824.0),
        }
    }

    /// 更新清理策略（仅写入提供的字段；下一次清理循环/收尾记账生效）
    pub fn set_cache_policy(
        &self,
        retain_days: Option<f64>,
        unfinished_days: Option<f64>,
        capacity_gb: Option<f64>,
    ) -> Result<CachePolicy, String> {
        if let Some(v) = retain_days {
            self.store.setting_set("cache.retain_days", &format!("{v}"))?;
        }
        if let Some(v) = unfinished_days {
            self.store.setting_set("cache.unfinished_days", &format!("{v}"))?;
        }
        if let Some(v) = capacity_gb {
            self.store.setting_set("cache.capacity_gb", &format!("{v}"))?;
        }
        Ok(self.cache_policy())
    }

    /// 当前网络出口策略（`system` / `direct`）
    pub fn net_config(&self) -> serde_json::Value {
        let raw = self.store.setting_get(NET_PROXY_KEY);
        serde_json::json!({ "mode": proxy_mode_str(parse_proxy_mode(raw.as_deref())) })
    }

    /// 切换网络出口：写设置 + 立即改进程级开关。
    ///
    /// client 是惰性构建的（见 `http_client`），所以下一次请求就换路，
    /// 不需要重启；已在途的连接仍按旧策略跑完。
    pub fn set_net_config(&self, mode: &str) -> Result<serde_json::Value, String> {
        let parsed = match mode {
            "direct" => pf_parser::ProxyMode::Direct,
            "system" => pf_parser::ProxyMode::System,
            other => return Err(format!("未知的网络出口：{other}（system | direct）")),
        };
        self.store.setting_set(NET_PROXY_KEY, proxy_mode_str(parsed))?;
        pf_parser::set_proxy_mode(parsed);
        Ok(self.net_config())
    }

    // ---------- P71 站点提取（yt-dlp 随包分发 + 开关） ----------

    /// 站点提取 yt-dlp 是否启用（缺省开启）
    pub fn ytdlp_enabled(&self) -> bool {
        match self.store.setting_get(EXTRACT_YTDLP_KEY) {
            Some(v) => v != "0" && !v.eq_ignore_ascii_case("false"),
            None => true,
        }
    }

    /// 写入 yt-dlp 开关
    pub fn set_ytdlp_enabled(&self, enabled: bool) -> Result<(), String> {
        self.store.setting_set(EXTRACT_YTDLP_KEY, if enabled { "1" } else { "0" })
    }

    /// yt-dlp 可执行文件路径（未找到 = None）
    pub fn ytdlp_path(&self) -> Option<PathBuf> {
        find_ytdlp()
    }

    /// yt-dlp 版本号（`--version`，3s 超时；不可用返回 None）
    pub async fn ytdlp_version(&self) -> Option<String> {
        let path = find_ytdlp()?;
        ytdlp_version(&path).await
    }

    /// 站点提取配置快照（设置页「站点提取」卡片）
    pub async fn extract_config(&self) -> serde_json::Value {
        let path = find_ytdlp();
        let version = match &path {
            Some(p) => ytdlp_version(p).await,
            None => None,
        };
        serde_json::json!({
            "ytdlpEnabled": self.ytdlp_enabled(),
            "ytdlpAvailable": path.is_some(),
            "ytdlpPath": path.map(|p| p.display().to_string()).unwrap_or_default(),
            "ytdlpVersion": version,
        })
    }

    /// P59 当前下载并发配置（settings 覆盖默认：4 路 / 让路 1 路 / 多进程关闭）
    pub fn download_config(&self) -> DownloadConfig {
        DownloadConfig {
            connections: self.connections.load(Ordering::Relaxed).clamp(1, DOWNLOAD_CONNECTIONS_MAX) as u32,
            prefetch_slots: self.prefetch_slots.load(Ordering::Relaxed).clamp(1, PREFETCH_SLOTS_MAX) as u32,
            processes: self.processes.load(Ordering::Relaxed).min(DOWNLOAD_PROCESSES_MAX) as u32,
        }
    }

    /// P59/P67 更新下载并发（只写传入字段）：并发数/多进程下一次起 job 生效，让路槽位下一轮取件生效
    pub fn set_download_config(
        &self,
        connections: Option<u32>,
        prefetch_slots: Option<u32>,
        processes: Option<u32>,
    ) -> Result<DownloadConfig, String> {
        if let Some(c) = connections {
            if c == 0 || c as usize > DOWNLOAD_CONNECTIONS_MAX {
                return Err(format!("connections 需在 1..={DOWNLOAD_CONNECTIONS_MAX}"));
            }
            self.store.setting_set("download.connections", &c.to_string())?;
            self.connections.store(c as usize, Ordering::Relaxed);
        }
        if let Some(s) = prefetch_slots {
            if s == 0 || s as usize > PREFETCH_SLOTS_MAX {
                return Err(format!("prefetchSlots 需在 1..={PREFETCH_SLOTS_MAX}"));
            }
            self.store.setting_set("download.prefetch_slots", &s.to_string())?;
            self.prefetch_slots.store(s as usize, Ordering::Relaxed);
        }
        if let Some(p) = processes {
            if p as usize > DOWNLOAD_PROCESSES_MAX {
                return Err(format!("processes 需在 0..={DOWNLOAD_PROCESSES_MAX}"));
            }
            self.store.setting_set("download.processes", &p.to_string())?;
            self.processes.store(p as usize, Ordering::Relaxed);
        }
        Ok(self.download_config())
    }

    /// 手动清理任务缓存（缓存管理页）：停在途 job → 删分片文件+索引，返回释放字节
    pub async fn purge_task(&self, task_id: &str) -> Result<u64, String> {
        let one = task_id.to_string();
        let (purged, freed, failed) = self.purge_tasks(std::slice::from_ref(&one)).await;
        if purged == 0 {
            return Err(failed
                .into_iter()
                .next()
                .map(|(_, e)| e)
                .unwrap_or_else(|| "任务不存在".into()));
        }
        Ok(freed)
    }

    pub fn new(store: CacheStore) -> Self {
        // 网络出口策略必须先落地：所有 client 都是惰性构建的（见 http_client），
        // 建引擎时把设置读进进程级开关，第一次请求才是对的那条路。
        pf_parser::set_proxy_mode(parse_proxy_mode(
            store.setting_get(NET_PROXY_KEY).as_deref(),
        ));
        let (events, _) = broadcast::channel(256);
        let connections = AtomicUsize::new(load_connections(&store));
        let prefetch_slots = AtomicUsize::new(load_prefetch_slots(&store));
        let processes = AtomicUsize::new(load_processes(&store));
        Self {
            store,
            tasks: TokioMutex::new(BTreeMap::new()),
            media: TokioMutex::new(BTreeMap::new()),
            healths: TokioMutex::new(BTreeMap::new()),
            playheads: TokioMutex::new(BTreeMap::new()),
            seek_txs: TokioMutex::new(HashMap::new()),
            flights: Mutex::new(HashMap::new()),
            moov_prefetch: Mutex::new(HashMap::new()),
            segment_locks: Mutex::new(HashMap::new()),
            keys_cache: TokioMutex::new(HashMap::new()),
            pstats: Mutex::new(HashMap::new()),
            proxy_push: Mutex::new(HashMap::new()),
            probing: Mutex::new(HashSet::new()),
            probe_errors: TokioMutex::new(HashMap::new()),
            playback: TokioMutex::new(PlaybackSelection::default()),
            job_stops: TokioMutex::new(HashMap::new()),
            last_touch: Mutex::new(HashMap::new()),
            events,
            seq: AtomicU64::new(0),
            connections,
            prefetch_slots,
            processes,
            links: pf_netdisk::LinkCache::new(),
            prefetch_inflight: TokioMutex::new(HashSet::new()),
            prefetch_schedule: TokioMutex::new(()),
            proxy_slot: Mutex::new(None),
            peer: Mutex::new(None),
            peer_stats: Mutex::new(PeerStats::default()),
        }
    }

    /// P61 注入/清空局域网 Peer 取片来源
    pub fn set_peer_source(&self, source: Option<Arc<dyn PeerSegmentSource>>) {
        *self.peer.lock().unwrap_or_else(|p| p.into_inner()) = source;
    }

    pub fn peer_stats(&self) -> PeerStats {
        *self.peer_stats.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn record_peer_hit(&self, bytes: usize, latency_ms: u64) {
        let mut s = self.peer_stats.lock().unwrap_or_else(|p| p.into_inner());
        let prev_hits = s.hits;
        s.hits += 1;
        s.bytes += bytes as u64;
        s.last_latency_ms = latency_ms;
        s.avg_latency_ms = if prev_hits == 0 {
            latency_ms
        } else {
            (s.avg_latency_ms * 4 + latency_ms + 2) / 5
        };
    }

    fn record_peer_miss(&self) {
        let mut s = self.peer_stats.lock().unwrap_or_else(|p| p.into_inner());
        s.misses += 1;
    }

    /// P61 局域网取片：命中返回明文分片（与源站解密后的口径一致），任何异常都回退 None
    async fn peer_fetch_segment(&self, task_id: &str, seg: &Segment, wait_ms: u64) -> Option<Vec<u8>> {
        let peer = self.peer.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        let (url, title) = {
            let tasks = self.tasks.lock().await;
            let task = tasks.get(task_id)?;
            (task.url.clone(), task.title.clone())
        };
        let live = {
            let media = self.media.lock().await;
            media.get(task_id).map(|ss| ss.primary.live).unwrap_or(false)
        };
        if live {
            return None;
        }
        let hit = peer.fetch_segment(&url, title.as_deref(), seg.seq, wait_ms).await?;
        let latency_ms = hit.latency_ms;
        let bytes = hit.bytes;
        if bytes.is_empty() {
            self.record_peer_miss();
            return None;
        }
        // MP4 块按本机 MediaIR 的 byterange 长度校验，避免镜像字节错位
        if let Some((_, len)) = seg.byterange {
            if bytes.len() as u64 != len {
                self.record_peer_miss();
                return None;
            }
        }
        self.record_peer_hit(bytes.len(), latency_ms);
        self.stat_peer_hit(task_id, bytes.len(), latency_ms);
        Some(bytes)
    }

    /// P46：启动时注入代理信息（预缓存循环建任务要用它拼 playUrl）
    pub fn set_proxy(&self, proxy: ProxyInfo) {
        *self.proxy_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(proxy);
    }

    fn proxy(&self) -> Option<ProxyInfo> {
        self.proxy_slot.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// P9b 网盘服务（账号/分享/目录/直链）——借用式门面，不复制状态
    pub fn netdisk(&self) -> NetdiskService<'_> {
        NetdiskService { store: &self.store, links: &self.links }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    pub fn store(&self) -> &CacheStore {
        &self.store
    }

    /// 共享 HTTP 客户端（pf-proxy 复用，带连接池）
    pub fn http(&self) -> &'static reqwest::Client {
        http_client()
    }

    async fn emit(&self, task_id: &str, status: TaskStatus, speed_bps: Option<u64>) {
        self.emit_task(task_id, Some(status), speed_bps, None).await;
    }

    async fn emit_task(
        &self,
        task_id: &str,
        status: Option<TaskStatus>,
        speed_bps: Option<u64>,
        job: Option<&DownloadJob>,
    ) {
        let mut tasks = self.tasks.lock().await;
        if job.is_some_and(|job| !job.running()) { return; }
        let Some(t) = tasks.get_mut(task_id) else { return };
        if let Some(status) = status {
            if matches!(status, TaskStatus::Downloading | TaskStatus::Probing | TaskStatus::Failed)
                && t.status == TaskStatus::Paused {
                return;
            }
            if status == TaskStatus::Downloading && t.cache_mode == CacheMode::Online { return; }
            if t.status != status { self.store.set_task_status(task_id, status.as_str()); }
            t.status = status;
        }
        let (d, tot, b) = self.store.progress(task_id);
        t.seg_done = Some(d);
        t.seg_total = Some(tot);
        t.bytes_done = Some(b);
        t.speed_bps = speed_bps;
        t.playhead_seq = self.playheads.lock().await.get(task_id).copied();
        t.retain_until = self.task_deadline(task_id);
        let snap = t.clone();
        drop(tasks);
        let _ = self.events.send(EngineEvent::TaskUpdated { task: snap });
    }

    fn task_deadline(&self, task_id: &str) -> Option<String> {
        let policy = self.cache_policy();
        self.store
            .cleanup_deadlines(Some(task_id), policy.retain_days, policy.unfinished_days)
            .first()
            .map(|(_, deadline, _)| iso_from_ms(*deadline))
    }

    pub async fn record_playback_progress(&self, task_id: &str, duration: f64, ranges: &[[f64; 2]]) -> Result<bool, String> {
        let mut tasks = self.tasks.lock().await;
        let task = tasks.get_mut(task_id).ok_or("任务不存在")?;
        if !self.store.record_watch_progress(task_id, duration, ranges, now_ms() as i64)? {
            return Ok(false);
        }
        task.retain_until = self.task_deadline(task_id);
        let snapshot = task.clone();
        drop(tasks);
        let _ = self.events.send(EngineEvent::TaskUpdated { task: snapshot });
        Ok(true)
    }

    async fn log(&self, level: &str, message: impl Into<String>) {
        let _ = self.events.send(EngineEvent::Log {
            level: level.to_string(),
            message: message.into(),
        });
    }

    /// 公共事件广播（pf-core 的 mpv 状态泵等外部模块推送用）
    pub fn broadcast_event(&self, ev: EngineEvent) {
        let _ = self.events.send(ev);
    }

    /// 创建任务：协议探测 → 解析（主源 + 镜像）→ 入库 → 水位驱动下载。
    /// `extra_sources`：镜像 URL 列表（对齐校验通过才纳入源池）。
    /// `cache_mode`：缓存三档（online/stream/precache，DESIGN §4.6）。
    /// 同 URL 复用既有任务 id（断点续传：已完成分片直接跳过）。
    /// 落一行任务：DB + 内存 + 事件，**不探测**。
    ///
    /// create_task 与 P46 预缓存共用：前者随后同步探测（起播要立刻拿到 playUrl），
    /// 后者把探测交给后台下载 job，避免 5s 调度循环被一次慢探测堵住。
    #[allow(clippy::too_many_arguments)]
    async fn upsert_task_row(
        &self,
        id: &str,
        url: &str,
        title: Option<String>,
        cache_mode: CacheMode,
        created_at: &str,
        proto: pf_parser::Protocol,
        status: TaskStatus,
        proxy: &ProxyInfo,
    ) -> Result<Task, String> {
        let play_url = if proto == pf_parser::Protocol::Mp4 {
            build_file_url(proxy, id)
        } else {
            build_play_url(proxy, id)
        };
        let master_url = (proto == pf_parser::Protocol::Hls).then(|| build_master_url(proxy, id));
        let mut task = Task {
            id: id.to_string(),
            url: url.to_string(),
            protocol: proto,
            title,
            series: None,
            status,
            created_at: created_at.to_string(),
            play_url: Some(play_url),
            master_url,
            cache_mode,
            retain_until: None,
            seg_done: None,
            seg_total: None,
            bytes_done: None,
            speed_bps: None,
            playhead_seq: None,
        };
        self.store.upsert_task(
            &task.id,
            &task.url,
            task.title.as_deref(),
            protocol_str(task.protocol),
            task.status.as_str(),
            false,
            None,
            task.cache_mode.as_str(),
            &task.created_at,
        )?;
        task.retain_until = self.task_deadline(id);
        let mut tasks = self.tasks.lock().await;
        task.series = self.store.task_series(Some(id)).remove(id);
        tasks.insert(id.to_string(), task.clone());
        let _ = self.events.send(EngineEvent::TaskUpdated { task: task.clone() });
        Ok(task)
    }

    pub async fn create_task(
        self: &Arc<Self>,
        url: &str,
        title: Option<String>,
        extra_sources: Vec<String>,
        cache_mode: CacheMode,
        proxy: &ProxyInfo,
    ) -> Result<Task, String> {
        if url.trim().is_empty() {
            return Err("url is empty".into());
        }
        let url = url.trim();
        // 保序去重：url 在前（主源）
        let mut urls: Vec<String> = Vec::new();
        for u in std::iter::once(url.to_string()).chain(extra_sources) {
            let u = u.trim().to_string();
            if !u.is_empty() && !urls.contains(&u) {
                urls.push(u);
            }
        }
        // 同 URL 复用（续播）
        let existing = self.store.find_task_id_by_url(url)?;
        let (id, created_at) = match &existing {
            Some(id) => {
                let created_at = {
                    let tasks = self.tasks.lock().await;
                    tasks
                        .get(id)
                        .map(|t| t.created_at.clone())
                        .unwrap_or_else(iso_now)
                };
                (id.clone(), created_at)
            }
            None => (
                format!("task-{}-{}", now_ms(), self.seq.fetch_add(1, Ordering::Relaxed)),
                iso_now(),
            ),
        };
        let proto = pf_parser::detect(url);
        // P29：复用任务的缓存档怎么定——
        //  · 用户在任务页显式切过（cache_mode_explicit=1）→ 尊重用户，本次请求的档位不生效；
        //  · 否则以本次请求为准（前端传的是「播放默认档」，缺省 precache），并随 upsert 写回库。
        // 早前这里只在内存换了新 Task、DB 的 cache_mode 一动不动，重启后档位会静默回退，
        // 表现为「设置里写了预缓存，重开还是边下边播」。
        let cache_mode = match &existing {
            Some(id) => match self.store.task_cache_mode_meta(id) {
                Ok(Some((mode, true))) => CacheMode::from_str(&mode).unwrap_or(cache_mode),
                _ => cache_mode,
            },
            None => cache_mode,
        };
        // F4：create_task 整体 deadline。probe_and_start 里 extract_fallback 的
        // 页面扫描 + yt-dlp 最坏可超 Electron 侧 task.create 的 75s 超时线
        // （SLOW_RPC_TIMEOUT），届时真实原因被掐成「RPC 超时」。这里 70s
        // （严格 < 75s）主动收口：标 Failed 并返回可读错误。
        let inner_id = id.clone();
        let task_fut = async move {
            let _task = self
                .upsert_task_row(
                    &inner_id,
                    url,
                    title,
                    cache_mode,
                    &created_at,
                    proto,
                    TaskStatus::Probing,
                    proxy,
                )
                .await?;
            if existing.is_some() {
                self.log("info", format!("任务复用既有缓存，续传中：{inner_id}"))
                    .await;
            }

            self.probe_and_start(inner_id.clone(), urls).await?;
            // 等 playlist 就绪再返回（若探测被去重，等待在途解析完成），
            // 保证 RPC 返回的 playUrl 立即可播。去重期间在途解析若失败，
            // 凭 probe_errors 立即返回真实错误，而非空转到超时。
            // deadline 覆盖 fetch_text 最坏重试链（3×10s + 退避 ≈ 32s）。
            let deadline = Instant::now() + Duration::from_secs(65);
            loop {
                if self.media.lock().await.contains_key(&inner_id) {
                    self.probe_errors.lock().await.remove(&inner_id);
                    break;
                }
                if let Some(e) = self.probe_errors.lock().await.get(&inner_id).cloned() {
                    return Err(e);
                }
                if Instant::now() > deadline {
                    return Err("等待 playlist 就绪超时（源站无响应或过慢）".into());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            self.tasks
                .lock()
                .await
                .get(&inner_id)
                .cloned()
                .ok_or_else(|| "任务不存在".to_string())
        };
        match tokio::time::timeout(Duration::from_secs(70), task_fut).await {
            Ok(r) => r,
            Err(_) => {
                // 标记失败：任务列表不再停留在 probing，重启恢复也不会误续传
                if !self.probing.lock().unwrap_or_else(|p| p.into_inner()).contains(&id) {
                    self.fail_probe(&id, "源站无响应（探测超时）").await;
                }
                self.log("error", format!("任务创建失败（探测超时）：{id}")).await;
                Err("源站无响应（探测超时）".into())
            }
        }
    }

    /// 任务快照列表（进度字段从 segments 表实时聚合）
    pub async fn list_tasks(&self) -> Vec<Task> {
        let mut tasks = self.tasks.lock().await;
        let playheads = self.playheads.lock().await;
        let policy = self.cache_policy();
        let deadlines: HashMap<_, _> = self.store.cleanup_deadlines(None, policy.retain_days, policy.unfinished_days)
            .into_iter().map(|(id, deadline, _)| (id, deadline)).collect();
        let mut series = self.store.task_series(None);
        for t in tasks.values_mut() {
            let (d, tot, b) = self.store.progress(&t.id);
            t.seg_done = Some(d);
            t.seg_total = Some(tot);
            t.bytes_done = Some(b);
            t.playhead_seq = playheads.get(&t.id).copied();
            t.retain_until = deadlines.get(&t.id).copied().map(iso_from_ms);
            t.series = series.remove(&t.id);
        }
        tasks.values().cloned().collect()
    }

    pub async fn prepare_task_playback(self: &Arc<Self>, id: &str, proxy: &ProxyInfo) -> Result<Task, String> {
        let task = self.tasks.lock().await.get(id).cloned().ok_or("任务不存在")?;
        if self.media.lock().await.contains_key(id) { return Ok(task); }
        if task.cache_mode != CacheMode::Online {
            if let Some(primary) = self.store.cached_playback_media(id) {
                self.healths.lock().await.entry(id.to_string())
                    .or_insert_with(|| vec![health::SourceHealth::new(0, &task.url)]);
                self.media.lock().await.entry(id.to_string())
                    .or_insert_with(|| SourceSet { primary, mirrors: Vec::new() });
                {
                    let mut tasks = self.tasks.lock().await;
                    tasks.get_mut(id).ok_or("任务不存在")?.master_url = None;
                }
                self.emit(id, TaskStatus::Ready, None).await;
                return self.tasks.lock().await.get(id).cloned().ok_or_else(|| "任务不存在".to_string());
            }
        }
        let sources = self.store.sources_of(id);
        self.create_task(&task.url, task.title, sources, task.cache_mode, proxy).await
    }

    /// 启动恢复（P5 起全量恢复）：扫描 DB 全部任务行——
    /// 恢复下载中的任务并保留其他状态。进程退出时中断的解析转为失败。
    pub async fn restore_from_db(self: Arc<Self>, proxy: ProxyInfo) {
        // P46：预缓存是定时循环驱动的，proxy 在这里注入一次供后续建任务用
        self.set_proxy(proxy.clone());
        let rows = self.store.all_tasks();
        let mut series = self.store.task_series(None);
        let now = now_ms() as i64;
        let policy = self.cache_policy();
        let deadlines: HashMap<_, _> = self.store.cleanup_deadlines(None, policy.retain_days, policy.unfinished_days)
            .into_iter().map(|(id, deadline, _)| (id, deadline)).collect();
        for (id, url, mode, status, title, created_at) in rows {
            let proto = pf_parser::detect(&url);
            let play_url = if proto == pf_parser::Protocol::Mp4 {
                build_file_url(&proxy, &id)
            } else {
                build_play_url(&proxy, &id)
            };
            let deadline = deadlines.get(&id).copied();
            let resume = status == "downloading" && deadline.is_none_or(|at| at > now)
                && !self.store.is_prefetch_managed(&id);
            let st = match status.as_str() {
                "ready" => TaskStatus::Ready,
                "paused" => TaskStatus::Paused,
                "pending" => TaskStatus::Pending,
                "downloading" if resume => TaskStatus::Probing,
                "downloading" => TaskStatus::Paused,
                _ => TaskStatus::Failed,
            };
            if status == "probing" {
                self.store.set_task_status(&id, TaskStatus::Failed.as_str());
            } else if status == "downloading" && !resume {
                self.store.set_task_status(&id, TaskStatus::Paused.as_str());
            }
            let task = Task {
                id: id.clone(),
                url: url.clone(),
                protocol: proto,
                title: self.store.restore_task_title(&id, title),
                series: series.remove(&id),
                status: st,
                created_at,
                play_url: Some(play_url),
                master_url: (proto == pf_parser::Protocol::Hls)
                    .then(|| build_master_url(&proxy, &id)),
                cache_mode: CacheMode::from_str(&mode).unwrap_or_default(),
                retain_until: deadline.map(iso_from_ms),
                seg_done: None,
                seg_total: None,
                bytes_done: None,
                speed_bps: None,
                playhead_seq: None,
            };
            // 保持 DB 中原 created_at：upsert 不覆盖该列
            self.tasks.lock().await.insert(id.clone(), task);
            self.log("info", format!("恢复任务：{id}（{status}）")).await;
            if resume {
                let this = self.clone();
                tokio::spawn(async move {
                    let mirrors = this.store.sources_of(&id);
                    if let Err(e) =
                        this.probe_and_start(id, std::iter::once(url).chain(mirrors).collect()).await
                    {
                        this.log("warn", format!("任务恢复失败：{e}")).await;
                    }
                });
            }
        }
    }

    /// P6 站点提取兜底（DESIGN §4.1）：非媒体 URL 或解析失败时的两级提取——
    /// ① 抓取页面 HTML，扫描内嵌 m3u8/mpd/mp4 候选流，逐个尝试（上限 5 个）；
    /// ② 无候选时若检出 yt-dlp.exe（pf-core 同目录或 PATH）则调用其提取直链。
    async fn extract_fallback(&self, url: &str) -> Result<MediaIR, String> {
        self.log("info", format!("非直链媒体 URL，尝试站点提取：{url}")).await;
        // 页面抓取失败的错误要留着：吞掉它就会把「网络/源站拒绝」说成「页面里没有流」，
        // 用户照着「装 yt-dlp」去试也不会有用（P21 同类问题的复现）。
        let mut page_err: Option<String> = None;
        match pf_parser::extract_from_page(self.http(), url).await {
            Ok(cands) if !cands.is_empty() => {
                self.log(
                    "info",
                    format!("页面扫描发现 {} 个候选流：{}", cands.len(), cands.join(" , ")),
                )
                .await;
                let mut last = String::from("无候选");
                for c in cands.iter().take(5) {
                    match pf_parser::load(self.http(), c).await {
                        Ok(ir) => {
                            self.log("info", format!("站点提取成功：{c}")).await;
                            return Ok(ir);
                        }
                        Err(e) => last = format!("{c}: {e}"),
                    }
                }
                return Err(format!("候选流解析均失败（最后一个：{last}）"));
            }
            Ok(_) => self.log("warn", "页面扫描未发现内嵌媒体流").await,
            Err(e) => {
                self.log("warn", format!("页面抓取失败：{e}")).await;
                page_err = Some(e);
            }
        }
        // P71：设置页可关闭 yt-dlp 站点提取（关闭后不再启动外部进程）
        if !self.ytdlp_enabled() {
            return Err(match page_err {
                Some(e) => format!("页面抓取失败：{e}（站点提取 yt-dlp 已在设置中关闭）{}", net_proxy_hint()),
                None => format!("页面未发现 m3u8/mpd/mp4 流；站点提取 yt-dlp 已在设置中关闭{}", net_proxy_hint()),
            });
        }
        let Some(yt) = find_ytdlp() else {
            return Err(match page_err {
                Some(e) => format!("页面抓取失败：{e}{}", net_proxy_hint()),
                None => format!(
                    "页面未发现 m3u8/mpd/mp4 流。将 yt-dlp.exe 放入应用目录或 PATH 可解锁站点提取{}",
                    net_proxy_hint()
                ),
            });
        };
        self.log("info", format!("调用 yt-dlp 提取直链：{}", yt.display())).await;
        match ytdlp_extract(&yt, url).await {
            Ok(links) if !links.is_empty() => {
                self.log("info", format!("yt-dlp 提取到 {} 条直链，尝试解析", links.len())).await;
                pf_parser::load(self.http(), &links[0])
                    .await
                    .map_err(|e| format!("yt-dlp 直链解析失败: {e}"))
            }
            Ok(_) => Err("yt-dlp 未返回可用直链".into()),
            // yt-dlp 自己也要联网：它失败时把前面页面抓取的错误一并带出来
            Err(e) => Err(match page_err {
                Some(pe) => format!("{e}（页面抓取同样失败：{pe}）"),
                None => e,
            }),
        }
    }

    /// 解析 playlist → 登记分片 → 启动下载循环（create 与 resume 共用）
    async fn probe_and_start(self: &Arc<Self>, id: String, urls: Vec<String>) -> Result<(), String> {
        struct ProbeGuard<'a>(&'a Mutex<HashSet<String>>, &'a str);
        impl Drop for ProbeGuard<'_> {
            fn drop(&mut self) { self.0.lock().unwrap_or_else(|p| p.into_inner()).remove(self.1); }
        }
        if !self.probing.lock().unwrap_or_else(|p| p.into_inner()).insert(id.clone()) {
            return Ok(());
        }
        let _probe = ProbeGuard(&self.probing, &id);
        self.probe_errors.lock().await.remove(&id);
        if self.tasks.lock().await.get(&id).is_some_and(|task| task.status != TaskStatus::Paused) {
            self.emit(&id, TaskStatus::Probing, None).await;
        }
        let r = tokio::time::timeout(Duration::from_secs(65), self.probe_and_start_inner(id.clone(), urls))
            .await.unwrap_or_else(|_| Err("源站无响应（探测超时）".into()));
        if let Err(e) = &r {
            self.fail_probe(&id, e).await;
        }
        r
    }

    async fn fail_probe(&self, id: &str, error: &str) {
        let status = self.tasks.lock().await.get(id).map(|task| task.status);
        let Some(status) = status else { return; };
        self.probe_errors.lock().await.insert(id.to_string(), error.to_string());
        if status != TaskStatus::Paused {
            self.emit(id, TaskStatus::Failed, None).await;
        }
    }

    async fn probe_and_start_inner(self: &Arc<Self>, id: String, urls: Vec<String>) -> Result<(), String> {
        let (url, mirrors) = urls.split_first().ok_or("源列表为空")?;
        let mp4 = pf_parser::detect(url) == pf_parser::Protocol::Mp4;

        // 主源：MP4 走 Range 探测（206 能力 + 总长 + 首块 hash）；HLS 走 playlist 解析。
        // 主源失败直接报错；镜像并发解析，失败/不对齐剔除。
        // P6：HLS 主源解析失败时走站点提取兜底（页面扫描 → yt-dlp）。
        let (primary, primary_probe) = if mp4 {
            let p = pf_parser::probe_mp4(self.http(), url).await?;
            let chunk = pf_parser::mp4_chunk_for(p.content_length);
            let ir = pf_parser::build_mp4_ir(url, p.content_length, chunk);
            if ir.tracks.first().map(|t| t.segments.is_empty()).unwrap_or(true) {
                return Err("MP4 文件为空（Content-Length=0）".into());
            }
            match moov_prefetch_seq_range(p.faststart, p.moov_range, p.content_length, chunk) {
                Some(range) => {
                    self.moov_prefetch
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(id.clone(), range);
                }
                None => {
                    self.moov_prefetch
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&id);
                }
            }
            // P68 兼容：旧版 4MiB 切块留下的缓存按 seq 存文件，新分块几何下会读错字节。
            // 检测到分块几何变化即清理旧缓存（索引 + 目录），按新分块重新下载。
            if let Some(old) = self
                .store
                .cached_media_raw(&id)
                .and_then(|raw| serde_json::from_str::<MediaIR>(&raw).ok())
            {
                if !mp4_geometry_matches(&old, &ir) {
                    let freed = self.purge_task_cache(&id);
                    self.log(
                        "info",
                        format!(
                            "MP4 分块几何已更新（旧缓存与新分块不一致），已清理旧缓存 {:.2} MB",
                            freed as f64 / 1048576.0
                        ),
                    )
                    .await;
                }
            }
            (ir, Some(p))
        } else {
            match pf_parser::load(self.http(), url).await {
                Ok(ir) => (ir, None),
                Err(e) => {
                    // 直链媒体（.m3u8/.mpd/.mp4）解析失败 = 源站直接拒绝或文件已不在，
                    // 再去扫页面只会白等 10-40s，并把错误替换成误导性的「页面未发现 m3u8」。
                    // 这里直接返回带处置建议的原始错误。
                    if pf_parser::looks_like_media_url(url) {
                        return Err(media_error_hint(&e));
                    }
                    match self.extract_fallback(url).await {
                        Ok(ir) => (ir, None),
                        Err(e2) => return Err(format!("{e}；{e2}")),
                    }
                }
            }
        };

        let mut ok_mirrors: Vec<MediaIR> = Vec::new();
        let mut ok_urls: Vec<String> = Vec::new();
        if mp4 {
            // MP4 镜像预检：Content-Length 一致 + 首 16KB hash 一致（DESIGN §5 禁止跨源混拼）
            let mut futs = Vec::new();
            for m in mirrors {
                let client = self.http().clone();
                let m = m.clone();
                futs.push(tokio::spawn(async move { (m.clone(), pf_parser::probe_mp4(&client, &m).await) }));
            }
            for f in futs {
                let (murl, res) = f.await.unwrap_or((String::new(), Err("join 失败".into())));
                match res {
                    Ok(p) if Some(&p) == primary_probe.as_ref() => {
                        ok_mirrors.push(pf_parser::build_mp4_ir(
                            &murl,
                            p.content_length,
                            pf_parser::mp4_chunk_for(p.content_length),
                        ));
                        ok_urls.push(murl);
                    }
                    Ok(p) => {
                        self.log(
                            "warn",
                            format!(
                                "MP4 镜像剔除（字节不一致，禁止跨源混拼）：{murl}（len {}≠{} / sha {}≠{}）",
                                p.content_length,
                                primary_probe.as_ref().map(|x| x.content_length).unwrap_or(0),
                                p.first_sha,
                                primary_probe.as_ref().map(|x| x.first_sha.clone()).unwrap_or_default()
                            ),
                        )
                        .await;
                    }
                    Err(e) => {
                        self.log("warn", format!("镜像探测失败，剔除：{murl} ({e})")).await;
                    }
                }
            }
        } else {
            let mut futs = Vec::new();
            for m in mirrors {
                let client = self.http().clone();
                let m = m.clone();
                futs.push(tokio::spawn(async move { (m.clone(), pf_parser::load(&client, &m).await) }));
            }
            for f in futs {
                let (murl, res) = f.await.unwrap_or((String::new(), Err("join 失败".into())));
                match res {
                    Ok(ir) if aligns(&primary, &ir) => {
                        ok_mirrors.push(ir);
                        ok_urls.push(murl);
                    }
                    Ok(_) => {
                        self.log(
                            "warn",
                            format!("镜像剔除（分片/时长不对齐，禁止跨源混拼）：{murl}"),
                        )
                        .await;
                    }
                    Err(e) => {
                        self.log("warn", format!("镜像解析失败，剔除：{murl} ({e})")).await;
                    }
                }
            }
        }

        // 用户可能在网络探测期间删除任务。已删除的行不应被重新写回。
        if !self.store.task_exists(&id) { return Err("任务已删除".into()); }

        // 健康度注册：index 0 = 主源
        let hs: Vec<health::SourceHealth> = std::iter::once(health::SourceHealth::new(0, url.as_str()))
            .chain(
                ok_urls
                    .iter()
                    .enumerate()
                    .map(|(i, u)| health::SourceHealth::new(i + 1, u.as_str())),
            )
            .collect();
        self.healths.lock().await.insert(id.clone(), hs);
        self.media.lock().await.insert(
            id.clone(),
            SourceSet {
                primary: primary.clone(),
                mirrors: ok_mirrors,
            },
        );
        let cache_mode = self
            .tasks
            .lock()
            .await
            .get(&id)
            .map(|t| t.cache_mode)
            .unwrap_or_default();
        {
            // Plain on-demand media can start straight from its local fragments after a restart.
            // A master playlist can still need alternate tracks, and fMP4 needs a separate init segment.
            let cached_media = (!primary.live && primary.map_uri.is_none() && primary.tracks.first().is_some_and(|track| {
                track.bandwidth.is_none() && track.resolution.is_none() && track.codecs.is_none()
                    && track.segments.iter().all(|segment| segment.key.as_ref()
                        .is_none_or(|key| key.method.eq_ignore_ascii_case("AES-128")))
            })).then(|| serde_json::to_string(&primary).ok()).flatten();
            let conn = self.store.conn.lock().unwrap_or_else(|p| p.into_inner());
            let updated = conn.execute(
                "UPDATE tasks SET protocol=?2, live=?3, total_duration=?4, cached_media=?5 WHERE id=?1",
                rusqlite::params![id, protocol_str(pf_parser::detect(url)), primary.live, primary.total_duration, cached_media],
            ).map_err(|error| error.to_string())?;
            if updated == 0 { return Err("任务已删除".into()); }
        }
        self.store.set_sources(&id, &ok_urls)?;
        let seg_count = primary.tracks.first().map(|t| t.segments.len()).unwrap_or(0);
        self.log(
            "info",
            format!(
                "解析完成：{} 分片 / {:.1}s / live={} / 源 {}+{} 镜像 / 模式 {}",
                seg_count,
                primary.total_duration.unwrap_or(0.0),
                primary.live,
                1,
                ok_urls.len(),
                cache_mode.as_str()
            ),
        )
        .await;

        // P2.5 online：不登记分片、不启动预取；proxy 请求时纯实时回源。
        if cache_mode == CacheMode::Online {
            self.store.set_task_status(&id, TaskStatus::Ready.as_str());
            self.emit(&id, TaskStatus::Ready, None).await;
            return Ok(());
        }

        // P70：所有轨道（DASH 音频轨同样落缓存）一并登记分片
        for track in &primary.tracks {
            self.store.upsert_segments(&id, &track.segments)?;
        }
        // P5：用户在探测期间已暂停——分片登记照常，但不启动下载（重启恢复同此语义）
        let paused = self
            .tasks
            .lock()
            .await
            .get(&id)
            .map(|t| t.status == TaskStatus::Paused)
            .unwrap_or(false);
        if paused {
            self.store.set_task_status(&id, TaskStatus::Paused.as_str());
            self.emit(&id, TaskStatus::Paused, None).await;
            return Ok(());
        }
        self.spawn_download_job(id).await;
        Ok(())
    }

    /// 下载循环（P2 水位驱动）：worker 池每轮按播放头优先级取分片，
    /// 播放头由 proxy /seg 请求实时更新，seek 即时重排，无需重启任务。
    /// P2.5：stream 只调度播放头窗口（前向 ≤14 片 + 回看 ≤7 片，无锚点按 0 起
    /// 跑起播缓冲），窗口外不预取；precache 全量低优预取（priority 分级天然让路）。
    /// P6/P59：HLS 与 MP4 共用 IDM 动态分段（对半分认领 + 在途窃取），
    /// 并发数取设置项 download.connections，失败时按自适应上限降级。
    async fn download_job(self: Arc<Self>, task_id: String, stop: Arc<DownloadJob>) {
        let job_start = Instant::now();
        // 分片表（seq → Segment）+ 待下载集合。
        // R2：media 缺失 / 无 track 的早退也必须摘掉自己的 job_stops 条目
        // （core 重启后 restore_from_db 只建 tasks 不建 media，把 online 任务
        // 切 stream/precache 档即可触达），否则残留的 stop=false 幽灵条目让
        // resume 假成功、清理器永久保护。按值 retain 摘除，与 finish_job 同款，
        // 不误删窗口内新起的 job 条目。
        // P70：DASH 多轨（视频 + 音频）全部纳入同一 seq 空间，统一租约/缓存/换源
        let (segs_map, extra_from): (BTreeMap<u64, Segment>, Option<u64>) = {
            let media = self.media.lock().await;
            let built = media.get(&task_id).and_then(|ss| {
                if ss.primary.tracks.first().is_none() {
                    return None;
                }
                let map = ss
                    .primary
                    .tracks
                    .iter()
                    .flat_map(|track| track.segments.iter())
                    .map(|s| (s.seq, s.clone()))
                    .collect::<BTreeMap<u64, Segment>>();
                let extra = ss
                    .primary
                    .tracks
                    .iter()
                    .skip(1)
                    .filter_map(|t| t.segments.first().map(|s| s.seq))
                    .min();
                Some((map, extra))
            });
            match built {
                Some(v) => v,
                None => {
                    drop(media);
                    self.log("warn", format!("任务 {task_id} 无可下载分片（media 缺失或无轨道），job 退出")).await;
                    self.prefetch_inflight.lock().await.remove(&task_id);
                    self.job_stops
                        .lock()
                        .await
                        .retain(|_, f| !Arc::ptr_eq(f, &stop));
                    return;
                }
            }
        };
        let live = {
            let media = self.media.lock().await;
            media.get(&task_id).map(|ss| ss.primary.live).unwrap_or(false)
        };
        let done = self.store.done_seqs(&task_id).unwrap_or_default();
        let todo: BTreeSet<u64> = segs_map
            .keys()
            .copied()
            .filter(|s| !done.contains(s))
            .collect();
        let seg_total = segs_map.len();
        let already = seg_total - todo.len();
        if already > 0 {
            self.log("info", format!("命中既有缓存 {already}/{seg_total} 分片，跳过"))
                .await;
        }
        struct Sched {
            todo: Mutex<BTreeSet<u64>>,
            inflight: Mutex<HashSet<u64>>,
            /// P59 IDM 认领块（HLS / MP4 共用）：空闲 worker 窃取的候选
            claims: Mutex<Vec<Arc<Claim>>>,
            /// P61-D：播放头锚点代际（起播/seek 时重排旧认领块到新锚点附近）
            anchor_state: Mutex<AnchorState>,
        }
        let sched = Arc::new(Sched {
            todo: Mutex::new(todo),
            inflight: Mutex::new(HashSet::new()),
            claims: Mutex::new(Vec::new()),
            anchor_state: Mutex::new(AnchorState::default()),
        });
        if sched.todo.lock().unwrap_or_else(|p| p.into_inner()).is_empty() {
            self.finish_job(&task_id, job_start, stop.clone()).await;
            return;
        }

        let bytes_delta = Arc::new(AtomicU64::new(0));
        let prefetch = self.prefetch_inflight.lock().await.contains(&task_id)
            && self.prefetch_config().mode != series::PrefetchMode::Off;
        // P59：单任务每进程并发（默认 4，上限 16）；自适应上限在 job 内按分片成败收放
        let connections = self
            .connections
            .load(Ordering::Relaxed)
            .clamp(1, DOWNLOAD_CONNECTIONS_MAX);
        // P67：MP4 任务启用多进程时启动 N 个下载子进程，每进程按 connections 路并发，
        // 总并发 = min(connections × processes, 64)；启动失败自动回退单进程。
        let protocol = self.tasks.lock().await.get(&task_id).map(|t| t.protocol);
        let mut mp_pool: Option<Arc<WorkerPool>> = None;
        let mut total_connections = connections;
        if protocol == Some(Protocol::Mp4) && !cfg!(target_os = "android") {
            let processes = self
                .processes
                .load(Ordering::Relaxed)
                .min(DOWNLOAD_PROCESSES_MAX);
            if processes > 0 {
                let proxy_mode = proxy_mode_str(parse_proxy_mode(
                    self.store.setting_get(NET_PROXY_KEY).as_deref(),
                ));
                match WorkerPool::spawn(processes, connections, proxy_mode) {
                    Ok(pool) => {
                        total_connections =
                            (connections * processes).min(DOWNLOAD_TOTAL_CONNECTIONS_MAX);
                        self.log(
                            "info",
                            format!(
                                "MP4 多进程下载已启用：{} 个子进程 × 每进程 {} 路（总并发上限 {} 路）",
                                pool.processes(),
                                pool.per_process(),
                                total_connections
                            ),
                        )
                        .await;
                        mp_pool = Some(Arc::new(pool));
                    }
                    Err(e) => {
                        self.log("warn", format!("MP4 多进程下载启动失败，回退单进程：{e}"))
                            .await;
                    }
                }
            }
        }
        let adaptive = Arc::new(AdaptiveSlots::new(total_connections));
        // P68：seek 抢占信号（本 job 起播时复用/创建任务级 epoch watch；note_playhead 跳变时递增）
        let seek_rx = {
            let mut txs = self.seek_txs.lock().await;
            let tx = txs
                .entry(task_id.clone())
                .or_insert_with(|| watch::channel(0u64).0);
            tx.subscribe()
        };
        // P68：moov 位于文件尾部的 MP4：起播即后台预取覆盖 moov 的分块（与调度共享单飞，不重复回源）
        let moov_seqs = self
            .moov_prefetch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&task_id)
            .copied();
        if protocol == Some(Protocol::Mp4) {
            if let Some((first_seq, last_seq)) = moov_seqs {
                let this = self.clone();
                let tid = task_id.clone();
                let stop_moov = stop.clone();
                let pool_moov = mp_pool.clone();
                let segs_moov = segs_map.clone();
                tokio::spawn(async move {
                    for seq in first_seq..=last_seq {
                        let Some(seg) = segs_moov.get(&seq).cloned() else {
                            continue;
                        };
                        let fut =
                            this.fetch_segment_shared(&tid, &seg, "moov", pool_moov.clone(), 3000);
                        tokio::select! {
                            _ = stop_moov.cancelled() => break,
                            res = fut => {
                                if let Err(e) = res {
                                    eprintln!("[pf-engine] moov 预取失败 seq={seq}: {e}");
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        }
        let mut workers = Vec::new();
        for _ in 0..total_connections {
            let this = self.clone();
            let task_id = task_id.clone();
            let sched = sched.clone();
            let segs_map = segs_map.clone();
            let bytes_delta = bytes_delta.clone();
            let stop = stop.clone();
            let adaptive = adaptive.clone();
            let mp_for_fetch = mp_pool.clone();
            let mut seek_rx = seek_rx.clone();
            workers.push(tokio::spawn(async move {
                let mode_for_job = |mode| match mode {
                    CacheMode::Stream if prefetch => CacheMode::Precache,
                    mode => mode,
                };
                // 归还认领块 [from, to) 的未完成片到 todo，并清理 inflight
                let requeue = |from: u64, to: u64| {
                    let mut todo = sched.todo.lock().unwrap_or_else(|p| p.into_inner());
                    let mut inflight = sched.inflight.lock().unwrap_or_else(|p| p.into_inner());
                    for s in from..to {
                        todo.insert(s);
                        inflight.remove(&s);
                    }
                };
                loop {
                    if !stop.running() { break; }
                    // 播放优先：预取 job 给「正在播放」让路 —— 播放任务还在下载/回源时，
                    // 本 job 最多保留 download.prefetch_slots 路并发（默认 1），其余连接
                    // 让给画面；播放任务下完（读本地缓存）或停播后自动恢复全速。
                    // 播放任务自己的 job 不受影响（它下载的就是用户正在看的画面）。
                    let throttled = prefetch
                        && match this.playback_network_state().await {
                            Some((playing, needs_net)) => {
                                prefetch_gives_way(&task_id, &playing, needs_net)
                            }
                            None => false,
                        };
                    enum Pick {
                        /// IDM 认领块（HLS / MP4 共用）：逐片下载 [next, stop_at)
                        Claim(Arc<Claim>),
                        /// 窗口未开 / 在途已满：稍后重试
                        Wait,
                        /// 全部完成
                        Done,
                    }
                    // 取下一个最高优先级区间（播放头锚点实时读取，seek 即时生效）
                    let pick = {
                        let anchor = this.playheads.lock().await.get(&task_id).copied();
                        let mode = mode_for_job(this.cache_mode_of(&task_id).await);
                        // P61-D：起播/seek 使播放头大幅跳变时递增代际，旧认领块会在处理循环里归还未下完片
                        let (anchor, gen) = {
                            let mut st = sched
                                .anchor_state
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            sync_anchor_state(&mut st, anchor, mode)
                        };
                        // P59 有效并发 = 自适应上限（按分片成败收放），让路时再压到槽位
                        let slots = this
                            .prefetch_slots
                            .load(Ordering::Relaxed)
                            .clamp(1, PREFETCH_SLOTS_MAX);
                        let limit = if throttled {
                            adaptive.limit().min(slots)
                        } else {
                            adaptive.limit()
                        };
                        let mut todo = sched.todo.lock().unwrap_or_else(|p| p.into_inner());
                        let mut inflight = sched.inflight.lock().unwrap_or_else(|p| p.into_inner());
                        // 与 todo/inflight 同序持有 claims 锁：保证「空闲槽位数」与认领/窃取
                        // 原子衔接，避免多个 worker 同时看到 claims.len()=0 而切分失衡。
                        let mut claims = sched.claims.lock().unwrap_or_else(|p| p.into_inner());
                        let claims_len = claims.len();
                        // P59 IDM 动态分段：空闲 worker 按空闲槽位均分最大剩余连续 run，
                        // 逐片走既有换源/重试管线；todo 无可认领时窃取最大在途块的剩余段。
                        let drained = todo.is_empty() && inflight.is_empty();
                        let at_cap = !drained && claims_len >= limit;
                        if at_cap {
                            Pick::Wait
                        } else if let Some((a, b)) = claim_range(&todo, anchor, mode, live, extra_from) {
                            let slots_left = limit.saturating_sub(claims_len).max(1);
                            let mid = claim_split_mid(a, b, anchor, mode, slots_left);
                            for s in a..mid {
                                todo.remove(&s);
                                inflight.insert(s);
                            }
                            let c = Claim::new(a, mid, gen);
                            claims.push(c.clone());
                            Pick::Claim(c)
                        } else if drained {
                            Pick::Done
                        } else if todo.is_empty() {
                            match try_steal_claim(&claims, IDM_STEAL_MIN, gen) {
                                Some(c) => Pick::Claim(c),
                                None => Pick::Wait,
                            }
                        } else {
                            Pick::Wait
                        }
                    };
                    match pick {
                        Pick::Claim(c) => {
                            // 逐片处理认领块：窗口随播放头实时校验，出窗剩余片归还 todo
                            loop {
                                let Some(seq) = c.take_next() else { break };
                                if !stop.running() { break; }
                                let (anchor, mode, gen) = {
                                    let a = this.playheads.lock().await.get(&task_id).copied();
                                    let m = mode_for_job(this.cache_mode_of(&task_id).await);
                                    let mut st = sched
                                        .anchor_state
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner());
                                    let (a, g) = sync_anchor_state(&mut st, a, m);
                                    (a, m, g)
                                };
                                let stale = mode == CacheMode::Precache
                                    && anchor.is_some()
                                    && c.gen != gen;
                                // P70：附加轨（DASH 音频）不受主轨播放头窗口限制，随窗口外低优落盘
                                let extra_in_window = extra_from.is_some_and(|from| seq >= from);
                                if stale || (!extra_in_window && !in_schedule_window(seq, anchor, mode, live)) {
                                    // 出窗 / 播放头跳变：本块剩余片（含当前）归还 todo，随锚点重排再认领
                                    requeue(seq, c.stop_at.load(Ordering::Relaxed));
                                    break;
                                }
                                if let Some(seg) = segs_map.get(&seq) {
                                    // P68：seek 抢占 —— 播放头大幅跳变时取消远离新播放头的在途回源
                                    let _ = *seek_rx.borrow_and_update();
                                    let outcome = {
                                        let fut = this.fetch_segment_shared(
                                            &task_id,
                                            seg,
                                            "eng",
                                            mp_for_fetch.clone(),
                                            3000,
                                        );
                                        tokio::pin!(fut);
                                        loop {
                                            tokio::select! {
                                                biased;
                                                _ = stop.cancelled() => break WorkerFetch::Stopped,
                                                res = &mut fut => break WorkerFetch::Done(res),
                                                _ = seek_rx.changed() => {
                                                    let _ = seek_rx.borrow_and_update();
                                                    let a = this
                                                        .playheads
                                                        .lock()
                                                        .await
                                                        .get(&task_id)
                                                        .copied();
                                                    let m = mode_for_job(this.cache_mode_of(&task_id).await);
                                                    if in_seek_keep_window(seq, a, m, live) {
                                                        continue;
                                                    }
                                                    break WorkerFetch::Preempted;
                                                }
                                            }
                                        }
                                    };
                                    match outcome {
                                        WorkerFetch::Done(Ok(bytes)) => {
                                            bytes_delta.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                                            adaptive.on_success();
                                        }
                                        WorkerFetch::Done(Err(e)) => {
                                            adaptive.on_failure();
                                            this.log("warn", format!("分片 {seq} 失败：{e}")).await;
                                        }
                                        WorkerFetch::Preempted => {
                                            this.bump_pstat(&task_id, |s| s.seek_preempts += 1);
                                            this.push_proxy_stats_throttled(&task_id);
                                            requeue(seq, c.stop_at.load(Ordering::Relaxed));
                                            break;
                                        }
                                        WorkerFetch::Stopped => break,
                                    }
                                }
                                sched
                                    .inflight
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&seq);
                            }
                            sched
                                .claims
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .retain(|x| !Arc::ptr_eq(x, &c));
                        }
                        Pick::Wait => {
                            tokio::select! {
                                _ = stop.cancelled() => break,
                                _ = seek_rx.changed() => { let _ = seek_rx.borrow_and_update(); }
                                _ = tokio::time::sleep(Duration::from_millis(WINDOW_WAIT_MS)) => {}
                            }
                        }
                        Pick::Done => break,
                    }
                }
            }));
        }

        // 心跳：进度 + 源健康度 + proxy 统计（节流广播）
        let ticker = {
            let this = self.clone();
            let task_id = task_id.clone();
            let bytes_delta = bytes_delta.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                let mut last_bytes: u64 = 0;
                loop {
                    tokio::time::sleep(Duration::from_millis(PROGRESS_TICK_MS)).await;
                    if !stop.running() {
                        break;
                    }
                    let cur = bytes_delta.load(Ordering::Relaxed);
                    let speed = (cur.saturating_sub(last_bytes)) * 1000 / PROGRESS_TICK_MS;
                    last_bytes = cur;
                    this.emit_task(&task_id, Some(TaskStatus::Downloading), Some(speed), Some(&stop))
                        .await;
                    this.push_source_stats(&task_id).await;
                    this.push_proxy_stats(&task_id);
                }
            })
        };
        for w in workers {
            let _ = w.await;
        }
        drop(mp_pool);
        ticker.abort();
        self.finish_job(&task_id, job_start, stop.clone()).await;
    }

    /// Record the result and release the download slot after every worker exits.
    async fn finish_job(&self, task_id: &str, job_start: Instant, stop: Arc<DownloadJob>) {
        if !self.job_stops.lock().await.get(task_id).is_some_and(|active| Arc::ptr_eq(active, &stop)) {
            return;
        }
        let (done, total, bytes) = self.store.progress(task_id);
        let failed = self.store.count_failed(task_id);
        let all_done = total > 0 && done == total;
        let status = if !all_done && failed > 0 && done == 0 {
            TaskStatus::Failed
        } else {
            TaskStatus::Ready
        };
        if all_done {
            self.store.mark_cache_finished(task_id, now_ms() as i64);
        }
        let secs = job_start.elapsed().as_secs_f64().max(0.001);
        self.log(
            "info",
            format!(
                "下载结束：{done}/{total} 分片 / {:.2} MB / 平均 {:.2} MB/s / 失败 {failed}",
                bytes as f64 / 1048576.0,
                bytes as f64 / 1048576.0 / secs
            ),
        )
        .await;
        self.emit_task(task_id, Some(status), None, Some(&stop)).await;
        if failed > 0 && !all_done && stop.running()
            && self.prefetch_inflight.lock().await.contains(task_id) {
            if let Some((series_id, index)) = self.store.series_episode_of(task_id) {
                if let Some(task) = self.store.task_brief(task_id) {
                    self.note_prefetch_error(&series_id, index, &task.url, "仍有分片下载失败").await;
                }
            }
        }
        self.prefetch_inflight.lock().await.remove(task_id);
        self.job_stops
            .lock()
            .await
            .retain(|_, f| !Arc::ptr_eq(f, &stop));
    }

    // ---------- P6 合并导出（DESIGN §4.6：任务完成可选合并导出） ----------

    /// 导出格式：TS 嗅探首片 0x47 同步字节；MP4/fMP4 → mp4
    async fn export_ext(&self, task_id: &str, protocol: Protocol) -> Result<String, String> {
        match protocol {
            Protocol::Mp4 => Ok("mp4".into()),
            Protocol::Dash | Protocol::Unknown => Err("该协议合并导出暂不支持".into()),
            Protocol::Hls => {
                let mut done: Vec<u64> = self
                    .store
                    .done_seqs(task_id)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                done.sort();
                let Some(&first) = done.first() else {
                    return Err("暂无可导出的缓存分片".into());
                };
                // 引擎落盘前已做 AES-128 解密（明文媒体），TS 包首字节恒 0x47；
                // fMP4 fragment 以 styp/moof/ftyp box 开头（'s'/'m'/'f'）
                let is_ts = std::fs::File::open(self.store.segment_path(task_id, first))
                    .and_then(|mut f| {
                        use std::io::Read;
                        let mut b = [0u8; 1];
                        f.read_exact(&mut b)?;
                        Ok(b[0] == 0x47)
                    })
                    .unwrap_or(false);
                Ok(if is_ts { "ts" } else { "mp4" }.into())
            }
        }
    }

    /// 导出探测：格式扩展名 + 缓存完成度（桌面端据此弹保存对话框）
    pub async fn export_info(&self, task_id: &str) -> Result<ExportInfo, String> {
        let protocol = self
            .tasks
            .lock()
            .await
            .get(task_id)
            .map(|t| t.protocol)
            .ok_or("任务不存在")?;
        let (done, total, _) = self.store.progress(task_id);
        if done == 0 {
            return Err("暂无可导出的缓存分片".into());
        }
        let ext = self.export_ext(task_id, protocol).await?;
        Ok(ExportInfo { ext, done, total })
    }

    /// 合并导出：分片二进制 concat（纯 Rust，无外部依赖）。
    /// · MP4 直链：块按 seq 拼回原始 .mp4；
    /// · HLS/TS：分片按 seq 拼接为 .ts；
    /// · HLS/fMP4：EXT-X-MAP init 段前置（导出时重新拉取），再拼 .m4s → .mp4。
    /// 未完成缓存允许导出（按已缓存分片拼接，日志告警）。
    pub async fn export_task(&self, task_id: &str, out_path: &str) -> Result<ExportResult, String> {
        let task = self
            .tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or("任务不存在")?;
        let mut done: Vec<u64> = self
            .store
            .done_seqs(task_id)
            .unwrap_or_default()
            .into_iter()
            .collect();
        done.sort();
        if done.is_empty() {
            return Err("暂无可导出的缓存分片".into());
        }
        let ext = self.export_ext(task_id, task.protocol).await?;
        let (_, total, _) = self.store.progress(task_id);
        self.log(
            "info",
            format!(
                "开始合并导出：{}/{} 分片 → {}（.{}）",
                done.len(),
                total,
                out_path,
                ext
            ),
        )
        .await;

        use tokio::io::AsyncWriteExt;
        // .part 先写，完成后 rename（防半截文件冒充成品）
        let tmp = format!("{out_path}.part");
        let mut out = tokio::fs::File::create(&tmp)
            .await
            .map_err(|e| format!("创建输出文件失败: {e}"))?;
        let mut bytes: u64 = 0;

        // fMP4：init 段（EXT-X-MAP）前置
        if task.protocol == Protocol::Hls && ext == "mp4" {
            let ir = pf_parser::load(self.http(), &task.url).await.map_err(|e| {
                format!("拉取 playlist 失败（无法获取 fMP4 init 段）: {e}")
            })?;
            let map_uri = ir
                .map_uri
                .ok_or("playlist 无 EXT-X-MAP（非 fMP4，无法确定 init 段）")?;
            let init = fetch_range(self.http(), &map_uri, ir.map_range)
                .await.map_err(|error| format!("拉取 init 段失败: {error}"))?;
            out.write_all(&init)
                .await
                .map_err(|e| format!("写入 init 段失败: {e}"))?;
            bytes += init.len() as u64;
        }

        let mut segments: u64 = 0;
        for seq in &done {
            let p = self.store.segment_path(task_id, *seq);
            let data = tokio::fs::read(&p).await.map_err(|e| format!("读取分片 {seq} 失败: {e}"))?;
            out.write_all(&data)
                .await
                .map_err(|e| format!("写入分片 {seq} 失败: {e}"))?;
            bytes += data.len() as u64;
            segments += 1;
        }
        out.flush().await.map_err(|e| format!("刷盘失败: {e}"))?;
        drop(out);
        tokio::fs::rename(&tmp, out_path)
            .await
            .map_err(|e| format!("落定输出文件失败: {e}"))?;
        if (done.len() as u64) < total {
            self.log(
                "warn",
                format!("导出使用未完成缓存：{}/{} 分片，成品可能不完整", done.len(), total),
            )
            .await;
        }
        self.log(
            "info",
            format!("导出完成：{out_path}（{:.2} MB / {segments} 分片）", bytes as f64 / 1048576.0),
        )
        .await;
        Ok(ExportResult {
            path: out_path.into(),
            bytes,
            segments,
        })
    }

    // ---------- P2.5 三档模式运行时（DESIGN §4.6） ----------

    /// 启动下载 job（登记停止标志；重复启动受在途标志保护）。
    /// 返回是否真的起了 job：已有在途 job 时去重早退返回 false，
    /// 调用方（activate/resume）据此不改写状态为「下载中」。
    async fn spawn_download_job(self: &Arc<Self>, task_id: String) -> bool {
        let stop = Arc::new(DownloadJob::new());
        {
            let mut tasks = self.tasks.lock().await;
            let Some(task) = tasks.get_mut(&task_id) else { return false };
            if task.status == TaskStatus::Paused || task.cache_mode == CacheMode::Online { return false; }
            let mut stops = self.job_stops.lock().await;
            if stops.contains_key(&task_id) { return false; }
            stops.insert(task_id.clone(), stop.clone());
            task.status = TaskStatus::Downloading;
            self.store.set_task_status(&task_id, TaskStatus::Downloading.as_str());
        }
        self.emit(&task_id, TaskStatus::Downloading, None).await;
        let this = self.clone();
        tokio::spawn(async move {
            this.download_job(task_id, stop.clone()).await;
            stop.0.send_replace(DownloadState::Finished);
        });
        true
    }

    async fn stop_download_job(&self, task_id: &str) -> Option<Arc<DownloadJob>> {
        let job = self.job_stops.lock().await.get(task_id).cloned()?;
        job.stop();
        Some(job)
    }

    async fn stop_download_jobs(&self, task_ids: &[String]) {
        let mut jobs = Vec::new();
        for id in task_ids {
            if let Some(job) = self.stop_download_job(id).await {
                jobs.push(job);
            }
        }
        for job in jobs {
            job.finished().await;
        }
    }

    /// 任务当前缓存模式（内存为准，pf-proxy 在线判断用）
    pub async fn cache_mode_of(&self, task_id: &str) -> CacheMode {
        self.tasks
            .lock()
            .await
            .get(task_id)
            .map(|t| t.cache_mode)
            .unwrap_or_default()
    }

    /// 清空任务已落盘缓存（segments 行 + 文件；模式切到 online 时调用），返回释放字节数
    fn purge_task_cache(&self, task_id: &str) -> u64 {
        let (_done, _total, bytes) = self.store.progress(task_id);
        let dir = self.store.cache_dir().join(task_id);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        self.store.clear_segments(task_id);
        bytes
    }

    /// 切换缓存模式（RPC task.set_cache_mode）：
    /// → online：停预取 + 清缓存（不占磁盘语义）；→ stream/precache：恢复调度。
    ///
    /// P40：**状态必须跟着真实调度走**。早前这里无条件 `emit(Downloading)`，
    /// 于是一个暂停中的任务被改档位后，库里/界面上写着「下载中」，而实际上
    /// 没有任何 job 在跑 —— 用户看到进度条不动，还以为是源站慢。
    pub async fn set_cache_mode(self: &Arc<Self>, task_id: &str, mode: CacheMode) -> Result<Task, String> {
        let old = {
            let mut tasks = self.tasks.lock().await;
            let t = tasks.get_mut(task_id).ok_or("任务不存在")?;
            let old = t.cache_mode;
            t.cache_mode = mode;
            old
        };
        self.store.set_cache_mode(task_id, mode.as_str())?;
        // 暂停是用户的明确意图（或 P40 的下载槽让位），改档位不该把它悄悄激活
        let paused = self
            .tasks
            .lock()
            .await
            .get(task_id)
            .map(|t| t.status == TaskStatus::Paused)
            .unwrap_or(false);

        let next = if mode == CacheMode::Online {
            if old != CacheMode::Online {
                if let Some(job) = self.stop_download_job(task_id).await {
                    job.finished().await;
                }
                let freed = self.purge_task_cache(task_id);
                self.log(
                    "info",
                    format!("任务 {task_id} 转 online：预取停止，释放缓存 {:.2} MB", freed as f64 / 1048576.0),
                )
                .await;
            }
            // online 不下载，终态就是 ready
            TaskStatus::Ready
        } else if paused {
            self.log("info", format!("任务 {task_id} → {}：保持暂停，需手动启动", mode.as_str())).await;
            TaskStatus::Paused
        } else {
            if old == CacheMode::Online || !self.job_running(task_id).await {
                self.activate_task(task_id).await?;
            }
            self.tasks.lock().await.get(task_id).ok_or("任务不存在")?.status
        };
        self.emit(task_id, next, None).await;
        self.tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| "任务不存在".to_string())
    }

    /// 某任务是否仍在下载
    async fn job_running(&self, task_id: &str) -> bool {
        let stops = self.job_stops.lock().await;
        stops
            .get(task_id)
            .is_some_and(|job| job.running())
    }

    /// 暂停任务下载（P5 RPC task.pause）：协同停 job + 状态 paused。
    /// 播放不受影响（proxy 未命中仍实时回源）；重启后保持暂停（unfinished_tasks 不含 paused）。
    pub async fn pause_task(self: &Arc<Self>, task_id: &str, automatic: bool) -> Result<Task, String> {
        let stopping = {
            let mut tasks = self.tasks.lock().await;
            let task = tasks.get_mut(task_id).ok_or("任务不存在")?;
            if automatic && task.status == TaskStatus::Paused {
                return Ok(task.clone());
            }
            task.status = TaskStatus::Paused;
            self.store.set_task_status(task_id, TaskStatus::Paused.as_str());
            self.store.set_prefetch_managed(task_id, automatic);
            self.stop_download_job(task_id).await
        };
        self.log("info", format!("任务 {task_id} 已暂停下载")).await;
        if let Some(job) = stopping {
            job.finished().await;
        }
        self.emit_task(task_id, None, None, None).await;
        self.tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| "任务不存在".to_string())
    }

    /// 恢复任务下载（P5 RPC task.resume）：复用剧集队列激活管线——
    /// media 在内存直接起 job（会话内暂停）；缺失则重新解析（core 重启后恢复）。
    pub async fn resume_task(self: &Arc<Self>, task_id: &str) -> Result<Task, String> {
        let stopping = self.job_stops.lock().await.get(task_id)
            .filter(|job| !job.running()).cloned();
        if let Some(job) = stopping {
            job.finished().await;
        }
        {
            let mut tasks = self.tasks.lock().await;
            let t = tasks.get_mut(task_id).ok_or("任务不存在")?;
            if t.cache_mode == CacheMode::Online {
                return Err("online 模式无预取可恢复".into());
            }
            self.store.set_prefetch_managed(task_id, false);
            if t.status == TaskStatus::Paused {
                t.status = TaskStatus::Pending;
                self.store.set_task_status(task_id, TaskStatus::Pending.as_str());
            }
        }
        if self.activate_task(task_id).await? {
            self.log("info", format!("任务 {task_id} 已恢复下载")).await;
        }
        self.tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| "任务不存在".to_string())
    }

    /// 删除任务（P5 RPC task.delete）：停 job → 清缓存（文件+分片索引）→
    /// 级联删库行（tasks/sources/segments）→ 移除全部内存态，返回释放字节。
    pub async fn delete_task(self: &Arc<Self>, task_id: &str) -> Result<u64, String> {
        let one = task_id.to_string();
        let url_before = self.tasks.lock().await.get(task_id).map(|t| t.url.clone());
        let (deleted, freed, failed) = self.delete_tasks(std::slice::from_ref(&one)).await;
        if deleted == 0 {
            return Err(failed
                .into_iter()
                .next()
                .map(|(_, e)| e)
                .unwrap_or_else(|| "任务不存在".into()));
        }
        if let (Some(url), Some(peer)) = (
            url_before,
            self.peer.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        ) {
            peer.close_task(&url);
        }
        Ok(freed)
    }

    /// P35 批量删除（媒体库 / 任务页的「清理」）：
    /// 先统一停 job → **只为确实在跑的任务等一次** worker 收尾 → 逐个清缓存 + 级联删库行。
    ///
    /// 不能直接循环调 `delete_task`：它每个都 `sleep(400ms)`，删 50 个要 20 秒，
    /// 期间界面只能一条条消失。这里把收尾等待折叠成一次，整体降到 ~0.4s。
    ///
    /// 返回 `(删除数, 释放字节, 失败项)`；不存在的 id 进失败项而不是整体报错，
    /// 因为清理场景里「列表快照过期」是常态，不该让其余任务陪葬。
    pub async fn delete_tasks(
        self: &Arc<Self>,
        ids: &[String],
    ) -> (usize, u64, Vec<(String, String)>) {
        let (targets, failed) = self.cleanup_targets(ids).await;
        if targets.is_empty() {
            return (0, 0, failed);
        }
        self.stop_download_jobs(&targets).await;
        let mut freed_total = 0u64;
        for id in &targets {
            freed_total += self.purge_task_cache(id);
            self.store.delete_task_cascade(id);
            self.forget_task(id).await;
        }
        let _ = self.events.send(EngineEvent::TasksRemoved { task_ids: targets.clone() });
        self.log(
            "info",
            format!(
                "清理 {} 个任务（释放 {:.2} MB）",
                targets.len(),
                freed_total as f64 / 1048576.0
            ),
        )
        .await;
        (targets.len(), freed_total, failed)
    }

    /// 批量清缓存（保留任务记录）：与 `delete_tasks` 同一套收尾折叠策略，
    /// 清完把状态打回 ready（缓存没了就不再是「已下完」）。
    pub async fn purge_tasks(&self, ids: &[String]) -> (usize, u64, Vec<(String, String)>) {
        let (targets, failed) = self.cleanup_targets(ids).await;
        if targets.is_empty() {
            return (0, 0, failed);
        }
        self.stop_download_jobs(&targets).await;
        let mut freed_total = 0u64;
        for id in &targets {
            freed_total += self.purge_task_cache(id);
            self.store.set_task_status(id, TaskStatus::Ready.as_str());
            self.emit(id, TaskStatus::Ready, None).await;
        }
        self.log(
            "info",
            format!(
                "清理 {} 个任务的缓存（释放 {:.2} MB）",
                targets.len(),
                freed_total as f64 / 1048576.0
            ),
        )
        .await;
        (targets.len(), freed_total, failed)
    }

    /// 清理前对任务去重，并报告已不存在的任务。
    /// 单独抽出来是因为删除与清缓存两条路径的判定完全相同，避免两处漂移。
    async fn cleanup_targets(
        &self,
        ids: &[String],
    ) -> (Vec<String>, Vec<(String, String)>) {
        let tasks = self.tasks.lock().await;
        let mut targets = Vec::with_capacity(ids.len());
        let mut failed = Vec::new();
        let mut seen = HashSet::new();
        for id in ids.iter().filter(|id| seen.insert(*id)) {
            if tasks.contains_key(id) {
                targets.push(id.clone());
            } else {
                failed.push((id.clone(), "任务不存在".to_string()));
            }
        }
        (targets, failed)
    }

    /// 移除任务在内存里的全部痕迹（表、媒体信息、健康度、播放头、job 停止位、活跃时间）
    async fn forget_task(&self, task_id: &str) {
        self.tasks.lock().await.remove(task_id);
        self.media.lock().await.remove(task_id);
        self.healths.lock().await.remove(task_id);
        self.playheads.lock().await.remove(task_id);
        self.seek_txs.lock().await.remove(task_id);
        self.flights
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(tid, _), _| tid != task_id);
        self.moov_prefetch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(task_id);
        self.segment_locks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(tid, _), _| tid != task_id);
        self.job_stops.lock().await.remove(task_id);
        self.prefetch_inflight.lock().await.remove(task_id);
        self.probe_errors.lock().await.remove(task_id);
        self.pstats.lock().unwrap_or_else(|p| p.into_inner()).remove(task_id);
        self.last_touch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(task_id);
    }

    /// 清理器主循环（pf-core 启动）：启动清扫 + 每 60s 一轮
    pub async fn cleanup_loop(self: Arc<Self>) {
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            self.run_cleanup_once().await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }

    /// series 预缓存队列循环（P3，pf-core 启动）：每 5s 推进一轮
    pub async fn series_queue_loop(self: Arc<Self>) {
        tokio::time::sleep(Duration::from_secs(10)).await; // 等启动恢复就绪
        loop {
            self.series_queue_tick().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    /// 单轮调度（每 5s）：
    /// 1. **P46 窗口**：当前集之后按策略（3 集 / 全部 / 自定义）串行推进；
    /// 2. **P3 顺延**：仅当预缓存关闭（off）时保留旧行为 —— 当前集 ≥95% 才激活下一集。
    ///
    /// 「当前集」= 最近 2min 有播放头活动的任务；没有活跃播放直接返回（不做无人观看的预取）。
    pub async fn series_queue_tick(self: &Arc<Self>) {
        let selected = self.playback.lock().await.task_id.clone();
        let cur_id = if let Some(id) = selected {
            (!id.is_empty()).then_some(id)
        } else {
            let ph = self.playheads.lock().await;
            let lt = self.last_touch.lock().unwrap_or_else(|p| p.into_inner());
            lt.iter()
                .filter(|(id, t)| t.elapsed() < Duration::from_secs(120) && ph.contains_key(*id))
                .max_by_key(|(_, t)| *t)
                .map(|(id, _)| id.clone())
        };
        let Some(cur_id) = cur_id else { return };
        let Some((series_id, cur_idx)) = self.store.series_episode_of(&cur_id) else {
            return;
        };
        self.dispatch_window(&series_id, cur_idx).await;
        if self.prefetch_matches_playback(&series_id, cur_idx).await && self.prefetch_config().mode == series::PrefetchMode::Off {
            self.activate_next_after_finish(&series_id, &cur_id).await;
        }
    }

    /// P3 旧行为（关闭预缓存时兜底）：当前集完结 → 激活下一集
    async fn activate_next_after_finish(self: &Arc<Self>, series_id: &str, cur_id: &str) {
        let eps = self.store.series_episodes(series_id);
        let snaps: Vec<series::EpisodeSnap> = eps
            .iter()
            .map(|(id, _idx, mode, status, live)| {
                let (done, total, _) = self.store.progress(id);
                series::EpisodeSnap {
                    task_id: id.clone(),
                    episode_index: *_idx,
                    live: *live,
                    online: CacheMode::from_str(mode) == Some(CacheMode::Online),
                    done: status == "ready" || (total > 0 && done as f64 / total as f64 >= 0.95),
                }
            })
            .collect();
        let Some(next) = series::pick_next_episode(&snaps, cur_id) else {
            return;
        };
        match self.activate_task(&next).await {
            Ok(true) => {
                self.prefetch_inflight.lock().await.insert(next.clone());
                let idx = eps.iter().find(|(id, ..)| *id == next).map(|(_, i, ..)| *i);
                self.log(
                    "info",
                    format!(
                        "剧集顺延：当前集 ≥95%，激活下一集 {next}（第 {} 集）",
                        idx.unwrap_or(-1) + 1
                    ),
                )
                .await;
            }
            Ok(false) => {}
            Err(e) => {
                self.log("warn", format!("剧集顺延激活失败 {next}: {e}")).await;
            }
        }
    }

    /// 激活任务（剧集队列/手动恢复用）：非 online、未在途 → 走解析/续传管线。
    /// 返回 false = 无需激活（已在途/online/不存在）。
    pub async fn activate_task(self: &Arc<Self>, task_id: &str) -> Result<bool, String> {
        let (url, mode) = {
            let tasks = self.tasks.lock().await;
            let t = tasks.get(task_id).ok_or("任务不存在")?;
            if t.status == TaskStatus::Paused { return Ok(false); }
            (t.url.clone(), t.cache_mode)
        };
        if mode == CacheMode::Online {
            return Ok(false);
        }
        // media 已在内存（会话内暂停/恢复）：跳过重新解析直接起 job。
        // F3：job 已在途时 spawn 去重早退返回 false → 上层按「无需激活」处理，
        // 不改写状态（否则 resume 假成功，界面「下载中」却永无下载）。
        let has_media = {
            let media = self.media.lock().await;
            if let Some(sources) = media.get(task_id) {
                if self.store.progress(task_id).1 == 0 {
                    for track in &sources.primary.tracks {
                        self.store.upsert_segments(task_id, &track.segments)?;
                    }
                }
                true
            } else {
                false
            }
        };
        if has_media {
            let started = self.spawn_download_job(task_id.to_string()).await;
            return Ok(started);
        }
        {
            let stops = self.job_stops.lock().await;
            if let Some(f) = stops.get(task_id) {
                if f.running() {
                    return Ok(false); // 已在途
                }
            }
        }
        let mirrors = self.store.sources_of(task_id);
        self.probe_and_start(task_id.to_string(), std::iter::once(url).chain(mirrors).collect())
            .await?;
        Ok(self.job_running(task_id).await)
    }

    async fn prefetch_matches_playback(&self, series_id: &str, episode_index: i64) -> bool {
        let playback = self.playback.lock().await;
        playback.task_id.as_deref().is_none_or(|id| {
            playback.started && self.store.series_episode_of(id)
                .is_some_and(|(series, index)| series == series_id && index == episode_index)
        })
    }

    /// 当前播放任务及它是否仍需出网带宽（预取让路的判据）：
    /// · None = 桌面端已停播（selection 为空）；
    /// · Some((id, true)) = 播放任务还在下载或 online 回源，带宽要留给它；
    /// · Some((id, false)) = 播放任务已下完，读的是本地缓存，带宽可全给预取。
    async fn playback_network_state(&self) -> Option<(String, bool)> {
        let id = {
            let playback = self.playback.lock().await;
            playback.task_id.as_deref().filter(|id| !id.is_empty())?.to_string()
        };
        let needs = self.cache_mode_of(&id).await == CacheMode::Online || self.job_running(&id).await;
        Some((id, needs))
    }

    pub async fn set_playback_task(self: &Arc<Self>, task_id: &str) {
        let _schedule = self.prefetch_schedule.lock().await;
        let prior = {
            let mut playback = self.playback.lock().await;
            if playback.task_id.as_deref() == Some(task_id) { return; }
            playback.started = false;
            playback.resume_prefetch = false;
            playback.task_id.replace(task_id.to_string())
        };
        if !task_id.is_empty() {
            self.store.touch_played(task_id, now_ms() as i64);
        }
        self.drop_out_of_window(&[], &[]).await;
        if let Some(id) = prior.filter(|id| !id.is_empty()) {
            let downloading = self.tasks.lock().await.get(&id).is_some_and(|task| matches!(task.status,
                TaskStatus::Pending | TaskStatus::Probing | TaskStatus::Downloading));
            if downloading { let _ = self.pause_task(&id, true).await; }
        }
    }

    pub async fn record_playback_started(self: &Arc<Self>, task_id: &str) {
        {
            let _schedule = self.prefetch_schedule.lock().await;
            let mut playback = self.playback.lock().await;
            if playback.task_id.as_deref() != Some(task_id) { return; }
            playback.started = true;
            playback.resume_prefetch = true;
        }
        // If the series arrives later, series.attach will consume the pending request.
        if let Some((series_id, index)) = self.store.series_episode_of(task_id) {
            self.dispatch_window(&series_id, index).await;
        }
    }

    /// 单轮清理：播完 TTL / 未播完 LRU / 容量 LRU / 孤儿分片（cleanup::sweep）
    pub async fn run_cleanup_once(&self) -> cleanup::CleanupReport {
        // 保护集：在途下载任务 + 最近有播放头活动的任务（正在播放）
        let mut protected: HashSet<String> = self
            .job_stops
            .lock()
            .await
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        {
            let last_touch = self.last_touch.lock().unwrap_or_else(|p| p.into_inner());
            let window = Duration::from_millis(PLAYING_WINDOW_MS as u64);
            protected.extend(last_touch.iter().filter(|(_, at)| at.elapsed() < window).map(|(id, _)| id.clone()));
        }
        {
            // F2：正在起播解析中的任务（probing 去重集）同样不许被清理，
            // 否则复用任务在探测窗口内会被 stale sweep 连根删掉。
            let probing = self.probing.lock().unwrap_or_else(|p| p.into_inner());
            for id in probing.iter() {
                protected.insert(id.clone());
            }
        }
        let playback = self.playback.lock().await;
        if let Some(active) = playback.task_id.as_ref() {
            protected.insert(active.clone());
        }
        let policy = self.cache_policy();
        let report = cleanup::sweep(
            &self.store,
            self.store.cache_dir(),
            &cleanup::CleanupConfig {
                retain_days: policy.retain_days,
                unfinished_days: policy.unfinished_days,
                capacity_bytes: (policy.capacity_gb * 1073741824.0) as u64,
                playing_window_ms: PLAYING_WINDOW_MS,
            },
            &protected,
            now_ms() as i64,
        );
        drop(playback);
        if report.deleted_tasks > 0 || report.orphan_files > 0 {
            self.log(
                "info",
                format!(
                    "缓存清理：删任务 {}（{} 分片 / {:.1} MB）· 孤儿 {} 个（{:.1} MB）",
                    report.deleted_tasks,
                    report.deleted_segments,
                    report.freed_bytes as f64 / 1048576.0,
                    report.orphan_files,
                    report.orphan_bytes as f64 / 1048576.0
                ),
            )
            .await;
        }
        // 内存同步：被清理任务移出任务表，并摘除 media/健康度/job_stops 等
        // 全部内存痕迹（F2：只删 tasks 会遗留 media/healths/job_stops/last_touch，
        // 在跑 job 还会复活 DB 行）。forget_task 自身会锁 tasks，
        // 必须等 tasks 锁 drop 之后再逐个调用，避免自锁。
        if !report.removed_ids.is_empty() {
            let removed = report.removed_ids.clone();
            {
                let mut tasks = self.tasks.lock().await;
                for id in &removed {
                    tasks.remove(id);
                }
            }
            for id in &removed {
                self.forget_task(id).await;
            }
            let _ = self.events.send(EngineEvent::TasksRemoved { task_ids: removed });
        }
        report
    }

    /// P68：统一分片回源入口（下载 worker 与 proxy 共用）：
    /// 已落盘直接命中；否则同 (task, seq) 单飞共享一次在途回源，
    /// 非 online 档位由单飞任务统一落盘，等待方全部断开时取消回源。
    async fn fetch_segment_shared(
        self: &Arc<Self>,
        task_id: &str,
        seg: &Segment,
        tag: &str,
        mp_pool: Option<Arc<WorkerPool>>,
        peer_wait_ms: u64,
    ) -> Result<Vec<u8>, String> {
        if let Some(bytes) = self.read_segment(task_id, seg.seq) {
            return Ok(bytes);
        }
        // P68：非 online 档位持有分片锁完成整次回源 —— 与 /file 流式回源互斥：
        // 流式在写同一分片时先等流结束；整片回源在途时流式请求等落盘后直接命中，
        // 避免同一块被源站重复拉取、避免双写最终分片文件。
        let online = self.cache_mode_of(task_id).await == CacheMode::Online;
        let stream_lock = if online {
            None
        } else {
            Some(self.segment_lock(&(task_id.to_string(), seg.seq)))
        };
        let _seg_guard = match &stream_lock {
            Some(lock) => Some(lock.clone().lock_owned().await),
            None => None,
        };
        if let Some(bytes) = self.read_segment(task_id, seg.seq) {
            return Ok(bytes);
        }
        let key = (task_id.to_string(), seg.seq);
        let (flight, leader) = {
            let mut map = self.flights.lock().unwrap_or_else(|p| p.into_inner());
            match map.get(&key) {
                Some(f) => (f.clone(), false),
                None => {
                    let f = Arc::new(FetchFlight::new());
                    map.insert(key.clone(), f.clone());
                    (f, true)
                }
            }
        };
        if !leader {
            // P68：命中已有单飞回源（没有重复向源站拉同一分片）
            self.bump_pstat(task_id, |s| s.single_flight_hits += 1);
        }
        flight.waiters.fetch_add(1, Ordering::AcqRel);
        let _guard = FlightWaitGuard {
            flight: flight.clone(),
            flights: &self.flights,
            key: key.clone(),
        };
        if leader {
            let this = self.clone();
            let tid = task_id.to_string();
            let seg = seg.clone();
            let tag = tag.to_string();
            let f = flight.clone();
            let key2 = key.clone();
            let handle = tokio::spawn(async move {
                let res = this
                    .fetch_segment_origin(&tid, &seg, mp_pool.as_deref(), peer_wait_ms)
                    .await;
                let result = match res {
                    Ok(bytes) => {
                        if this.cache_mode_of(&tid).await != CacheMode::Online {
                            if let Err(e) = this.store_segment(&tid, seg.seq, &bytes, &tag) {
                                eprintln!("[pf-engine] 分片落盘失败 seq={}: {e}", seg.seq);
                            }
                        }
                        Ok(bytes)
                    }
                    Err(e) => Err(e),
                };
                f.complete(result);
                let mut map = this.flights.lock().unwrap_or_else(|p| p.into_inner());
                if map.get(&key2).is_some_and(|x| Arc::ptr_eq(x, &f)) {
                    map.remove(&key2);
                }
            });
            *flight.abort.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle.abort_handle());
        }
        let mut done_rx = flight.done.subscribe();
        loop {
            if let Some(res) = flight.result() {
                return res;
            }
            if done_rx.changed().await.is_err() {
                return flight.result().unwrap_or_else(|| Err("回源被取消".into()));
            }
        }
    }

    /// 单分片回源核心（P2 逐片换源）：健康度择优 → 失败同源重试 → 换次优源；
    /// 成功后 AES-128 解密返回明文（落盘由调用方统一处理）。
    /// P67：MP4 任务传入多进程池时，Range 拉取交给子进程写临时文件，主进程校验并读回。
    async fn fetch_segment_origin(
        &self,
        task_id: &str,
        seg: &Segment,
        mp_pool: Option<&WorkerPool>,
        peer_wait_ms: u64,
    ) -> Result<Vec<u8>, String> {
        let mut exclude: Vec<usize> = Vec::new();
        let mut same_tried = 0usize;
        let mut last_idx = usize::MAX;
        let mut last_err = String::from("无可用源");
        let mut tries = 0i64;
        let mut round = 1usize;
        // P4 P2SP：MP4 多镜像（字节一致已预检）纯 seq 轮转分摊带宽
        let spread = self
            .tasks
            .lock()
            .await
            .get(task_id)
            .map(|t| t.protocol == pf_parser::Protocol::Mp4)
            .unwrap_or(false);
        // 多进程只接管 MP4 的明文 Range 分片；HLS/AES 与子进程失效时自动回退进程内下载
        let mp_pool =
            mp_pool.filter(|p| spread && seg.key.is_none() && seg.byterange.is_some() && p.healthy());
        enum Fetched {
            Bytes(Vec<u8>),
            /// 子进程已写入临时分片：字节数 + 临时文件路径
            File(u64, PathBuf),
        }
        // P61：局域网 Peer 优先，命中即视为明文落盘，不走源站/二次解密
        if let Some(plain) = self.peer_fetch_segment(task_id, seg, peer_wait_ms).await {
            return Ok(plain);
        }
        loop {
            let idx = {
                let hs = self.healths.lock().await;
                health::pick_source(
                    hs.get(task_id).map(|v| v.as_slice()).unwrap_or(&[]),
                    &exclude,
                    Instant::now(),
                    seg.seq,
                    spread,
                )
            };
            let Some(idx) = idx else {
                // 一轮里所有源都被排除：源站或本地代理可能只是整体抖一下，
                // 解冻所有源、稍等再来一轮（不换源不换集也能自愈）；仍失败才放弃这一片
                if round < SOURCE_ROUNDS && tries < RETRY_PER_SEGMENT as i64 {
                    round += 1;
                    exclude.clear();
                    same_tried = 0;
                    last_idx = usize::MAX;
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    continue;
                }
                break;
            };
            if idx == last_idx {
                same_tried += 1;
            } else {
                same_tried = 0;
                last_idx = idx;
            }
            let uri = self.segment_uri_at(task_id, idx, seg.seq).await;
            let t0 = Instant::now();
            let res: Result<Fetched, String> = match uri {
                Some(u) => {
                    let worker = mp_pool.filter(|p| p.healthy());
                    match (worker, seg.byterange) {
                        (Some(pool), Some(range)) => {
                            let dir = self.store.cache_dir().join(task_id);
                            pool.fetch(&u, range, &dir, seg.seq)
                                .await
                                .map(|(bytes, part)| Fetched::File(bytes, part))
                        }
                        _ => fetch_range(self.http(), &u, seg.byterange)
                            .await
                            .map(Fetched::Bytes),
                    }
                }
                None => Err(format!("源{idx} 无 seq={} 分片（镜像不对齐）", seg.seq)),
            };
            match res {
                Ok(Fetched::File(bytes, part)) => {
                    let lat = t0.elapsed().as_secs_f64();
                    self.health_record(task_id, idx, true, lat, bytes).await;
                    let data = std::fs::read(&part);
                    let _ = std::fs::remove_file(&part);
                    match data {
                        Ok(data) if data.len() as u64 == bytes => return Ok(data),
                        Ok(data) => {
                            let msg = format!("源{idx} 分片长度不符: 期望 {bytes} 实际 {}", data.len());
                            self.store
                                .mark_segment(task_id, seg.seq, "failed", None, None, tries + 1);
                            return Err(msg);
                        }
                        Err(e) => {
                            self.store
                                .mark_segment(task_id, seg.seq, "failed", None, None, tries + 1);
                            return Err(format!("源{idx} 临时分片不可读: {e}"));
                        }
                    }
                }
                Ok(Fetched::Bytes(bytes)) => {
                    let lat = t0.elapsed().as_secs_f64();
                    self.health_record(task_id, idx, true, lat, bytes.len() as u64)
                        .await;
                    // AES-128 本地解密（非加密分片原样返回）
                    let plain = match self.decrypt_for(task_id, seg, &bytes).await {
                        Ok(p) => p,
                        Err(e) => {
                            self.store
                                .mark_segment(task_id, seg.seq, "failed", None, None, tries + 1);
                            return Err(format!("源{idx} 解密失败: {e}"));
                        }
                    };
                    return Ok(plain);
                }
                Err(e) => {
                    let lat = t0.elapsed().as_secs_f64();
                    self.health_record(task_id, idx, false, lat, 0).await;
                    last_err = format!("源{idx}: {e}");
                    if same_tried + 1 >= SAME_SOURCE_TRIES {
                        exclude.push(idx);
                    }
                }
            }
            tries += 1;
            if tries >= RETRY_PER_SEGMENT as i64 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(RETRY_BACKOFF_MS << tries.min(4))).await;
        }
        self.store
            .mark_segment(task_id, seg.seq, "failed", None, None, tries);
        Err(last_err)
    }

    /// proxy 未命中回源（P68）：走统一单飞管线（与下载 worker 共享在途回源、非 online 统一落盘）
    pub async fn proxy_fetch_segment(self: &Arc<Self>, task_id: &str, seq: u64) -> Result<Vec<u8>, String> {
        let seg = {
            let media = self.media.lock().await;
            let ss = media.get(task_id).ok_or("任务不存在")?;
            find_segment(&ss.primary, seq)
                .cloned()
                .ok_or("segment not found")?
        };
        self.fetch_segment_shared(task_id, &seg, "prx", None, 600).await
    }

    /// P68：分片级互斥锁（同 task+seq 的流式回源与整片回源串行化）
    fn segment_lock(&self, key: &(String, u64)) -> Arc<TokioMutex<()>> {
        let mut map = self
            .segment_locks
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if map.len() > 4096 {
            map.retain(|_, v| Arc::strong_count(v) > 1);
        }
        map.entry(key.clone())
            .or_insert_with(|| Arc::new(TokioMutex::new(())))
            .clone()
    }

    /// P68：字节级流式回源（MP4 /file 虚拟文件用）——只拉分片内 `need_lo..need_hi` 区间，
    /// 收到多少推多少（首字节延迟 ≈ 源站首包而非整块）；非 online 档位 tee 到
    /// `{seq}.stream.part`（`.stream.start` 记录起始偏移），断连/seek 后可从已收字节续传；
    /// 整片收齐（start=0 且到片尾）原子落盘为 done。客户端断开（tx 关闭）立即取消回源。
    pub async fn stream_segment_to(
        self: &Arc<Self>,
        task_id: &str,
        seq: u64,
        need_lo: u64,
        need_hi: u64,
        tx: mpsc::Sender<bytes::Bytes>,
    ) -> Result<StreamReport, String> {
        let seg = {
            let media = self.media.lock().await;
            let ss = media.get(task_id).ok_or("任务不存在")?;
            ss.primary
                .tracks
                .first()
                .and_then(|t| t.segments.iter().find(|s| s.seq == seq))
                .cloned()
                .ok_or("segment not found")?
        };
        if seg.key.is_some() {
            return Err("流式回源仅支持明文分片".into());
        }
        let Some((off, len)) = seg.byterange else {
            return Err("流式回源需要 byterange 分片".into());
        };
        let need_hi = need_hi.min(len);
        if need_lo >= need_hi {
            return Ok(StreamReport::default());
        }
        let mut report = StreamReport::default();
        let stream_t0 = Instant::now();
        let online = self.cache_mode_of(task_id).await == CacheMode::Online;

        // 完整命中：直接切片推送（不再回源）
        if let Some(bytes) = self.read_segment(task_id, seq) {
            report.sent = send_cached_slice(&tx, &bytes, need_lo, need_hi).await;
            return Ok(report);
        }

        // 同分片串行：避免与下载 worker / 并发请求重复回源、重复写同一部分文件
        let lock = self.segment_lock(&(task_id.to_string(), seq));
        let _guard = lock.lock_owned().await;
        if let Some(bytes) = self.read_segment(task_id, seq) {
            report.sent = send_cached_slice(&tx, &bytes, need_lo, need_hi).await;
            return Ok(report);
        }

        let dir = self.store.cache_dir().join(task_id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建任务目录失败: {e}"))?;
        let part_path = dir.join(format!("{seq:08}.stream.part"));
        let start_path = dir.join(format!("{seq:08}.stream.start"));

        // 部分缓存：确定已连续覆盖的 [start_off, stored_end)
        let mut start_off = need_lo;
        let mut stored_end = need_lo;
        let mut reusable = false;
        if !online {
            let saved_start = std::fs::read_to_string(&start_path)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            let saved_len = std::fs::metadata(&part_path).ok().map(|m| m.len());
            if let (Some(s), Some(n)) = (saved_start, saved_len) {
                let end = s.saturating_add(n);
                if s <= need_lo && need_lo <= end {
                    start_off = s;
                    stored_end = end;
                    reusable = true;
                }
            }
            if !reusable {
                let _ = std::fs::remove_file(&part_path);
                let _ = std::fs::remove_file(&start_path);
            }
        }
        let mut origin_pos = need_lo;
        if reusable && stored_end > need_lo {
            // 先推送部分缓存中已覆盖的字节
            let serve_to = stored_end.min(need_hi);
            let mut f = std::fs::File::open(&part_path)
                .map_err(|e| format!("打开部分缓存失败: {e}"))?;
            let offset = need_lo - start_off;
            if offset > 0 {
                f.seek(SeekFrom::Start(offset))
                    .map_err(|e| format!("定位部分缓存失败: {e}"))?;
            }
            let mut remain = serve_to - need_lo;
            let mut buf = vec![0u8; STREAM_PUSH_BYTES];
            while remain > 0 {
                let want = (remain as usize).min(buf.len());
                let n = f
                    .read(&mut buf[..want])
                    .map_err(|e| format!("读取部分缓存失败: {e}"))?;
                if n == 0 {
                    break;
                }
                if tx
                    .send(bytes::Bytes::copy_from_slice(&buf[..n]))
                    .await
                    .is_err()
                {
                    return Ok(report); // 客户端断开：保留部分缓存供下次续传
                }
                report.sent += n as u64;
                self.bump_pstat(task_id, |s| s.stream_resume_bytes += n as u64);
                remain -= n as u64;
            }
            let served_end = serve_to - remain;
            stored_end = served_end;
            origin_pos = served_end;
        }

        // tee 部分缓存（online 不落盘）
        let mut tee: Option<std::fs::File> = None;
        if !online {
            if !reusable {
                std::fs::write(&start_path, start_off.to_string())
                    .map_err(|e| format!("写部分缓存元信息失败: {e}"))?;
                tee = Some(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(&part_path)
                        .map_err(|e| format!("创建部分缓存失败: {e}"))?,
                );
            } else {
                tee = Some(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&part_path)
                        .map_err(|e| format!("打开部分缓存失败: {e}"))?,
                );
            }
        }

        // 多源流式回源：失败/提前断流从已收位置续传（部分缓存已 tee 落盘）
        if origin_pos < need_hi {
            let spread = self
                .tasks
                .lock()
                .await
                .get(task_id)
                .map(|t| t.protocol == pf_parser::Protocol::Mp4)
                .unwrap_or(false);
            let mut exclude: Vec<usize> = Vec::new();
            let mut same_tried = 0usize;
            let mut last_idx = usize::MAX;
            let mut last_err = String::from("无可用源");
            let mut tries = 0i64;
            let mut round = 1usize;
            while origin_pos < need_hi {
                let idx = {
                    let hs = self.healths.lock().await;
                    health::pick_source(
                        hs.get(task_id).map(|v| v.as_slice()).unwrap_or(&[]),
                        &exclude,
                        Instant::now(),
                        seq,
                        spread,
                    )
                };
                let Some(idx) = idx else {
                    if round < SOURCE_ROUNDS && tries < RETRY_PER_SEGMENT as i64 {
                        round += 1;
                        exclude.clear();
                        same_tried = 0;
                        last_idx = usize::MAX;
                        tokio::time::sleep(Duration::from_millis(800)).await;
                        continue;
                    }
                    break;
                };
                if idx == last_idx {
                    same_tried += 1;
                } else {
                    same_tried = 0;
                    last_idx = idx;
                }
                let uri = self.segment_uri_at(task_id, idx, seq).await;
                let t0 = Instant::now();
                let attempt_start = origin_pos;
                let Some(u) = uri else {
                    self.health_record(task_id, idx, false, t0.elapsed().as_secs_f64(), 0)
                        .await;
                    last_err = format!("源{idx} 无 seq={seq} 分片");
                    exclude.push(idx);
                    tries += 1;
                    if tries >= RETRY_PER_SEGMENT as i64 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(RETRY_BACKOFF_MS << tries.min(4)))
                        .await;
                    continue;
                };
                // P68：首段限长 256KiB，后续再按需续拉，缩短 seek 首帧等待
                let fetch_end = if need_hi - origin_pos > STREAM_FIRST_SPAN {
                    origin_pos + STREAM_FIRST_SPAN
                } else {
                    need_hi
                };
                let req = self
                    .http()
                    .get(&u)
                    .header("Range", format!("bytes={}-{}", off + origin_pos, off + fetch_end - 1));
                let resp = match req.send().await {
                    Ok(r) => r,
                    Err(e) => {
                        self.health_record(task_id, idx, false, t0.elapsed().as_secs_f64(), 0)
                            .await;
                        last_err = format!("源{idx}: {e}");
                        if same_tried + 1 >= SAME_SOURCE_TRIES {
                            exclude.push(idx);
                        }
                        tries += 1;
                        if tries >= RETRY_PER_SEGMENT as i64 {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(RETRY_BACKOFF_MS << tries.min(4)))
                            .await;
                        continue;
                    }
                };
                let status = resp.status();
                let accept = status == reqwest::StatusCode::PARTIAL_CONTENT
                    || (status.is_success() && off + origin_pos == 0 && fetch_end == len);
                if !accept {
                    self.health_record(task_id, idx, false, t0.elapsed().as_secs_f64(), 0)
                        .await;
                    last_err = format!("源{idx}: HTTP {status}");
                    if same_tried + 1 >= SAME_SOURCE_TRIES {
                        exclude.push(idx);
                    }
                    tries += 1;
                    if tries >= RETRY_PER_SEGMENT as i64 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(RETRY_BACKOFF_MS << tries.min(4)))
                        .await;
                    continue;
                }
                let mut stream = resp.bytes_stream();
                let mut fail: Option<String> = None;
                let mut client_gone = false;
                while origin_pos < fetch_end {
                    let next = tokio::select! {
                        _ = tx.closed() => { client_gone = true; break; }
                        item = stream.next() => item,
                    };
                    let Some(item) = next else { break };
                    match item {
                        Ok(chunk) => {
                            let remaining = (fetch_end - origin_pos) as usize;
                            let data = if chunk.len() > remaining {
                                &chunk[..remaining]
                            } else {
                                &chunk[..]
                            };
                            if data.is_empty() {
                                continue;
                            }
                            if report.origin_bytes == 0 {
                                let ms = stream_t0.elapsed().as_millis() as u64;
                                self.bump_pstat(task_id, |s| s.stream_first_byte_ms = ms);
                            }
                            if let Some(f) = tee.as_mut() {
                                if let Err(e) = f.write_all(data) {
                                    fail = Some(format!("写部分缓存失败: {e}"));
                                    break;
                                }
                            }
                            if tx.send(bytes::Bytes::copy_from_slice(data)).await.is_err() {
                                client_gone = true;
                                break;
                            }
                            report.sent += data.len() as u64;
                            report.origin_bytes += data.len() as u64;
                            origin_pos += data.len() as u64;
                            stored_end = origin_pos;
                        }
                        Err(e) => {
                            fail = Some(format!("读取响应失败: {e}"));
                            break;
                        }
                    }
                }
                if client_gone {
                    self.health_record(
                        task_id,
                        idx,
                        true,
                        t0.elapsed().as_secs_f64(),
                        report.origin_bytes,
                    )
                    .await;
                    return Ok(report);
                }
                if fail.is_none() && origin_pos < fetch_end {
                    fail = Some("源响应提前结束".into());
                }
                if let Some(e) = fail {
                    self.health_record(task_id, idx, false, t0.elapsed().as_secs_f64(), 0)
                        .await;
                    last_err = format!("源{idx}: {e}");
                    if same_tried + 1 >= SAME_SOURCE_TRIES {
                        exclude.push(idx);
                    }
                    tries += 1;
                    if tries >= RETRY_PER_SEGMENT as i64 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(RETRY_BACKOFF_MS << tries.min(4)))
                        .await;
                    continue;
                }
                self.health_record(
                    task_id,
                    idx,
                    true,
                    t0.elapsed().as_secs_f64(),
                    origin_pos - attempt_start,
                )
                .await;
                if origin_pos < need_hi {
                    continue; // 首段切片完成，续拉剩余区间
                }
                break;
            }
            if origin_pos < need_hi {
                drop(tee);
                return Err(last_err);
            }
        }

        // 整片收齐（起始偏移 0 且覆盖到片尾）→ 原子落盘 done
        drop(tee);
        if !online && start_off == 0 && stored_end >= len {
            let final_path = self.store.segment_path(task_id, seq);
            let _ = std::fs::remove_file(&final_path);
            if std::fs::rename(&part_path, &final_path).is_ok() {
                let _ = std::fs::remove_file(&start_path);
                self.store.mark_segment(
                    task_id,
                    seq,
                    "done",
                    Some(len),
                    Some(final_path.to_string_lossy().as_ref()),
                    0,
                );
            }
        }
        Ok(report)
    }

    /// 源 idx 上 seq 分片的绝对 URL（镜像独立 MediaIR，按 seq 对齐）
    async fn segment_uri_at(&self, task_id: &str, src_idx: usize, seq: u64) -> Option<String> {
        let media = self.media.lock().await;
        let ss = media.get(task_id)?;
        let ir = if src_idx == 0 { &ss.primary } else { ss.mirrors.get(src_idx - 1)? };
        find_segment(ir, seq).map(|s| s.uri.clone())
    }

    /// 健康度记账；熔断触发时广播告警
    async fn health_record(&self, task_id: &str, idx: usize, ok: bool, latency: f64, bytes: u64) {
        let mut circuit_msg = None;
        {
            let mut hs = self.healths.lock().await;
            if let Some(list) = hs.get_mut(task_id) {
                if let Some(h) = list.get_mut(idx) {
                    let now = Instant::now();
                    if ok {
                        h.record_success(latency, bytes, now);
                    } else {
                        h.record_fail(now);
                        if h.state == health::SourceState::CircuitOpen {
                            circuit_msg = Some(format!(
                                "源{idx}({}) 连续失败熔断 60s，期间仅保活试探",
                                h.url
                            ));
                        }
                    }
                }
            }
        }
        if let Some(m) = circuit_msg {
            self.log("warn", m).await;
        }
    }

    /// 源健康度快照广播（调试面板）
    async fn push_source_stats(&self, task_id: &str) {
        let hs = self.healths.lock().await;
        if let Some(list) = hs.get(task_id) {
            let now = Instant::now();
            let stats: Vec<SourceStat> = list.iter().map(|h| h.stat(now)).collect();
            let _ = self.events.send(EngineEvent::SourcesUpdated {
                task_id: task_id.to_string(),
                sources: stats,
            });
        }
    }

    /// proxy 统计广播
    fn push_proxy_stats(&self, task_id: &str) {
        let stats = self.proxy_stat(task_id);
        let _ = self.events.send(EngineEvent::ProxyStats {
            task_id: task_id.to_string(),
            stats,
        });
    }

    /// P62：代理路径（在线播放 / 纯代理取片）的统计推送——
    /// worker ticker 只在下载任务运行时推送，online 模式没有 worker，
    /// 由 pf-proxy 在每次命中/回源后调用本方法，按任务 300ms 频控推送事件。
    pub fn push_proxy_stats_throttled(&self, task_id: &str) {
        let now = Instant::now();
        {
            let mut m = self.proxy_push.lock().unwrap_or_else(|p| p.into_inner());
            if m
                .get(task_id)
                .is_some_and(|t| now.duration_since(*t) < Duration::from_millis(300))
            {
                return;
            }
            if m.len() > 128 {
                m.clear();
            }
            m.insert(task_id.to_string(), now);
        }
        self.push_proxy_stats(task_id);
    }

    // ---------- 播放头与 proxy 统计（pf-proxy 调用） ----------

    /// 播放头锚点更新（proxy /seg 请求驱动）：跳跃 >2 片视为 seek；
    /// 同时节流落库 last_played_at（清理器「正在播放/最久未播放」依据）
    pub async fn note_playhead(&self, task_id: &str, seq: u64) {
        let protocol = self.tasks.lock().await.get(task_id).map(|t| t.protocol);
        // P70：DASH 多轨时音频轨 seq 顺延在视频之后，音频分片请求不能污染视频播放头
        // （否则会被误判为 seek）。视频轨 seq ∈ [0, 视频分片数)。
        if protocol == Some(Protocol::Dash) {
            let video_count = {
                let media = self.media.lock().await;
                media
                    .get(task_id)
                    .and_then(|ss| ss.primary.tracks.first())
                    .map(|t| t.segments.len() as u64)
                    .unwrap_or(0)
            };
            if video_count > 0 && seq >= video_count {
                return;
            }
        }
        let (seek, first_anchor) = {
            let mut ph = self.playheads.lock().await;
            let prev = ph.get(task_id).copied();
            let seek = prev.is_some_and(|old| is_playhead_seek(protocol, old, seq));
            ph.insert(task_id.to_string(), seq);
            (seek, prev.is_none())
        };
        // P68：seek/首次锚点递增抢占代际，唤醒下载 worker 取消远离新播放头的在途回源
        if seek || first_anchor {
            if let Some(tx) = self.seek_txs.lock().await.get(task_id) {
                tx.send_modify(|e| *e = e.wrapping_add(1));
            }
        }
        if seek {
            self.log("info", format!("检测到 seek：播放头跳至分片 {seq}，调度重排"))
                .await;
        }
        // 播放活跃记账（30s 节流）
        let due = {
            let mut lt = self.last_touch.lock().unwrap_or_else(|p| p.into_inner());
            match lt.get(task_id) {
                Some(t) if t.elapsed() < TOUCH_THROTTLE => false,
                _ => {
                    lt.insert(task_id.to_string(), Instant::now());
                    true
                }
            }
        };
        if due {
            self.store.touch_played(task_id, now_ms() as i64);
        }
        // P61：把播放头传给已配对电脑，驱动其预取窗口跟随手机进度
        let peer_opt = self.peer.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(peer) = peer_opt {
            let (url, title) = {
                let tasks = self.tasks.lock().await;
                match tasks.get(task_id) {
                    Some(t) => (t.url.clone(), t.title.clone()),
                    None => return,
                }
            };
            let total = {
                let media = self.media.lock().await;
                media.get(task_id).map(|ss| {
                    (ss.primary.live, ss.primary.tracks.first().map(|t| t.segments.len() as u64))
                })
            };
            if let Some((live, total)) = total {
                if !live {
                    peer.hint_playhead(&url, title.as_deref(), seq, total);
                }
            }
        }
    }

    /// P68：更新代理/调度扩展统计（不存在则创建默认项）
    fn bump_pstat(&self, task_id: &str, f: impl FnOnce(&mut ProxyStat)) {
        let mut m = self.pstats.lock().unwrap_or_else(|p| p.into_inner());
        let s = m.entry(task_id.to_string()).or_default();
        f(s);
    }

    pub fn stat_proxy_hit(&self, task_id: &str, bytes: usize) {
        let mut m = self.pstats.lock().unwrap_or_else(|p| p.into_inner());
        let s = m.entry(task_id.to_string()).or_default();
        s.cache_hits += 1;
        s.bytes_served += bytes as u64;
    }

    pub fn stat_proxy_fetch(&self, task_id: &str, bytes: usize) {
        let mut m = self.pstats.lock().unwrap_or_else(|p| p.into_inner());
        let s = m.entry(task_id.to_string()).or_default();
        s.origin_fetches += 1;
        s.bytes_served += bytes as u64;
    }

    /// P62：每任务累计局域网 Peer 命中（不含全局总量，由 record_peer_hit 负责）
    fn stat_peer_hit(&self, task_id: &str, bytes: usize, latency_ms: u64) {
        let mut m = self.pstats.lock().unwrap_or_else(|p| p.into_inner());
        let s = m.entry(task_id.to_string()).or_default();
        let prev_hits = s.peer_hits;
        s.peer_hits += 1;
        s.peer_bytes += bytes as u64;
        s.peer_last_latency_ms = latency_ms;
        s.peer_avg_latency_ms = if prev_hits == 0 {
            latency_ms
        } else {
            (s.peer_avg_latency_ms * 4 + latency_ms + 2) / 5
        };
    }

    pub fn proxy_stat(&self, task_id: &str) -> ProxyStat {
        *self
            .pstats
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(task_id)
            .unwrap_or(&ProxyStat::default())
    }

    // ---------- AES-128 本地解密 ----------

    /// 按分片 KEY 解密（仅 AES-128；SAMPLE-AES/无加密原样返回）
    pub async fn decrypt_for(
        &self,
        task_id: &str,
        seg: &Segment,
        data: &[u8],
    ) -> Result<Vec<u8>, String> {
        let Some(k) = &seg.key else {
            return Ok(data.to_vec());
        };
        if !k.method.eq_ignore_ascii_case("AES-128") {
            return Ok(data.to_vec());
        }
        let key = self.key_bytes(task_id, &k.uri).await?;
        let iv = crypto::iv_from(k.iv.as_deref(), seg.seq)?;
        crypto::decrypt_aes128(data, &key, &iv)
    }

    /// 拉取并缓存 16B 解密 key
    async fn key_bytes(&self, task_id: &str, uri: &str) -> Result<[u8; 16], String> {
        {
            let cache = self.keys_cache.lock().await;
            if let Some(k) = cache.get(&(task_id.to_string(), uri.to_string())) {
                return Ok(*k);
            }
        }
        let resp = self
            .http()
            .get(uri)
            .send()
            .await
            .map_err(|e| format!("key 拉取失败 {uri}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("key 拉取 HTTP {} {uri}", resp.status()));
        }
        let bytes = resp.bytes().await.map_err(|e| format!("key 读取失败: {e}"))?;
        if bytes.len() != 16 {
            return Err(format!("key 长度非法: {}（应 16B）", bytes.len()));
        }
        let mut key = [0u8; 16];
        key.copy_from_slice(&bytes);
        self.keys_cache
            .lock()
            .await
            .insert((task_id.to_string(), uri.to_string()), key);
        Ok(key)
    }

    /// 分片落盘（引擎与 proxy tee 共用）：写临时文件 → 原子改名 → SQLite 标记 done
    pub fn store_segment(
        &self,
        task_id: &str,
        seq: u64,
        bytes: &[u8],
        tag: &str,
    ) -> Result<(), String> {
        let dir = self.store.cache_dir().join(task_id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建任务目录失败: {e}"))?;
        let final_path = self.store.segment_path(task_id, seq);
        let part = dir.join(format!("{seq:08}.{tag}.part"));
        std::fs::write(&part, bytes).map_err(|e| format!("写分片失败: {e}"))?;
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        std::fs::rename(&part, &final_path).map_err(|e| format!("重命名分片失败: {e}"))?;
        self.store.mark_segment(
            task_id,
            seq,
            "done",
            Some(bytes.len() as u64),
            Some(final_path.to_string_lossy().as_ref()),
            0,
        );
        // P68：整片落盘后清理同片流式部分缓存（避免残留）
        let _ = std::fs::remove_file(dir.join(format!("{seq:08}.stream.part")));
        let _ = std::fs::remove_file(dir.join(format!("{seq:08}.stream.start")));
        Ok(())
    }

    // ---------- pf-proxy 查询接口 ----------

    /// 主源 MediaIR（playlist 重写用；分片已本地解密）
    pub async fn media_ir(&self, task_id: &str) -> Option<MediaIR> {
        self.media.lock().await.get(task_id).map(|ss| ss.primary.clone())
    }

    pub async fn media_init_uri(&self, task_id: &str) -> Option<String> {
        self.media.lock().await.get(task_id)?.primary.map_uri.clone()
    }

    /// 任务源 URL（master playlist 透传重取用）
    pub async fn task_url(&self, task_id: &str) -> Option<String> {
        self.tasks.lock().await.get(task_id).map(|t| t.url.clone())
    }

    pub async fn segment_uri(&self, task_id: &str, seq: u64) -> Option<String> {
        let media = self.media.lock().await;
        let ss = media.get(task_id)?;
        find_segment(&ss.primary, seq).map(|s| s.uri.clone())
    }

    /// 任务内去重后的解密 key 列表（SAMPLE-AES 等未本地解密场景由 /key 透传）
    pub async fn keys(&self, task_id: &str) -> Vec<KeyInfo> {
        let media = self.media.lock().await;
        let Some(ss) = media.get(task_id) else { return Vec::new() };
        let mut out: Vec<KeyInfo> = Vec::new();
        for track in &ss.primary.tracks {
            for seg in &track.segments {
                // AES-128 已本地解密，无需下发 key
                if let Some(k) = &seg.key {
                    if !k.method.eq_ignore_ascii_case("AES-128") && !out.contains(k) {
                        out.push(k.clone());
                    }
                }
            }
        }
        out
    }

    /// 读取已落盘分片内容（缓存命中路径；P2 起落盘均为明文）
    pub fn read_segment(&self, task_id: &str, seq: u64) -> Option<Vec<u8>> {
        std::fs::read(self.store.segment_path(task_id, seq)).ok()
    }

    /// 分片回源信息：绝对 URL + byterange（保留给 /key 等直连场景）
    pub async fn segment_source(
        &self,
        task_id: &str,
        seq: u64,
    ) -> Option<(String, Option<(u64, u64)>)> {
        let media = self.media.lock().await;
        let ss = media.get(task_id)?;
        find_segment(&ss.primary, seq).map(|s| (s.uri.clone(), s.byterange))
    }
}

/// P70：跨轨道查找分片（DASH 多轨 seq 全局唯一；HLS/MP4 只有 1 条轨）
fn find_segment<'a>(ir: &'a MediaIR, seq: u64) -> Option<&'a Segment> {
    ir.tracks
        .iter()
        .flat_map(|t| t.segments.iter())
        .find(|s| s.seq == seq)
}

/// P68：moov 预取上限（避免异常布局把整文件当 moov 预取，16 块 = 16MiB）
const MOOV_PREFETCH_MAX_CHUNKS: u64 = 16;

/// P68：计算起播需要预取的 moov 分片闭区间。
/// faststart → None；已知尾部 moov 区间 → 覆盖该区间的全部分块（含 64 位 mdat 布局）；
/// 未知尾部布局 → 保底末块。
fn moov_prefetch_seq_range(
    faststart: bool,
    moov_range: Option<(u64, u64)>,
    content_length: u64,
    chunk: u64,
) -> Option<(u64, u64)> {
    if faststart || chunk == 0 || content_length == 0 {
        return None;
    }
    let last = (content_length - 1) / chunk;
    match moov_range {
        Some((start, len)) if len > 0 => {
            let first = (start / chunk).min(last);
            let last_moov = ((start.saturating_add(len).saturating_sub(1)) / chunk)
                .min(last)
                .min(first.saturating_add(MOOV_PREFETCH_MAX_CHUNKS - 1));
            Some((first, last_moov))
        }
        _ => Some((last, last)),
    }
}

/// P68：MP4 分块几何是否一致（旧缓存兼容校验：分块数与每块 byterange 完全相同）
fn mp4_geometry_matches(old: &MediaIR, new: &MediaIR) -> bool {
    let old_segs = old.tracks.first().map(|t| t.segments.as_slice()).unwrap_or(&[]);
    let new_segs = new.tracks.first().map(|t| t.segments.as_slice()).unwrap_or(&[]);
    old_segs.len() == new_segs.len()
        && old_segs
            .iter()
            .zip(new_segs)
            .all(|(a, b)| a.byterange == b.byterange)
}

/// 镜像对齐校验：分片数一致且时长差 ≤ max(10%, 1s)（HLS 禁止跨源混拼的前提）
fn aligns(a: &MediaIR, b: &MediaIR) -> bool {
    // P70：多轨任务需轨道数一致且每轨分片数逐一相等
    if a.tracks.len() != b.tracks.len() {
        return false;
    }
    if a.tracks
        .iter()
        .zip(&b.tracks)
        .any(|(x, y)| x.segments.is_empty() || x.segments.len() != y.segments.len())
    {
        return false;
    }
    let sa = a.tracks.first().map(|t| t.segments.len()).unwrap_or(0);
    let sb = b.tracks.first().map(|t| t.segments.len()).unwrap_or(0);
    if sa == 0 || sa != sb {
        return false;
    }
    let da = a.total_duration.unwrap_or(0.0);
    let db = b.total_duration.unwrap_or(0.0);
    (da - db).abs() <= (da * ALIGN_TOLERANCE).max(1.0)
}

/// P68：把已缓存字节的 [lo, hi) 切片推给流式响应体（客户端断开即停止）
async fn send_cached_slice(tx: &mpsc::Sender<bytes::Bytes>, bytes: &[u8], lo: u64, hi: u64) -> u64 {
    let lo = (lo as usize).min(bytes.len());
    let hi = (hi as usize).min(bytes.len());
    if lo >= hi {
        return 0;
    }
    let mut sent = 0u64;
    for part in bytes[lo..hi].chunks(STREAM_PUSH_BYTES) {
        if tx.send(bytes::Bytes::copy_from_slice(part)).await.is_err() {
            break;
        }
        sent += part.len() as u64;
    }
    sent
}

/// 带 Range 的 GET（BYTERANGE 单文件变体必须带 Range，否则整文件下载）
pub(crate) async fn fetch_range(
    client: &reqwest::Client,
    url: &str,
    byterange: Option<(u64, u64)>,
) -> Result<Vec<u8>, String> {
    let mut req = client.get(url);
    if let Some((off, len)) = byterange {
        let end = len.checked_sub(1).and_then(|n| off.checked_add(n)).ok_or("字节范围无效")?;
        req = req.header("Range", format!("bytes={off}-{end}"));
    }
    let resp = req.send().await.map_err(|e| format!("请求失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    if let Some((off, len)) = byterange {
        let partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        if !partial && (off != 0 || resp.content_length() != Some(len)) {
            return Err("源站未返回请求的字节范围".into());
        }
    }
    let bytes = resp.bytes().await.map_err(|e| format!("读取失败: {e}"))?;
    if byterange.is_some_and(|(_, len)| bytes.len() as u64 != len) {
        return Err("源站返回的分片长度与请求范围不符".into());
    }
    Ok(bytes.to_vec())
}

/// playUrl 格式：http://127.0.0.1:{port}/m3u8/{token}/{task_id}/playlist.m3u8
pub fn build_play_url(proxy: &ProxyInfo, task_id: &str) -> String {
    format!(
        "http://127.0.0.1:{}/m3u8/{}/{}/playlist.m3u8",
        proxy.port, proxy.token, task_id
    )
}

/// masterUrl 格式（P3 mpv 轨道选择）：http://127.0.0.1:{port}/m3u8/{token}/{task_id}/master.m3u8
pub fn build_master_url(proxy: &ProxyInfo, task_id: &str) -> String {
    format!(
        "http://127.0.0.1:{}/m3u8/{}/{}/master.m3u8",
        proxy.port, proxy.token, task_id
    )
}

/// MP4 虚拟文件 URL（P4）：http://127.0.0.1:{port}/file/{token}/{task_id}
/// 按客户端 Range 组装：已下载块读盘、未下载块同步回源（DESIGN §4.3）
pub fn build_file_url(proxy: &ProxyInfo, task_id: &str) -> String {
    format!(
        "http://127.0.0.1:{}/file/{}/{}",
        proxy.port, proxy.token, task_id
    )
}

/// 直链媒体解析失败时的处置建议：把裸 HTTP 状态码变成用户能照做的结论。
fn media_error_hint(err: &str) -> String {
    if err.contains("HTTP 403") {
        format!("{err}（源站 403：该 CDN 对直连做了防盗链/风控，多为临时性拦截 —— 换源或稍后重试；若长期如此请改用该片的其它播放源）")
    } else if err.contains("HTTP 404") || err.contains("HTTP 410") {
        format!("{err}（源站已无此文件：多半是采集站数据滞后/已下架，换源重试）")
    } else if err.contains("HTTP 5") {
        format!("{err}（源站 5xx：CDN 边缘节点故障，稍后重试或换源）")
    } else {
        err.to_string()
    }
}

/// HLS 判定（master 透传仅对 HLS 有意义）
fn protocol_is_hls(url: &str) -> bool {
    pf_parser::detect(url) == pf_parser::Protocol::Hls
}

/// 协议 → DB protocol 列字符串（与 shared TS 小写枚举一致）
fn protocol_str(p: pf_parser::Protocol) -> &'static str {
    match p {
        pf_parser::Protocol::Hls => "hls",
        pf_parser::Protocol::Dash => "dash",
        pf_parser::Protocol::Mp4 => "mp4",
        pf_parser::Protocol::Unknown => "unknown",
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 本地随机 hex（P9b 网盘账号 id / shim 密钥）：用 OS 熵播种的 RandomState，
/// 不为一个短标识引入额外随机数依赖。
pub fn rand_hex(len: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::with_capacity(len + 16);
    while out.len() < len {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos());
        h.write_u64(rand_hex_counter());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out.truncate(len);
    out
}

/// 同纳秒内多次取值时的去重计数
fn rand_hex_counter() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
}

/// ISO8601（UTC，毫秒精度）
fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// epoch ms → ISO8601（retain_until 序列化用）
fn iso_from_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// 播完 TTL：保留天数 → 保留毫秒数（负数/NaN 视为永久 → None）
fn retain_ms(days: f64) -> Option<i64> {
    if !days.is_finite() || days < 0.0 {
        None
    } else {
        Some((days * 86_400_000.0) as i64)
    }
}

/// P68：MP4 分块下播放器可能按大 Range 顺序前进（向前跳过若干块属正常消费），
/// 仅回退 >2 块或向前跳超过该块数才视为 seek，避免误伤顺序读
const MP4_SEEK_FORWARD_CHUNKS: u64 = 16;

/// P68：播放头跳变是否视为 seek（需要抢占在途旧回源）
fn is_playhead_seek(protocol: Option<Protocol>, old: u64, seq: u64) -> bool {
    match protocol {
        Some(Protocol::Mp4) => seq + 2 < old || seq > old + MP4_SEEK_FORWARD_CHUNKS,
        _ => old.abs_diff(seq) > 2,
    }
}

/// P68：seek 抢占时保留仍在「新播放头近邻窗口」内的在途分片（避免顺序读/起播误取消）
fn in_seek_keep_window(seq: u64, anchor: Option<u64>, mode: CacheMode, live: bool) -> bool {
    if live && mode == CacheMode::Precache {
        return in_schedule_window(seq, anchor, CacheMode::Stream, live);
    }
    match mode {
        CacheMode::Online => false,
        CacheMode::Stream => in_schedule_window(seq, anchor, mode, live),
        CacheMode::Precache => match anchor {
            Some(a) => seq + 4 >= a && seq <= a + 16,
            None => true,
        },
    }
}

/// 调度窗口谓词（P2.5 三档差异的核心）：
/// · stream：只调度播放头窗口（前向 ≤14 片起播缓冲，回看 ≤7 片）；
///   无锚点（尚未起播）按 seq 0 开窗，保证起播缓冲先行。
/// · precache：全量在窗（priority 分级保证播放头附近恒优先）。
/// · online：不进调度（job 根本不启动，防御性返回 false）。
/// · P4：live 直播无「全量」概念（playlist 滑动刷新），precache 退化为 stream 窗口。
fn in_schedule_window(seq: u64, anchor: Option<u64>, mode: CacheMode, live: bool) -> bool {
    let mode = if live && mode == CacheMode::Precache {
        CacheMode::Stream
    } else {
        mode
    };
    match mode {
        CacheMode::Online => false,
        CacheMode::Precache => true,
        CacheMode::Stream => {
            let a = anchor.unwrap_or(0);
            seq + 7 >= a && seq <= a + 14
        }
    }
}

/// 预取是否给「正在播放」让路：只有另一个任务在播、且它仍要出网时才让路。
/// 播放任务自己的 job 永不让路 —— 它下载的就是用户正在看的画面。
fn prefetch_gives_way(job_task: &str, playing_task: &str, playing_needs_network: bool) -> bool {
    playing_needs_network && playing_task != job_task
}

#[cfg(test)]
mod tests {
    use super::*;
    use pf_parser::{Track, TrackKind};

    fn temp_store(tag: &str) -> (CacheStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pf-engine-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store =
            CacheStore::open(&dir.join("core.db"), dir.join("cache")).expect("open store");
        (store, dir)
    }

    fn seg(seq: u64, dur: f64, uri: &str) -> Segment {
        Segment {
            seq,
            duration: dur,
            uri: uri.to_string(),
            byterange: None,
            key: None,
        }
    }

    fn ir(segs: Vec<Segment>, dur: f64) -> MediaIR {
        MediaIR {
            tracks: vec![Track {
                kind: TrackKind::Video,
                bandwidth: None,
                resolution: None,
                codecs: None,
                segments: segs,
                init_uri: None,
                init_range: None,
            }],
            live: false,
            total_duration: Some(dur),
            map_uri: None,
            map_range: None,
        }
    }

    #[test]
    fn store_roundtrip_and_progress() {
        let (store, dir) = temp_store("roundtrip");
        store
            .upsert_task("t1", "https://a.com/x.m3u8", Some("测试"), "hls", "downloading", false, Some(10.0), "stream", &iso_now())
            .unwrap();
        assert_eq!(store.find_task_id_by_url("https://a.com/x.m3u8").unwrap(), Some("t1".into()));
        let segs: Vec<Segment> = (0..4)
            .map(|i| seg(i, 2.5, &format!("https://a.com/seg{i}.ts")))
            .collect();
        store.upsert_segments("t1", &segs).unwrap();
        let (d, t, b) = store.progress("t1");
        assert_eq!((d, t, b), (0, 4, 0));
        store.mark_segment("t1", 0, "done", Some(100), Some("p"), 0);
        store.mark_segment("t1", 3, "failed", None, None, 3);
        assert_eq!(store.done_seqs("t1").unwrap(), HashSet::from([0]));
        assert_eq!(store.count_failed("t1"), 1);
        let (d, _t, b) = store.progress("t1");
        assert_eq!((d, b), (1, 100));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn segment_path_is_idempotent() {
        let (store, dir) = temp_store("path");
        let p = store.segment_path("t1", 7);
        assert!(p.ends_with(r"t1\00000007.bin") || p.to_string_lossy().ends_with("t1/00000007.bin"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn sources_roundtrip() {
        let (store, dir) = temp_store("sources");
        store.set_sources("t1", &["https://b/1.m3u8".into(), "https://c/1.m3u8".into()]).unwrap();
        assert_eq!(
            store.sources_of("t1"),
            vec!["https://b/1.m3u8".to_string(), "https://c/1.m3u8".to_string()]
        );
        // 全量重建
        store.set_sources("t1", &["https://d/1.m3u8".into()]).unwrap();
        assert_eq!(store.sources_of("t1"), vec!["https://d/1.m3u8".to_string()]);
        assert!(store.sources_of("t2").is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn play_url_format() {
        let proxy = ProxyInfo { port: 50000, token: "tok".into() };
        assert_eq!(
            build_play_url(&proxy, "t1"),
            "http://127.0.0.1:50000/m3u8/tok/t1/playlist.m3u8"
        );
    }

    #[test]
    fn alignment_checks() {
        let a = ir((0..4).map(|i| seg(i, 4.0, "u")).collect(), 16.0);
        // 完全一致
        assert!(aligns(&a, &a));
        // 分片数不同
        let b = ir((0..3).map(|i| seg(i, 4.0, "u")).collect(), 12.0);
        assert!(!aligns(&a, &b));
        // 时长差超容差
        let c = ir((0..4).map(|i| seg(i, 6.0, "u")).collect(), 24.0);
        assert!(!aligns(&a, &c));
        // 时长差在容差内（10%）
        let d = ir((0..4).map(|i| seg(i, 4.2, "u")).collect(), 16.8);
        assert!(aligns(&a, &d));
    }

    #[test]
    fn decrypt_roundtrip_with_media_ir() {
        // 端到端：构造 KeyInfo → 手工加密 → decrypt_for 走 seq 派生 IV
        let key = [3u8; 16];
        let iv = [4u8; 16];
        let plain = b"PolyFrame AES segment payload".to_vec();
        let ct = {
            use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
            type Enc = cbc::Encryptor<aes::Aes128>;
            Enc::new((&key).into(), (&iv).into()).encrypt_padded_vec_mut::<Pkcs7>(&plain)
        };
        let mut s = seg(0, 4.0, "https://a/0.ts");
        s.key = Some(KeyInfo {
            method: "AES-128".into(),
            uri: "https://a/key.bin".into(),
            iv: Some("0x04040404040404040404040404040404".into()),
        });
        let (store, dir) = temp_store("crypto");
        let tm = TaskManager::new(store);
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // key 未拉取前无法解密；直接注入缓存模拟已拉取
            tm.keys_cache.lock().await.insert(
                ("t1".to_string(), "https://a/key.bin".to_string()),
                key,
            );
            let out = tm.decrypt_for("t1", &s, &ct).await.unwrap();
            assert_eq!(out, plain);
            // 无 key 分片原样返回
            let s2 = seg(1, 4.0, "u");
            assert_eq!(tm.decrypt_for("t1", &s2, &ct).await.unwrap(), ct);
        });
        rt.shutdown_timeout(Duration::from_secs(1));
        std::fs::remove_dir_all(dir).ok();
    }

    struct MockPeer {
        payload: Vec<u8>,
        latency_ms: u64,
    }

    #[async_trait::async_trait]
    impl PeerSegmentSource for MockPeer {
        async fn fetch_segment(
            &self,
            _url: &str,
            _title: Option<&str>,
            _seq: u64,
            _wait_ms: u64,
        ) -> Option<PeerSegmentResult> {
            Some(PeerSegmentResult {
                bytes: self.payload.clone(),
                latency_ms: self.latency_ms,
            })
        }
        fn hint_playhead(&self, _url: &str, _title: Option<&str>, _seq: u64, _total: Option<u64>) {}
        fn close_task(&self, _url: &str) {}
    }

    #[test]
    fn proxy_stats_event_emitted_and_throttled() {
        let (store, dir) = temp_store("proxypush");
        let tm = TaskManager::new(store);
        let mut rx = tm.subscribe();
        tm.stat_proxy_hit("t1", 100);
        tm.bump_pstat("t1", |s| {
            s.seek_preempts += 1;
            s.single_flight_hits += 2;
            s.stream_first_byte_ms = 35;
            s.stream_resume_bytes += 64;
        });
        tm.push_proxy_stats_throttled("t1");
        match rx.try_recv() {
            Ok(EngineEvent::ProxyStats { task_id, stats }) => {
                assert_eq!(task_id, "t1");
                assert_eq!(stats.cache_hits, 1);
                assert_eq!(stats.bytes_served, 100);
                assert_eq!(stats.seek_preempts, 1);
                assert_eq!(stats.single_flight_hits, 2);
                assert_eq!(stats.stream_first_byte_ms, 35);
                assert_eq!(stats.stream_resume_bytes, 64);
            }
            other => panic!("应收到 ProxyStats 事件，实际: {}", matches!(other, Ok(_))),
        }
        // 同一任务 300ms 内再次推送被频控
        tm.stat_proxy_hit("t1", 100);
        tm.push_proxy_stats_throttled("t1");
        assert!(rx.try_recv().is_err());
        // 其它任务不受影响
        tm.push_proxy_stats_throttled("t2");
        assert!(matches!(rx.try_recv(), Ok(EngineEvent::ProxyStats { .. })));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn peer_hit_accumulates_per_task_proxy_stats() {
        let (store, dir) = temp_store("peerstat");
        let tm = TaskManager::new(store);
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let task = Task {
                id: "t1".into(),
                url: "https://a.com/p.m3u8".into(),
                protocol: Protocol::Hls,
                title: Some("测试".into()),
                series: None,
                status: TaskStatus::Ready,
                created_at: iso_now(),
                play_url: None,
                master_url: None,
                cache_mode: CacheMode::Stream,
                retain_until: None,
                seg_done: None,
                seg_total: None,
                bytes_done: None,
                speed_bps: None,
                playhead_seq: None,
            };
            tm.tasks.lock().await.insert("t1".into(), task);
            tm.media.lock().await.insert(
                "t1".into(),
                SourceSet {
                    primary: ir(vec![seg(0, 4.0, "u")], 4.0),
                    mirrors: Vec::new(),
                },
            );
            tm.set_peer_source(Some(Arc::new(MockPeer { payload: vec![9u8; 128], latency_ms: 42 })));
            let s = seg(0, 4.0, "u");
            let got = tm.peer_fetch_segment("t1", &s, 600).await;
            assert_eq!(got.as_ref().map(|b| b.len()), Some(128));
            let ps = tm.proxy_stat("t1");
            assert_eq!((ps.peer_hits, ps.peer_bytes), (1, 128));
            assert_eq!((ps.peer_last_latency_ms, ps.peer_avg_latency_ms), (42, 42));
            let global = tm.peer_stats();
            assert_eq!((global.hits, global.bytes), (1, 128));
            assert_eq!((global.last_latency_ms, global.avg_latency_ms), (42, 42));
            // 第二次命中延迟样本：EWMA = (42*4 + 62 + 2) / 5 = 46
            tm.set_peer_source(Some(Arc::new(MockPeer { payload: vec![9u8; 128], latency_ms: 62 })));
            assert!(tm.peer_fetch_segment("t1", &s, 600).await.is_some());
            let ps = tm.proxy_stat("t1");
            assert_eq!((ps.peer_last_latency_ms, ps.peer_avg_latency_ms), (62, 46));
            assert_eq!(tm.peer_stats().avg_latency_ms, 46);
            // 无来源时不计入任何统计，ProxyStat 默认零值
            tm.set_peer_source(None);
            assert!(tm.peer_fetch_segment("t1", &s, 600).await.is_none());
            let ps = tm.proxy_stat("t1");
            assert_eq!((ps.peer_hits, ps.peer_bytes), (2, 256));
        });
        rt.shutdown_timeout(Duration::from_secs(1));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn iv_defaults_to_media_seq() {
        // 分片 seq=5 且 KEY 无 IV → IV = 5（big-endian）
        let iv = crypto::iv_from(None, 5).unwrap();
        assert_eq!(iv[15], 5);
        assert!(iv[..15].iter().all(|&b| b == 0));
    }

    #[test]
    fn schedule_window_by_mode() {
        // stream：无锚点按 0 开窗（起播缓冲）
        assert!(in_schedule_window(0, None, CacheMode::Stream, false));
        assert!(in_schedule_window(14, None, CacheMode::Stream, false));
        assert!(!in_schedule_window(15, None, CacheMode::Stream, false));
        // stream：锚点 100 → 回看 ≥93、前向 ≤114
        assert!(in_schedule_window(93, Some(100), CacheMode::Stream, false));
        assert!(!in_schedule_window(92, Some(100), CacheMode::Stream, false));
        assert!(in_schedule_window(114, Some(100), CacheMode::Stream, false));
        assert!(!in_schedule_window(115, Some(100), CacheMode::Stream, false));
        // precache：全量在窗
        assert!(in_schedule_window(999, None, CacheMode::Precache, false));
        // online：不进调度
        assert!(!in_schedule_window(0, None, CacheMode::Online, false));
        // P4 live：precache 退化为 stream 窗口（直播无全量预取概念）
        assert!(!in_schedule_window(999, Some(100), CacheMode::Precache, true));
        assert!(in_schedule_window(114, Some(100), CacheMode::Precache, true));
        // live 不影响 stream/online 语义
        assert!(in_schedule_window(114, Some(100), CacheMode::Stream, true));
        assert!(!in_schedule_window(0, None, CacheMode::Online, true));
    }

    /// P68：moov 预取分片区间（精确尾部区间 → 覆盖全部分块；未知 → 保底末块；faststart → 不预取）
    #[test]
    fn moov_prefetch_range_calc() {
        let chunk = 1024 * 1024;
        let len = 100 * 1024 * 1024;
        // faststart：不预取
        assert_eq!(moov_prefetch_seq_range(true, None, len, chunk), None);
        // 尾部 moov 跨 3 块：start=97.5MiB, len=3MiB → 分片 97..=100? 100MiB=100 块 0..99
        let start = 97 * chunk + chunk / 2;
        let moov_len = 3 * chunk;
        let (a, b) = moov_prefetch_seq_range(false, Some((start, moov_len)), len, chunk).unwrap();
        assert_eq!(a, 97);
        assert_eq!(b, 99); // 被总块数夹住
        // 小 moov 只占末块
        let (a, b) =
            moov_prefetch_seq_range(false, Some((99 * chunk + 100, 500)), len, chunk).unwrap();
        assert_eq!((a, b), (99, 99));
        // 未知尾部布局：保底末块
        assert_eq!(
            moov_prefetch_seq_range(false, None, len, chunk),
            Some((99, 99))
        );
        // 超长区间被上限截断
        let (a, b) =
            moov_prefetch_seq_range(false, Some((10 * chunk, 40 * chunk)), len, chunk).unwrap();
        assert_eq!((a, b), (10, 25));
    }

    /// P68：MP4 分块几何兼容判定（4MiB 旧缓存 vs 1MiB/512KiB 新分块必须判定不一致以清理）
    #[test]
    fn mp4_geometry_change_detected() {
        let url = "https://cdn.example.com/v.mp4";
        let old = pf_parser::build_mp4_ir(url, 10 * 1024 * 1024, 4 * 1024 * 1024);
        let new = pf_parser::build_mp4_ir(url, 10 * 1024 * 1024, 1024 * 1024);
        let small = pf_parser::build_mp4_ir(url, 10 * 1024 * 1024, 512 * 1024);
        assert!(!mp4_geometry_matches(&old, &new));
        assert!(!mp4_geometry_matches(&new, &small));
        assert!(mp4_geometry_matches(&new, &new.clone()));
    }

    /// P68：seek 判定与抢占保留窗口（HLS 严格 / MP4 容忍大 Range 顺序前进）
    #[test]
    fn seek_detection_and_keep_window() {
        // HLS：顺序推进不触发，跳 >2 触发
        assert!(!is_playhead_seek(Some(Protocol::Hls), 10, 11));
        assert!(!is_playhead_seek(Some(Protocol::Hls), 10, 12));
        assert!(is_playhead_seek(Some(Protocol::Hls), 10, 13));
        assert!(!is_playhead_seek(Some(Protocol::Hls), 10, 8));
        assert!(is_playhead_seek(Some(Protocol::Hls), 10, 7));
        // MP4：向前跳 16 块内（大 Range 顺序读）不触发；回退 >2 或前进 >16 触发
        assert!(!is_playhead_seek(Some(Protocol::Mp4), 10, 26));
        assert!(is_playhead_seek(Some(Protocol::Mp4), 10, 27));
        assert!(!is_playhead_seek(Some(Protocol::Mp4), 10, 8));
        assert!(is_playhead_seek(Some(Protocol::Mp4), 10, 7));
        // 保留窗口：新锚点附近 [-4, +16] 内的在途片继续下；远离的被抢占
        assert!(in_seek_keep_window(100, Some(100), CacheMode::Precache, false));
        assert!(in_seek_keep_window(96, Some(100), CacheMode::Precache, false));
        assert!(in_seek_keep_window(116, Some(100), CacheMode::Precache, false));
        assert!(!in_seek_keep_window(95, Some(100), CacheMode::Precache, false));
        assert!(!in_seek_keep_window(117, Some(100), CacheMode::Precache, false));
        // stream 沿用窗口谓词；precache 无锚点（尚未起播）不抢占
        assert!(in_seek_keep_window(110, Some(100), CacheMode::Stream, false));
        assert!(!in_seek_keep_window(120, Some(100), CacheMode::Stream, false));
        assert!(in_seek_keep_window(999, None, CacheMode::Precache, false));
    }

    #[test]
    fn prefetch_yields_only_to_another_playing_task() {
        // 播放任务还在出网 + 本 job 是另一集的预取 → 让路
        assert!(prefetch_gives_way("task-ep4", "task-ep3", true));
        // 播放任务已下完（读本地缓存）→ 不让路，预取全速
        assert!(!prefetch_gives_way("task-ep4", "task-ep3", false));
        // 本 job 就是播放任务自己 → 永不让路（它下载的就是画面）
        assert!(!prefetch_gives_way("task-ep3", "task-ep3", true));
        // 没有播放任务（None 分支不调用，防御性语义：空 id 不等于在播）
        assert!(!prefetch_gives_way("task-ep4", "", false));
    }

    #[test]
    fn cache_mode_roundtrip_and_retain() {
        assert_eq!(CacheMode::from_str("online"), Some(CacheMode::Online));
        assert_eq!(CacheMode::from_str("stream"), Some(CacheMode::Stream));
        assert_eq!(CacheMode::from_str("precache"), Some(CacheMode::Precache));
        assert_eq!(CacheMode::from_str("xxx"), None);
        assert_eq!(CacheMode::Precache.as_str(), "precache");
        // TTL 换算：1 天 / 0 天 / 永久
        assert_eq!(retain_ms(1.0), Some(86_400_000));
        assert_eq!(retain_ms(0.0), Some(0));
        assert_eq!(retain_ms(-1.0), None);
        assert_eq!(retain_ms(f64::INFINITY), None);
    }

    // ---------- P6 IDM 动态分段 ----------

    fn todo_set(v: &[u64]) -> BTreeSet<u64> {
        v.iter().copied().collect()
    }

    /// IDM 认领源：窗口内最大连续 run（precache 全量在窗）
    #[test]
    fn idm_largest_run() {
        // precache：整段连续 → 全量一个 run
        let todo = todo_set(&(0..256).collect::<Vec<_>>());
        assert_eq!(largest_window_run(&todo, None, CacheMode::Precache, false, None), Some((0, 256)));
        // 断裂 run 取最长：[0,3) 长 3 > [10,12) 长 2 > 单点
        let todo = todo_set(&[0, 1, 2, 10, 11, 20]);
        assert_eq!(largest_window_run(&todo, None, CacheMode::Precache, false, None), Some((0, 3)));
        // stream 窗口过滤：锚点 100 → 只看 [93, 114]
        let todo = todo_set(&(0..256).collect::<Vec<_>>());
        assert_eq!(largest_window_run(&todo, Some(100), CacheMode::Stream, false, None), Some((93, 115)));
        // 窗口内全空 → None
        let todo = todo_set(&[200, 300]);
        assert_eq!(largest_window_run(&todo, Some(100), CacheMode::Stream, false, None), None);
        // 空 todo → None
        assert_eq!(largest_window_run(&todo_set(&[]), None, CacheMode::Precache, false, None), None);
    }

    /// P70：DASH 附加轨（音频）不受主轨窗口限制，窗口外也可认领
    #[test]
    fn extra_track_scheduled_outside_stream_window() {
        let todo = todo_set(&[200, 201, 202]);
        assert_eq!(largest_window_run(&todo, Some(100), CacheMode::Stream, false, None), None);
        assert_eq!(
            largest_window_run(&todo, Some(100), CacheMode::Stream, false, Some(200)),
            Some((200, 203))
        );
        let todo = todo_set(&[100, 200, 201]);
        assert_eq!(
            claim_range(&todo, Some(100), CacheMode::Stream, false, Some(200)),
            Some((100, 101))
        );
    }

    /// P70：多轨（DASH 视频 + 音频）镜像对齐要求轨道数与每轨分片数逐一相等
    #[test]
    fn aligns_multi_track_requires_same_track_layout() {
        fn seg(seq: u64) -> Segment {
            Segment {
                seq,
                duration: 2.0,
                uri: format!("https://cdn.example.com/{seq}.m4s"),
                byterange: None,
                key: None,
            }
        }
        let mk = |tracks: Vec<Vec<u64>>| MediaIR {
            tracks: tracks
                .into_iter()
                .map(|seqs| Track {
                    kind: TrackKind::Video,
                    bandwidth: None,
                    resolution: None,
                    codecs: None,
                    segments: seqs.into_iter().map(seg).collect(),
                    init_uri: None,
                    init_range: None,
                })
                .collect(),
            live: false,
            total_duration: Some(12.0),
            map_uri: None,
            map_range: None,
        };
        let a = mk(vec![vec![0, 1, 2], vec![3, 4, 5]]);
        let same = mk(vec![vec![0, 1, 2], vec![6, 7, 8]]);
        let diff_audio = mk(vec![vec![0, 1, 2], vec![3, 4]]);
        let single = mk(vec![vec![0, 1, 2]]);
        assert!(aligns(&a, &same));
        assert!(!aligns(&a, &diff_audio));
        assert!(!aligns(&a, &single));
    }

    /// P59 认领区间优先播放头之后：stream 档不从回看窗口最左端开始顺序下
    #[test]
    fn claim_range_prefers_playhead() {
        let todo = todo_set(&(0..256).collect::<Vec<_>>());
        // 锚点 100 → 从 100 起，到窗口右端 114（不含）
        assert_eq!(claim_range(&todo, Some(100), CacheMode::Stream, false, None), Some((100, 115)));
        // 锚点片已下完 → 从下一片起
        let mut todo = todo_set(&(0..256).collect::<Vec<_>>());
        todo.remove(&100);
        assert_eq!(claim_range(&todo, Some(100), CacheMode::Stream, false, None), Some((101, 115)));
        // 锚点之后窗口内无剩片 → 回落到窗口内最大 run（回看补齐）
        let todo = todo_set(&[93, 94, 95]);
        assert_eq!(claim_range(&todo, Some(100), CacheMode::Stream, false, None), Some((93, 96)));
        // 无锚点 → 与最大 run 同口径
        let todo = todo_set(&[0, 1, 2, 10, 11]);
        assert_eq!(claim_range(&todo, None, CacheMode::Precache, false, None), Some((0, 3)));
    }

    /// P61-D：precache 有播放头锚点时认领块按小块切开，让多个 worker 都贴近播放头；
    /// 无锚点/stream 保持 P59 对半分。
    #[test]
    fn focus_claim_split_and_anchor_generation() {
        // 无锚点 + 2 个空闲槽：对半分
        assert_eq!(claim_split_mid(70, 1053, None, CacheMode::Precache, 2), 70 + (983 + 1) / 2);
        // 有锚点 + precache：限制首块 24 片
        assert_eq!(claim_split_mid(70, 1053, Some(70), CacheMode::Precache, 2), 94);
        // 剩余不足 24 片：按槽位均分（切分点不超过块长度）
        assert_eq!(claim_split_mid(70, 80, Some(70), CacheMode::Precache, 2), 75);
        // 单片
        assert_eq!(claim_split_mid(70, 71, Some(70), CacheMode::Precache, 2), 71);
        // stream 模式 + 2 个空闲槽：对半分
        assert_eq!(claim_split_mid(93, 115, Some(100), CacheMode::Stream, 2), 93 + 23 / 2);
        // P67：8 片 / 4 个空闲槽 → 每块 2 片，不再切成 4/2/1/1
        assert_eq!(claim_split_mid(0, 8, None, CacheMode::Precache, 4), 2);
        // P67：8 片 / 8 个空闲槽 → 每块 1 片，多进程可瞬间铺满全部连接
        assert_eq!(claim_split_mid(0, 8, None, CacheMode::Precache, 8), 1);
        // P67：256 片 / 4 个空闲槽 → 每块 64 片，四路均衡
        assert_eq!(claim_split_mid(0, 256, None, CacheMode::Precache, 4), 64);

        // 代际：首锚点触发一次；平滑推进不触发；seek 跳变触发
        let mut st = AnchorState::default();
        let (_, g0) = sync_anchor_state(&mut st, None, CacheMode::Precache);
        assert_eq!(g0, 0);
        let (a, g1) = sync_anchor_state(&mut st, Some(70), CacheMode::Precache);
        assert_eq!((a, g1), (Some(70), 1));
        let (_, g2) = sync_anchor_state(&mut st, Some(75), CacheMode::Precache);
        assert_eq!(g2, 1);
        let (_, g3) = sync_anchor_state(&mut st, Some(120), CacheMode::Precache);
        assert_eq!(g3, 2);
        // stream 模式不依赖代际重排（窗口自身会归还出窗分片）
        let (_, g4) = sync_anchor_state(&mut st, Some(500), CacheMode::Stream);
        assert_eq!(g4, 2);
    }

    /// IDM 认领块：CAS 游标逐片取件 + 空闲窃取对半分接管
    #[test]
    fn idm_claim_and_steal() {
        let c = Claim::new(10, 20, 7);
        assert_eq!(c.take_next(), Some(10));
        assert_eq!(c.take_next(), Some(11));
        assert_eq!(c.remaining(), 8);
        // 窃取：剩余 8 ≥ 4 → 对半分，原块 [12, 16)，新块 [16, 20)
        let stolen = try_steal_claim(std::slice::from_ref(&c), IDM_STEAL_MIN, 7).unwrap();
        assert_eq!(c.stop_at.load(Ordering::Relaxed), 16);
        assert_eq!(c.remaining(), 4);
        assert_eq!(stolen.gen, 7);
        assert_eq!(stolen.take_next(), Some(16));
        // 原块耗尽
        assert_eq!(c.take_next(), Some(12));
        assert_eq!(c.take_next(), Some(13));
        assert_eq!(c.take_next(), Some(14));
        assert_eq!(c.take_next(), Some(15));
        assert_eq!(c.take_next(), None);
        // 新块耗尽
        let got: Vec<u64> = std::iter::from_fn(|| stolen.take_next()).collect();
        assert_eq!(got, vec![17, 18, 19]);
        // 剩余不足不窃取
        let small = Claim::new(0, 3, 0);
        assert!(try_steal_claim(std::slice::from_ref(&small), IDM_STEAL_MIN, 0).is_none());
    }

    #[test]
    fn adaptive_slots_halve_and_recover() {
        let a = AdaptiveSlots::new(4);
        assert_eq!(a.limit(), 4);
        // 失败减半，下限 1
        a.on_failure();
        assert_eq!(a.limit(), 2);
        a.on_failure();
        assert_eq!(a.limit(), 1);
        a.on_failure();
        assert_eq!(a.limit(), 1);
        // 连续成功满一个恢复周期才 +1，且不超过配置上限
        for _ in 0..ADAPTIVE_RECOVER_STREAK - 1 {
            a.on_success();
        }
        assert_eq!(a.limit(), 1);
        a.on_success();
        assert_eq!(a.limit(), 2);
        for _ in 0..ADAPTIVE_RECOVER_STREAK * 8 {
            a.on_success();
        }
        assert_eq!(a.limit(), 4);
        // 中途失败清零连续成功计数
        a.on_success();
        a.on_failure();
        assert_eq!(a.limit(), 2);
    }

    #[test]
    fn finished_ttl_and_lru_queries() {
        let (store, dir) = temp_store("ttl");
        let now: i64 = 1_800_000_000_000; // 固定「当前时间」
        store
            .upsert_task("t1", "u1", None, "hls", "ready", false, None, "stream", &iso_now())
            .unwrap();
        // 旧版落库的短保留期来自下载完成。
        store.conn.lock().unwrap().execute(
            "UPDATE tasks SET finished_at=?1, retain_until=?2 WHERE id='t1'",
            rusqlite::params![now - 86_400_000, now - 1000],
        ).unwrap();
        store.touch_played("t1", now - 1000);
        assert_eq!(store.cleanup_deadlines(Some("t1"), 1.0, 14.0)[0].1, now - 1000 + 14 * 86_400_000);
        store.mark_watched("t1", now - 1000).unwrap();
        assert_eq!(store.cleanup_deadlines(Some("t1"), 1.0, 14.0)[0].1, now - 1000 + 86_400_000);
        assert!(store.cleanup_deadlines(Some("t1"), -1.0, 14.0).is_empty());

        // 未播完 LRU：14 天未动
        store
            .upsert_task("t2", "u2", None, "hls", "downloading", false, None, "stream", &iso_now())
            .unwrap();
        store.touch_played("t2", now); // 活跃中，不受 LRU 影响
        let old_iso = iso_from_ms(now - 15 * 86_400_000);
        store
            .upsert_task("t3", "u3", None, "hls", "downloading", false, None, "stream", &old_iso)
            .unwrap();
        assert_eq!(store.stale_unfinished_tasks(now, (UNFINISHED_TTL_DAYS * 86_400_000.0) as i64), vec!["t3".to_string()]);

        // 容量 LRU 候选：bytes 聚合 + activity（last_played_at 优先）
        let segs: Vec<Segment> = (0..2).map(|i| seg(i, 4.0, "u")).collect();
        store.upsert_segments("t1", &segs).unwrap();
        store.mark_segment("t1", 0, "done", Some(500), Some("p"), 0);
        store.mark_segment("t1", 1, "done", Some(300), Some("p"), 0);
        let rows = store.task_bytes_by_activity();
        let t1 = rows.iter().find(|(id, _, _)| id == "t1").unwrap();
        assert_eq!(t1.1, 800);
        assert_eq!(t1.2, now - 1000); // last_played_at
        let t3 = rows.iter().find(|(id, _, _)| id == "t3").unwrap();
        assert_eq!(t3.2, now - 15 * 86_400_000); // created_at 兜底

        // series 挂接 + 级联删除
        store.upsert_series("s1", Some("剧集")).unwrap();
        store.attach_task_series("t1", "s1", 0).unwrap();
        store.mark_segment("t1", 0, "done", Some(500), Some("p"), 0);
        store.delete_task_cascade("t1");
        assert!(store.find_task_id_by_url("u1").unwrap().is_none());
        assert!(store.task_bytes_by_activity().iter().all(|(id, _, _)| id != "t1"));
        std::fs::remove_dir_all(dir).ok();
    }
}
