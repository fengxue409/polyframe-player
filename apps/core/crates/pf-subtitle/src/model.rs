//! 字幕领域模型（camelCase 与 packages/shared 同构）

use serde::{Deserialize, Serialize};

/// 字幕候选（搜索出参）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleCandidate {
    /// 下载用的文件 id（OpenSubtitles `attributes.files[].file_id`）
    pub file_id: i64,
    pub language: String,
    pub download_count: i64,
    /// 发布名/文件名（如 `The.Movie.2024.1080p.WEB-DL`）
    pub release: String,
    /// 文件原始名（如 `The.Movie.2024.zh.srt`）
    pub file_name: String,
    /// 来源标识（首期恒为 `opensubtitles`）
    pub source: String,
}

/// 字幕搜索条件
#[derive(Debug, Clone, Default)]
pub struct SubtitleSearchQuery {
    pub name: String,
    pub year: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

/// 下载结果：`bytes` 为已解压、待编码归一化的字幕原始字节
#[derive(Debug, Clone)]
pub struct SubtitleDownload {
    pub file_name: String,
    pub bytes: Vec<u8>,
    /// 当日剩余配额（OpenSubtitles 免费档约 20 次；None = 未知）
    pub remaining: Option<i64>,
}
