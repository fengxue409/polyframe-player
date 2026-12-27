//! P61 局域网互联存储层：
//! - 设备名册 `lan_peers`
//! - 观看记录变更日志/发件箱 `history_changes` + HLC（混合逻辑时钟）与 LWW 合并
//!
//! 同一套方法在电脑（Hub）与手机（Client）两端复用：
//! 本地写入记 `source='local'`；应用远端变更记 `source='remote', synced=1` 不再回推。

use rand::Rng;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::{CacheStore, PlayHistoryRow};

/// 历史同步变更（API/日志同构，camelCase）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryChange {
    /// 变更日志序号（推送载荷可为 0；拉取响应带服务端序号）
    #[serde(default)]
    pub seq: i64,
    pub hkey: String,
    pub hlc: String,
    pub origin_device: String,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub record: Option<PlayHistoryRow>,
}

/// 拉取响应
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryFeed {
    pub changes: Vec<HistoryChange>,
    pub next_cursor: i64,
    /// true = 客户端游标过旧/服务端重置，changes 为当前全量快照
    pub reset: bool,
}

/// 每设备能力权限（缺省全开）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanPermissions {
    #[serde(default = "default_true")]
    pub sync_history: bool,
    #[serde(default = "default_true")]
    pub use_cache: bool,
}

fn default_true() -> bool {
    true
}

impl Default for LanPermissions {
    fn default() -> Self {
        Self {
            sync_history: true,
            use_cache: true,
        }
    }
}

/// P62：地址列表合并去重（primary 在前保持顺序，secondary 仅追加未出现项）
fn merge_addresses(primary: &[String], secondary: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for addr in primary.iter().chain(secondary.iter()) {
        let a = addr.trim();
        if a.is_empty() || out.iter().any(|x| x == a) {
            continue;
        }
        out.push(a.to_string());
    }
    out
}

/// 已关联设备行（PC 侧存手机，手机侧存电脑；不暴露 token_hash）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanPeerRow {
    pub id: String,
    pub name: String,
    pub platform: String,
    /// 对端角色：电脑侧记录手机为 client，手机侧记录电脑为 host
    pub role: String,
    pub permissions: LanPermissions,
    pub cert_fp: String,
    pub cert_hex: String,
    pub addresses: Vec<String>,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub last_address: Option<String>,
    pub revoked_at: Option<i64>,
}

const LAN_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lan_peers(
  peer_id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  platform TEXT NOT NULL,
  role TEXT NOT NULL,
  token_hash TEXT,
  cert_fp TEXT NOT NULL DEFAULT '',
  cert_hex TEXT NOT NULL DEFAULT '',
  permissions TEXT NOT NULL DEFAULT '{\"syncHistory\":true,\"useCache\":true}',
  addresses TEXT NOT NULL DEFAULT '[]',
  created_at INTEGER NOT NULL,
  last_seen_at INTEGER,
  last_address TEXT,
  revoked_at INTEGER
);
CREATE TABLE IF NOT EXISTS history_changes(
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  hkey TEXT NOT NULL,
  hlc TEXT NOT NULL,
  origin_device TEXT NOT NULL,
  deleted INTEGER NOT NULL DEFAULT 0,
  payload TEXT,
  source TEXT NOT NULL DEFAULT 'local',
  synced INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_changes_pending ON history_changes(synced, seq);
CREATE INDEX IF NOT EXISTS idx_history_changes_hkey ON history_changes(hkey);
";

const SET_DEVICE_ID: &str = "lan.device_id";
const SET_DEVICE_NAME: &str = "lan.device_name";
const SET_HLC_LAST: &str = "lan.hlc_last";
const SET_BACKFILLED: &str = "lan.history_backfilled";

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn setting_get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

fn setting_set(conn: &Connection, key: &str, value: &str) {
    let _ = conn.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        rusqlite::params![key, value],
    );
}

/// 本机 device_id（缺失时生成并持久化）
pub fn ensure_device_id(conn: &Connection) -> String {
    if let Some(id) = setting_get(conn, SET_DEVICE_ID).filter(|s| !s.is_empty()) {
        return id;
    }
    let id = format!("{:032x}", rand::thread_rng().gen::<u128>());
    setting_set(conn, SET_DEVICE_ID, &id);
    id
}

fn parse_clock(conn: &Connection) -> (u64, u64) {
    setting_get(conn, SET_HLC_LAST)
        .and_then(|raw| {
            let mut parts = raw.split(':');
            let ms = parts.next()?.parse::<u64>().ok()?;
            let counter = parts.next().unwrap_or("0").parse::<u64>().unwrap_or(0);
            Some((ms, counter))
        })
        .unwrap_or((0, 0))
}

fn store_clock(conn: &Connection, ms: u64, counter: u64) {
    setting_set(conn, SET_HLC_LAST, &format!("{ms}:{counter}"));
}

/// 生成下一个 HLC：ms 优先，相等或时钟回退时逻辑计数自增
pub fn next_hlc(conn: &Connection, device: &str) -> String {
    let now = now_ms().max(1) as u64;
    let (last_ms, last_counter) = parse_clock(conn);
    let (ms, counter) = if now > last_ms {
        (now, 0)
    } else {
        (last_ms, last_counter.saturating_add(1))
    };
    store_clock(conn, ms, counter);
    format_hlc(ms, counter, device)
}

/// 按指定毫秒生成 HLC（旧记录回填，保证「后播的更新」）
fn next_hlc_at(conn: &Connection, device: &str, at_ms: i64) -> String {
    let want = at_ms.max(1) as u64;
    let (last_ms, last_counter) = parse_clock(conn);
    let (ms, counter) = if want > last_ms {
        (want, 0)
    } else {
        (last_ms, last_counter.saturating_add(1))
    };
    store_clock(conn, ms, counter);
    format_hlc(ms, counter, device)
}

fn format_hlc(ms: u64, counter: u64, device: &str) -> String {
    let short: String = device.chars().take(8).collect();
    format!("{ms:013}-{counter:04}-{short}")
}

/// 收到远端 HLC 时推进本地逻辑时钟
fn observe_hlc(conn: &Connection, incoming: &str) {
    let mut parts = incoming.split('-');
    let Some(ms) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return;
    };
    let counter = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let (last_ms, last_counter) = parse_clock(conn);
    if ms > last_ms || (ms == last_ms && counter > last_counter) {
        store_clock(conn, ms, counter);
    }
}

pub fn hlc_ms(hlc: &str) -> i64 {
    hlc.split('-')
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
}

const HISTORY_ROW_SQL: &str = "SELECT hkey,title,episode_name,episode_url,site_name,api,vod_id,poster,\
    groups,group_index,position_sec,duration_sec,played_at,hlc,origin_device,deleted_at \
    FROM play_history";

fn read_row(r: &rusqlite::Row) -> rusqlite::Result<PlayHistoryRow> {
    Ok(PlayHistoryRow {
        key: r.get(0)?,
        title: r.get(1)?,
        episode_name: r.get(2)?,
        episode_url: r.get(3)?,
        site_name: r.get(4)?,
        api: r.get(5)?,
        vod_id: r.get(6)?,
        poster: r.get(7)?,
        groups: r.get(8)?,
        group_index: r.get(9)?,
        position_sec: r.get(10)?,
        duration_sec: r.get(11)?,
        played_at: r.get(12)?,
        hlc: r.get(13)?,
        origin_device: r.get(14)?,
        deleted_at: r.get(15)?,
    })
}

fn select_row(conn: &Connection, hkey: &str) -> Result<Option<PlayHistoryRow>, String> {
    conn.query_row(&format!("{HISTORY_ROW_SQL} WHERE hkey=?1"), [hkey], read_row)
        .optional()
        .map_err(|e| e.to_string())
}

fn write_row(
    conn: &Connection,
    row: &PlayHistoryRow,
    hlc: &str,
    origin_device: &str,
    updated_at: i64,
    deleted_at: Option<i64>,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO play_history(hkey,title,episode_name,episode_url,site_name,api,vod_id,poster,\
         groups,group_index,position_sec,duration_sec,played_at,updated_at,hlc,origin_device,deleted_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17) \
         ON CONFLICT(hkey) DO UPDATE SET \
           title=excluded.title, episode_name=excluded.episode_name, episode_url=excluded.episode_url,\
           site_name=excluded.site_name, api=excluded.api, vod_id=excluded.vod_id, poster=excluded.poster,\
           groups=excluded.groups, group_index=excluded.group_index,\
           position_sec=excluded.position_sec, duration_sec=excluded.duration_sec,\
           played_at=excluded.played_at, updated_at=excluded.updated_at, hlc=excluded.hlc,\
           origin_device=excluded.origin_device, deleted_at=excluded.deleted_at",
        rusqlite::params![
            row.key,
            row.title,
            row.episode_name,
            row.episode_url,
            row.site_name,
            row.api,
            row.vod_id,
            row.poster,
            row.groups,
            row.group_index,
            row.position_sec,
            row.duration_sec,
            row.played_at,
            updated_at,
            hlc,
            origin_device,
            deleted_at,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_change(
    conn: &Connection,
    hkey: &str,
    hlc: &str,
    origin_device: &str,
    deleted: bool,
    record: Option<&PlayHistoryRow>,
    source: &str,
    synced: bool,
    created_at: i64,
) -> Result<(), String> {
    let payload = match record {
        Some(row) => Some(serde_json::to_string(row).map_err(|e| e.to_string())?),
        None => None,
    };
    conn.execute(
        "INSERT INTO history_changes(hkey,hlc,origin_device,deleted,payload,source,synced,created_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        rusqlite::params![
            hkey,
            hlc,
            origin_device,
            i64::from(deleted),
            payload,
            source,
            i64::from(synced),
            created_at
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 本地写入/更新后追加一条待同步变更（在同一事务内调用）
pub(crate) fn record_local_change(
    conn: &Connection,
    row: &PlayHistoryRow,
    hlc: &str,
    origin_device: &str,
    deleted: bool,
    created_at: i64,
) -> Result<(), String> {
    append_change(conn, &row.key, hlc, origin_device, deleted, Some(row), "local", false, created_at)
}

/// 初始化 LAN 表与历史同步元数据（旧库迁移 + 旧历史回填为变更日志）
pub(crate) fn init(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(LAN_SCHEMA).map_err(|e| format!("初始化局域网表失败: {e}"))?;
    let device = ensure_device_id(conn);
    // 旧库回填 updated_at/hlc/origin_device
    let _ = conn.execute(
        "UPDATE play_history SET updated_at=played_at WHERE updated_at=0 OR updated_at IS NULL",
        [],
    );
    if setting_get(conn, SET_BACKFILLED).is_some() {
        return Ok(());
    }
    let rows: Vec<(PlayHistoryRow, Option<String>)> = {
        let mut stmt = conn
            .prepare(&format!("{HISTORY_ROW_SQL} WHERE deleted_at IS NULL ORDER BY played_at ASC"))
            .map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| {
                let row = read_row(r)?;
                let hlc: Option<String> = r.get(13)?;
                Ok((row, hlc))
            })
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };
    for (mut row, existing_hlc) in rows {
        if existing_hlc.is_some() {
            continue;
        }
        let hlc = next_hlc_at(conn, &device, row.played_at);
        row.origin_device = Some(device.clone());
        row.hlc = Some(hlc.clone());
        row.deleted_at = None;
        write_row(conn, &row, &hlc, &device, row.played_at.max(1), None)?;
        append_change(
            conn,
            &row.key,
            &hlc,
            &device,
            false,
            Some(&row),
            "local",
            false,
            row.played_at.max(1),
        )?;
    }
    setting_set(conn, SET_BACKFILLED, "1");
    Ok(())
}

impl CacheStore {
    /// 本机设备 ID
    pub fn local_device_id(&self) -> String {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        ensure_device_id(&conn)
    }

    /// 本机设备名（默认空，由 pf-lan / 设置页补齐）
    pub fn local_device_name(&self) -> String {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        setting_get(&conn, SET_DEVICE_NAME).unwrap_or_default()
    }

    pub fn set_local_device_name(&self, name: &str) -> Result<(), String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        setting_set(&conn, SET_DEVICE_NAME, name);
        Ok(())
    }

    // ---------- 历史同步 ----------

    /// 手机推送：待同步的本地变更（按 seq 升序）
    pub fn history_changes_pending(&self, limit: u32) -> Result<Vec<HistoryChange>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = conn
            .prepare(
                "SELECT seq,hkey,hlc,origin_device,deleted,payload FROM history_changes \
                 WHERE source='local' AND synced=0 ORDER BY seq ASC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([limit.max(1)], |r| {
                let payload: Option<String> = r.get(5)?;
                let record = payload.and_then(|p| serde_json::from_str::<PlayHistoryRow>(&p).ok());
                Ok(HistoryChange {
                    seq: r.get(0)?,
                    hkey: r.get(1)?,
                    hlc: r.get(2)?,
                    origin_device: r.get(3)?,
                    deleted: r.get::<_, i64>(4)? != 0,
                    record,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    /// 推送成功后标记已同步
    pub fn mark_history_changes_synced(&self, seqs: &[i64]) -> Result<usize, String> {
        if seqs.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut n = 0usize;
        for seq in seqs {
            n += tx
                .execute("UPDATE history_changes SET synced=1 WHERE seq=?1", [seq])
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(n)
    }

    /// 待推送数量
    pub fn history_pending_count(&self) -> i64 {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT COUNT(*) FROM history_changes WHERE source='local' AND synced=0",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }

    /// Hub 拉取：since 之后的变更；游标失效/服务端重建时返回全量快照并 reset=true
    pub fn history_changes_since(&self, since: i64, limit: u32) -> Result<HistoryFeed, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let max_seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq),0) FROM history_changes", [], |r| r.get(0))
            .unwrap_or(0);
        let min_seq: Option<i64> = conn
            .query_row("SELECT MIN(seq) FROM history_changes", [], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();
        let need_reset = since < 0
            || since > max_seq
            || min_seq.is_some_and(|min| min > since.saturating_add(1));
        if need_reset {
            let mut stmt = conn
                .prepare(&format!(
                    "{HISTORY_ROW_SQL} WHERE deleted_at IS NULL ORDER BY played_at DESC LIMIT 5000"
                ))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], read_row)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let device = ensure_device_id(&conn);
            let changes = rows
                .into_iter()
                .map(|row| {
                    let hlc = row
                        .hlc
                        .clone()
                        .unwrap_or_else(|| format_hlc(row.played_at.max(1) as u64, 0, &device));
                    let origin = row.origin_device.clone().unwrap_or_else(|| device.clone());
                    HistoryChange {
                        seq: max_seq,
                        hkey: row.key.clone(),
                        hlc,
                        origin_device: origin,
                        deleted: false,
                        record: Some(row),
                    }
                })
                .collect();
            return Ok(HistoryFeed { changes, next_cursor: max_seq, reset: true });
        }

        let mut stmt = conn
            .prepare(
                "SELECT seq,hkey,hlc,origin_device,deleted,payload FROM history_changes \
                 WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let mut changes: Vec<HistoryChange> = stmt
            .query_map(rusqlite::params![since, limit.max(1)], |r| {
                let payload: Option<String> = r.get(5)?;
                let record = payload.and_then(|p| serde_json::from_str::<PlayHistoryRow>(&p).ok());
                Ok(HistoryChange {
                    seq: r.get(0)?,
                    hkey: r.get(1)?,
                    hlc: r.get(2)?,
                    origin_device: r.get(3)?,
                    deleted: r.get::<_, i64>(4)? != 0,
                    record,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let next_cursor = changes.last().map(|c| c.seq).unwrap_or(since);
        changes.shrink_to_fit();
        Ok(HistoryFeed { changes, next_cursor, reset: false })
    }

    /// 应用一条远端历史变更（HLC LWW + 墓碑；幂等）。返回是否实际生效。
    pub fn apply_remote_history_change(&self, incoming: &HistoryChange) -> Result<bool, String> {
        if incoming.hkey.trim().is_empty() || incoming.hlc.trim().is_empty() {
            return Err("invalid history change".into());
        }
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let existing = select_row(&tx, &incoming.hkey)?;
        if let Some(cur) = existing.as_ref().and_then(|r| r.hlc.as_deref()) {
            if cur >= incoming.hlc.as_str() {
                return Ok(false);
            }
        }
        observe_hlc(&tx, &incoming.hlc);
        let now = now_ms();
        let device = ensure_device_id(&tx);
        let mut row = match (&incoming.record, existing) {
            (Some(rec), _) => {
                let mut r = rec.clone();
                r.key = incoming.hkey.clone();
                r
            }
            (None, Some(prev)) => prev,
            (None, None) => {
                if incoming.deleted {
                    return Ok(false);
                }
                return Err("history change missing record".into());
            }
        };
        if row.played_at <= 0 {
            row.played_at = now;
        }
        row.origin_device = Some(incoming.origin_device.clone());
        row.hlc = Some(incoming.hlc.clone());
        row.deleted_at = incoming.deleted.then_some(now);
        write_row(&tx, &row, &incoming.hlc, &incoming.origin_device, now, row.deleted_at)?;
        if row.origin_device.is_none() {
            row.origin_device = Some(device);
        }
        append_change(
            &tx,
            &incoming.hkey,
            &incoming.hlc,
            &incoming.origin_device,
            incoming.deleted,
            Some(&row),
            "remote",
            true,
            now,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(true)
    }

    // ---------- 设备名册 ----------

    pub fn lan_list_peers(&self) -> Result<Vec<LanPeerRow>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = conn
            .prepare(
                "SELECT peer_id,name,platform,role,cert_fp,cert_hex,permissions,addresses,\
                 created_at,last_seen_at,last_address,revoked_at FROM lan_peers \
                 WHERE revoked_at IS NULL ORDER BY created_at ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let perms_raw: String = r.get(6)?;
                let permissions: LanPermissions =
                    serde_json::from_str(&perms_raw).unwrap_or_default();
                let addrs_raw: String = r.get(7)?;
                let addresses: Vec<String> = serde_json::from_str(&addrs_raw).unwrap_or_default();
                Ok(LanPeerRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    platform: r.get(2)?,
                    role: r.get(3)?,
                    cert_fp: r.get(4)?,
                    cert_hex: r.get(5)?,
                    permissions,
                    addresses,
                    created_at: r.get(8)?,
                    last_seen_at: r.get(9)?,
                    last_address: r.get(10)?,
                    revoked_at: r.get(11)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn lan_get_peer(&self, peer_id: &str) -> Result<Option<LanPeerRow>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT peer_id,name,platform,role,cert_fp,cert_hex,permissions,addresses,\
             created_at,last_seen_at,last_address,revoked_at FROM lan_peers WHERE peer_id=?1 AND revoked_at IS NULL",
            [peer_id],
            Self::row_to_peer,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    fn row_to_peer(r: &rusqlite::Row) -> rusqlite::Result<LanPeerRow> {
        let perms_raw: String = r.get(6)?;
        let permissions: LanPermissions = serde_json::from_str(&perms_raw).unwrap_or_default();
        let addrs_raw: String = r.get(7)?;
        let addresses: Vec<String> = serde_json::from_str(&addrs_raw).unwrap_or_default();
        Ok(LanPeerRow {
            id: r.get(0)?,
            name: r.get(1)?,
            platform: r.get(2)?,
            role: r.get(3)?,
            cert_fp: r.get(4)?,
            cert_hex: r.get(5)?,
            permissions,
            addresses,
            created_at: r.get(8)?,
            last_seen_at: r.get(9)?,
            last_address: r.get(10)?,
            revoked_at: r.get(11)?,
        })
    }

    /// 新增/更新已关联设备（PC 侧传 token_hash；手机侧 token_hash=None）
    /// P62 合并语义：证书新值为空保留旧值；地址合并去重（保留已有 + 追加新地址）；
    /// permissions 按本次传入更新（主机侧授权语义）。
    #[allow(clippy::too_many_arguments)]
    pub fn lan_upsert_peer(
        &self,
        peer_id: &str,
        name: &str,
        platform: &str,
        role: &str,
        token_hash: Option<&str>,
        cert_fp: &str,
        cert_hex: &str,
        permissions: &LanPermissions,
        addresses: &[String],
    ) -> Result<LanPeerRow, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_ms();
        let perms = serde_json::to_string(permissions).unwrap_or_else(|_| "{}".into());
        let existing_addrs: Option<String> = conn
            .query_row(
                "SELECT addresses FROM lan_peers WHERE peer_id=?1",
                [peer_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let merged = match existing_addrs
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        {
            Some(old) => merge_addresses(&old, addresses),
            None => addresses.to_vec(),
        };
        let addrs = serde_json::to_string(&merged).unwrap_or_else(|_| "[]".into());
        let last_addr = addresses.first().cloned();
        conn.execute(
            "INSERT INTO lan_peers(peer_id,name,platform,role,token_hash,cert_fp,cert_hex,permissions,addresses,created_at,last_seen_at,last_address) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,NULL,?11)\
             ON CONFLICT(peer_id) DO UPDATE SET name=excluded.name, platform=excluded.platform, role=excluded.role,\
               token_hash=COALESCE(excluded.token_hash, lan_peers.token_hash),\
               cert_fp=CASE WHEN excluded.cert_fp != '' THEN excluded.cert_fp ELSE lan_peers.cert_fp END,\
               cert_hex=CASE WHEN excluded.cert_hex != '' THEN excluded.cert_hex ELSE lan_peers.cert_hex END,\
               permissions=excluded.permissions, addresses=excluded.addresses,\
               revoked_at=NULL",
            rusqlite::params![
                peer_id,
                name,
                platform,
                role,
                token_hash,
                cert_fp,
                cert_hex,
                perms,
                addrs,
                now,
                last_addr
            ],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.lan_get_peer(peer_id)?
            .ok_or_else(|| "关联设备写入后读取失败".to_string())
    }

    /// P62：客户端发起配对成功后写入「可作为加速来源」的对端（pull 方向）。
    /// 插入：`role='host'`、默认权限、无 token_hash；
    /// 已存在（例如本机先前作为主机批准过同一设备）：只更新名称/平台/角色、补齐非空证书、
    /// 地址合并去重（新地址置前），保留既有 `token_hash` 与 `permissions`。
    pub fn lan_upsert_pull_peer(
        &self,
        peer_id: &str,
        name: &str,
        platform: &str,
        cert_fp: &str,
        cert_hex: &str,
        addresses: &[String],
    ) -> Result<LanPeerRow, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_ms();
        let existing_addrs: Option<String> = conn
            .query_row(
                "SELECT addresses FROM lan_peers WHERE peer_id=?1",
                [peer_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let merged = match existing_addrs
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        {
            Some(old) => merge_addresses(addresses, &old),
            None => addresses.to_vec(),
        };
        let addrs = serde_json::to_string(&merged).unwrap_or_else(|_| "[]".into());
        let last_addr = addresses.first().cloned();
        let perms = serde_json::to_string(&LanPermissions::default()).unwrap_or_else(|_| "{}".into());
        conn.execute(
            "INSERT INTO lan_peers(peer_id,name,platform,role,token_hash,cert_fp,cert_hex,permissions,addresses,created_at,last_seen_at,last_address) \
             VALUES(?1,?2,?3,'host',NULL,?4,?5,?6,?7,?8,NULL,?9)\
             ON CONFLICT(peer_id) DO UPDATE SET name=excluded.name, platform=excluded.platform, role='host',\
               cert_fp=CASE WHEN excluded.cert_fp != '' THEN excluded.cert_fp ELSE lan_peers.cert_fp END,\
               cert_hex=CASE WHEN excluded.cert_hex != '' THEN excluded.cert_hex ELSE lan_peers.cert_hex END,\
               addresses=excluded.addresses,\
               last_address=COALESCE(lan_peers.last_address, excluded.last_address),\
               revoked_at=NULL",
            rusqlite::params![
                peer_id,
                name,
                platform,
                cert_fp,
                cert_hex,
                perms,
                addrs,
                now,
                last_addr
            ],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.lan_get_peer(peer_id)?
            .ok_or_else(|| "关联设备写入后读取失败".to_string())
    }

    /// 按 token 哈希查设备（未吊销）
    pub fn lan_peer_by_token_hash(&self, token_hash: &str) -> Result<Option<LanPeerRow>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT peer_id,name,platform,role,cert_fp,cert_hex,permissions,addresses,\
             created_at,last_seen_at,last_address,revoked_at FROM lan_peers \
             WHERE token_hash=?1 AND revoked_at IS NULL",
            [token_hash],
            Self::row_to_peer,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 读取 token 哈希（诊断/测试用）
    pub fn lan_peer_token_hash(&self, peer_id: &str) -> Result<Option<String>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT token_hash FROM lan_peers WHERE peer_id=?1",
            [peer_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
        .map(|v| v.flatten())
    }

    pub fn lan_touch_peer(&self, peer_id: &str, address: Option<&str>) -> Result<(), String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "UPDATE lan_peers SET last_seen_at=?2, last_address=COALESCE(?3,last_address) WHERE peer_id=?1",
            rusqlite::params![peer_id, now_ms(), address],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn lan_update_peer(
        &self,
        peer_id: &str,
        name: Option<&str>,
        permissions: Option<&LanPermissions>,
        addresses: Option<&[String]>,
    ) -> Result<Option<LanPeerRow>, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(name) = name.filter(|s| !s.trim().is_empty()) {
            conn.execute("UPDATE lan_peers SET name=?2 WHERE peer_id=?1", rusqlite::params![peer_id, name.trim()])
                .map_err(|e| e.to_string())?;
        }
        if let Some(permissions) = permissions {
            let raw = serde_json::to_string(permissions).map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE lan_peers SET permissions=?2 WHERE peer_id=?1",
                rusqlite::params![peer_id, raw],
            )
            .map_err(|e| e.to_string())?;
        }
        if let Some(addresses) = addresses {
            let raw = serde_json::to_string(addresses).map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE lan_peers SET addresses=?2, last_address=COALESCE(?3,last_address) WHERE peer_id=?1",
                rusqlite::params![peer_id, raw, addresses.first()],
            )
            .map_err(|e| e.to_string())?;
        }
        drop(conn);
        self.lan_get_peer(peer_id)
    }

    pub fn lan_remove_peer(&self, peer_id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let n = conn
            .execute("DELETE FROM lan_peers WHERE peer_id=?1", [peer_id])
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }
}

// ---------- 测试 ----------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CacheStore, PlayHistoryRecord};

    fn store() -> CacheStore {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pf-lan-store-{}-{}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&dir);
        CacheStore::open(&dir.join("core.db"), dir.join("cache")).unwrap()
    }

    fn rec(key: &str, title: &str, pos: f64) -> PlayHistoryRecord {
        PlayHistoryRecord {
            key: key.into(),
            title: title.into(),
            episode_name: "第1集".into(),
            episode_url: format!("https://example.com/{key}.m3u8"),
            groups: "[]".into(),
            group_index: 0,
            position_sec: Some(pos),
            duration_sec: Some(1000.0),
            ..Default::default()
        }
    }

    #[test]
    fn local_writes_and_tombstone_are_journaled() {
        let s = store();
        let row = s.upsert_play_history(&rec("k1", "片A", 12.0)).unwrap();
        assert_eq!(row.position_sec, 12.0);
        assert_eq!(s.history_pending_count(), 1);
        s.update_play_history_progress("k1", 30.0, 1000.0).unwrap();
        assert_eq!(s.history_pending_count(), 2);
        assert!(s.delete_play_history("k1").unwrap());
        assert_eq!(s.history_pending_count(), 3);
        assert!(!s.delete_play_history("k1").unwrap());
        assert!(s.get_play_history("k1").unwrap().is_none());
        let feed = s.history_changes_since(0, 100).unwrap();
        assert_eq!(feed.changes.len(), 3);
        assert!(feed.changes[2].deleted);
        assert!(feed.changes[2].record.is_some());
    }

    #[test]
    fn lww_merges_by_hlc_and_tombstone_blocks_stale() {
        let a = store();
        let b = store();
        let row = a.upsert_play_history(&rec("k1", "片A", 100.0)).unwrap();
        let feed = a.history_changes_since(0, 100).unwrap();
        assert!(b.apply_remote_history_change(&feed.changes[0]).unwrap());
        let got = b.get_play_history("k1").unwrap().unwrap();
        assert_eq!(got.position_sec, 100.0);
        assert_eq!(got.title, "片A");

        // 旧变更重复应用：幂等忽略
        assert!(!b.apply_remote_history_change(&feed.changes[0]).unwrap());

        // B 本地前进 → 推给 A 生效
        b.update_play_history_progress("k1", 250.0, 1000.0).unwrap();
        let pending = b.history_changes_pending(100).unwrap();
        let last = pending.last().unwrap();
        assert!(a.apply_remote_history_change(last).unwrap());
        assert_eq!(a.get_play_history("k1").unwrap().unwrap().position_sec, 250.0);
        let _ = row;

        // B 删除 → 墓碑；A 的旧进度不能复活
        b.delete_play_history("k1").unwrap();
        let del = b.history_changes_pending(100).unwrap();
        let del = del.last().unwrap().clone();
        assert!(a.apply_remote_history_change(&del).unwrap());
        assert!(a.get_play_history("k1").unwrap().is_none());
        let old = b.history_changes_pending(100).unwrap().into_iter().find(|c| !c.deleted).unwrap();
        assert!(!a.apply_remote_history_change(&old).unwrap());
    }

    #[test]
    fn feed_cursor_and_reset_snapshot() {
        let s = store();
        s.upsert_play_history(&rec("k1", "片A", 1.0)).unwrap();
        s.upsert_play_history(&rec("k2", "片B", 2.0)).unwrap();
        let all = s.history_changes_since(0, 100).unwrap();
        assert!(!all.reset);
        assert_eq!(all.changes.len(), 2);
        let cursor = all.next_cursor;
        let none = s.history_changes_since(cursor, 100).unwrap();
        assert!(none.changes.is_empty());
        assert_eq!(none.next_cursor, cursor);
        // 游标超前（服务端重建）：返回快照
        let reset = s.history_changes_since(cursor + 100, 100).unwrap();
        assert!(reset.reset);
        assert_eq!(reset.changes.len(), 2);
        assert_eq!(reset.next_cursor, cursor);
    }

    #[test]
    fn peers_roundtrip_and_permissions() {
        let s = store();
        let perms = LanPermissions::default();
        let p = s
            .lan_upsert_peer("phone1", "Xiaomi", "android", "client", Some("hashabc"), "", "", &perms, &["192.168.1.5:47890".into()])
            .unwrap();
        assert_eq!(p.name, "Xiaomi");
        assert_eq!(p.addresses.len(), 1);
        assert!(s.lan_peer_by_token_hash("hashabc").unwrap().is_some());
        assert_eq!(s.lan_peer_token_hash("phone1").unwrap().as_deref(), Some("hashabc"));
        s.lan_touch_peer("phone1", Some("192.168.1.6:47890")).unwrap();
        assert!(s.lan_get_peer("phone1").unwrap().unwrap().last_seen_at.is_some());
        let new_perms = LanPermissions { sync_history: false, use_cache: true };
        let p = s.lan_update_peer("phone1", Some("新名字"), Some(&new_perms), None).unwrap().unwrap();
        assert!(!p.permissions.sync_history);
        assert_eq!(p.name, "新名字");
        assert!(s.lan_remove_peer("phone1").unwrap());
        assert!(s.lan_get_peer("phone1").unwrap().is_none());
    }

    #[test]
    fn pull_peer_upsert_preserves_host_grant_and_merges_addresses() {
        let s = store();
        // 本机先作为主机批准同一设备：保存 token_hash、证书与自定义授权
        let perms = LanPermissions { sync_history: false, use_cache: true };
        s.lan_upsert_peer(
            "pc2",
            "旧名字",
            "windows",
            "client",
            Some("hash-pc2"),
            "fp-old",
            "cert-old",
            &perms,
            &["192.168.1.8".into()],
        )
        .unwrap();
        // 本机再反向配对：只补齐来源信息，不覆盖 token_hash / permissions / 旧证书
        let p = s
            .lan_upsert_pull_peer(
                "pc2",
                "PC-2",
                "windows",
                "",
                "",
                &["192.168.1.8:47890".into(), "192.168.1.9:47890".into()],
            )
            .unwrap();
        assert_eq!(p.role, "host");
        assert_eq!(p.name, "PC-2");
        assert_eq!(p.cert_fp, "fp-old");
        assert_eq!(p.cert_hex, "cert-old");
        assert_eq!(s.lan_peer_token_hash("pc2").unwrap().as_deref(), Some("hash-pc2"));
        assert!(!p.permissions.sync_history);
        assert!(p.permissions.use_cache);
        assert_eq!(
            p.addresses,
            vec!["192.168.1.8:47890".to_string(), "192.168.1.9:47890".to_string(), "192.168.1.8".to_string()]
        );
    }

    #[test]
    fn hub_upsert_keeps_cert_and_appends_new_addresses() {
        let s = store();
        // 客户端先配对写入来源名册（含证书与带端口地址）
        s.lan_upsert_pull_peer(
            "pc1",
            "PC-1",
            "windows",
            "fp-pc1",
            "cert-pc1",
            &["192.168.1.10:47890".into()],
        )
        .unwrap();
        // 随后本机主机批准该设备的反向配对：证书为空应保留旧值，地址合并去重
        let perms = LanPermissions { sync_history: false, use_cache: false };
        let p = s
            .lan_upsert_peer(
                "pc1",
                "PC-1",
                "windows",
                "client",
                Some("hash-pc1"),
                "",
                "",
                &perms,
                &["192.168.1.10".into(), "192.168.1.10:47890".into()],
            )
            .unwrap();
        assert_eq!(p.role, "client");
        assert_eq!(p.cert_fp, "fp-pc1");
        assert_eq!(p.cert_hex, "cert-pc1");
        assert_eq!(s.lan_peer_token_hash("pc1").unwrap().as_deref(), Some("hash-pc1"));
        assert!(!p.permissions.sync_history);
        assert!(!p.permissions.use_cache);
        assert_eq!(
            p.addresses,
            vec!["192.168.1.10:47890".to_string(), "192.168.1.10".to_string()]
        );
    }

    #[test]
    fn pull_peer_insert_defaults_host_role_and_permissions() {
        let s = store();
        let p = s
            .lan_upsert_pull_peer("pc9", "PC-9", "windows", "fp9", "cert9", &["10.0.0.9:47890".into()])
            .unwrap();
        assert_eq!(p.role, "host");
        assert_eq!(p.cert_hex, "cert9");
        assert!(p.permissions.sync_history && p.permissions.use_cache);
        assert!(s.lan_peer_token_hash("pc9").unwrap().is_none());
        assert_eq!(p.addresses, vec!["10.0.0.9:47890".to_string()]);
    }
}
