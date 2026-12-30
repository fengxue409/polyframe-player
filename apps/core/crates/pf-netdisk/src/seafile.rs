//! Seafile 网盘适配器（Seafile Server Web API v2 / v2.1）
//!
//! 鉴权：`POST /api2/auth-token/`（username + password）换取 Account-Token；
//! 也支持用户直接粘贴已有 API Token。Seafile 11+ 要求 `Authorization: Bearer <token>`，
//! 旧版本要求 `Authorization: Token <token>` —— 这里在 `prepare()` 阶段自动探测并记入
//! `cred.extra.scheme`，后续请求沿用；遇到 401 仍会换另一种 scheme 兜底重试。
//!
//! 标识模型：Seafile 的仓库（资料库）是 UUID，文件/目录以「仓库 + 路径」定位。
//! 因此统一把 `fileId/dirId` 编码为 `{repo_id}|{绝对路径}`：
//!  - 根目录列举 → 仓库列表（每项 id = `{repo_id}|/`）
//!  - 目录列举 → `GET /api2/repos/{repo_id}/dir/?p={path}`
//!  - 播放解析 → `GET /api2/repos/{repo_id}/file/?p={path}&reuse=1` 返回 JSON 字符串直链
//!
//! 直链特性：`reuse=1` 生成的下载链接可在 1 小时内重复访问（支持 Range 拖动），
//! 按 55 分钟保守缓存；过期或 403 由本地 shim 代理自动换链。

use std::time::Duration;

use serde_json::Value;

use crate::{
    http::{client, join_url, now_ms, opt_i64, opt_str, read_limited_text, urlencode},
    AuthMode, BoxFut, Credentials, NetdiskItem, Page, PlayTarget, Provider, ProviderKind, ShareRef,
};

/// reuse=1 下载链接名义 1 小时有效；保守按 55 分钟缓存，到期前换链
const DLINK_TTL_MS: i64 = 55 * 60 * 1000;

pub struct SeafileProvider;

impl SeafileProvider {
    pub fn new() -> Self {
        Self
    }

    fn base_of(cred: &Credentials) -> Result<String, String> {
        let base = cred
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            .map(|s| s.trim_end_matches('/').to_string())
            .ok_or_else(|| "缺少 Seafile 服务器地址（baseUrl，需 http(s) 开头）".to_string())?;
        Ok(base)
    }

    fn token_of(cred: &Credentials) -> Result<String, String> {
        cred.access_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| "缺少 Seafile API Token（请填写账号密码登录，或粘贴已有 Token）".to_string())
    }

    /// 已探测到的鉴权头 scheme（旧版 Seafile 用 Token，11+ 用 Bearer）
    fn scheme_of(cred: &Credentials) -> String {
        cred.extra
            .as_ref()
            .and_then(|e| e.get("scheme"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "Token".to_string())
    }

    /// 账号密码登录 → Account-Token
    async fn login(base: &str, username: &str, password: &str) -> Result<String, String> {
        let mut resp = client()
            .post(format!("{base}/api2/auth-token/"))
            .timeout(Duration::from_secs(20))
            .form(&[("username", username), ("password", password)])
            .send()
            .await
            .map_err(|e| format!("Seafile 登录请求失败：{e}"))?;
        let status = resp.status().as_u16();
        let text = read_limited_text(&mut resp).await.unwrap_or_default();
        if !(200..300).contains(&status) {
            let brief = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("non_field_errors")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| opt_str(&v, &["detail", "error_msg", "error"]))
                })
                .unwrap_or_else(|| text.chars().take(160).collect());
            return Err(format!("Seafile 登录失败：HTTP {status} {brief}"));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("登录响应非 JSON：{e}"))?;
        opt_str(&v, &["token"]).ok_or_else(|| "Seafile 登录响应缺少 token".to_string())
    }

    /// 探测鉴权 scheme 并取账号信息（用于校验 token 与回填 user_id）
    async fn account_info(base: &str, cred: &Credentials) -> Result<(Value, &'static str), String> {
        let token = Self::token_of(cred)?;
        let url = format!("{base}/api2/account/info/");
        let mut last_err = String::new();
        for scheme in ["Token", "Bearer"] {
            let mut resp = client()
                .get(&url)
                .timeout(Duration::from_secs(20))
                .header("Authorization", format!("{scheme} {token}"))
                .send()
                .await
                .map_err(|e| format!("请求失败：{e}"))?;
            let status = resp.status().as_u16();
            let text = read_limited_text(&mut resp).await.unwrap_or_default();
            if (200..300).contains(&status) {
                let v: Value = serde_json::from_str(&text).map_err(|e| format!("响应非 JSON：{e}"))?;
                return Ok((v, scheme));
            }
            if status == 401 {
                last_err = format!("Seafile 鉴权失败：HTTP 401 {}", text.chars().take(160).collect::<String>());
                continue;
            }
            return Err(format!(
                "Seafile 账号信息请求失败：HTTP {status} {}",
                text.chars().take(160).collect::<String>()
            ));
        }
        Err(last_err)
    }

    /// 带鉴权的 GET（优先用已探测 scheme，401 时换另一种重试）
    async fn get_value(url: &str, cred: &Credentials, timeout_s: u64) -> Result<Value, String> {
        let token = Self::token_of(cred)?;
        let primary = Self::scheme_of(cred);
        let secondary = if primary.eq_ignore_ascii_case("bearer") { "Token" } else { "Bearer" };
        let mut last_err = String::new();
        for scheme in [primary.as_str(), secondary] {
            let mut resp = client()
                .get(url)
                .timeout(Duration::from_secs(timeout_s))
                .header("Authorization", format!("{scheme} {token}"))
                .send()
                .await
                .map_err(|e| format!("请求失败：{e}"))?;
            let status = resp.status().as_u16();
            let text = read_limited_text(&mut resp).await.unwrap_or_default();
            if (200..300).contains(&status) {
                if text.trim().is_empty() {
                    return Ok(Value::Null);
                }
                return serde_json::from_str(&text).map_err(|e| {
                    format!("响应非 JSON（{e}）：{}", text.chars().take(160).collect::<String>())
                });
            }
            if status == 401 {
                last_err = format!("Seafile 鉴权失败：HTTP 401 {}", text.chars().take(160).collect::<String>());
                continue;
            }
            return Err(format!(
                "Seafile 请求失败：HTTP {status} {}",
                text.chars().take(200).collect::<String>()
            ));
        }
        Err(last_err)
    }

    /// 仓库列表（根目录）
    async fn list_repos(cred: &Credentials) -> Result<Vec<NetdiskItem>, String> {
        let base = Self::base_of(cred)?;
        let v = Self::get_value(&format!("{base}/api2/repos/"), cred, 25).await?;
        let arr = v.as_array().ok_or_else(|| "Seafile 仓库列表响应格式异常".to_string())?;
        let mut out = Vec::new();
        for r in arr {
            // 加密资料库需要额外密码解密，暂不支持浏览
            if r.get("encrypted").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            let Some(repo_id) = opt_str(r, &["repo_id", "id"]) else { continue };
            if !valid_repo_id(&repo_id) {
                continue;
            }
            let name = opt_str(r, &["repo_name", "name"]).unwrap_or_else(|| repo_id.clone());
            let size = opt_i64(r, &["size"]).unwrap_or(0).max(0) as u64;
            let mtime = parse_mtime(r);
            out.push(NetdiskItem::classify(
                format!("{repo_id}|/"),
                name,
                true,
                size,
                mtime,
            ));
        }
        Ok(out)
    }
}

impl Default for SeafileProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for SeafileProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Seafile
    }
    fn name(&self) -> &'static str {
        "Seafile"
    }
    fn auth_modes(&self) -> Vec<AuthMode> {
        vec![AuthMode::Password, AuthMode::Token]
    }

    /// 账号密码登录换 token / 探测鉴权 scheme 并回填 user_id
    fn prepare<'a>(&'a self, cred: &'a mut Credentials) -> BoxFut<'a, Result<bool, String>> {
        Box::pin(async move {
            let base = Self::base_of(cred)?;
            let mut dirty = false;
            let has_token = cred
                .access_token
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if !has_token {
                let user = cred
                    .username
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "缺少 Seafile 账号（用户名或邮箱）".to_string())?;
                let pass = cred
                    .password
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "缺少 Seafile 密码".to_string())?;
                cred.access_token = Some(Self::login(&base, user, pass).await?);
                dirty = true;
            }
            let has_scheme = cred
                .extra
                .as_ref()
                .and_then(|e| e.get("scheme"))
                .and_then(Value::as_str)
                .is_some();
            let has_user = cred.user_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false);
            if !dirty && has_scheme && has_user {
                return Ok(false);
            }
            let (info, scheme) = Self::account_info(&base, cred).await?;
            let mut extra = cred.extra.clone().unwrap_or_else(|| serde_json::json!({}));
            if let Some(obj) = extra.as_object_mut() {
                obj.insert("scheme".into(), Value::String(scheme.to_string()));
            } else {
                extra = serde_json::json!({ "scheme": scheme });
            }
            cred.extra = Some(extra);
            if let Some(uid) = opt_str(&info, &["email", "name", "username"]) {
                cred.user_id = Some(uid);
            }
            Ok(true)
        })
    }

    fn verify<'a>(&'a self, cred: &'a Credentials) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move { self.list(cred, "", None, 1).await.map(|_| ()) })
    }

    fn list<'a>(
        &'a self,
        cred: &'a Credentials,
        dir_id: &'a str,
        cursor: Option<&'a str>,
        page_size: u32,
    ) -> BoxFut<'a, Result<Page, String>> {
        Box::pin(async move {
            let dir = dir_id.trim();
            // 根目录（空 / root / /）→ 仓库列表
            let mut all = if dir.is_empty() || dir == "root" || dir == "/" {
                Self::list_repos(cred).await?
            } else {
                let base = Self::base_of(cred)?;
                let (repo_id, path) = split_file_id(dir)?;
                let url = format!("{base}/api2/repos/{repo_id}/dir/?p={}", urlencode(&path));
                let v = Self::get_value(&url, cred, 25).await?;
                // /api2 返回数组；兼容 v2.1 的 { dirent_list: [...] } 形态
                let arr = v
                    .as_array()
                    .cloned()
                    .or_else(|| v.get("dirent_list").and_then(Value::as_array).cloned())
                    .ok_or_else(|| "Seafile 目录响应格式异常".to_string())?;
                let mut items = Vec::new();
                for e in &arr {
                    let name = opt_str(e, &["name", "obj_name"]).unwrap_or_default();
                    if name.is_empty() || name == "." || name == ".." {
                        continue;
                    }
                    let typ = e.get("type").and_then(Value::as_str).unwrap_or("");
                    let is_dir = typ == "dir"
                        || e.get("is_dir").and_then(Value::as_bool).unwrap_or(false);
                    let full = join_path(&path, &name);
                    let size = opt_i64(e, &["size"]).unwrap_or(0).max(0) as u64;
                    let mtime = parse_mtime(e);
                    items.push(NetdiskItem::classify(
                        format!("{repo_id}|{full}"),
                        name,
                        is_dir,
                        size,
                        mtime,
                    ));
                }
                items
            };
            // Seafile 原生接口一次返回整个目录，这里按游标（偏移量）做上层分页
            let size = page_size.clamp(1, 200) as usize;
            let offset = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
            let total = all.len();
            let end = (offset.saturating_add(size)).min(total);
            let items: Vec<NetdiskItem> = if offset < total {
                all.drain(offset..end).collect()
            } else {
                Vec::new()
            };
            let next_cursor = (end < total).then(|| end.to_string());
            Ok(Page { items, next_cursor, total: Some(total as u64) })
        })
    }

    fn resolve<'a>(&'a self, cred: &'a Credentials, file_id: &'a str) -> BoxFut<'a, Result<PlayTarget, String>> {
        Box::pin(async move {
            let base = Self::base_of(cred)?;
            let (repo_id, path) = split_file_id(file_id)?;
            if path == "/" || path.is_empty() {
                return Err("不是文件（缺少文件路径）".to_string());
            }
            // reuse=1：生成 1 小时内可重复访问的下载链接（Range 拖动必需）
            let url = format!(
                "{base}/api2/repos/{repo_id}/file/?p={}&reuse=1",
                urlencode(&path)
            );
            let v = Self::get_value(&url, cred, 25).await?;
            // 旧版返回 JSON 字符串（带引号的直链），新版可能返回 { url, exp }
            let raw = match &v {
                Value::String(s) => s.trim().to_string(),
                _ => opt_str(&v, &["url", "link", "downloadUrl"]).unwrap_or_default(),
            };
            if raw.is_empty() {
                return Err("Seafile 未返回下载链接（文件可能不存在或无权限）".to_string());
            }
            let link = join_url(&base, &raw);
            if !(link.starts_with("http://") || link.starts_with("https://")) {
                return Err("Seafile 返回的下载链接非法".to_string());
            }
            let ext = std::path::Path::new(&path)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase());
            Ok(PlayTarget {
                url: link,
                headers: vec![],
                expires_at: Some(now_ms() + DLINK_TTL_MS),
                ext,
            })
        })
    }

    fn refresh<'a>(&'a self, cred: &'a Credentials) -> BoxFut<'a, Result<Credentials, String>> {
        Box::pin(async move {
            let base = Self::base_of(cred)?;
            let user = cred.username.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let pass = cred.password.as_deref().filter(|s| !s.is_empty());
            let mut next = cred.clone();
            // 清空派生字段，让 prepare 重新探测 scheme 并拉取账号信息
            next.extra = None;
            next.user_id = None;
            if let (Some(u), Some(p)) = (user, pass) {
                next.access_token = Some(Self::login(&base, u, p).await?);
            } else if !cred
                .access_token
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
            {
                return Err("缺少 Seafile 账号密码或 API Token（请重新添加账号）".to_string());
            }
            self.prepare(&mut next).await?;
            Ok(next)
        })
    }

    fn list_share<'a>(
        &'a self,
        _cred: &'a Credentials,
        _share: &'a ShareRef,
        _dir_id: &'a str,
        _cursor: Option<&'a str>,
        _page_size: u32,
    ) -> BoxFut<'a, Result<Page, String>> {
        Box::pin(async { Err("Seafile 暂不支持分享链接直接浏览（请添加账号后浏览自己的资料库）".into()) })
    }
}

/// 仓库 id 白名单：Seafile 仓库为 UUID（十六进制 + `-`），拒绝路径注入字符
fn valid_repo_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `{repo_id}|{path}` → (repo_id, 绝对路径)
fn split_file_id(id: &str) -> Result<(String, String), String> {
    let (repo, rest) = id
        .split_once('|')
        .ok_or_else(|| "非法的 Seafile 文件标识（缺少仓库 id）".to_string())?;
    let repo = repo.trim();
    if !valid_repo_id(repo) {
        return Err("非法的 Seafile 仓库 id".to_string());
    }
    let path = if rest.is_empty() {
        "/".to_string()
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };
    Ok((repo.to_string(), path))
}

/// 目录路径 + 条目名 → 绝对路径
fn join_path(dir: &str, name: &str) -> String {
    let d = dir.trim_end_matches('/');
    if d.is_empty() {
        format!("/{name}")
    } else {
        format!("{d}/{name}")
    }
}

/// 修改时间归一为 epoch ms（Seafile 目录项为秒级整数，仓库项为 ISO 字符串）
fn parse_mtime(v: &Value) -> Option<i64> {
    if let Some(n) = opt_i64(v, &["mtime", "last_modify", "modified"]) {
        return Some(if n < 10_000_000_000 { n * 1000 } else { n });
    }
    let s = opt_str(v, &["last_modified", "modified_at"])?;
    chrono::DateTime::parse_from_rfc3339(&s)
        .ok()
        .map(|d| d.timestamp_millis())
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S")
                .ok()
                .map(|d| d.and_utc().timestamp_millis())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn split_and_join_file_ids() {
        let (repo, path) = split_file_id("0c4e9c2a-ca5f-4881-8453-164d8b819f6f|/电影/预告 片.mp4").unwrap();
        assert_eq!(repo, "0c4e9c2a-ca5f-4881-8453-164d8b819f6f");
        assert_eq!(path, "/电影/预告 片.mp4");
        // 仓库根
        let (_, root) = split_file_id("repo1|/").unwrap();
        assert_eq!(root, "/");
        // 路径中带 `|` 仍可解析（仅首个 `|` 分隔）
        let (_, p2) = split_file_id("repo1|/a|b.mp4").unwrap();
        assert_eq!(p2, "/a|b.mp4");
        // 非法仓库 id（含 `/`）被拒
        assert!(split_file_id("../x|/a.mp4").is_err());
        assert!(split_file_id("no-sep").is_err());
        assert_eq!(join_path("/", "a.mp4"), "/a.mp4");
        assert_eq!(join_path("/电影", "a.mp4"), "/电影/a.mp4");
        assert_eq!(join_path("/电影/", "a.mp4"), "/电影/a.mp4");
    }

    #[test]
    fn parse_repo_and_dirent_shapes() {
        // /api2/repos/ 仓库项
        let repo = json!({
            "type": "mine",
            "repo_id": "abc-123",
            "repo_name": "电影库",
            "size": 1024,
            "last_modified": "2026-12-01T10:20:30+08:00",
            "encrypted": false,
            "permission": "rw"
        });
        assert_eq!(opt_str(&repo, &["repo_id", "id"]).as_deref(), Some("abc-123"));
        assert_eq!(opt_str(&repo, &["repo_name", "name"]).as_deref(), Some("电影库"));
        assert!(parse_mtime(&repo).is_some());
        // 旧版仓库项（name + mtime 秒）
        let old = json!({ "id": "r2", "name": "老库", "mtime": 1_700_000_000i64, "encrypted": false });
        assert_eq!(opt_str(&old, &["repo_id", "id"]).as_deref(), Some("r2"));
        assert_eq!(parse_mtime(&old), Some(1_700_000_000_000));
        // 目录项（秒级 mtime）
        let dirent = json!({
            "type": "file",
            "id": "objid",
            "name": "第01集.mp4",
            "mtime": 1_700_000_100i64,
            "size": 2048,
            "permission": "r"
        });
        assert_eq!(parse_mtime(&dirent), Some(1_700_000_100_000));
        assert_eq!(opt_i64(&dirent, &["size"]), Some(2048));
        let dir = json!({ "type": "dir", "id": "d1", "name": "子目录", "mtime": 1_700_000_200i64 });
        assert_eq!(dir.get("type").and_then(Value::as_str), Some("dir"));
    }

    #[test]
    fn provider_metadata() {
        let p = SeafileProvider::new();
        assert_eq!(p.kind(), ProviderKind::Seafile);
        assert_eq!(p.kind().as_str(), "seafile");
        assert_eq!(ProviderKind::parse("Seafile"), Some(ProviderKind::Seafile));
        assert_eq!(p.auth_modes(), vec![AuthMode::Password, AuthMode::Token]);
        assert!(!p.supports_share());
    }
}
