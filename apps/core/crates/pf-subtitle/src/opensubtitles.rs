//! OpenSubtitles.com REST v1 客户端。
//!
//! - 鉴权：`Api-Key: <key>`（用户自配，同 TMDB Key 模式）。
//! - 搜索：`GET /subtitles?query=...`，多维度（名称/年份/季/集），按下载量排序，语言限中文系。
//! - 下载：`POST /download {file_id}` 拿临时直链 + 剩余配额，再 `GET link` 取文件（reqwest 自动解 gzip）。
//! - `PF_OPENSUBTITLES_API` 可覆盖根地址（冒烟测试用本地假站，对齐 PF_TMDB_API 手法）。

use std::time::Duration;

use serde_json::{json, Value};

use crate::model::{SubtitleCandidate, SubtitleDownload, SubtitleSearchQuery};

const DEFAULT_BASE: &str = "https://api.opensubtitles.com/api/v1";

#[derive(Debug)]
pub struct SubtitleError {
    pub kind: String,
    pub message: String,
}

impl SubtitleError {
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.to_string(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SubtitleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SubtitleError {}

pub struct OpenSubtitlesClient {
    http: reqwest::Client,
    base: String,
    api_key: String,
}

impl OpenSubtitlesClient {
    pub fn new(api_key: &str) -> Result<Self, SubtitleError> {
        let base = std::env::var("PF_OPENSUBTITLES_API")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE.to_string());
        Self::with_base(api_key, &base)
    }

    /// 指定接口根地址（测试指向本地假站）
    pub fn with_base(api_key: &str, base: &str) -> Result<Self, SubtitleError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("PolyFramePlayer/0.1 (+https://github.com/polyframe)")
            .build()
            .map_err(|e| SubtitleError::new("network", format!("HTTP 客户端初始化失败：{e}")))?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    async fn get_json(&self, path: &str, query: &[(&str, String)]) -> Result<Value, SubtitleError> {
        let resp = self
            .http
            .get(self.url(path))
            .query(query)
            .header("Api-Key", &self.api_key)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    SubtitleError::new("timeout", "OpenSubtitles 请求超时（网络不通或接口被墙）")
                } else {
                    SubtitleError::new("network", format!("OpenSubtitles 请求失败：{e}"))
                }
            })?;
        Self::check_status(resp.status().as_u16())?;
        resp.json::<Value>()
            .await
            .map_err(|e| SubtitleError::new("parse", format!("OpenSubtitles 响应解析失败：{e}")))
    }

    async fn post_json(&self, path: &str, body: Value) -> Result<Value, SubtitleError> {
        let resp = self
            .http
            .post(self.url(path))
            .header("Api-Key", &self.api_key)
            .header("Accept", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    SubtitleError::new("timeout", "OpenSubtitles 请求超时（网络不通或接口被墙）")
                } else {
                    SubtitleError::new("network", format!("OpenSubtitles 请求失败：{e}"))
                }
            })?;
        Self::check_status(resp.status().as_u16())?;
        resp.json::<Value>()
            .await
            .map_err(|e| SubtitleError::new("parse", format!("OpenSubtitles 响应解析失败：{e}")))
    }

    fn check_status(code: u16) -> Result<(), SubtitleError> {
        if code == 401 || code == 403 {
            return Err(SubtitleError::new(
                "auth",
                "OpenSubtitles 鉴权失败（API Key 无效或未开通）",
            ));
        }
        if code == 429 {
            return Err(SubtitleError::new(
                "quota",
                "OpenSubtitles 接口调用超限（免费档按天计），请稍后重试",
            ));
        }
        if !(200..300).contains(&code) {
            return Err(SubtitleError::new(
                "http",
                format!("OpenSubtitles 返回 HTTP {code}"),
            ));
        }
        Ok(())
    }

    /// 按名称（+年份/季/集）搜索字幕候选，语言限中文系
    pub async fn search(&self, q: &SubtitleSearchQuery) -> Result<Vec<SubtitleCandidate>, SubtitleError> {
        if q.name.trim().is_empty() {
            return Err(SubtitleError::new("invalid", "片名不能为空"));
        }
        let mut query: Vec<(&str, String)> = vec![
            ("query", q.name.trim().to_string()),
            ("languages", "zh-cn,zh,zh-tw,zh-hans,zh-hant".to_string()),
            ("order_by", "download_count".to_string()),
            ("page", "1".to_string()),
        ];
        if let Some(y) = &q.year {
            if !y.trim().is_empty() {
                query.push(("year", y.trim().to_string()));
            }
        }
        if let Some(s) = q.season {
            query.push(("season_number", s.to_string()));
        }
        if let Some(e) = q.episode {
            query.push(("episode_number", e.to_string()));
        }

        let body = self.get_json("/subtitles", &query).await?;
        let Some(data) = body.get("data").and_then(|d| d.as_array()) else {
            return Err(SubtitleError::new("parse", "OpenSubtitles 响应缺少 data"));
        };
        let mut out = Vec::new();
        for item in data {
            let attrs = item.get("attributes");
            let Some(file_id) = attrs
                .and_then(|a| a.get("files"))
                .and_then(|f| f.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("file_id"))
                .and_then(|v| v.as_i64())
            else {
                continue;
            };
            let file_name = attrs
                .and_then(|a| a.get("files"))
                .and_then(|f| f.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("file_name"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let language = attrs
                .and_then(|a| a.get("language"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let download_count = attrs
                .and_then(|a| a.get("download_count"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let release = attrs
                .and_then(|a| a.get("release"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            out.push(SubtitleCandidate {
                file_id,
                language: language.to_string(),
                download_count,
                release: release.to_string(),
                file_name: file_name.to_string(),
                source: "opensubtitles".to_string(),
            });
        }
        Ok(out)
    }

    /// 下载字幕文件：`bytes` 已解压，`remaining` 为当日剩余配额
    pub async fn download(&self, file_id: i64) -> Result<SubtitleDownload, SubtitleError> {
        let body = self.post_json("/download", json!({ "file_id": file_id })).await?;
        let Some(link) = body.get("link").and_then(|v| v.as_str()) else {
            return Err(SubtitleError::new(
                "parse",
                "OpenSubtitles 下载响应缺少 link",
            ));
        };
        let file_name = body
            .get("file_name")
            .and_then(|v| v.as_str())
            .unwrap_or("subtitle.srt")
            .to_string();
        let remaining = body.get("remaining").and_then(|v| v.as_i64());

        let resp = self
            .http
            .get(link)
            .send()
            .await
            .map_err(|e| SubtitleError::new("network", format!("字幕文件下载失败：{e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(SubtitleError::new(
                "http",
                format!("字幕文件下载失败：HTTP {}", status.as_u16()),
            ));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| SubtitleError::new("network", format!("字幕文件读取失败：{e}")))?
            .to_vec();
        Ok(SubtitleDownload {
            file_name,
            bytes,
            remaining,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// 最小 HTTP 假站：`/subtitles` 搜索、`/download` 下载、`/file/sub1` 字幕文本。
    /// 返回 `(base_url, join_handle)`，base 用 `with_base` 指给客户端。
    async fn spawn_fake_api() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let _ = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await;
                    let req = String::from_utf8_lossy(&buf);
                    let first = req.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let full_path = parts.next().unwrap_or("/");
                    let path = full_path.split('?').next().unwrap_or("/");
                    let (status, content_type, body) = match (method, path) {
                        ("GET", "/subtitles") => (
                            "200 OK",
                            "application/json",
                            r#"{"data":[{"attributes":{"language":"zh-cn","download_count":150,"release":"The.Movie.2024.1080p.WEB-DL","files":[{"file_id":1001,"file_name":"The.Movie.2024.zh.srt"}]}}]}"#.to_string(),
                        ),
                        ("POST", "/download") => (
                            "200 OK",
                            "application/json",
                            format!(r#"{{"link":"http://127.0.0.1:{port}/file/sub1","file_name":"The.Movie.2024.zh.srt","requests":1,"remaining":19}}"#),
                        ),
                        ("GET", "/file/sub1") => (
                            "200 OK",
                            "text/plain",
                            "1\n00:00:01,000 --> 00:00:02,000\n你好\n".to_string(),
                        ),
                        _ => ("404 Not Found", "application/json", "{}".to_string()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[tokio::test]
    async fn rejects_empty_query() {
        let q = SubtitleSearchQuery {
            name: "  ".to_string(),
            ..Default::default()
        };
        let client = OpenSubtitlesClient::with_base("dummy", "http://127.0.0.1:1").unwrap();
        // search 会先校验 name 为空 → 在发请求前就返回 invalid
        let err = client.search(&q).await.unwrap_err();
        assert_eq!(err.kind, "invalid");
    }

    #[tokio::test]
    async fn search_parses_candidates() {
        let (base, _h) = spawn_fake_api().await;
        let client = OpenSubtitlesClient::with_base("test-key", &base).unwrap();
        let q = SubtitleSearchQuery {
            name: "The Movie".into(),
            year: Some("2024".into()),
            ..Default::default()
        };
        let items = client.search(&q).await.unwrap();
        assert_eq!(items.len(), 1);
        let c = &items[0];
        assert_eq!(c.file_id, 1001);
        assert_eq!(c.language, "zh-cn");
        assert_eq!(c.download_count, 150);
        assert_eq!(c.release, "The.Movie.2024.1080p.WEB-DL");
        assert_eq!(c.file_name, "The.Movie.2024.zh.srt");
        assert_eq!(c.source, "opensubtitles");
    }

    #[tokio::test]
    async fn download_parses_and_fetches_content() {
        let (base, _h) = spawn_fake_api().await;
        let client = OpenSubtitlesClient::with_base("test-key", &base).unwrap();
        let dl = client.download(1001).await.unwrap();
        assert_eq!(dl.file_name, "The.Movie.2024.zh.srt");
        assert_eq!(dl.remaining, Some(19));
        let text = String::from_utf8_lossy(&dl.bytes);
        assert!(text.contains("你好"));
        assert!(text.contains("-->"));
    }

    #[test]
    fn check_status_maps_errors() {
        assert_eq!(OpenSubtitlesClient::check_status(401).unwrap_err().kind, "auth");
        assert_eq!(OpenSubtitlesClient::check_status(403).unwrap_err().kind, "auth");
        assert_eq!(OpenSubtitlesClient::check_status(429).unwrap_err().kind, "quota");
        assert_eq!(OpenSubtitlesClient::check_status(500).unwrap_err().kind, "http");
        assert!(OpenSubtitlesClient::check_status(200).is_ok());
    }
}
