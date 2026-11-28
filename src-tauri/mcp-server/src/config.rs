use std::path::PathBuf;

/// Minimal view of the main app's `config.json`.
///
/// The MCP sidecar never writes this file. P0 only needs the tokens; P1 will also
/// read `data_dir` for TLS certificate pinning.
pub struct AppConfigView {
    pub mcp_api_token: Option<String>,
    pub web_api_token: Option<String>,
}

pub fn config_path() -> PathBuf {
    config_path_with(std::env::var("LS_CONFIG_DIR").ok().map(PathBuf::from))
}

fn config_path_with(override_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.join("config.json");
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".link-searcher")
        .join("config.json")
}

pub fn load() -> Result<AppConfigView, String> {
    let path = config_path();
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AppConfigView {
                mcp_api_token: None,
                web_api_token: None,
            });
        }
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
    let string_of = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };

    Ok(AppConfigView {
        mcp_api_token: string_of("mcp_api_token"),
        web_api_token: string_of("web_api_token"),
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::config_path_with;

    /// `LS_CONFIG_DIR` is the documented test/portable override; keep it wired
    /// without mutating process env in tests.
    #[test]
    fn config_dir_override_is_honoured() {
        let dir = PathBuf::from(r"D:\tmp\ls-mcp-cfg");
        assert_eq!(config_path_with(Some(dir.clone())), dir.join("config.json"));
    }
}
