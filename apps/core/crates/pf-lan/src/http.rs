//! 局域网 HTTP 响应辅助与客户端构建

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::{Response, StatusCode};

use crate::identity::pinned_client_config;

pub type BoxBody = http_body_util::combinators::BoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

pub fn boxed_full(bytes: Bytes) -> BoxBody {
    Full::new(bytes)
        .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { match e {} })
        .boxed()
}

pub fn json_response(status: StatusCode, value: &serde_json::Value) -> Response<BoxBody> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header("content-type", "application/json; charset=utf-8")
        .header("cache-control", "no-store")
        .body(boxed_full(Bytes::from(body)))
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}

pub fn text_response(status: StatusCode, text: &str) -> Response<BoxBody> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(boxed_full(Bytes::from(text.to_string())))
        .unwrap_or_else(|_| Response::new(boxed_full(Bytes::new())))
}

pub fn error_json(status: StatusCode, message: &str) -> Response<BoxBody> {
    json_response(status, &serde_json::json!({ "error": message }))
}

pub fn bytes_response(bytes: Vec<u8>, extra_headers: &[(&str, String)]) -> Response<BoxBody> {
    let len = bytes.len();
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/octet-stream")
        .header("content-length", len.to_string());
    for (k, v) in extra_headers {
        builder = builder.header(*k, v.as_str());
    }
    builder
        .body(boxed_full(Bytes::from(bytes)))
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}

/// 固定证书的局域网客户端（绕过系统代理，避免 LAN 流量被系统代理劫持）
pub fn pinned_client(cert_der: &[u8]) -> Result<reqwest::Client, String> {
    let tls = pinned_client_config(cert_der)?;
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .no_proxy()
        .http1_only()
        .connect_timeout(std::time::Duration::from_millis(1200))
        .pool_idle_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| format!("创建局域网客户端失败: {e}"))
}

/// 首次配对（尚无证书或用户未提供时）：仅用于配对握手，拿到证书后立即换固定证书客户端
pub fn insecure_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .no_proxy()
        .http1_only()
        .connect_timeout(std::time::Duration::from_millis(1500))
        .build()
        .map_err(|e| format!("创建配对客户端失败: {e}"))
}

pub fn build_client(cert_hex: Option<&str>) -> Result<reqwest::Client, String> {
    match cert_hex.and_then(crate::identity::hex_decode) {
        Some(der) => pinned_client(&der),
        None => insecure_client(),
    }
}

pub fn bearer_token(headers: &hyper::HeaderMap) -> Option<String> {
    let raw = headers.get("authorization")?.to_str().ok()?;
    let token = raw.strip_prefix("Bearer ").or_else(|| raw.strip_prefix("bearer "))?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}
