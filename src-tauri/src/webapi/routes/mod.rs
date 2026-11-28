pub mod search;
pub mod files;
pub mod index;
pub mod dirs;
pub mod ai;
pub mod settings;
pub mod session;
pub mod setup;
pub mod events;
pub mod logs;
pub mod tesseract;
pub mod backup;
pub mod config;
pub mod lark;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Json},
    Router,
};
use serde::Serialize;

use crate::webapi::auth;
use crate::webapi::state::ApiState;
use crate::webapi::static_files;
#[derive(Serialize)]
pub struct ApiError {
    pub error: String,
}

pub fn default_page() -> usize {
    1
}
pub fn default_page_size() -> usize {
    20
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (StatusCode::BAD_REQUEST, Json(self)).into_response()
    }
}

/// Deserialize an optional string list from a query parameter.
///
/// Accepts two wire formats (sidecar/WebUI use the first, older clients the second):
/// - JSON array string: `["pdf","docx"]`
/// - legacy comma-separated: `pdf,docx`
///
/// Items are trimmed, empties dropped, and duplicates removed (order preserved).
pub(crate) fn deserialize_string_list<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize as _;
    use serde::de::Error as _;

    let raw = Option::<String>::deserialize(deserializer)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }

    let values: Vec<String> = if raw.starts_with('[') {
        serde_json::from_str(raw).map_err(D::Error::custom)?
    } else {
        raw.split(',').map(str::to_string).collect()
    };

    let mut seen = std::collections::HashSet::new();
    let mut cleaned = Vec::with_capacity(values.len());
    for value in values {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        if seen.insert(value.to_string()) {
            cleaned.push(value.to_string());
        }
    }
    Ok(if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    })
}

/// 目录枚举的**越界防护**（Web API 入口层）。
///
/// 实际判定在 [`crate::db::dir_config::path_within_registered_roots`] —— 桌面端
/// `list_dir_entries` / `get_dir_children` 也走同一份逻辑（2026-10-24 修复：
/// 此前桌面端不校验，浏览页「上一级」可从资料库根一路走到 `D:\`）。
pub(crate) fn ensure_within_registered_roots(
    conn: &rusqlite::Connection,
    requested: &str,
) -> Result<(), ApiError> {
    let allowed = crate::db::dir_config::path_within_registered_roots(conn, requested)
        .map_err(|e| ApiError { error: e.to_string() })?;
    if allowed {
        Ok(())
    } else {
        Err(ApiError {
            error: "path is outside the registered index roots".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ensure_within_registered_roots;

    fn db_with_root(root: &str) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().expect("in-memory db");
        crate::db::init_db(&conn).expect("schema");
        conn.execute(
            "INSERT INTO dir_config (id, path, alias, recursive, created_at, updated_at) \
             VALUES ('d1', ?1, NULL, 1, 0, 0)",
            rusqlite::params![root],
        )
        .expect("insert dir");
        conn
    }

    /// Web 端目录枚举必须被限制在已注册根之内，且拒绝 `..` 穿越。
    #[test]
    fn enumeration_guard_rejects_paths_outside_roots() {
        let root = if cfg!(windows) { r"D:\docs" } else { "/docs" };
        let conn = db_with_root(root);
        let inside = if cfg!(windows) { r"D:\docs\sub" } else { "/docs/sub" };
        let outside = if cfg!(windows) { r"D:\secret" } else { "/secret" };
        let sibling_prefix = if cfg!(windows) { r"D:\docs2" } else { "/docs2" };
        let escape = if cfg!(windows) { r"D:\docs\..\secret" } else { "/docs/../secret" };

        assert!(ensure_within_registered_roots(&conn, root).is_ok(), "根本身应放行");
        assert!(ensure_within_registered_roots(&conn, inside).is_ok(), "根之内应放行");
        assert!(ensure_within_registered_roots(&conn, outside).is_err(), "根之外必须拒绝");
        // 前缀相同的兄弟目录不能被当成"根之内"
        assert!(ensure_within_registered_roots(&conn, sibling_prefix).is_err(), "同前缀兄弟目录必须拒绝");
        assert!(ensure_within_registered_roots(&conn, escape).is_err(), "`..` 穿越必须拒绝");
        assert!(ensure_within_registered_roots(&conn, "").is_err(), "空路径必须拒绝");
    }

    /// 没有任何已注册目录时，一律拒绝（不能用"枚举整盘"当作后备）。
    #[test]
    fn enumeration_guard_rejects_when_no_root_registered() {
        let conn = rusqlite::Connection::open_in_memory().expect("in-memory db");
        crate::db::init_db(&conn).expect("schema");
        let any = if cfg!(windows) { r"D:\anything" } else { "/anything" };
        assert!(ensure_within_registered_roots(&conn, any).is_err());
    }

    /// 盘符根作为资料库（`D:\`）时，前缀判断不能被 `D://` 拼错。
    #[test]
    #[cfg(windows)]
    fn drive_root_prefix_is_handled() {
        let conn = db_with_root(r"D:\");
        assert!(ensure_within_registered_roots(&conn, r"D:\docs").is_ok());
        assert!(ensure_within_registered_roots(&conn, "D:/docs/deep").is_ok());
        assert!(ensure_within_registered_roots(&conn, r"E:\docs").is_err());
    }

    #[derive(serde::Deserialize, Debug)]
    struct ListQuery {
        #[serde(default, deserialize_with = "super::deserialize_string_list")]
        a: Option<Vec<String>>,
    }

    fn parse(json: serde_json::Value) -> Option<Vec<String>> {
        serde_json::from_value::<ListQuery>(json).expect("query").a
    }

    #[test]
    fn string_list_accepts_json_and_legacy_csv() {
        assert_eq!(
            parse(serde_json::json!({"a": "[\"pdf\",\"docx\"]"})),
            Some(vec!["pdf".to_string(), "docx".to_string()])
        );
        assert_eq!(
            parse(serde_json::json!({"a": "pdf, docx"})),
            Some(vec!["pdf".to_string(), "docx".to_string()])
        );
        assert_eq!(parse(serde_json::json!({"a": ""})), None);
        assert_eq!(parse(serde_json::json!({})), None);
    }

    #[test]
    fn string_list_handles_commas_inside_paths_via_json() {
        assert_eq!(
            parse(serde_json::json!({"a": "[\"D:\\\\a,b\",\"D:\\\\c\"]"})),
            Some(vec![r"D:\a,b".to_string(), r"D:\c".to_string()])
        );
    }

    #[test]
    fn string_list_rejects_invalid_json_arrays() {
        let err = serde_json::from_value::<ListQuery>(serde_json::json!({"a": "[\"pdf\""}));
        assert!(err.is_err());
    }
}

pub fn build_router(state: ApiState) -> Router {
    // All `/api/*` routes (including token rotation) sit behind bearer auth.
    // A forgotten token can only be reset from the desktop Settings page —
    // an unauthenticated reset endpoint would let anyone on the network
    // overwrite the token and take over the API.
    //
    // Layer order: `route_layer` added later runs first on the request, so
    // `bearer_auth` (token check) wraps `session_guard` (**在线状态记录**；阶段四起不再排他):
    // a wrong token gets 401 before any session state is touched/created.
    search::router(state.clone())
        .merge(files::router(state.clone()))
        .merge(index::router(state.clone()))
        .merge(dirs::router(state.clone()))
        .merge(ai::router(state.clone()))
        .merge(settings::router(state.clone()))
        .merge(session::router(state.clone()))
        .merge(setup::router(state.clone()))
        .merge(logs::router(state.clone()))
        .merge(tesseract::router(state.clone()))
        .merge(backup::router(state.clone()))
        .merge(config::router(state.clone()))
        .merge(events::router(state.clone()))
        .merge(lark::router(state.clone()))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::webapi::session::session_guard,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::webapi::auth::readonly_guard,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::bearer_auth,
        ))
        // 静态资源（SPA 的 HTML/JS/CSS）不走鉴权与会话：浏览器必须先加载页面
        // 才能输入 token 登录；API 一律在上面两层之内。
        .fallback(static_files::serve_static)
        .with_state(state)
}
