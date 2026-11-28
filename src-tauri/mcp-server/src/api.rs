use std::io::Read;
#[cfg(debug_assertions)]
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

/// Upper bound for a search/list response body. P0 only uses search.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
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
            ApiError::Forbidden => {
                write!(f, "[权限不足] 只读令牌访问了白名单之外的接口")
            }
            ApiError::RouteMissing => write!(
                f,
                "[路由不存在] sidecar 与主程序版本不匹配，请升级对应组件"
            ),
            ApiError::Server(code, detail) => {
                write!(f, "[服务错误] HTTP {code}: {detail}")
            }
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
            ApiError::Protocol(msg) => {
                write!(f, "[版本不匹配] 无法解析应用响应：{msg}")
            }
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

#[derive(Debug, Deserialize, serde::Serialize)]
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

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct SearchResponse {
    pub total: u64,
    pub page: usize,
    pub page_size: usize,
    pub took_ms: u64,
    #[serde(default)]
    pub semantic_applied: bool,
    pub hits: Vec<SearchHit>,
}

pub struct Api {
    agent: ureq::Agent,
    base: String,
    token: String,
}

impl Api {
    pub fn new(base: String, token: String, insecure_tls: bool) -> Self {
        Self {
            agent: build_agent(insecure_tls),
            base,
            token,
        }
    }

    pub fn search(&self, q: &SearchQuery) -> Result<SearchResponse, ApiError> {
        let page = q.page.to_string();
        let page_size = q.limit.to_string();
        let semantic = if q.semantic { "true" } else { "false" };
        let fuzzy = if q.fuzzy { "true" } else { "false" };

        let request = self
            .agent
            .get(&format!("{}/api/search", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
            .query("q", &q.query)
            .query("page", &page)
            .query("page_size", &page_size)
            .query("semantic", semantic)
            .query("fuzzy", fuzzy)
            .query("sort", &q.sort)
            .query("sort_order", &q.sort_order);

        let response = match request.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => return Err(map_status(code, r)),
            Err(ureq::Error::Transport(t)) => {
                return Err(ApiError::Transport(t.to_string()));
            }
        };

        // With `redirects(0)` ureq may return 3xx as a normal response; never
        // follow it (the Authorization header must not leave this origin).
        if (300..400).contains(&response.status()) {
            return Err(ApiError::Redirect(response.status()));
        }

        let body = read_capped(response, MAX_BODY_BYTES)?;
        serde_json::from_str(&body).map_err(|e| {
            ApiError::Protocol(format!(
                "{e}（前 200 字符：{}）",
                clip_chars(&body, 200)
            ))
        })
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
                .and_then(|v| {
                    v.get("error")
                        .and_then(|e| e.as_str())
                        .map(str::to_string)
                })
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

/// P0-only insecure agent: accepts any certificate. Compiled in debug builds
/// only; release builds always use the normal TLS configuration.
fn build_agent(insecure_tls: bool) -> ureq::Agent {
    let builder = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(30));

    #[cfg(debug_assertions)]
    let builder = if insecure_tls {
        match insecure_tls_config() {
            Ok(config) => builder.tls_config(config),
            Err(e) => {
                log::error!("[MCP] dev TLS config failed: {e}");
                builder
            }
        }
    } else {
        builder
    };

    #[cfg(not(debug_assertions))]
    let builder = {
        let _ = insecure_tls;
        builder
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
