//! 设备身份与自签 TLS 证书（P61）
//!
//! 每个安装实例首次开启互联时生成 ECDSA P-256 自签证书，持久化在 `data_root/lan/identity/`。
//! 证书指纹（SHA-256）用于配对时固定，客户端后续只信任该证书（等价 LocalSend / KDE Connect 模式）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct Identity {
    pub device_id: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub cert_hex: String,
    pub fingerprint: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn hex_decode(raw: &str) -> Option<Vec<u8>> {
    if raw.len() % 2 != 0 {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn identity_dir(data_root: &Path) -> PathBuf {
    data_root.join("lan").join("identity")
}

impl Identity {
    /// 读取或生成证书。`device_id` 由 CacheStore 持久化提供。
    pub fn load_or_create(data_root: &Path, device_id: String) -> Result<Self, String> {
        let dir = identity_dir(data_root);
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建身份目录失败: {e}"))?;
        let cert_path = dir.join("cert.der");
        let key_path = dir.join("key.der");
        let (cert_der, key_der) = match (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            (Ok(cert), Ok(key)) if !cert.is_empty() && !key.is_empty() => (cert, key),
            _ => {
                let certified = rcgen::generate_simple_self_signed(vec![
                    "polyframe.local".to_string(),
                    "localhost".to_string(),
                ])
                .map_err(|e| format!("生成自签证书失败: {e}"))?;
                let cert_der = certified.cert.der().to_vec();
                let key_der = certified.signing_key.serialize_der();
                std::fs::write(&cert_path, &cert_der).map_err(|e| format!("写入证书失败: {e}"))?;
                std::fs::write(&key_path, &key_der).map_err(|e| format!("写入私钥失败: {e}"))?;
                (cert_der, key_der)
            }
        };
        let fingerprint = sha256_hex(&cert_der);
        let cert_hex = hex_encode(&cert_der);
        Ok(Self {
            device_id,
            cert_der,
            key_der,
            cert_hex,
            fingerprint,
        })
    }

    /// 服务端 TLS 配置（自签证书）
    pub fn server_config(&self) -> Result<Arc<rustls::ServerConfig>, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let certs = vec![rustls::pki_types::CertificateDer::from(self.cert_der.clone())];
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(self.key_der.clone()),
        );
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS 配置失败: {e}"))?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| format!("加载 TLS 证书失败: {e}"))?;
        Ok(Arc::new(cfg))
    }
}

/// 只信任固定 DER 证书的校验器（忽略主机名，因为局域网 IP 会变化）
#[derive(Debug)]
struct PinnedCertVerifier {
    cert_der: Vec<u8>,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.cert_der.as_slice() {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("证书指纹不匹配".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// 固定指定证书的 rustls 客户端配置
pub fn pinned_client_config(cert_der: &[u8]) -> Result<rustls::ClientConfig, String> {
    let provider = rustls::crypto::ring::default_provider();
    let algs = provider.signature_verification_algorithms;
    let verifier = Arc::new(PinnedCertVerifier {
        cert_der: cert_der.to_vec(),
        algs,
    });
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS 客户端配置失败: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(cfg)
}

// ---------- 手机侧 token 文件（应用私有目录，不进 SQLite/日志） ----------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PeerSecret {
    pub token: String,
    #[serde(default)]
    pub cert_hex: String,
}

fn peer_secret_dir(data_root: &Path) -> PathBuf {
    data_root.join("lan").join("peers")
}

pub fn save_peer_secret(data_root: &Path, peer_id: &str, secret: &PeerSecret) -> Result<(), String> {
    let dir = peer_secret_dir(data_root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建关联凭据目录失败: {e}"))?;
    let path = dir.join(format!("{peer_id}.json"));
    let body = serde_json::to_vec_pretty(secret).map_err(|e| e.to_string())?;
    std::fs::write(&path, body).map_err(|e| format!("保存关联凭据失败: {e}"))
}

pub fn load_peer_secret(data_root: &Path, peer_id: &str) -> Option<PeerSecret> {
    let path = peer_secret_dir(data_root).join(format!("{peer_id}.json"));
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// P62：本机持有对端 token（可用于取片/同步）——能力判定的唯一依据
pub fn peer_has_pull_secret(data_root: &Path, peer_id: &str) -> bool {
    load_peer_secret(data_root, peer_id).is_some_and(|s| !s.token.trim().is_empty())
}

pub fn remove_peer_secret(data_root: &Path, peer_id: &str) {
    let path = peer_secret_dir(data_root).join(format!("{peer_id}.json"));
    let _ = std::fs::remove_file(path);
}
