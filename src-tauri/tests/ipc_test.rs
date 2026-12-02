//! IPC integration tests — verifies that frontend IPC command invocations
//! reach the correct Rust handler and return the expected response shape.
//!
//! These tests use a mock Tauri runtime with temp-file storage so they don't
//! need a real window or full app config.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, atomic::AtomicBool};

use serde_json::{json, Value};
use tauri::ipc::CallbackFn;
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
use tauri::webview::InvokeRequest;

use link_searcher_lib::db;
use link_searcher_lib::indexer::IndexerService;
use link_searcher_lib::scanner::Scanner;
use link_searcher_lib::search::IndexManager;
use link_searcher_lib::state::{AppState, ScanDelta};

// ---------------------------------------------------------------------------
// Temp dir with automatic cleanup
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ls_ipc_{prefix}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Build a mock Tauri app with managed [`AppState`] and the registered IPC
/// command handlers, then create a webview window for IPC testing.
///
/// The mock context from `mock_context(noop_assets())` has an empty ACL with
/// no allowed commands, so we inject `__allow_command` for each tested command
/// directly into the runtime authority.
fn setup_app(
    tmp: &TempDir,
) -> (tauri::App<tauri::test::MockRuntime>, tauri::WebviewWindow<tauri::test::MockRuntime>) {
    let db_path = tmp.path().join("test.db");
    let db_str = db_path.to_str().unwrap();
    let conn = rusqlite::Connection::open(db_str).unwrap();
    db::init_db(&conn).unwrap();
    drop(conn);
    let pool = db::get_pool(db_str).unwrap();
    let data_dir = tmp.path().join("data");
    let index_dir = tmp.path().join("index");
    std::fs::create_dir_all(&data_dir).unwrap();

    let im = Arc::new(RwLock::new(IndexManager::create_in_ram()));
    let indexer = Arc::new(IndexerService::new(pool.clone(), im.clone()));
    let scanner = Arc::new(Scanner::new(pool.clone(), indexer.clone()));
    let is_scanning = Arc::new(AtomicBool::new(false));

    let (dummy_tx, _) = std::sync::mpsc::channel();
    let app_state = AppState::new(
        pool,
        im,
        indexer,
        scanner,
        is_scanning,
        Arc::new(AtomicBool::new(false)),           // is_rebuilding
        Arc::new(AtomicBool::new(false)),           // cancel_scan
        Arc::new(AtomicBool::new(false)),           // is_restoring
        Arc::new(Mutex::new(ScanDelta::default())), // scan_delta
        tmp.path().join("data"),               // data_dir (subdir so add_dir targets don't overlap)
        index_dir,
        db_path,
        dummy_tx,
        None,
    );

    let mut ctx = mock_context(noop_assets());
    for cmd in &["list_dirs", "add_dir", "get_index_status", "search", "suggest", "get_settings", "conversation_ask"] {
        ctx.runtime_authority_mut()
            .__allow_command(cmd.to_string(), tauri::utils::acl::ExecutionContext::Local);
    }

    let app = mock_builder()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            link_searcher_lib::commands::dirs::list_dirs,
            link_searcher_lib::commands::dirs::add_dir,
            link_searcher_lib::commands::index::get_index_status,
            link_searcher_lib::commands::search::search,
            link_searcher_lib::commands::search::suggest,
            link_searcher_lib::commands::settings::get_settings,
            link_searcher_lib::commands::ai::conversation_ask,
        ])
        .build(ctx)
        .expect("failed to build mock app");

    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .expect("failed to create webview window");

    (app, webview)
}

/// Invoke a Tauri IPC command and return the deserialized response body.
/// Invoke a command and return its error instead of panicking. Used by tests
/// that only assert the *argument shape* (a business error such as "AI not
/// configured" is expected on machines without an LLM).
fn invoke_cmd_opt(
    webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    args: Value,
) -> Result<Value, String> {
    let response = get_ipc_response(
        webview,
        InvokeRequest {
            cmd: cmd.to_string(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            // Windows 上 Tauri 的本地源是 `http://tauri.localhost`，其它平台是
            // `tauri://localhost`；用错会被 ACL 判为 Remote 而拒绝所有命令。
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: args.clone().into(),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        },
    )
    .map_err(|e| e.to_string())?;

    response.deserialize::<Value>().map_err(|e| e.to_string())
}

fn invoke_cmd(
    webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    args: Value,
) -> Value {
    invoke_cmd_opt(webview, cmd, args)
        .unwrap_or_else(|e| panic!("IPC call '{cmd}' returned error: {e}"))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn test_ipc_list_dirs() {
    let tmp = TempDir::new("list_dirs");
    let (_app, webview) = setup_app(&tmp);

    let result = invoke_cmd(&webview, "list_dirs", json!({}));
    assert_eq!(result, json!([]), "expected empty dir list");
}

#[test]
fn test_ipc_add_dir() {
    let tmp = TempDir::new("add_dir");
    let (_app, webview) = setup_app(&tmp);

    let dir_path = tmp.path().join("mydir");
    std::fs::create_dir_all(&dir_path).unwrap();

    let result = invoke_cmd(
        &webview,
        "add_dir",
        json!({
            "path": dir_path.to_str().unwrap(),
            "alias": "test",
            "recursive": true,
        }),
    );

    // add_dir 会按 normalize_os_path 把路径统一为正斜杠（跨平台索引存储），
    // 因此断言也要用归一化后的形式，不能直接比 Windows 的反斜杠路径。
    let expected_path = dir_path.to_str().unwrap().replace('\\', "/");
    assert_eq!(
        result["path"], json!(expected_path),
        "path should match"
    );
    assert_eq!(result["alias"], json!("test"), "alias should match");
    assert_eq!(result["recursive"], json!(true), "recursive should match");
}

#[test]
fn test_ipc_get_index_status() {
    let tmp = TempDir::new("index_status");
    let (_app, webview) = setup_app(&tmp);

    // NOTE: `get_index_status` 刻意走进程级「界面专用只读连接」(`ui_conn_guard`,
    // 提交 2db9c21)，**不读**注入的 AppState 连接池 —— 它读的是真实 data_dir 的
    // 统计，因此无法断言临时库计数为 0。只断言返回形状与来自注入 AppState 的字段。
    let result = invoke_cmd(&webview, "get_index_status", json!({}));

    assert!(result.is_object(), "index status should be an object");
    for key in ["total_files", "indexed", "pending", "errors"] {
        assert!(result.get(key).is_some(), "index status should contain '{key}'");
    }
    assert_eq!(result["is_scanning"], json!(false), "injected AppState is not scanning");
}

#[test]
fn test_ipc_search() {
    let tmp = TempDir::new("search");
    let (_app, webview) = setup_app(&tmp);

    let result = invoke_cmd(
        &webview,
        "search",
        json!({
            "query": "",
            "page": 1,
            "page_size": 20,
        }),
    );

    assert_eq!(result["total"], json!(0), "expected total=0");
    assert_eq!(result["hits"], json!([]), "expected empty hits");
}

#[test]
fn test_ipc_suggest() {
    let tmp = TempDir::new("suggest");
    let (_app, webview) = setup_app(&tmp);

    let result = invoke_cmd(&webview, "suggest", json!({"prefix": ""}));

    assert_eq!(result, json!([]), "expected empty suggestions");
}

#[test]
fn test_ipc_get_settings() {
    let tmp = TempDir::new("settings");
    let (_app, webview) = setup_app(&tmp);

    let result = invoke_cmd(&webview, "get_settings", json!({}));

    assert!(
        result.as_object().unwrap().contains_key("ocr_lang"),
        "settings should contain 'ocr_lang' key"
    );
    assert_eq!(result["ocr_lang"], json!("chi_sim"), "expected ocr_lang=chi_sim");
}

// ── full_recall 参数传递测试 ──

/// 验证 `conversation_ask` 接受 `full_recall` 参数（全量召回开关）。
/// 参数解析成功 → 进入函数体（若 LLM 已配置则继续；否则返回配置错误）。
/// 参数解析失败 → Tauri 框架直接返回错误，不含 "AI" 字样。
/// 本测试只断言"参数被正确接收"，不依赖 LLM 是否可用。
#[test]
fn test_ipc_conversation_ask_full_recall_param_accepted() {
    let tmp = TempDir::new("full_recall");
    let (_app, webview) = setup_app(&tmp);

    let err = invoke_cmd_opt(
        &webview,
        "conversation_ask",
        json!({
            "messages": [{"role": "user", "content": "测试"}],
            "sourceIds": [],
            "scope": {},
            "sessionRetrievalScope": [],
            "strictDocs": false,
            "fullRecall": true,
        }),
    )
    .err()
    .unwrap_or_default();

    // 参数解析成功的标志：错误来自函数体内部（包含 "AI"），而非框架参数错误（含 "field"/"missing"）

    assert!(
        !err.contains("field") && !err.contains("missing"),
        "full_recall 参数未被正确接收：{err}"
    );
}

/// 验证 `conversation_ask` 在不传 `fullRecall` 时保持向后兼容。
#[test]
fn test_ipc_conversation_ask_full_recall_omitted_backward_compat() {
    let tmp = TempDir::new("full_recall_compat");
    let (_app, webview) = setup_app(&tmp);

    let err = invoke_cmd_opt(
        &webview,
        "conversation_ask",
        json!({
            "messages": [{"role": "user", "content": "测试"}],
            "sourceIds": [],
            "scope": {},
            "sessionRetrievalScope": [],
            "strictDocs": false,
        }),
    )
    .err()
    .unwrap_or_default();

    assert!(
        !err.contains("field") && !err.contains("missing"),
        "省略 fullRecall 时应向后兼容：{err}"
    );
}