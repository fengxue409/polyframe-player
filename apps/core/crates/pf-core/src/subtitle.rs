//! P75 字幕：RPC 编排
//!
//! 职责：OpenSubtitles Key 持久化、按片名搜索、下载落盘（编码归一 UTF-8）、本地列表/删除。
//! 纯逻辑在 `pf-subtitle`（模型/客户端/编码检测），本模块只做网络编排 + 出参序列化 + 落盘。
//! 落盘目录与弹幕 ASS 同级但独立子树（`<data_root>/subtitles/`，不在 cache 子树内，避免被清理器整目录扫）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use pf_engine::TaskManager;
use pf_subtitle::{decode_to_utf8, OpenSubtitlesClient, SubtitleSearchQuery};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{error_response, ok_response};

const KEY_API_KEY: &str = "subtitle.opensubtitles.key";
/// 已下载字幕最多保留文件数（超出按 mtime 从旧到新删）
const SUBTITLE_KEEP_FILES: usize = 60;
/// 最长保留时间（秒）
const SUBTITLE_MAX_AGE_SECS: u64 = 7 * 24 * 3600;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// ---------- 参数辅助 ----------

fn str_param(p: &Value, k: &str) -> Option<String> {
    p.get(k)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
}

fn int_param(p: &Value, k: &str) -> Option<i64> {
    p.get(k).and_then(|v| v.as_i64())
}

// ---------- 落盘目录与文件治理 ----------

fn subtitle_dir(store: &pf_engine::CacheStore) -> PathBuf {
    store
        .cache_dir()
        .parent()
        .map(|p| p.join("subtitles"))
        .unwrap_or_else(|| PathBuf::from("subtitles"))
}

/// 从原始文件名提炼可读前缀（去扩展名、替换非法字符、限长），用于落盘文件名可读性
fn sanitize_stem(name: &str) -> String {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let out: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect::<String>()
        .trim_matches(|c: char| c == ' ' || c == '.')
        .to_string();
    if out.is_empty() {
        "subtitle".to_string()
    } else {
        out
    }
}

/// 从文件名推断扩展名（小写，默认 srt）
fn ext_of(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "srt" | "ass" | "ssa" | "sub" | "vtt"))
        .unwrap_or_else(|| "srt".to_string())
}

struct SubEntry {
    path: PathBuf,
    mtime: u64,
    size: u64,
}

fn sub_entries(dir: &Path) -> Vec<SubEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()).is_none() {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        out.push(SubEntry {
            path,
            mtime,
            size: meta.len(),
        });
    }
    out
}

/// 清理：先删超期的，再按「最新在前」只留 `keep` 个。返回 `(删除数, 释放字节)`。
fn clean_subtitle_cache(dir: &Path, keep: usize, max_age_secs: u64) -> (usize, u64) {
    let mut e = sub_entries(dir);
    if e.is_empty() {
        return (0, 0);
    }
    e.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    let now = now_ms() / 1000;
    let mut removed = 0usize;
    let mut freed = 0u64;
    for (idx, x) in e.iter().enumerate() {
        let too_old = max_age_secs > 0 && now.saturating_sub(x.mtime) > max_age_secs;
        let over_quota = idx >= keep;
        if !(too_old || over_quota) {
            continue;
        }
        if std::fs::remove_file(&x.path).is_ok() {
            removed += 1;
            freed += x.size;
        }
    }
    (removed, freed)
}

// ---------- 出参结构 ----------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalSubtitle {
    path: String,
    /// 落盘文件名（可读）
    file: String,
    bytes: u64,
    created_at: u64,
}

// ---------- 主分发 ----------

pub async fn handle(
    rest: &str,
    params: &Value,
    id: Value,
    engine: &Arc<TaskManager>,
) -> Option<String> {
    match handle_inner(rest, params, engine).await {
        Ok(v) => Some(ok_response(id, v)),
        Err((code, msg)) if code == -32601 => {
            let _ = msg;
            None // 未识别方法交给上层报 method not found
        }
        Err((code, msg)) => Some(error_response(id, code, &msg)),
    }
}

async fn handle_inner(
    rest: &str,
    params: &Value,
    engine: &Arc<TaskManager>,
) -> Result<Value, (i32, String)> {
    let store = engine.store();
    match rest {
        "config.get" => Ok(json!({
            "key": store.setting_get(KEY_API_KEY).unwrap_or_default()
        })),

        "config.set" => {
            let key = str_param(params, "key").map(|s| s.trim().to_string()).unwrap_or_default();
            if key.chars().count() > 128 {
                return Err((-32602, "invalid params: key too long".to_string()));
            }
            store
                .setting_set(KEY_API_KEY, &key)
                .map_err(|e| (-32000, e))?;
            Ok(json!({ "key": key }))
        }

        "search" => {
            let Some(name) = str_param(params, "name").map(|s| s.trim().to_string()) else {
                return Err((-32602, "invalid params: name required".to_string()));
            };
            let key = store.setting_get(KEY_API_KEY).unwrap_or_default();
            if key.is_empty() {
                return Err((-32000, "未配置 OpenSubtitles API Key（设置 → 字幕）".to_string()));
            }
            let q = SubtitleSearchQuery {
                name,
                year: str_param(params, "year").map(|s| s.trim().to_string()),
                season: int_param(params, "season"),
                episode: int_param(params, "episode"),
            };
            let client = OpenSubtitlesClient::new(&key).map_err(|e| (-32000, e.message))?;
            let items = client.search(&q).await.map_err(|e| (-32000, e.message))?;
            Ok(json!({ "items": items }))
        }

        "download" => {
            let Some(file_id) = int_param(params, "fileId") else {
                return Err((-32602, "invalid params: fileId required".to_string()));
            };
            let key = store.setting_get(KEY_API_KEY).unwrap_or_default();
            if key.is_empty() {
                return Err((-32000, "未配置 OpenSubtitles API Key（设置 → 字幕）".to_string()));
            }
            let client = OpenSubtitlesClient::new(&key).map_err(|e| (-32000, e.message))?;
            let dl = client.download(file_id).await.map_err(|e| (-32000, e.message))?;

            // 编码归一 UTF-8，再按内容 hash 去重落盘
            let text = decode_to_utf8(&dl.bytes);
            let mut hasher = Sha256::new();
            hasher.update(text.as_bytes());
            let hash = format!("{:x}", hasher.finalize());
            let ext = ext_of(&dl.file_name);
            let stem = sanitize_stem(&dl.file_name);
            let dir = subtitle_dir(store);
            std::fs::create_dir_all(&dir).map_err(|e| (-32000, format!("创建字幕目录失败：{e}")))?;
            let file = format!("{stem}.{}.{ext}", &hash[..8.min(hash.len())]);
            let path = dir.join(&file);
            // 同内容已存在则复用，不重复写盘
            if !path.exists() {
                std::fs::write(&path, text.as_bytes()).map_err(|e| (-32000, format!("字幕落盘失败：{e}")))?;
                let _ = clean_subtitle_cache(&dir, SUBTITLE_KEEP_FILES, SUBTITLE_MAX_AGE_SECS);
            }
            Ok(json!({
                "path": path.to_string_lossy(),
                "fileName": file,
                "remaining": dl.remaining,
                // 已归一 UTF-8 的字幕文本：libmpv 用 path 走 sub-add，hls.js 用 content 转 WebVTT
                "content": text
            }))
        }

        "list" => {
            let dir = subtitle_dir(store);
            let mut files: Vec<LocalSubtitle> = sub_entries(&dir)
                .into_iter()
                .map(|x| LocalSubtitle {
                    path: x.path.to_string_lossy().to_string(),
                    file: x.path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
                    bytes: x.size,
                    created_at: x.mtime,
                })
                .collect();
            files.sort_by(|a, b| b.created_at.cmp(&a.created_at));
            Ok(json!({ "files": files }))
        }

        "remove" => {
            let Some(raw) = str_param(params, "path") else {
                return Err((-32602, "invalid params: path required".to_string()));
            };
            let dir = subtitle_dir(store);
            let dir_canon = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            let target = PathBuf::from(&raw);
            // 仅允许删除字幕目录内的文件，防路径穿越
            let target_canon = target.canonicalize();
            let allowed = target_canon
                .as_ref()
                .map(|t| t.starts_with(&dir_canon))
                .unwrap_or(false);
            if !allowed {
                return Err((-32602, "invalid params: path outside subtitle dir".to_string()));
            }
            let removed = std::fs::remove_file(&target).is_ok();
            Ok(json!({ "removed": removed }))
        }

        _ => Err((-32601, format!("method not found: subtitle.{rest}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stem_sanitizes_and_truncates() {
        assert_eq!(sanitize_stem("The.Movie.2024.1080p.WEB-DL.zh.srt"), "The.Movie.2024.1080p.WEB-DL.zh");
        assert_eq!(sanitize_stem("a/b\\c:srt"), "a_b_c_srt");
        assert_eq!(sanitize_stem("..."), "subtitle");
    }

    #[test]
    fn ext_lowercased_and_defaulted() {
        assert_eq!(ext_of("x.SRT"), "srt");
        assert_eq!(ext_of("x.ass"), "ass");
        assert_eq!(ext_of("x"), "srt");
        assert_eq!(ext_of("x.mp4"), "srt");
    }

    #[test]
    fn clean_respects_quota() {
        let dir = std::env::temp_dir().join(format!("pf-sub-test-{}", now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("c{i}.srt")), vec![b'a'; 100]).unwrap();
        }
        // 非字幕文件不删（虽然 sub_entries 会统计它，这里只验证字幕文件配额）
        let (removed, freed) = clean_subtitle_cache(&dir, 2, SUBTITLE_MAX_AGE_SECS);
        assert_eq!(removed, 3);
        assert_eq!(freed, 300);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
