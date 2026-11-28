use clap::Parser;

/// Command line surface for the P0 spike.
///
/// P0 deliberately exposes **no** array filters (`ext` / `dir_ids`): the current
/// Web API cannot parse them (see the P0 report). They arrive in P1 together with
/// the server-side fix.
#[derive(Debug, Parser)]
#[command(
    name = "link-searcher-mcp",
    version,
    about = "MCP stdio server exposing Link-Searcher search to local LLM clients (P0 spike)"
)]
pub struct Args {
    /// Link-Searcher Web API base URL. Only https://127.0.0.1[:port] or
    /// https://[::1][:port] is accepted.
    #[arg(long, env = "LS_WEB_API_URL", value_name = "URL")]
    pub base_url: Option<String>,

    /// Token override. Prefer config.json / environment over this flag because
    /// argv is visible to other local processes.
    #[arg(long, env = "LS_MCP_API_TOKEN", hide_env_values = true)]
    pub token: Option<String>,

    /// Log filter (stderr only). Defaults to `warn`.
    #[arg(long, env = "RUST_LOG", default_value = "warn")]
    pub log_level: String,

    /// Run connectivity/compatibility checks and exit (no MCP loop).
    #[arg(long)]
    pub selftest: bool,

    /// Machine-readable selftest output.
    #[arg(long)]
    pub json: bool,

    /// P0 only: allow the existing `web_api_token` from config.json.
    /// Debug builds only; release builds do not recognise this flag.
    #[cfg(debug_assertions)]
    #[arg(long, hide = true)]
    pub dev_legacy_token: bool,

    /// P0 only: accept the self-signed Web API certificate without pinning.
    /// Debug builds only; release builds do not recognise this flag.
    #[cfg(debug_assertions)]
    #[arg(long, hide = true)]
    pub dev_insecure_tls: bool,
}

/// Validate and normalise the Web API base URL.
///
/// Deliberately strict: P0 must never send a token to anything but the local
/// Web API. No `localhost` (DNS), no userinfo, no query/fragment, no path.
pub fn strict_base_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let rest = raw
        .strip_prefix("https://")
        .ok_or_else(|| "Base URL must use https://".to_string())?;
    if rest.is_empty() {
        return Err("Base URL has no host".to_string());
    }
    if rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return Err("Base URL must not contain userinfo, query or fragment".to_string());
    }
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (rest, None),
    };
    if let Some(path) = path {
        if !path.is_empty() {
            return Err("Base URL must not contain a path".to_string());
        }
    }

    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let end = v6
            .find(']')
            .ok_or_else(|| "Base URL has malformed IPv6 host".to_string())?;
        let host = &v6[..end];
        let tail = &v6[end + 1..];
        if host != "::1" {
            return Err("Only ::1 is allowed".to_string());
        }
        if tail.is_empty() {
            ("::1", 8443)
        } else {
            let port = tail
                .strip_prefix(':')
                .ok_or_else(|| "Base URL has malformed port".to_string())?;
            ("::1", parse_port(port)?)
        }
    } else {        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if host != "127.0.0.1" {
            return Err("Only 127.0.0.1 is allowed".to_string());
        }
        let port = match port {
            Some(p) => parse_port(p)?,
            None => 8443,
        };
        ("127.0.0.1", port)
    };

    let host_part = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Ok(format!("https://{host_part}:{port}"))
}

fn parse_port(raw: &str) -> Result<u16, String> {
    let port: u16 = raw
        .parse()
        .map_err(|_| format!("Invalid port: {raw}"))?;
    if port == 0 {
        return Err("Port must be in 1..=65535".to_string());
    }
    Ok(port)
}

/// Token resolution order for P0.
///
/// `explicit` is already the union of `--token` and `LS_MCP_API_TOKEN`.
/// `allow_legacy` is the debug-only `--dev-legacy-token` switch.
pub fn pick_token(
    explicit: Option<String>,
    config_mcp: Option<String>,
    config_web: Option<String>,
    env_web: Option<String>,
    allow_legacy: bool,
) -> Result<(String, &'static str), String> {
    let clean = |v: Option<String>| {
        v.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    if let Some(t) = clean(explicit) {
        return Ok((t, "cli/env"));
    }
    if let Some(t) = clean(config_mcp) {
        return Ok((t, "config:mcp_api_token"));
    }
    if allow_legacy {
        if let Some(t) = clean(env_web) {
            return Ok((t, "env:web_api_token"));
        }
        if let Some(t) = clean(config_web) {
            return Ok((t, "config:web_api_token"));
        }
    }
    Err(
        "No MCP token available. P0 requires `--dev-legacy-token` plus an existing \
         web_api_token (or pass LS_MCP_API_TOKEN / --token)."
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::{pick_token, strict_base_url};

    #[test]
    fn base_url_accepts_only_loopback_https() {
        assert_eq!(
            strict_base_url("https://127.0.0.1:8443").unwrap(),
            "https://127.0.0.1:8443"
        );
        assert_eq!(
            strict_base_url("https://127.0.0.1").unwrap(),
            "https://127.0.0.1:8443"
        );
        assert_eq!(
            strict_base_url("https://[::1]:9443/").unwrap(),
            "https://[::1]:9443"
        );
        for bad in [
            "http://127.0.0.1:8443",
            "https://localhost:8443",
            "https://192.168.1.5:8443",
            "https://127.0.0.1:8443@evil",
            "https://127.0.0.1:8443?x=1",
            "https://127.0.0.1:8443/api",
            "https://[::2]:8443",
            "https://127.0.0.1:0",
            "https://127.0.0.1:99999",
        ] {
            assert!(strict_base_url(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn token_precedence_is_explicit_then_mcp_then_legacy() {
        let (t, src) = pick_token(
            Some("explicit".into()),
            Some("mcp".into()),
            Some("web".into()),
            None,
            true,
        )
        .unwrap();
        assert_eq!((t.as_str(), src), ("explicit", "cli/env"));

        let (t, src) = pick_token(None, Some("mcp".into()), Some("web".into()), None, true)
            .unwrap();
        assert_eq!((t.as_str(), src), ("mcp", "config:mcp_api_token"));

        assert!(pick_token(None, None, Some("web".into()), None, false).is_err());

        let (t, src) =
            pick_token(None, None, Some("web".into()), None, true).unwrap();
        assert_eq!((t.as_str(), src), ("web", "config:web_api_token"));
    }
}
