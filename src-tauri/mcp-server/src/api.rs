use std::io::Read;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Upper bound for a search/list response body.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Text windows are small; a tighter cap avoids buffering surprises.
const MAX_TEXT_BODY_BYTES: usize = 1024 * 1024;
/// Error bodies are small; never buffer an unbounded error page.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub enum ApiError {
    Auth,
    Business(String),
    Forbidden,
    RouteMissing,
    Server(u16, String),
    Redirect(u16),
    Transport(String),
    TooLarge,
    Protocol(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Auth => write!(
                f,
                "[鉴权失败] MCP 令牌与应用不一致；请重新生成令牌后重启 MCP 客户端"
            ),
            ApiError::Business(msg) => write!(f, "[业务错误] {msg}"),
            ApiError::Forbidden => write!(f, "[权限不足] 只读令牌访问了白名单之外的接口"),
            ApiError::RouteMissing => {
                write!(f, "[路由不存在] sidecar 与主程序版本不匹配，请升级对应组件")
            }
            ApiError::Server(code, detail) => write!(f, "[服务错误] HTTP {code}: {detail}"),
            ApiError::Redirect(code) => {
                write!(f, "[重定向被拒绝] HTTP {code}（不跟随重定向）")
            }
            ApiError::Transport(msg) => write!(
                f,
                "[未连接] {msg}；请确认 Link-Searcher 正在运行且 Web API 已启用"
            ),
            ApiError::TooLarge => write!(
                f,
                "[响应过大] 应用返回的内容超过 {} MiB；请缩小查询范围",
                MAX_BODY_BYTES / (1024 * 1024)
            ),
            ApiError::Protocol(msg) => write!(f, "[版本不匹配] 无法解析应用响应：{msg}"),
        }
    }
}

impl std::error::Error for ApiError {}

pub struct SearchQuery {
    pub query: String,
    pub limit: usize,
    pub page: usize,
    pub semantic: bool,
    pub fuzzy: bool,
    pub sort: String,
    pub sort_order: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SearchHit {
    pub file_id: String,
    pub file_name: String,
    pub file_ext: String,
    pub path: String,
    pub snippet: String,
    pub score: f64,
    pub mtime: i64,
    pub file_size: u64,
    #[serde(default)]
    pub duplicate_count: u64,
    #[serde(default)]
    pub duplicate_paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SearchResponse {
    pub total: u64,
    pub page: usize,
    pub page_size: usize,
    pub took_ms: u64,
    #[serde(default)]
    pub semantic_applied: bool,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DirEntry {
    pub id: String,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DirsResponse {
    pub dirs: Vec<DirEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FileItem {
    pub file_id: String,
    pub file_name: String,
    pub rel_path: String,
    pub file_ext: String,
    pub indexed: i64,
    pub file_size: u64,
    pub mtime: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub quality_score: Option<f64>,
    #[serde(default)]
    pub char_count: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FileListResponse {
    pub items: Vec<FileItem>,
    pub page: usize,
    pub page_size: usize,
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TextWindow {
    pub file_id: String,
    pub path: String,
    pub content: String,
    pub offset: usize,
    pub limit: usize,
    pub returned: usize,
    pub total_chars: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SubwordFreq {
    pub word: String,
    pub doc_freq: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TermFreqDetail {
    pub term: String,
    pub exact_doc_freq: u64,
    pub mode: String,
    #[serde(default)]
    pub subwords: Vec<SubwordFreq>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TermFreqResponse {
    pub terms: Vec<TermFreqDetail>,
}

pub struct ListFilesQuery {
    pub filter: Option<String>,
    pub ext: Option<String>,
    pub search: Option<String>,
    pub sort: String,
    pub order: String,
    pub page: usize,
    pub page_size: usize,
}

pub struct Api {
    base: String,
    agent: ureq::Agent,
    token: RwLock<String>,
}

impl Api {
    pub fn new(base: String, token: String, agent: ureq::Agent) -> Self {
        Self {
            base,
            agent,
            token: RwLock::new(token),
        }
    }

    fn token(&self) -> String {
        self.token.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Reload the MCP token from config.json after a 401. Returns true if it changed.
    fn refresh_token(&self) -> bool {
        let Ok(cfg) = crate::config::load() else {
            return false;
        };
        let Some(next) = cfg.mcp_api_token.filter(|t| !t.trim().is_empty()) else {
            return false;
        };
        let mut current = self.token.write().unwrap_or_else(|e| e.into_inner());
        if *current == next {
            return false;
        }
        *current = next;
        true
    }

    fn with_retry<T>(
        &self,
        call: impl Fn(&str) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let first = call(&self.token());
        match first {
            Err(ApiError::Auth) if self.refresh_token() => call(&self.token()),
            other => other,
        }
    }

    fn call_json(
        &self,
        method: &str,
        path: &str,
        pairs: &[(&str, String)],
        body: Option<&serde_json::Value>,
        max_bytes: usize,
    ) -> Result<serde_json::Value, ApiError> {
        self.with_retry(|token| {
            let url = format!("{}{}", self.base, path);
            let mut request = self
                .agent
                .request(method, &url)
                .set("Authorization", &format!("Bearer {token}"));
            for (key, value) in pairs {
                request = request.query(key, value);
            }
            let response = match body {
                Some(value) => {
                    let payload = serde_json::to_string(value)
                        .map_err(|e| ApiError::Protocol(e.to_string()))?;
                    request
                        .set("Content-Type", "application/json")
                        .send_string(&payload)
                }
                None => request.call(),
            };

            let response = match response {
                Ok(r) => r,
                Err(ureq::Error::Status(code, r)) => return Err(map_status(code, r)),
                Err(ureq::Error::Transport(t)) => {
                    return Err(ApiError::Transport(t.to_string()));
                }
            };
            if (300..400).contains(&response.status()) {
                return Err(ApiError::Redirect(response.status()));
            }
            let text = read_capped(response, max_bytes)?;
            serde_json::from_str(&text).map_err(|e| {
                ApiError::Protocol(format!("{e}（前 200 字符：{}）", clip_chars(&text, 200)))
            })
        })
    }

    pub fn search(&self, q: &SearchQuery) -> Result<SearchResponse, ApiError> {
        let pairs = vec![
            ("q", q.query.clone()),
            ("page", q.page.to_string()),
            ("page_size", q.limit.to_string()),
            ("semantic", q.semantic.to_string()),
            ("fuzzy", q.fuzzy.to_string()),
            ("sort", q.sort.clone()),
            ("sort_order", q.sort_order.clone()),
        ];
        let value = self.call_json("GET", "/api/search", &pairs, None, MAX_BODY_BYTES)?;
        serde_json::from_value(value).map_err(|e| ApiError::Protocol(e.to_string()))
    }

    pub fn read_document(
        &self,
        file_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<TextWindow, ApiError> {
        let path = format!("/api/files/{file_id}/text");
        let pairs = vec![
            ("offset", offset.to_string()),
            ("limit", limit.to_string()),
        ];
        let value = self.call_json("GET", &path, &pairs, None, MAX_TEXT_BODY_BYTES)?;
        serde_json::from_value(value).map_err(|e| ApiError::Protocol(e.to_string()))
    }

    pub fn list_libraries(&self) -> Result<DirsResponse, ApiError> {
        let value = self.call_json("GET", "/api/dirs", &[], None, MAX_BODY_BYTES)?;
        serde_json::from_value(value).map_err(|e| ApiError::Protocol(e.to_string()))
    }

    pub fn list_files(&self, q: &ListFilesQuery) -> Result<FileListResponse, ApiError> {
        let mut pairs: Vec<(&str, String)> = vec![
            ("sort", q.sort.clone()),
            ("order", q.order.clone()),
            ("page", q.page.to_string()),
            ("page_size", q.page_size.to_string()),
        ];
        if let Some(filter) = &q.filter {
            pairs.push(("filter", filter.clone()));
        }
        if let Some(ext) = &q.ext {
            pairs.push(("ext", ext.clone()));
        }
        if let Some(search) = &q.search {
            pairs.push(("search", search.clone()));
        }
        let value = self.call_json("GET", "/api/files", &pairs, None, MAX_BODY_BYTES)?;
        serde_json::from_value(value).map_err(|e| ApiError::Protocol(e.to_string()))
    }

    pub fn index_status(&self) -> Result<serde_json::Value, ApiError> {
        self.call_json("GET", "/api/index/status", &[], None, MAX_BODY_BYTES)
    }

    pub fn check_terms(&self, terms: &[String]) -> Result<TermFreqResponse, ApiError> {
        let body = serde_json::json!({ "terms": terms });
        let value = self.call_json(
            "POST",
            "/api/search/term-freq",
            &[],
            Some(&body),
            MAX_BODY_BYTES,
        )?;
        serde_json::from_value(value).map_err(|e| ApiError::Protocol(e.to_string()))
    }

    pub fn version(&self) -> Result<serde_json::Value, ApiError> {
        self.call_json("GET", "/api/version", &[], None, MAX_BODY_BYTES)
    }
}

fn map_status(code: u16, response: ureq::Response) -> ApiError {
    match code {
        401 => ApiError::Auth,
        403 => ApiError::Forbidden,
        404 => ApiError::RouteMissing,
        _ if (300..400).contains(&code) => ApiError::Redirect(code),
        400 => {
            let body = read_capped(response, MAX_ERROR_BODY_BYTES).unwrap_or_default();
            let detail = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or_else(|| clip_chars(&body, 500));
            ApiError::Business(detail)
        }
        _ => {
            let body = read_capped(response, MAX_ERROR_BODY_BYTES).unwrap_or_default();
            ApiError::Server(code, clip_chars(&body, 500))
        }
    }
}

fn read_capped(response: ureq::Response, max: usize) -> Result<String, ApiError> {
    let mut buf = Vec::new();
    response
        .into_reader()
        .take(max as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| ApiError::Transport(format!("读取响应失败：{e}")))?;
    if buf.len() > max {
        return Err(ApiError::TooLarge);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// Build the HTTP agent.
///
/// - redirects disabled, environment proxies disabled (always);
/// - `insecure_tls` is debug-only and exists for the P0 spike;
/// - otherwise `tls_config` is the certificate-pinned config from [`crate::tls`].
pub fn build_agent(insecure_tls: bool, tls_config: Option<Arc<rustls::ClientConfig>>) -> ureq::Agent {
    let builder = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(60));

    #[cfg(debug_assertions)]
    let builder = if insecure_tls {
        match insecure_tls_config() {
            Ok(config) => builder.tls_config(config),
            Err(e) => {
                log::error!("[MCP] dev TLS config failed: {e}");
                builder
            }
        }
    } else if let Some(config) = tls_config {
        builder.tls_config(config)
    } else {
        builder
    };

    #[cfg(not(debug_assertions))]
    let builder = {
        let _ = insecure_tls;
        match tls_config {
            Some(config) => builder.tls_config(config),
            None => builder,
        }
    };

    builder.build()
}

#[cfg(debug_assertions)]
fn insecure_tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny { provider }))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[cfg(debug_assertions)]
#[derive(Debug)]
struct AcceptAny {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

#[cfg(debug_assertions)]
impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::clip_chars;

    #[test]
    fn clipping_is_character_based() {
        assert_eq!(clip_chars("张三", 10), "张三");
        assert_eq!(clip_chars("张三李四", 2), "张三…");
    }
}
