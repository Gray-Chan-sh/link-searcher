use std::net::{IpAddr, SocketAddr};
use std::sync::RwLock;

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::Response,
};
use tauri::Manager;

use crate::webapi::state::ApiState;

/// Which credential authenticated the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiScope {
    /// Full Web API token (WebUI / Lark bot / desktop).
    ReadWrite,
    /// MCP-only token: read endpoints + explicitly whitelisted read-only POSTs.
    ReadOnly,
}

/// In-memory MCP token, seeded from `config.json` at startup.
///
/// Single authority: the token lives only in `config.json`; this state is the
/// fast path for the auth middleware. It is never stored in `app_settings`, so
/// the generic settings APIs cannot return it.
#[derive(Debug)]
pub struct McpTokenState(RwLock<String>);

impl McpTokenState {
    pub fn new(token: String) -> Self {
        Self(RwLock::new(token))
    }

    pub fn get(&self) -> String {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set(&self, token: String) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = token;
    }

    pub fn matches(&self, candidate: &str) -> bool {
        let token = self.0.read().unwrap_or_else(|e| e.into_inner());
        !token.is_empty() && constant_time_eq(candidate, &token)
    }
}

/// Length-independent, constant-time string equality.
///
/// Used to compare bearer tokens so that response timing does not leak
/// how many leading bytes of a guess matched the real token.
pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    // Fold the length difference into the same accumulator so neither the
    // length nor the content comparison short-circuits.
    let mut diff = a.len() ^ b.len();
    let max = a.len().max(b.len());
    for i in 0..max {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

/// Bearer token auth middleware.
///
/// Accepts either the full Web API token (DB) or the MCP-only token (in-memory),
/// and records the resulting [`ApiScope`] on the request.
pub async fn bearer_auth(
    State(state): State<ApiState>,
    mut req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let header_token = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("");
    if header_token.is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }

    if let Some(mcp) = state.app_handle.try_state::<McpTokenState>()
        && mcp.matches(header_token)
    {
        req.extensions_mut().insert(ApiScope::ReadOnly);
        return Ok(next.run(req).await);
    }

    let db_token = {
        let app_state = state.app_handle.state::<crate::state::AppState>();
        app_state.db.get().ok().and_then(|conn| {
            conn.query_row::<String, _, _>(
                "SELECT value FROM app_settings WHERE key = 'web_api_token'",
                [],
                |r| r.get(0),
            )
            .ok()
        })
    };
    if let Some(db_token) = &db_token
        && constant_time_eq(header_token, db_token)
    {
        req.extensions_mut().insert(ApiScope::ReadWrite);
        return Ok(next.run(req).await);
    }
    Err(StatusCode::UNAUTHORIZED)
}

/// Read-only scope guard: runs after [`bearer_auth`].
///
/// - `ReadWrite`: pass through unchanged.
/// - `ReadOnly`: only loopback peers and the read-only allowlist pass.
/// - missing scope: fail closed.
pub async fn readonly_guard(
    State(_state): State<ApiState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    match req.extensions().get::<ApiScope>().copied() {
        Some(ApiScope::ReadWrite) => Ok(next.run(req).await),
        Some(ApiScope::ReadOnly) => {
            if !is_loopback_source(addr.ip()) {
                return Err(StatusCode::FORBIDDEN);
            }
            if !scope_allows(req.method(), req.uri().path()) {
                return Err(StatusCode::FORBIDDEN);
            }
            Ok(next.run(req).await)
        }
        None => Err(StatusCode::UNAUTHORIZED),
    }
}

/// IPv4/IPv6 loopback, including IPv4-mapped IPv6 (`::ffff:127.x`).
pub fn is_loopback_source(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Routes the MCP read-only token may call.
///
/// Deliberately narrow: no absolute-path/export/preview endpoints, no writes.
pub fn scope_allows(method: &Method, path: &str) -> bool {
    if method == Method::GET {
        if matches!(
            path,
            "/api/version"
                | "/api/search"
                | "/api/files"
                | "/api/dirs"
                | "/api/index/status"
                | "/api/ai/capabilities"
        ) {
            return true;
        }
        if let Some(rest) = path.strip_prefix("/api/files/")
            && let Some(id) = rest.strip_suffix("/text")
        {
            return !id.is_empty() && !id.contains('/');
        }
        return false;
    }

    if method == Method::POST {
        return path == "/api/search/term-freq";
    }

    false
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use axum::http::Method;

    use super::{constant_time_eq, is_loopback_source, scope_allows};

    #[test]
    fn equal_tokens_match() {
        assert!(constant_time_eq("deadbeef", "deadbeef"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn different_tokens_do_not_match() {
        assert!(!constant_time_eq("deadbeef", "deadbeee"));
        assert!(!constant_time_eq("deadbeef", "deadbee"));
        assert!(!constant_time_eq("deadbeef", "deadbeeff"));
        assert!(!constant_time_eq("", "x"));
        assert!(!constant_time_eq("x", ""));
    }

    #[test]
    fn prefix_padding_does_not_falsely_match() {
        let short = "x";
        let long = format!("x{}", "\0".repeat(255));
        assert!(!constant_time_eq(short, &long));
    }

    #[test]
    fn loopback_covers_v4_v6_and_mapped() {
        for ok in ["127.0.0.1", "127.5.5.5", "::1", "::ffff:127.0.0.1"] {
            assert!(
                is_loopback_source(ok.parse::<IpAddr>().unwrap()),
                "{ok} must be loopback"
            );
        }
        for bad in ["192.168.1.5", "10.0.0.1", "::ffff:192.168.1.5", "0.0.0.0"] {
            assert!(
                !is_loopback_source(bad.parse::<IpAddr>().unwrap()),
                "{bad} must not be loopback"
            );
        }
    }

    #[test]
    fn read_only_allowlist_is_narrow() {
        let get = Method::GET;
        for ok in [
            "/api/version",
            "/api/search",
            "/api/files",
            "/api/files/abc/text",
            "/api/dirs",
            "/api/index/status",
            "/api/ai/capabilities",
        ] {
            assert!(scope_allows(&get, ok), "{ok} must be allowed");
        }
        for bad in [
            "/api/files/abc",
            "/api/files/abc/abs-path",
            "/api/files/abc/export",
            "/api/files/abc/preview",
            "/api/settings",
            "/api/scan/trigger",
            "/api/files//text",
        ] {
            assert!(!scope_allows(&get, bad), "{bad} must be denied");
        }
        assert!(scope_allows(&Method::POST, "/api/search/term-freq"));
        assert!(!scope_allows(&Method::POST, "/api/scan/trigger"));
        assert!(!scope_allows(&Method::DELETE, "/api/search"));
    }
}
