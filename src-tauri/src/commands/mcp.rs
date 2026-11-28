use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct McpBinaryInfo {
    pub path: String,
    pub exists: bool,
    pub version: String,
    pub source: String,
}

#[derive(Debug, Serialize)]
pub struct McpStatus {
    pub configured: bool,
    pub binary: McpBinaryInfo,
}

fn sidecar_name() -> &'static str {
    if cfg!(windows) {
        "link-searcher-mcp.exe"
    } else {
        "link-searcher-mcp"
    }
}

fn copy_executable(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::copy(src, dst)
        .map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod {}: {e}", dst.display()))?;
    }
    Ok(())
}

/// Resolve the sidecar path the same way Tauri does: next to the main binary.
///
/// AppImage mounts are ephemeral, so there we copy the sidecar into
/// `data_dir()/mcp/<version>/` and return that stable path instead.
fn resolve_binary(app: &AppHandle) -> Result<McpBinaryInfo, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "current executable has no parent directory".to_string())?;
    let candidate = dir.join(sidecar_name());
    let version = env!("CARGO_PKG_VERSION").to_string();

    if std::env::var_os("APPIMAGE").is_some() {
        let data_dir = app.state::<AppState>().data_dir.clone();
        let stable = data_dir.join("mcp").join(&version).join(sidecar_name());
        if !stable.exists() {
            copy_executable(&candidate, &stable)?;
        }
        return Ok(McpBinaryInfo {
            path: stable.to_string_lossy().into_owned(),
            exists: stable.exists(),
            version,
            source: "appimage-copy".to_string(),
        });
    }

    Ok(McpBinaryInfo {
        exists: candidate.exists(),
        path: candidate.to_string_lossy().into_owned(),
        version,
        source: "next-to-exe".to_string(),
    })
}

#[tauri::command]
pub async fn resolve_mcp_binary(app: AppHandle) -> Result<McpBinaryInfo, String> {
    tauri::async_runtime::spawn_blocking(move || resolve_binary(&app))
        .await
        .map_err(|e| format!("task failed: {e}"))?
}

#[tauri::command]
pub async fn mcp_status(app: AppHandle) -> Result<McpStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let configured = !crate::config::mcp_api_token().trim().is_empty();
        let binary = resolve_binary(&app)?;
        Ok(McpStatus { configured, binary })
    })
    .await
    .map_err(|e| format!("task failed: {e}"))?
}

/// Rotate the read-only token. Returns only `{ ok: true }` — never the token.
#[tauri::command]
pub async fn regenerate_mcp_token(app: AppHandle) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let token = uuid::Uuid::new_v4().simple().to_string();
        crate::webapi::apply_mcp_token(&app, &token)?;
        Ok(serde_json::json!({ "ok": true }))
    })
    .await
    .map_err(|e| format!("task failed: {e}"))?
}

#[derive(Debug, Serialize)]
pub struct McpSelftest {
    pub ok: bool,
    pub output: String,
    pub stderr: String,
}

/// Run the sidecar's `--selftest --json` and relay its report.
#[tauri::command]
pub async fn mcp_selftest(app: AppHandle) -> Result<McpSelftest, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let binary = resolve_binary(&app)?;
        if !binary.exists {
            return Err(format!(
                "sidecar 不存在：{}（请重新安装或运行 npm run sidecar）",
                binary.path
            ));
        }
        let mut cmd = std::process::Command::new(&binary.path);
        cmd.arg("--selftest").arg("--json");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("spawn {}: {e}", binary.path))?;
        Ok(McpSelftest {
            ok: out.status.success(),
            output: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    })
    .await
    .map_err(|e| format!("task failed: {e}"))?
}

/// Kept for tests / callers that need just the path.
pub fn expected_sidecar_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    Ok(exe
        .parent()
        .ok_or_else(|| "no parent".to_string())?
        .join(sidecar_name()))
}
