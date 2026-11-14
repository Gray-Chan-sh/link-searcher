use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::db;
use crate::db::tracker;
use crate::extractor::ocr;
use crate::indexer::IndexerService;
use crate::scanner::{ScanProgress, ScanResult, Scanner};
use crate::search::IndexManager;
use crate::state::{AppState, ScanDelta};

#[derive(Serialize)]
pub struct IndexHealth {
    pub healthy: bool,
    pub num_segments: usize,
    pub num_docs: u64,
    pub db_integrity: String,
}

#[derive(Serialize)]
pub struct IndexIntegrityReport {
    /// Files marked indexed=1 in the DB (expected to be searchable).
    pub db_indexed: u64,
    /// Documents actually present in the Tantivy index.
    pub tantivy_docs: u64,
    /// difference = db_indexed - tantivy_docs (positive means orphans).
    pub difference: i64,
    /// Files that were stuck at indexed=3 (extracted, never written) and
    /// were reset to pending so a re-scan rewrites them into Tantivy.
    pub resurrected: u64,
}

#[derive(Serialize, Clone)]
pub struct IndexStatus {
    pub total_files: u64,
    pub indexed: u64,
    pub pending: u64,
    pub errors: u64,
    pub ocred: u64,
    pub total_images: u64,
    pub last_scan: Option<i64>,
    pub is_scanning: bool,
    pub scan_delta: Option<ScanDelta>,
    /// task ids currently running (frontend uses to keep buttons disabled
    /// across page switches; see `state::running_task_ids`).
    pub running_tasks: Vec<String>,
    /// finished-task briefs, newest first (frontend shows these as the
    /// "task report" notification source).
    pub briefs: Vec<crate::state::TaskBrief>,
    /// live progress of running tasks (e.g. vector backfill), for UI bars.
    pub task_progress: Vec<crate::state::TaskProgress>,
    /// 自适应并发（内存压力）：当前档位 + 生效值，供状态页显示。
    pub load_level: String,
    pub load_page_window: usize,
    pub load_ocr_permits: usize,
    pub load_doc_permits: usize,
    /// 待回填时间轴的音频数（同内容只算一次）。0 = 无需回填。
    pub pending_audio_timeline: u64,
    /// 已索引音频的唯一内容数（"全量重转"的规模）。
    pub audio_files: u64,
}

#[derive(Clone, Serialize)]
pub struct ScanEventPayload {
    pub phase: String,
    pub current: u64,
    pub total: u64,
    pub current_file: String,
    pub dir_id: String,
}

fn get_last_scan(conn: &rusqlite::Connection) -> Option<i64> {
    let mut stmt = conn
        .prepare(
            "SELECT MAX(CAST(value AS INTEGER)) FROM app_settings WHERE key LIKE 'last_scan_%'",
        )
        .ok()?;
    stmt.query_row([], |row| row.get::<_, Option<i64>>(0))
        .ok()
        .flatten()
}

/// 界面专用的只读连接：与提取流水线**不共用连接池**。
///
/// 2026-10-15 实测：提取 worker 在整个提取期（含几分钟 OCR）持有连接，池被占满时界面
/// 的状态查询只能排队，窗口被 Windows 标成"无响应"（WebView 还在空转烧 CPU）。给界面
/// 一条**独立连接**，状态查询就永远有路可走，不必等流水线释放。
static UI_CONN: std::sync::OnceLock<std::sync::Mutex<Option<rusqlite::Connection>>> =
    std::sync::OnceLock::new();

fn ui_conn_guard() -> std::sync::MutexGuard<'static, Option<rusqlite::Connection>> {
    let cell = UI_CONN.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = cell.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_none() {
        let path = crate::config::load_config().data_dir.join("data.db");
        match rusqlite::Connection::open(&path) {
            Ok(conn) => {
                // 只读查询 + 短等待：界面宁可失败也不阻塞。
                let _ = conn.execute_batch("PRAGMA busy_timeout=2000;");
                *guard = Some(conn);
            }
            Err(e) => log::warn!("[UI] 打开界面专用连接失败: {e}"),
        }
    }
    guard
}

#[tauri::command]
pub async fn get_index_status(state: State<'_, AppState>) -> Result<IndexStatus, String> {
    // 界面走**专用连接**（不参与提取流水线的连接池竞争）；开不出来才退回池（2 秒上限）。
    let ui = ui_conn_guard();
    let pool_conn;
    let conn: &rusqlite::Connection = match ui.as_ref() {
        Some(c) => c,
        None => {
            pool_conn = state
                .db
                .get_timeout(std::time::Duration::from_secs(2))
                .map_err(|e| format!("db busy（界面查询不与提取流水线抢等待）: {e}"))?;
            &pool_conn
        }
    };
    let stats = db::tracker::get_stats(&conn, None).map_err(|e| format!("stats error: {e}"))?;
    let ocred = db::tracker::get_ocred_count(&conn).map_err(|e| format!("ocred error: {e}"))?;
    let total_images =
        db::tracker::get_total_image_files(&conn).map_err(|e| format!("images error: {e}"))?;
    let last_scan = get_last_scan(&conn);
    let load = crate::load::current_limits();
    Ok(IndexStatus {
        total_files: stats.total,
        indexed: stats.indexed,
        pending: stats.pending,
        errors: stats.errors,
        ocred,
        total_images,
        last_scan,
        load_level: crate::load::level().as_str().to_string(),
        load_page_window: load.page_window,
        load_ocr_permits: load.ocr_permits,
        load_doc_permits: load.doc_permits,
        is_scanning: state.is_scanning.load(Ordering::Acquire),
        scan_delta: Some({
            let d = state.scan_delta.lock().unwrap_or_else(|e| e.into_inner());
            d.clone()
        }),
        running_tasks: crate::state::running_task_ids(),
        briefs: crate::state::task_brief_snapshot(),
        task_progress: crate::state::task_progress_snapshot(),
        pending_audio_timeline: pending_audio_timeline_count(&conn),
        audio_files: indexed_audio_count(&conn),
    })
}

/// Everything one scan pass needs. Extracted from [`trigger_scan`] so the
/// post-removal resume runs *exactly* the same code (progress events, session
/// log, post-scan maintenance) instead of duplicating the loop.
///
/// The caller must already have claimed `is_scanning` (compare_exchange
/// false→true); [`ScanWorker::run`] clears `is_scanning`/`cancel_scan` on every
/// exit path.
/// Generic over the runtime so the command can also run under
/// `tauri::test::MockRuntime` (`tests/auto_ui_e2e.rs`); production uses `Wry`.
pub(crate) struct ScanWorker<R: Runtime> {
    pub app: AppHandle<R>,
    pub db: Pool<SqliteConnectionManager>,
    pub scanner: Arc<Scanner>,
    pub indexer: Arc<IndexerService>,
    pub is_scanning: Arc<AtomicBool>,
    pub cancel_scan: Arc<AtomicBool>,
    pub scan_delta: Arc<Mutex<ScanDelta>>,
    pub logs_dir: PathBuf,
}

/// 扫描标志的 RAII 复位：**panic 也要复位**。
///
/// `is_scanning` 一旦卡在 true，之后所有扫描（IPC/Web/删除目录后的续扫）都会
/// 被「a scan is already in progress」拒绝，直到重启应用 —— Web 路径已有同名
/// `ScanFlagGuard`，IPC 路径此前只有手写复位（panic 会漏）。`is_rebuilding`
/// 同理会永久拒绝 `quality_audit` / 搜索等命令。
struct ScanFlagReset {
    is_scanning: Arc<AtomicBool>,
    cancel_scan: Arc<AtomicBool>,
    is_rebuilding: Option<Arc<AtomicBool>>,
}

impl Drop for ScanFlagReset {
    fn drop(&mut self) {
        self.is_scanning.store(false, Ordering::SeqCst);
        self.cancel_scan.store(false, Ordering::SeqCst);
        if let Some(b) = &self.is_rebuilding {
            b.store(false, Ordering::SeqCst);
        }
    }
}

impl<R: Runtime> ScanWorker<R> {
    /// `dir_id = None` scans every configured directory (full scan);
    /// `Some(id)` scans that one incrementally.
    pub fn run(self, dir_id: Option<String>) {
        let ScanWorker {
            app: app_clone,
            db: db_pool,
            scanner,
            indexer,
            is_scanning,
            cancel_scan,
            scan_delta,
            logs_dir,
        } = self;

        // 任何退出路径（含 panic）都要复位标志：Drop 兜底。
        let _flags = ScanFlagReset {
            is_scanning: is_scanning.clone(),
            cancel_scan: cancel_scan.clone(),
            is_rebuilding: None,
        };

        cancel_scan.store(false, Ordering::Release);
        let mut slog = crate::logs::session::SessionLogGuard::open(&logs_dir, "scan");
        let conn = match db_pool.get() {
            Ok(c) => c,
            Err(e) => {
                log::error!("[SCAN] db connection failed: {e}");
                is_scanning.store(false, Ordering::SeqCst);
                cancel_scan.store(false, Ordering::SeqCst);
                return;
            }
        };
        let dirs = match db::dir_config::list_dirs(&conn) {
            Ok(d) => d,
            Err(e) => {
                log::error!("[SCAN] failed to list dirs: {e}");
                is_scanning.store(false, Ordering::SeqCst);
                cancel_scan.store(false, Ordering::SeqCst);
                return;
            }
        };
        drop(conn);

        let mut added = 0u64;
        let mut deleted = 0u64;
        let mut modified = 0u64;
        let mut total_errors = 0u64;
        let mut total_duration_ms = 0u64;

        let targets: Vec<_> = if let Some(single_id) = &dir_id {
            // 显式指定单个目录：即使已停用也照做（用户主动操作）。
            dirs.into_iter().filter(|d| d.id == *single_id).collect()
        } else {
            // 批量/自动扫描：跳过停用的目录。
            dirs.into_iter().filter(|d| d.monitor_enabled).collect()
        };

        if targets.is_empty() {
            log::warn!("[SCAN] no directories configured");
            slog.write_line("[SCAN] 无已配置目录");
            is_scanning.store(false, Ordering::SeqCst);
            cancel_scan.store(false, Ordering::SeqCst);
            return;
        }

        let full = dir_id.is_none();
        slog.write_line(&format!("[SCAN] 开始扫描 {} 个目录", targets.len()));
        for dir in &targets {
            if cancel_scan.load(Ordering::Acquire) {
                log::info!("[SCAN] scan cancelled by user");
                break;
            }
            let result: Result<ScanResult, String> = if full {
                let p = |prog: ScanProgress| {
                    let _ = app_clone.emit(
                        "scan-progress",
                        ScanEventPayload {
                            phase: prog.phase.into(),
                            current: prog.processed,
                            total: prog.total,
                            current_file: prog.current_file,
                            dir_id: dir.id.clone(),
                        },
                    );
                };
                scanner.full_scan(&dir.id, p).map_err(|e| format!("{e}"))
            } else {
                let p = |prog: ScanProgress| {
                    let _ = app_clone.emit(
                        "scan-progress",
                        ScanEventPayload {
                            phase: prog.phase.into(),
                            current: prog.processed,
                            total: prog.total,
                            current_file: prog.current_file,
                            dir_id: dir.id.clone(),
                        },
                    );
                };
                scanner
                    .incremental_scan(&dir.id, p)
                    .map_err(|e| format!("{e}"))
            };
            match result {
                Ok(r) => {
                    let line = format!(
                        "[SCAN] {}: {} files, {} indexed, {} errors in {}ms",
                        dir.id, r.total_files, r.indexed, r.errors, r.duration_ms
                    );
                    log::info!("{line}");
                    slog.write_line(&line);
                    added += r.added;
                    deleted += r.deleted;
                    modified += r.modified;
                    total_errors += r.errors;
                    total_duration_ms += r.duration_ms;
                }
                Err(e) => {
                    let line = format!("[SCAN] {} failed: {e}", dir.id);
                    log::error!("{line}");
                    slog.write_line(&line);
                }
            }
        }

        {
            let mut delta = scan_delta.lock().unwrap_or_else(|e| e.into_inner());
            *delta = ScanDelta {
                added,
                deleted,
                modified,
                errors: total_errors,
                duration_ms: total_duration_ms,
            };
        }

        is_scanning.store(false, Ordering::SeqCst);
        cancel_scan.store(false, Ordering::SeqCst);
        slog.write_line("[SCAN] 扫描完成");
        drop(slog);
        let _ = app_clone.emit("scan-completed", serde_json::json!({}));

        // After a scan, backfill any files newly indexed without embeddings
        // (idempotent — only fills gaps). Runs in background so it never
        // delays scan completion.
        if crate::ai::embedding_enabled() {
            let db_pool_bg = db_pool.clone();
            std::thread::spawn(move || {
                let _ = run_backfill_embeddings(&db_pool_bg);
            });
        }

        // Backfill doc_chunks for long documents indexed before chunking
        // existed (idempotent, capped per run).
        {
            let db_pool_c = db_pool.clone();
            std::thread::spawn(move || {
                let _ = crate::db::chunks::run_backfill_chunks(&db_pool_c);
            });
        }

        // After a scan, verify content validity of the files just indexed
        // (empty-content check, idempotent; dead files skipped automatically).
        let db_pool_v = db_pool.clone();
        let indexer_v = indexer.clone();
        std::thread::spawn(move || {
            let _ = run_verify_core(&db_pool_v, &indexer_v, false);
        });

        // Heal DB↔Tantivy drift: schema-mismatch rebuilds clear the Tantivy
        // index without re-populating it, and incremental scans skip unchanged
        // indexed=1 records — missing files would never be re-written. Diff
        // DB vs Tantivy and re-index what is absent (idempotent).
        let db_pool_h = db_pool.clone();
        let indexer_h = indexer.clone();
        std::thread::spawn(move || {
            let _ = run_index_integrity_heal(&db_pool_h, &indexer_h);
        });
    }
}

#[tauri::command]
pub async fn trigger_scan<R: Runtime>(
    state: State<'_, AppState>,
    dir_id: Option<String>,
    app: AppHandle<R>,
) -> Result<(), String> {
    if state
        .is_scanning
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("a scan is already in progress".to_string());
    }

    // Check OCR engine status before starting scan
    {
        let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
        let ocr_setting: String = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = 'ocr_engine'",
                [],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| "PaddleOCR".to_string());
        // Drop connection before the long-running scan
        drop(conn);

        if ocr_setting != "None"
            && !match ocr_setting.as_str() {
                "PaddleOCR" => true, // built-in, always available
                "Tesseract" => ocr::is_tesseract_available(),
                _ => !ocr::detect_available_engines().is_empty(),
            }
        {
            state.is_scanning.store(false, Ordering::SeqCst);
            return Err("OCR 引擎不可用，请在设置页面检查 OCR 引擎配置".to_string());
        }
    }

    let worker = ScanWorker {
        app,
        db: state.db.clone(),
        scanner: state.scanner.clone(),
        indexer: state.indexer.clone(),
        is_scanning: state.is_scanning.clone(),
        cancel_scan: state.cancel_scan.clone(),
        scan_delta: state.scan_delta.clone(),
        logs_dir: state.data_dir.join("logs"),
    };
    tokio::task::spawn_blocking(move || worker.run(dir_id));

    Ok(())
}

/// Truncate the index-facing tables before a rebuild. Embeddings/summaries
/// must go too, or stale rows would rank ghost docs in semantic search.
///
/// Runs inside the caller's transaction so a failure rolls back the whole
/// rebuild preparation step.
fn clear_index_tables(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    for table in [
        "file_tracking",
        "content_index",
        "doc_embeddings",
        "doc_summaries",
        "chunk_embeddings",
    ] {
        conn.execute(&format!("DELETE FROM {table}"), [])
            .map_err(|e| {
                log::error!("[SCAN] failed to clear {table}: {e}");
                e
            })?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 重建索引状态机
// 重建涉及「文件系统目录 + DB 表」两套状态，无法单事务完成。用 `rebuild_phase`
// 记录进度，崩溃/断电后可由下次启动或用户再次触发重建时自愈。

const REBUILD_PHASE_KEY: &str = "rebuild_phase";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RebuildPhase {
    Idle,
    TmpReady,  // 临时 Tantivy 索引已构建并提交
    DbCleared, // DB 索引表已清空
    Swapped,   // 目录已原子交换
}

impl RebuildPhase {
    fn as_str(&self) -> &'static str {
        match self {
            RebuildPhase::Idle => "idle",
            RebuildPhase::TmpReady => "tmp_ready",
            RebuildPhase::DbCleared => "db_cleared",
            RebuildPhase::Swapped => "swapped",
        }
    }

    fn from_str(s: &str) -> Self {
        match s.trim() {
            "tmp_ready" => RebuildPhase::TmpReady,
            "db_cleared" => RebuildPhase::DbCleared,
            "swapped" => RebuildPhase::Swapped,
            _ => RebuildPhase::Idle,
        }
    }
}

fn read_rebuild_phase(conn: &rusqlite::Connection) -> RebuildPhase {
    conn.query_row(
        "SELECT value FROM app_settings WHERE key = ?1",
        [REBUILD_PHASE_KEY],
        |r| r.get::<_, String>(0),
    )
    .map(|s| RebuildPhase::from_str(&s))
    .unwrap_or(RebuildPhase::Idle)
}

fn write_rebuild_phase(
    conn: &rusqlite::Connection,
    phase: RebuildPhase,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![REBUILD_PHASE_KEY, phase.as_str()],
    )?;
    Ok(())
}

/// Complete or roll back an interrupted rebuild. Called at the start of
/// `rebuild_index` and during startup recovery.
///
/// - `tmp_ready`:  DB 尚未清空，直接清理 tmp 目录即可回到 idle。
/// - `db_cleared`: DB 已清空但目录未交换；若 tmp 索引仍完整则完成交换，
///                 否则只能保留旧索引并把 phase 重置为 idle（DB 已空，
///                 需要一次新的 rebuild 或全量扫描来恢复）。
/// - `swapped`:    新索引已在位，只需把 phase 重置为 idle。
pub fn recover_interrupted_rebuild(state: &AppState) -> Result<(), String> {
    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    let phase = read_rebuild_phase(&conn);
    drop(conn);

    if phase == RebuildPhase::Idle {
        return Ok(());
    }

    log::warn!("[REBUILD] 检测到上次重建中断在 {phase:?}，尝试自愈");

    let index_dir = &state.index_dir;
    let tmp_candidates: Vec<std::path::PathBuf> =
        std::fs::read_dir(index_dir.parent().unwrap_or(index_dir.as_path()))
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("index.tmp-"))
                    })
                    .collect()
            })
            .unwrap_or_default();

    match phase {
        RebuildPhase::TmpReady => {
            for p in tmp_candidates {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
        RebuildPhase::DbCleared => {
            // 尝试把 tmp 索引换到位；没有 tmp 就只好让用户再 rebuild 一次。
            if let Some(tmp_dir) = tmp_candidates.into_iter().next() {
                let backup = index_dir.with_file_name("index.old");
                let _ = std::fs::remove_dir_all(&backup);
                if index_dir.exists() {
                    let _ = std::fs::rename(index_dir, &backup);
                }
                if std::fs::rename(&tmp_dir, index_dir).is_ok() {
                    let _ = std::fs::remove_dir_all(&backup);
                    log::info!("[REBUILD] 已从中断点完成目录交换");
                } else {
                    log::error!("[REBUILD] 目录交换失败，需要手动重新重建索引");
                }
            } else {
                log::error!("[REBUILD] 中断后找不到临时索引，需要重新重建索引");
            }
            // 重新打开索引，让后续搜索基于当前磁盘上的目录。
            {
                let mut mgr = state
                    .index_manager
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                match crate::search::IndexManager::open_or_create(index_dir) {
                    Ok(m) => *mgr = m,
                    Err(e) => log::error!("[REBUILD] 重新打开索引失败: {e}"),
                }
            }
            state.indexer.reset_writer();
        }
        RebuildPhase::Swapped => {
            // 新索引已在位，只需 reopen 保证句柄正确。
            {
                let mut mgr = state
                    .index_manager
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                match crate::search::IndexManager::open_or_create(index_dir) {
                    Ok(m) => *mgr = m,
                    Err(e) => log::error!("[REBUILD] 重新打开索引失败: {e}"),
                }
            }
            state.indexer.reset_writer();
        }
        RebuildPhase::Idle => {}
    }

    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    if let Err(e) = write_rebuild_phase(&conn, RebuildPhase::Idle) {
        log::warn!("[REBUILD] 重置 phase 失败: {e}");
    }
    drop(conn);
    Ok(())
}

/// Retry files whose indexing failed.
///
/// A plain scan **skips** failed records — `needs_reindex` returns false for
/// `indexed=2` — which is why the UI's "重试" button (which only triggered a
/// scan) did nothing. Reset them to pending first, then kick a scan so they are
/// picked up immediately.
///
/// Returns the number of records reset.
#[tauri::command]
pub async fn retry_failed_files<R: Runtime>(
    state: State<'_, AppState>,
    app: AppHandle<R>,
) -> Result<u64, String> {
    let reset = {
        let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
        tracker::mark_failed_for_reindex(&conn).map_err(|e| format!("{e}"))?
    };
    if reset == 0 {
        log::info!("[INDEX] 重试失败文件：没有需要重置的记录");
        return Ok(0);
    }

    // Kick a scan so the reset files are retried now.
    if state
        .is_scanning
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let worker = ScanWorker {
            app,
            db: state.db.clone(),
            scanner: state.scanner.clone(),
            indexer: state.indexer.clone(),
            is_scanning: state.is_scanning.clone(),
            cancel_scan: state.cancel_scan.clone(),
            scan_delta: state.scan_delta.clone(),
            logs_dir: state.data_dir.join("logs"),
        };
        tokio::task::spawn_blocking(move || worker.run(None));
    } else {
        log::warn!("[INDEX] 重试失败文件：已有扫描在进行，重置后的记录将由该扫描处理");
    }

    log::info!("[INDEX] 重试失败文件：已重置 {reset} 个记录，开始重新索引");
    Ok(reset)
}

/// 先删了 Tantivy 文档、重建又失败时，DB 仍声称 `indexed=1`，而索引里已经没有该
/// 文档 —— 完整性自愈会因此反复报「缺失 N 份」（实测元凶）。统一降级为失败态，
/// 保持 DB 与索引一致；该文件仍可由扫描或「重试」按钮再次尝试。
fn mark_failed_after_reindex(
    pool: &Pool<SqliteConnectionManager>,
    file_id: &str,
    rel_path: &str,
    err: &str,
) {
    match pool.get() {
        Ok(conn) => {
            if let Err(e) =
                tracker::mark_failed_retry(&conn, file_id, &format!("重建索引失败: {err}"))
            {
                log::warn!("[INDEX] {rel_path}: 标记失败态失败: {e}");
            }
        }
        Err(e) => log::warn!("[INDEX] {file_id}: 标记失败态取连接失败: {e}"),
    }
}

#[tauri::command]
pub async fn rebuild_index(state: State<'_, AppState>, app: AppHandle) -> Result<(), String> {
    // If a scan is already in progress, cancel it and wait for it to finish
    // before starting the rebuild (avoids the "scan already in progress" error).
    if state.is_scanning.swap(true, Ordering::SeqCst) {
        // Signal the running scan to cancel
        state.cancel_scan.store(true, Ordering::SeqCst);
        // Wait up to 10s for the current scan to exit
        for _ in 0..20 {
            if !state.is_scanning.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    state.is_rebuilding.store(true, Ordering::SeqCst);

    // 若上次重建中断，先尝试自愈（不会与本次重建抢锁，因为 is_scanning 已置位）。
    if let Err(e) = recover_interrupted_rebuild(&state) {
        log::warn!("[REBUILD] 启动前自愈失败: {e}");
    }

    let index_dir = state.index_dir.clone();
    let db_pool = state.db.clone();
    let index_manager = state.index_manager.clone();
    let indexer = state.indexer.clone();
    let scanner = state.scanner.clone();
    let is_scanning = state.is_scanning.clone();
    let is_rebuilding = state.is_rebuilding.clone();
    let cancel_scan = state.cancel_scan.clone();
    let scan_delta = state.scan_delta.clone();
    let logs_dir = state.data_dir.join("logs");

    tokio::task::spawn_blocking(move || {
        cancel_scan.store(false, Ordering::Release);
        // 任何退出路径（含 panic）都要复位三个标志：Drop 兜底。否则
        // `is_rebuilding` 卡 true 会永久拒绝 quality_audit / 搜索等命令。
        let _flags = ScanFlagReset {
            is_scanning: is_scanning.clone(),
            cancel_scan: cancel_scan.clone(),
            is_rebuilding: Some(is_rebuilding.clone()),
        };
        let mut added = 0u64;
        let mut deleted = 0u64;
        let mut modified = 0u64;
        let mut total_errors = 0u64;
        let mut total_duration_ms = 0u64;

        // 1. 建临时索引目录（不删旧索引；扫描完成后再原子替换）
        let tmp_name = format!("index.tmp-{}", uuid::Uuid::new_v4().simple());
        let tmp_dir = index_dir.with_file_name(&tmp_name);
        if let Err(e) = std::fs::create_dir_all(&tmp_dir) {
            log::error!("[SCAN] failed to create tmp index dir: {e}");
            return;
        }

        // 2. 在临时目录上打开 IndexManager 并替换内存引用
        match IndexManager::open_or_create(&tmp_dir) {
            Ok(new_mgr) => {
                if let Ok(mut mgr) = index_manager.write() {
                    *mgr = new_mgr;
                }
            }
            Err(e) => {
                log::error!("[SCAN] failed to create index: {e}");
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return;
            }
        }

        // 3. Reset indexer writer (next write will create from new manager)
        indexer.reset_writer();

        // 4. 在单事务中清空 DB 索引表并记录 rebuild_phase。
        //    失败即回滚，DB 保持原状；成功则进入 db_cleared 状态。
        {
            let conn = match db_pool.get() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("[SCAN] db connection failed: {e}");
                    let _ = std::fs::remove_dir_all(&tmp_dir);
                    return;
                }
            };
            let tx = match conn.unchecked_transaction() {
                Ok(tx) => tx,
                Err(e) => {
                    log::error!("[SCAN] failed to begin clear-tables transaction: {e}");
                    let _ = std::fs::remove_dir_all(&tmp_dir);
                    return;
                }
            };
            if let Err(e) = clear_index_tables(&tx) {
                log::error!("[SCAN] failed to clear index tables: {e}");
                let _ = tx.rollback();
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return;
            }
            if let Err(e) = write_rebuild_phase(&tx, RebuildPhase::DbCleared) {
                log::error!("[SCAN] failed to set rebuild_phase=db_cleared: {e}");
                let _ = tx.rollback();
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return;
            }
            if let Err(e) = tx.commit() {
                log::error!("[SCAN] failed to commit table-clear transaction: {e}");
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return;
            }
            drop(conn);
        }

        // 5. Run full scan on all dirs: repopulates DB + writes to tmp index.
        let conn = match db_pool.get() {
            Ok(c) => c,
            Err(e) => {
                log::error!("[SCAN] db connection failed: {e}");
                return;
            }
        };
        let dirs = match db::dir_config::list_enabled_dirs(&conn) {
            Ok(d) => d,
            Err(e) => {
                log::error!("[SCAN] failed to list dirs: {e}");
                return;
            }
        };
        drop(conn);

        let mut slog = crate::logs::session::SessionLogGuard::open(&logs_dir, "scan");
        slog.write_line(&format!("[SCAN] 开始重建索引，扫描 {} 个目录", dirs.len()));

        for dir in &dirs {
            if cancel_scan.load(Ordering::Acquire) {
                log::info!("[SCAN] rebuild cancelled by user");
                break;
            }
            let p = |prog: ScanProgress| {
                let _ = app.emit(
                    "scan-progress",
                    ScanEventPayload {
                        phase: prog.phase.into(),
                        current: prog.processed,
                        total: prog.total,
                        current_file: prog.current_file,
                        dir_id: dir.id.clone(),
                    },
                );
            };
            match scanner.full_scan(&dir.id, p) {
                Ok(r) => {
                    let line = format!(
                        "[SCAN] {}: {} files, {} indexed, {} errors, {}ms",
                        dir.id, r.total_files, r.indexed, r.errors, r.duration_ms
                    );
                    log::info!("{line}");
                    slog.write_line(&line);
                    added += r.added;
                    deleted += r.deleted;
                    modified += r.modified;
                    total_errors += r.errors;
                    total_duration_ms += r.duration_ms;
                }
                Err(e) => {
                    let line = format!("[SCAN] {} failed: {e}", dir.id);
                    log::error!("{line}");
                    slog.write_line(&line);
                }
            }
        }

        // 6. 提交，确保 tmp 索引全部落盘
        if let Err(e) = indexer.commit() {
            log::error!("[SCAN] failed to commit tmp index: {e}");
            return;
        }

        // 7. 临时索引已就绪
        {
            let conn = match db_pool.get() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("[SCAN] failed to get DB connection for phase tracking: {e}");
                    return;
                }
            };
            if let Err(e) = write_rebuild_phase(&conn, RebuildPhase::TmpReady) {
                log::error!("[SCAN] failed to set rebuild_phase=tmp_ready: {e}");
                return;
            }
            drop(conn);
        }

        // 8. 释放 Tantivy 句柄，准备目录交换
        indexer.reset_writer();

        // 9. 原子替换磁盘目录：旧索引 → backup，tmp → index_dir。
        //
        // Windows 上只要 Tantivy 仍持有 `tmp_dir` 内的打开句柄，`fs::rename`
        // 就会被拒（os error 5），因此交换前必须先释放所有句柄。
        // 整个交换在 `index_manager` 写锁内完成，期间搜索会短暂命中空的内存索引。
        let backup = index_dir.with_file_name("index.old");
        {
            let mut mgr = index_manager.write().unwrap_or_else(|e| e.into_inner());
            *mgr = IndexManager::create_in_ram();

            if index_dir.exists() {
                let _ = std::fs::remove_dir_all(&backup);
                if let Err(e) = std::fs::rename(&index_dir, &backup) {
                    log::error!("[SCAN] failed to move old index aside: {e}");
                }
            }
            match std::fs::rename(&tmp_dir, &index_dir) {
                Ok(()) => {
                    match IndexManager::open_or_create(&index_dir) {
                        Ok(m) => *mgr = m,
                        Err(e) => log::error!("[SCAN] failed to reopen index after swap: {e}"),
                    }
                    let _ = std::fs::remove_dir_all(&backup);
                }
                Err(e) => {
                    log::error!("[SCAN] failed to swap index dir: {e}");
                    if backup.exists() {
                        let _ = std::fs::rename(&backup, &index_dir);
                    }
                    match IndexManager::open_or_create(&index_dir) {
                        Ok(m) => *mgr = m,
                        Err(e) => log::error!("[SCAN] failed to reopen old index: {e}"),
                    }
                    let _ = std::fs::remove_dir_all(&tmp_dir);
                    // Swap failed: leave phase as tmp_ready so recovery can retry.
                    return;
                }
            }
        }
        // Next write opens a writer on whichever index is now installed.
        indexer.reset_writer();

        // 10. 标记 swapped
        {
            let conn = match db_pool.get() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("[SCAN] failed to get DB connection after swap: {e}");
                    return;
                }
            };
            if let Err(e) = write_rebuild_phase(&conn, RebuildPhase::Swapped) {
                log::error!("[SCAN] failed to set rebuild_phase=swapped: {e}");
                return;
            }
            drop(conn);
        }

        // 11. 完成：重置 phase 为 idle
        {
            let conn = match db_pool.get() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("[SCAN] failed to get DB connection to reset phase: {e}");
                    return;
                }
            };
            if let Err(e) = write_rebuild_phase(&conn, RebuildPhase::Idle) {
                log::warn!("[SCAN] failed to reset rebuild_phase to idle: {e}");
            }
            drop(conn);
        }

        {
            let mut delta = scan_delta.lock().unwrap_or_else(|e| e.into_inner());
            *delta = ScanDelta {
                added,
                deleted,
                modified,
                errors: total_errors,
                duration_ms: total_duration_ms,
            };
        }

        slog.write_line("[SCAN] 索引重建完成");
        drop(slog);
        let _ = app.emit("scan-completed", serde_json::json!({}));
    });

    Ok(())
}

#[tauri::command]
pub async fn cancel_scan(state: State<'_, AppState>) -> Result<(), String> {
    let was_scanning = state.is_scanning.load(Ordering::Acquire);
    state.cancel_scan.store(true, Ordering::Release);
    log::info!("[SCAN] cancel requested (was_scanning={was_scanning})");
    Ok(())
}

#[tauri::command]
pub async fn check_index_health(state: State<'_, AppState>) -> Result<IndexHealth, String> {
    let index = state.index_manager.read().map_err(|e| format!("{e}"))?;
    let reader = index.reader().map_err(|e| format!("{e}"))?;
    let searcher = reader.searcher();
    let num_segments = searcher.segment_readers().len();
    let num_docs = searcher.num_docs();

    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    let db_integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap_or_else(|_| "error".to_string());
    drop(conn);

    Ok(IndexHealth {
        healthy: db_integrity == "ok" && num_segments > 0,
        num_segments,
        num_docs,
        db_integrity,
    })
}

/// Index integrity audit: compares DB marked-indexed count vs documents
/// actually present in Tantivy, and resurrects files stuck at indexed=3
/// (extracted but never written — e.g. after a crash) back to pending so a
/// re-scan rewrites them. Run after a crash or when search seems incomplete.
#[tauri::command]
pub fn check_index_integrity(state: State<'_, AppState>) -> Result<IndexIntegrityReport, String> {
    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    let db_indexed: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_tracking WHERE indexed = 1",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("{e}"))?;
    // Files at indexed=3 never made it into Tantivy (crash between Phase-1
    // extraction and Phase-2 write). Reset them to pending (indexed=0) so
    // needs_reindex re-queues them on the next scan.
    let resurrected = conn
        .execute(
            "UPDATE file_tracking SET indexed = 0, updated_at = ?1 WHERE indexed = 3",
            rusqlite::params![chrono::Utc::now().timestamp()],
        )
        .map_err(|e| format!("{e}"))? as u64;
    drop(conn);

    let index = state.index_manager.read().map_err(|e| format!("{e}"))?;
    let reader = index.reader().map_err(|e| format!("{e}"))?;
    let tantivy_docs = reader.searcher().num_docs();
    drop(index);

    Ok(IndexIntegrityReport {
        db_indexed,
        tantivy_docs,
        difference: db_indexed as i64 - tantivy_docs as i64,
        resurrected,
    })
}

mod integrity;
pub use integrity::IndexHealReport;
pub(crate) use integrity::run_index_integrity_heal;

mod legacy_vectors;
pub use legacy_vectors::LegacyVectorReport;

/// 核验 `model_fp` 为空的历史向量是否真的来自当前模型（抽样重算比对，只读）。
#[tauri::command]
pub async fn verify_legacy_embeddings(
    state: State<'_, AppState>,
) -> Result<LegacyVectorReport, String> {
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || legacy_vectors::sample(&db_pool))
        .await
        .map_err(|e| format!("legacy embedding task panicked: {e}"))?
}

/// Manual trigger for [`run_index_integrity_heal`] (exposed to the frontend).
#[tauri::command]
pub async fn heal_index_integrity(state: State<'_, AppState>) -> Result<IndexHealReport, String> {
    let indexer = state.indexer.clone();
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || run_index_integrity_heal(&db_pool, &indexer))
        .await
        .map_err(|e| format!("heal task panicked: {e}"))?
}

/// Restore soft-deleted records to `active` and re-index them in place.
///
/// Used from the Browse "已删除" view: files wrongly marked deleted by a
/// transient directory outage come back without re-OCR/re-transcription
/// (content cache is keyed by md5 and untouched by soft-delete).
/// Records whose file is genuinely gone from disk are left deleted.
#[tauri::command]
pub async fn restore_files(state: State<'_, AppState>, ids: Vec<String>) -> Result<u64, String> {
    let indexer = state.indexer.clone();
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || restore_files_core(&db_pool, &indexer, &ids))
        .await
        .map_err(|e| format!("restore task panicked: {e}"))?
}

fn restore_files_core(
    db_pool: &r2d2::Pool<r2d2_sqlite::SqliteConnectionManager>,
    indexer: &std::sync::Arc<crate::indexer::IndexerService>,
    ids: &[String],
) -> Result<u64, String> {
    let _guard = crate::state::TaskGuard::new("restore-files");
    let conn = db_pool.get().map_err(|e| format!("db error: {e}"))?;

    // dir_id → monitor root for disk existence checks.
    let dir_roots: std::collections::HashMap<String, String> =
        crate::db::dir_config::list_dirs(&conn)
            .map_err(|e| format!("{e}"))?
            .into_iter()
            .map(|d| (d.id, d.path))
            .collect();

    let mut restored = 0u64;
    for id in ids {
        let Some(rec) =
            crate::db::tracker::get_file_by_id(&conn, id).map_err(|e| format!("{e}"))?
        else {
            continue;
        };
        if rec.status != "deleted" {
            continue;
        }
        let disk_ok = dir_roots
            .get(&rec.dir_id)
            .map(|root| crate::scanner::helpers::to_absolute(root, &rec.path).exists())
            .unwrap_or(false);
        if !disk_ok {
            log::info!("[RESTORE] {} 磁盘上已不存在，保持删除状态", rec.path);
            continue;
        }
        conn.execute(
            "UPDATE file_tracking SET status='active', indexed=0, error_msg=NULL, updated_at=?1 WHERE id=?2",
            rusqlite::params![chrono::Utc::now().timestamp(), id],
        )
        .map_err(|e| format!("restore update failed for {id}: {e}"))?;

        let full_path = crate::scanner::helpers::to_absolute(
            dir_roots.get(&rec.dir_id).map(String::as_str).unwrap_or(""),
            &rec.path,
        );
        match indexer.index_file(id, &full_path, &rec.dir_id, None) {
            Ok(()) => restored += 1,
            Err(e) => log::warn!("[RESTORE] 重建索引失败 {}: {e}", rec.path),
        }
    }
    if restored > 0 {
        let _ = indexer.commit_now();
        crate::state::push_task_brief("restore-files", format!("已恢复 {restored} 个文件"));
    }
    Ok(restored)
}

/// Backfill missing semantic embeddings for already-indexed files.
///
/// Reads each indexed file's extracted text from `content_index` (via md5 —
/// no re-extraction / no OCR), embeds it in batches, and upserts into
/// `doc_embeddings` (**md5-keyed**: duplicate files share one vector).
/// Idempotent: only content without an embedding (or with a stale one) is
/// picked up, so it is safe to run repeatedly and after every scan.
///
/// Exposed both as a Tauri command (manual trigger) and called by the scan
/// completion hook in the background.
#[tauri::command]
pub async fn backfill_embeddings(state: State<'_, AppState>) -> Result<BackfillReport, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || run_backfill_embeddings(&db))
        .await
        .map_err(|e| format!("backfill task failed: {e}"))?
}

mod embeddings;
pub use embeddings::{
    BackfillReport, ensure_embedding_keepers, run_backfill_chunk_embeddings_public,
    run_backfill_embeddings_public, schedule_backfill_embeddings,
};
use embeddings::{run_backfill_chunk_embeddings, run_backfill_embeddings};

mod vector_health;
#[cfg(test)]
use embeddings::{existing_chunk_indexes, missing_chunk_embedding_md5s, missing_embedding_rows};
pub use vector_health::{
    ClaimLegacyReport, CorpusState, EmbeddingConsistency, RebuildEmbeddingsReport,
    check_embedding_consistency, claim_legacy_embeddings, corpus_snapshot, has_foreign_vectors,
    rebuild_embeddings,
};

/// Tauri command: manually trigger chunk-embedding backfill.
#[tauri::command]
pub async fn backfill_chunk_embeddings(
    state: State<'_, AppState>,
) -> Result<BackfillReport, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || run_backfill_chunk_embeddings(&db))
        .await
        .map_err(|e| format!("backfill chunk task failed: {e}"))?
}

/// Summary of a [`reextract_missing_content`] run.
#[derive(Serialize)]
pub struct ReextractReport {
    pub processed: u64,
    pub ok: u64,
    pub failed: u64,
}

/// Re-extract content for tracked files whose md5 has no `content_index`
/// row (historical extraction failures: stale .doc, scans OCR'd later, …).
/// Reuses `reindex_file`'s per-file path (clear dedup cache first) but
/// removes any stale Tantivy doc before re-adding, so no duplicates.
#[tauri::command]
pub async fn reextract_missing_content(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<ReextractReport, String> {
    let limit = limit.unwrap_or(500);
    let indexer = state.indexer.clone();
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = crate::state::TaskGuard::new("reextract");
        let conn = db_pool.get().map_err(|e| format!("db error: {e}"))?;
        let mut stmt = conn
            .prepare(
                "SELECT ft.id, ft.dir_id, ft.path, COALESCE(ft.md5, '') AS md5, ft.indexed
                 FROM file_tracking ft
                 WHERE ft.status = 'active' AND ft.indexed IN (1, 2)
                   AND NOT EXISTS (SELECT 1 FROM content_index c WHERE c.md5 = ft.md5)
                 LIMIT ?1",
            )
            .map_err(|e| format!("db prepare error: {e}"))?;
        let rows = stmt
            .query_map(rusqlite::params![limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| format!("db query error: {e}"))?;
        let targets: Vec<_> = rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| format!("{e}"))?;

        let (mut ok, mut failed) = (0u64, 0u64);
        for (file_id, dir_id, rel_path, md5) in targets {
            let conn = match db_pool.get() {
                Ok(c) => c,
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            let full_path = match crate::db::dir_config::get_dir(&conn, &dir_id)
                .map_err(|e| format!("{e}"))
                .and_then(|d| d.ok_or_else(|| "dir config missing".to_string()))
            {
                Ok(d) => crate::scanner::helpers::to_absolute(&d.path, &rel_path),
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            // NOTE: 这里**不能**先删内容行 —— 见 reindex_files 的「先删后写」注释。
            // 本命令的候选本就"md5 无内容行"，删除是多余动作；而并发扫描刚写回的
            // 内容行会被这一删打掉（index_file 失败/取消时不写回 → 永久丢失）。
            drop(conn);
            // Must delete the stale Tantivy doc first — re-adding without it
            // leaves a duplicate document for the same file.
            if let Err(e) = indexer.delete_document_only(&file_id) {
                log::warn!("[REEXTRACT] delete stale doc failed {file_id}: {e}");
            }
            match indexer.index_file(&file_id, &full_path, &dir_id, None) {
                Ok(()) => {
                    // 兜底：index_file 走 dedup/早退时不落库，补一行避免文件从质量页隐身。
                    if !md5.is_empty()
                        && let Ok(conn) = db_pool.get()
                        && let Err(e) = ensure_content_row(&conn, &md5, &rel_path)
                    {
                        log::warn!("[REEXTRACT] ensure_content_row {file_id}: {e}");
                    }
                    ok += 1;
                }
                Err(e) => {
                    log::warn!("[REEXTRACT] {rel_path}: {e}");
                    mark_failed_after_reindex(&db_pool, &file_id, &rel_path, &e.to_string());
                    failed += 1;
                }
            }
        }
        crate::state::push_task_brief(
            "reextract",
            format!("重提取缺失内容完成: {ok} 成功, {failed} 失败"),
        );
        Ok(ReextractReport {
            processed: ok + failed,
            ok,
            failed,
        })
    })
    .await
    .map_err(|e| format!("task panicked: {e}"))?
}

/// Batch re-index of user-selected files. Reuses `reindex_file`'s per-file
/// path (clear dedup cache → delete stale Tantivy doc → index_file), run in
/// `spawn_blocking` so a large selection doesn't block the event loop.
/// `reindex_file` itself stays for single-file/restore paths.
/// 确保 `md5` 在 `content_index` 里**至少有一行**。
///
/// 用于重索引/重提取之后兜底：`index_file` 可能命中 dedup 缓存（只返回文本、
/// 不落库）或提前返回，导致该 md5 **没有内容行**。而「质量」页是
/// `content_index` 的 INNER JOIN，缺行 = 文件**彻底隐身**（界面看不出异常、
/// 无法一键修复）。这里补一行空内容，让它至少可见、可被质量体检列出。
///
/// 已有行时**不动**（避免覆盖刚提取出来的正文）。
pub(crate) fn ensure_content_row(
    conn: &rusqlite::Connection,
    md5: &str,
    path: &str,
) -> Result<(), String> {
    let exists: bool = conn
        .query_row(
            "SELECT 1 FROM content_index WHERE md5 = ?1",
            rusqlite::params![md5],
            |_| Ok(()),
        )
        .is_ok();
    if exists {
        return Ok(());
    }
    // 用空文本 + 低质量标记落一行。质量分给 0（列在待处理里）。
    //
    // 注意 `file_size` 要显式给一个**非空**值：`compute_quality` 用
    // `file_size <= EMPTY_SOURCE_MAX_BYTES` 判定"源文件本来就空、无需处理"，
    // 而这里恰恰相反 —— 文件非空却没提出正文，是**真问题**，必须打低质量标记
    // 让它在「质量」页可见、可重试。
    let quality = crate::extractor::quality::compute_quality(
        "",
        &crate::extractor::quality::ExtractMeta {
            file_size: Some(1024),
            ..Default::default()
        },
        path.rsplit('.').next().unwrap_or(""),
    );
    crate::db::tracker::store_content_with_quality(conn, md5, "", false, None, Some(&quality))
        .map_err(|e| format!("ensure_content_row store failed: {e}"))?;
    log::warn!("[REINDEX] {path}: 重提取后仍无内容行，已补空行（避免从质量页隐身）");
    Ok(())
}

/// 音频扩展名集合（SQL `IN (...)` 片段，纯常量、无注入面）。
const AUDIO_EXTS_SQL: &str = "'mp3','wav','m4a','aac','flac','ogg','opus','wma'";

/// 待回填时间轴的音频数：**同内容（md5）只算一次**。
///
/// 判据是 `audio_timeline IS NULL` —— 老音频（v12 及更早索引的）都为 NULL；
/// 本次改动后新索引的音频一定有值（除非确实无人声）。
pub(crate) fn pending_audio_timeline_count(conn: &rusqlite::Connection) -> u64 {
    let sql = format!(
        "SELECT COUNT(DISTINCT ft.md5)
         FROM file_tracking ft
         JOIN content_index ci ON ci.md5 = ft.md5
         WHERE ft.status = 'active'
           AND ft.indexed = 1
           AND lower(coalesce(ft.file_ext, '')) IN ({AUDIO_EXTS_SQL})
           AND ci.audio_timeline IS NULL"
    );
    conn.query_row(&sql, [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64
}

/// 已索引音频的**唯一内容数**（同 md5 只算一次）——"全量重转"的规模。
pub(crate) fn indexed_audio_count(conn: &rusqlite::Connection) -> u64 {
    let sql = format!(
        "SELECT COUNT(DISTINCT ft.md5)
         FROM file_tracking ft
         WHERE ft.status = 'active'
           AND ft.indexed = 1
           AND lower(coalesce(ft.file_ext, '')) IN ({AUDIO_EXTS_SQL})
           AND ft.md5 IS NOT NULL"
    );
    conn.query_row(&sql, [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64
}

#[derive(Serialize, Clone)]
pub struct AudioTimelineReport {
    pub processed: usize,
    pub ok: usize,
    pub failed: usize,
    /// 本批结束后仍待处理的音频数（0 = 完成）。
    pub remaining: u64,
}

/// 为音频补/重做时间轴（分批，供 UI 循环调用）。
///
/// * `force = false`（默认）：只处理 `audio_timeline IS NULL` 的老音频；
/// * `force = true`：**不管有没有时间轴**，把全部已索引音频重新转写一遍
///   —— 用于"识别算法改进后重跑"（如 2026-10-23 的降噪/切分修正）。
///
/// 为什么必须强制重提取：`index_file` 命中 md5 去重就直接复用旧正文，
/// 不跳过去重就永远补不出/换不掉转写（`index_file_forced`）。
///
/// `offset` 只在 `force` 模式使用：候选集是稳定的全量音频，前端按批累加 offset
/// 顺序推进；非 force 模式下候选集会随写入而缩小，所以始终取前 `limit` 个。
///
/// 成本 ≈ 音频总时长 ÷ 2~4（降噪后 VAD 段更多，实测 552s 音频约 330s）+ 分离一遍。
/// 默认一批 3 个、由前端循环驱动并随时可停。
#[tauri::command]
pub async fn backfill_audio_timeline(
    state: State<'_, AppState>,
    limit: Option<usize>,
    force: Option<bool>,
    offset: Option<usize>,
) -> Result<AudioTimelineReport, String> {
    let limit = limit.unwrap_or(3).clamp(1, 50);
    let force = force.unwrap_or(false);
    let offset = offset.unwrap_or(0);
    let indexer = state.indexer.clone();
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = crate::state::TaskGuard::new("audio-timeline");
        let conn = db_pool.get().map_err(|e| format!("db error: {e}"))?;
        // force 模式不按时间轴过滤，但要按 md5 分组并按 (mtime, md5) 稳定排序，
        // 否则 OFFSET 分页会重复/漏处理。
        let pending_clause = if force {
            ""
        } else {
            "AND ci.audio_timeline IS NULL"
        };
        let sql = format!(
            "SELECT ft.id, ft.dir_id, ft.path
             FROM file_tracking ft
             JOIN content_index ci ON ci.md5 = ft.md5
             WHERE ft.status = 'active'
               AND ft.indexed = 1
               AND lower(coalesce(ft.file_ext, '')) IN ({AUDIO_EXTS_SQL})
               {pending_clause}
             GROUP BY ft.md5
             ORDER BY ft.mtime, ft.md5
             LIMIT ?1 OFFSET ?2"
        );
        let candidates: Vec<(String, String, String)> = {
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| format!("db prepare error: {e}"))?;
            let rows = stmt
                .query_map(rusqlite::params![limit as i64, offset as i64], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| format!("db query error: {e}"))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| format!("{e}"))?
        };
        drop(conn);

        let total = candidates.len();
        let (mut ok, mut failed) = (0usize, 0usize);
        for (i, (file_id, dir_id, rel_path)) in candidates.iter().enumerate() {
            crate::state::set_task_progress(
                "audio-timeline",
                (i + 1) as u64,
                total as u64,
                rel_path.clone(),
            );
            // 目录配置 → 绝对路径（目录被移除的残留记录直接算失败）。
            let full_path = db_pool
                .get()
                .ok()
                .and_then(|c| db::dir_config::get_dir(&c, dir_id).ok().flatten())
                .map(|d| crate::scanner::helpers::to_absolute(&d.path, rel_path));
            let Some(full_path) = full_path else {
                failed += 1;
                log::warn!("[AUDIO-TL] {rel_path}: 目录配置缺失，跳过");
                continue;
            };
            // 必须先删旧文档：同一 file_id 重复 add 会留重复 doc（与 reindex_files 同）。
            if let Err(e) = indexer.delete_document_only(file_id) {
                log::warn!("[AUDIO-TL] delete stale doc failed {file_id}: {e}");
            }
            match indexer.index_file_forced(file_id, &full_path, dir_id, None) {
                Ok(()) => {
                    ok += 1;
                    log::info!("[AUDIO-TL] 完成 {rel_path} ({}/{total})", i + 1);
                    // 文本变了、**md5 没变**（同一份文件重新转写）：`index_file` 里
                    // `clear_stale_embeddings` 只在 md5 变化时才清向量，这里抓不到
                    // → 旧向量仍按"占位文本/旧转写"参与语义排序。显式作废，交给
                    // 向量回填任务重建（代价远小于重跑 ASR）。
                    if let Ok(conn) = db_pool.get()
                        && let Ok(Some(rec)) = tracker::get_file_by_id(&conn, file_id)
                        && let Some(md5) = rec.md5.as_deref()
                    {
                        if let Err(e) =
                            conn.execute("DELETE FROM doc_embeddings WHERE md5 = ?1", [md5])
                        {
                            log::warn!("[AUDIO-TL] 作废 doc 向量失败 {md5}: {e}");
                        }
                        if let Err(e) = crate::db::tracker::delete_chunk_embeddings(&conn, md5) {
                            log::warn!("[AUDIO-TL] 作废 chunk 向量失败 {md5}: {e}");
                        }
                    }
                }
                Err(e) => {
                    failed += 1;
                    log::warn!("[AUDIO-TL] {rel_path}: {e}");
                }
            }
        }

        let remaining = db_pool
            .get()
            .map(|c| {
                if force {
                    // 全量重转：候选集固定，按 offset 推算还剩多少
                    let all = indexed_audio_count(&c) as usize;
                    all.saturating_sub(offset + total) as u64
                } else {
                    pending_audio_timeline_count(&c)
                }
            })
            .unwrap_or(0);
        crate::state::push_task_brief(
            "audio-timeline",
            if force {
                format!("音频全量重转：{ok} 成功 / {failed} 失败，剩余 {remaining}")
            } else {
                format!("音频时间轴回填：{ok} 成功 / {failed} 失败，剩余 {remaining}")
            },
        );
        Ok(AudioTimelineReport {
            processed: total,
            ok,
            failed,
            remaining,
        })
    })
    .await
    .map_err(|e| format!("task panicked: {e}"))?
}

#[tauri::command]
pub async fn reindex_files(
    state: State<'_, AppState>,
    file_ids: Vec<String>,
) -> Result<ReextractReport, String> {
    let indexer = state.indexer.clone();
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let (mut ok, mut failed) = (0u64, 0u64);
        for file_id in file_ids {
            let conn = match db_pool.get() {
                Ok(c) => c,
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            let rec = match tracker::get_file_by_id(&conn, &file_id)
                .map_err(|e| format!("{e}"))
                .and_then(|r| r.ok_or_else(|| "file not found".to_string()))
            {
                Ok(r) => r,
                Err(e) => {
                    log::warn!("[REINDEX_FILES] {file_id}: {e}");
                    failed += 1;
                    continue;
                }
            };
            let dir = match db::dir_config::get_dir(&conn, &rec.dir_id)
                .map_err(|e| format!("{e}"))
                .and_then(|d| d.ok_or_else(|| "dir config not found".to_string()))
            {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("[REINDEX_FILES] {file_id}: {e}");
                    failed += 1;
                    continue;
                }
            };
            // NOTE: 这里**不能**先删内容行。
            //
            // 旧实现是「先 delete_content(md5) 再 index_file」，意图是清掉去重缓存
            // 以便真正重新提取。但 `index_file` 内部有两条路径**不写回**内容行：
            //   ① 命中 dedup 缓存（`break 'dedup t` 只返回文本，不落库）
            //   ② 提取失败/被取消（直接 `return Err`）
            // 于是"删了但没写回"→ 该 md5 的内容行**永久消失**；更糟的是同一 md5
            // 被多个文件共用时（实测全库 562 组），一个副本的删除会打掉所有副本
            // 共用的那一行，而并发中的另一个副本若恰好命中 dedup 就不会重建它。
            // 实测后果：文件从「质量」页消失（该页 join content_index），
            // 界面上看不出异常，也无法一键修复。
            //
            // 改法：**先让 index_file 正常走完**（它会用 INSERT OR REPLACE 覆盖
            // 同一 md5 的内容行），成功后再确保内容行存在。见下方 ensure_content_row。
            let full_path = crate::scanner::helpers::to_absolute(&dir.path, &rec.path);
            let md5_for_check = rec.md5.clone();
            drop(conn);
            // Must delete the stale Tantivy doc first — re-adding without it
            // leaves a duplicate document for the same file.
            if let Err(e) = indexer.delete_document_only(&file_id) {
                log::warn!("[REINDEX_FILES] delete stale doc failed {file_id}: {e}");
            }
            match indexer.index_file(&file_id, &full_path, &rec.dir_id, None) {
                Ok(()) => {
                    // 保证内容行存在：万一 index_file 走了 dedup/早退而没有落库，
                    // 这里补一行（空内容 + 标记），杜绝"文件从质量页隐身"。
                    if let Some(ref md5) = md5_for_check
                        && let Ok(conn) = db_pool.get()
                    {
                        if let Err(e) = ensure_content_row(&conn, md5, &rec.path) {
                            log::warn!("[REINDEX_FILES] ensure_content_row {file_id}: {e}");
                        }
                    }
                    ok += 1;
                }
                Err(e) => {
                    log::warn!("[REINDEX_FILES] {}: {e}", rec.path);
                    mark_failed_after_reindex(&db_pool, &file_id, &rec.path, &e.to_string());
                    failed += 1;
                }
            }
        }
        Ok(ReextractReport {
            processed: ok + failed,
            ok,
            failed,
        })
    })
    .await
    .map_err(|e| format!("task panicked: {e}"))?
}

#[tauri::command]
pub fn get_index_errors(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<tracker::IndexError>, String> {
    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    tracker::get_index_errors(&conn, limit.unwrap_or(50)).map_err(|e| format!("{e}"))
}

mod verify;
pub use verify::VerifyReport;
#[cfg(test)]
use verify::next_reextract_state;
pub(crate) use verify::reextract_one;
use verify::run_verify_core;

/// Verify index-content validity: files marked indexed=1 but whose extracted
/// content is empty (trimmed text length 0) are re-extracted once. Recovery
/// updates content + Tantivy; still-empty files are flagged dead_content=1 so
/// automatic runs skip them (manual force re-verify can retry).
#[tauri::command]
pub async fn verify_index_content(
    state: State<'_, AppState>,
    force_dead: bool,
) -> Result<VerifyReport, String> {
    let indexer = state.indexer.clone();
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || run_verify_core(&db_pool, &indexer, force_dead))
        .await
        .map_err(|e| format!("task panicked: {e}"))?
}

#[derive(Serialize)]
pub struct ReextractOutcome {
    pub reextracted: bool,
    pub old_score: Option<f64>,
    pub new_score: Option<f64>,
    pub reason: Option<String>,
}

#[derive(Serialize)]
pub struct QualityReextractReport {
    pub processed: usize,
    pub ok: usize,
    pub failed: usize,
    pub exhausted: usize,
}

#[tauri::command]
pub async fn get_quality_summary(
    state: State<'_, AppState>,
) -> Result<tracker::QualitySummary, String> {
    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    tracker::get_quality_summary(&conn).map_err(|e| format!("{e}"))
}

#[tauri::command]
pub async fn quality_audit(
    state: State<'_, AppState>,
    max_score: Option<f64>,
    limit: Option<usize>,
) -> Result<Vec<tracker::LowQualityRow>, String> {
    if state.is_rebuilding.load(Ordering::SeqCst) {
        return Err("索引重建中，请稍后再试".to_string());
    }
    // `quality_audit` 要求 max_score>0（0 会被 `.unwrap_or(0.5)` 吞成 0.5），
    // 前端用 1.01 表示"全部有评分的文件"。
    let clamped_score = max_score.unwrap_or(0.5).clamp(1e-6, 1.01);
    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    let lim = limit.unwrap_or(100).min(1000);
    tracker::get_low_quality_files(&conn, clamped_score, lim).map_err(|e| format!("{e}"))
}

#[tauri::command]
pub async fn re_extract_file(
    state: State<'_, AppState>,
    file_id: String,
    engine: Option<String>,
) -> Result<ReextractOutcome, String> {
    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    let (old_score, old_count, _old_confidence) = {
        let rec = tracker::get_file_by_id(&conn, &file_id)
            .map_err(|e| format!("{e}"))?
            .ok_or_else(|| "file not found".to_string())?;
        let md5 = rec
            .md5
            .clone()
            .ok_or_else(|| "file has no md5".to_string())?;
        match tracker::get_content_quality(&conn, &md5).map_err(|e| format!("{e}"))? {
            Some(v) => v,
            None => (None, 0, None),
        }
    };
    drop(conn);
    let engine_override = engine.map(|s| ocr::map_engine(&s));
    reextract_one(
        &state.db,
        &state.indexer,
        &file_id,
        old_score,
        old_count,
        engine_override,
    )
    .map_err(|e| format!("{e}"))
}

#[tauri::command]
pub async fn re_extract_low_quality(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<QualityReextractReport, String> {
    let limit = limit.unwrap_or(100);
    let indexer = state.indexer.clone();
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = crate::state::TaskGuard::new("re-extract-low");
        let conn = db_pool.get().map_err(|e| format!("db error: {e}"))?;
        let rows = tracker::get_low_quality_files(&conn, 0.5, limit).map_err(|e| format!("{e}"))?;
        drop(conn);

        let mut processed = 0usize;
        let mut ok = 0usize;
        let mut failed = 0usize;
        let mut exhausted = 0usize;
        let mut seen_md5s = std::collections::HashSet::new();

        for row in &rows {
            let Some(ref file_id) = row.file_id else {
                continue;
            };
            if row.reextract_count >= 3 {
                exhausted += 1;
                continue;
            }
            if !seen_md5s.insert(&row.md5) {
                continue;
            }

            processed += 1;
            match reextract_one(
                &db_pool,
                &indexer,
                file_id,
                row.quality_score,
                row.reextract_count,
                None,
            ) {
                Ok(outcome) if outcome.reextracted => {
                    if outcome.reason.as_deref() == Some("exhausted") {
                        exhausted += 1;
                    } else {
                        ok += 1;
                    }
                }
                Ok(_) => exhausted += 1,
                Err(e) => {
                    log::warn!("[RE-EXTRACT-LOW] {file_id}: {e}");
                    failed += 1;
                }
            }
        }
        crate::state::push_task_brief(
            "re-extract-low",
            format!(
                "低质量文件重提取完成: {processed} 处理, {ok} 成功, {failed} 失败, {exhausted} 耗尽"
            ),
        );
        Ok(QualityReextractReport {
            processed,
            ok,
            failed,
            exhausted,
        })
    })
    .await
    .map_err(|e| format!("task panicked: {e}"))?
}

#[derive(Serialize)]
pub struct QualityBackfillReport {
    pub processed: usize,
    pub scored: usize,
}

/// Shared quality-backfill core: compute and persist quality scores for up to
/// `limit` content rows that are missing one. Returns `(processed, scored)`.
/// Used by the Tauri command [`backfill_quality`] and the CLI
/// `link-searcher quality backfill`. Resolves PDF page counts via
/// [`extractor::pdf::get_pdf_page_count`] and image dims via
/// `image::image_dimensions` using the dir_config roots — identical to the
/// inline logic previously embedded in the Tauri command.
pub(crate) fn run_quality_backfill(
    conn: &rusqlite::Connection,
    limit: usize,
) -> anyhow::Result<(usize, usize)> {
    let dir_roots: std::collections::HashMap<String, String> =
        crate::db::dir_config::list_dirs(conn)?
            .into_iter()
            .map(|d| (d.id, d.path))
            .collect();

    let rows = tracker::get_content_missing_quality(conn, limit)?;
    let mut processed = 0usize;
    let mut scored = 0usize;

    for row in &rows {
        processed += 1;
        let ext = row
            .rel_path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).extension())
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let mut meta = crate::extractor::quality::ExtractMeta {
            ocr_used: row.ocr_used,
            mean_confidence: None,
            page_count: None,
            image_dims: None,
            pre_sanitize_fffd_ratio: None,
            file_size: None,
            ..Default::default()
        };

        // 源文件大小：区分"本来就没有正文"（空文件）与"抽不出正文"（真问题）。
        if let (Some(dir_id), Some(rel)) = (&row.dir_id, &row.rel_path)
            && let Some(root) = dir_roots.get(dir_id)
        {
            let abs = crate::scanner::helpers::to_absolute(root, rel);
            meta.file_size = std::fs::metadata(&abs).ok().map(|m| m.len());
            if ext == "pdf" {
                meta.page_count = crate::extractor::pdf::get_pdf_page_count(&abs).ok();
            } else if matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tiff" | "tif"
            ) {
                meta.image_dims = ::image::image_dimensions(&abs).ok();
            }
        }

        let quality = crate::extractor::quality::compute_quality(&row.text_content, &meta, &ext);
        let flags_json = crate::extractor::quality::flags_to_json(&quality.flags);
        if let Err(e) =
            tracker::update_content_quality(conn, &row.md5, quality.score as f64, &flags_json)
        {
            log::warn!("[QUALITY-BACKFILL] update failed {}: {e}", row.md5);
            continue;
        }
        scored += 1;
    }

    Ok((processed, scored))
}

#[tauri::command]
pub async fn backfill_quality(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<QualityBackfillReport, String> {
    let limit = limit.unwrap_or(2000).min(20000);
    let db_pool = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = crate::state::TaskGuard::new("quality-backfill");
        let conn = db_pool.get().map_err(|e| format!("db error: {e}"))?;
        let (processed, scored) = run_quality_backfill(&conn, limit).map_err(|e| format!("{e}"))?;
        log::info!("[QUALITY-BACKFILL] done: {processed} processed, {scored} scored");
        crate::state::push_task_brief(
            "quality-backfill",
            format!("质量评分回填完成: {processed} 处理, {scored} 评分"),
        );
        Ok(QualityBackfillReport { processed, scored })
    })
    .await
    .map_err(|e| format!("quality-backfill task panicked: {e}"))?
}

/// Manual re-index of a single file. Looks up the DB record, resolves the
/// full disk path from dir_config, and re-extracts + re-indexes.
#[tauri::command]
pub async fn reindex_file(state: State<'_, AppState>, file_id: String) -> Result<(), String> {
    let conn = state.db.get().map_err(|e| format!("db error: {e}"))?;
    let rec = tracker::get_file_by_id(&conn, &file_id)
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "file not found".to_string())?;
    let dir = db::dir_config::get_dir(&conn, &rec.dir_id)
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "dir config not found".to_string())?;
    // NOTE: 不预先 delete_content —— 见 reindex_files 的「先删后写」注释：
    // index_file 失败/取消时不会写回，会永久丢内容行（同一 md5 的其它副本一并受害）。
    // index_file 内部 INSERT OR REPLACE 覆盖同一 md5，成功后再兜底补行。
    let md5 = rec.md5.clone();
    let rel_path = rec.path.clone();
    let full_path = crate::scanner::helpers::to_absolute(&dir.path, &rec.path);
    drop(conn);
    state
        .indexer
        .index_file(&file_id, &full_path, &rec.dir_id, None)
        .map_err(|e| format!("{e}"))?;
    if let Some(md5) = md5
        && let Ok(conn) = state.db.get()
        && let Err(e) = ensure_content_row(&conn, &md5, &rel_path)
    {
        log::warn!("[REINDEX] ensure_content_row {file_id}: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn setup_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        db::init_db(&conn).unwrap();
        conn
    }

    #[test]
    fn indexed_audio_count_counts_unique_content() {
        let conn = setup_conn();
        for (path, md5, indexed) in [
            ("x/a.mp3", "same-md5", 1),
            ("x/b.mp3", "same-md5", 1), // 同内容重复文件 → 只算一次
            ("x/c.wav", "other-md5", 1),
            ("x/d.pdf", "pdf-md5", 1), // 非音频
            ("x/e.mp3", "pending", 0), // 未索引完
        ] {
            tracker::upsert_file(&conn, path, "d1", 0, 1, Some(md5)).unwrap();
            let fid = tracker::get_file_by_path(&conn, path).unwrap().unwrap().id;
            conn.execute(
                "UPDATE file_tracking SET indexed = ?1 WHERE id = ?2",
                rusqlite::params![indexed, fid],
            )
            .unwrap();
        }
        assert_eq!(indexed_audio_count(&conn), 2, "只数已索引音频的唯一内容");
    }

    #[test]
    fn pending_audio_timeline_counts_only_audio_without_timeline() {
        let conn = setup_conn();
        // a.mp3 无时间轴（待回填）、b.mp3 有时间轴、c.mp3 与 a 同内容（只算一次）、
        // d.pdf 非音频、e.mp3 还没索引完（indexed=0，不算）。
        for (path, md5, indexed) in [
            ("x/a.mp3", "same-md5", 1),
            ("x/b.mp3", "with-timeline", 1),
            ("x/c.mp3", "same-md5", 1),
            ("x/d.pdf", "pdf-md5", 1),
            ("x/e.mp3", "pending-md5", 0),
        ] {
            tracker::upsert_file(&conn, path, "d1", 0, 1, Some(md5)).unwrap();
            let fid = tracker::get_file_by_path(&conn, path).unwrap().unwrap().id;
            conn.execute(
                "UPDATE file_tracking SET indexed = ?1 WHERE id = ?2",
                rusqlite::params![indexed, fid],
            )
            .unwrap();
        }

        tracker::store_content(&conn, "same-md5", "同一段音频", false, None).unwrap();
        tracker::store_content(&conn, "with-timeline", "有轴音频", false, None).unwrap();
        tracker::store_audio_timeline(
            &conn,
            "with-timeline",
            &[crate::transcript::AudioSegment {
                start_ms: 0,
                end_ms: 1_000,
                speaker: Some(0),
                text: "有轴音频".into(),
            }],
        )
        .unwrap();
        tracker::store_content(&conn, "pdf-md5", "合同", false, None).unwrap();
        tracker::store_content(&conn, "pending-md5", "还没索引完", false, None).unwrap();

        assert_eq!(
            pending_audio_timeline_count(&conn),
            1,
            "只应统计「已索引 + 音频 + 无时间轴」的唯一内容（a/c 同 md5 只算一次）"
        );

        // 补上时间轴后归零
        tracker::store_audio_timeline(
            &conn,
            "same-md5",
            &[crate::transcript::AudioSegment {
                start_ms: 0,
                end_ms: 1_000,
                speaker: None,
                text: "同一段音频".into(),
            }],
        )
        .unwrap();
        assert_eq!(pending_audio_timeline_count(&conn), 0);
    }

    #[test]
    fn audio_timeline_roundtrips_through_db() {
        let conn = setup_conn();
        tracker::store_content(&conn, "m1", "第一句\n第二句", false, None).unwrap();
        // 无时间轴 → 空
        assert!(tracker::get_audio_timeline(&conn, "m1").is_empty());
        let segs = vec![
            crate::transcript::AudioSegment {
                start_ms: 0,
                end_ms: 2_000,
                speaker: Some(1),
                text: "第一句".into(),
            },
            crate::transcript::AudioSegment {
                start_ms: 2_000,
                end_ms: 4_000,
                speaker: None,
                text: "第二句".into(),
            },
        ];
        tracker::store_audio_timeline(&conn, "m1", &segs).unwrap();
        assert_eq!(tracker::get_audio_timeline(&conn, "m1"), segs);
        // 重写正文（INSERT OR REPLACE）会把时间轴清成 NULL —— 这正是
        // indexer 必须「先正文、后时间轴」的原因。
        tracker::store_content(&conn, "m1", "重写了", false, None).unwrap();
        assert!(tracker::get_audio_timeline(&conn, "m1").is_empty());
    }

    #[test]
    fn ensure_content_row_creates_missing_row_and_keeps_existing() {
        let conn = setup_conn();
        // 缺行 → 补一行空内容，避免文件从质量页（INNER JOIN content_index）隐身
        assert!(tracker::get_content(&conn, "md5miss").unwrap().is_none());
        ensure_content_row(&conn, "md5miss", "LF 李枫/证据/09 照片.pdf").unwrap();
        let row = tracker::get_content(&conn, "md5miss").unwrap();
        assert!(row.is_some(), "必须补出内容行");
        assert_eq!(row.unwrap(), "", "补的行应为空正文");
        // 质量分应为 0（列在待处理里），不算"已修好"
        let (score, _, _) = tracker::get_content_quality(&conn, "md5miss")
            .unwrap()
            .unwrap();
        assert_eq!(score, Some(0.0));

        // 已有正文 → 绝不能覆盖
        tracker::store_content(&conn, "md5has", "真实正文", false, None).unwrap();
        ensure_content_row(&conn, "md5has", "some/path.pdf").unwrap();
        assert_eq!(
            tracker::get_content(&conn, "md5has").unwrap().unwrap(),
            "真实正文",
            "已有内容行不得被兜底逻辑覆盖"
        );
    }

    #[test]
    fn backfill_picks_only_indexed_files_without_embedding() {
        let conn = setup_conn();
        conn.execute("INSERT INTO dir_config (id,path,recursive,created_at,updated_at) VALUES ('d1','/tmp',1,0,0)", [])
            .unwrap();
        let id_a = tracker::upsert_file(&conn, "/a.txt", "d1", 1000, 10, Some("md5a")).unwrap();
        let id_b = tracker::upsert_file(&conn, "/b.txt", "d1", 1000, 10, Some("md5b")).unwrap();
        let id_c = tracker::upsert_file(&conn, "/c.txt", "d1", 1000, 10, Some("md5c")).unwrap();

        // a: indexed + content + NO embedding → should be picked
        tracker::store_content(&conn, "md5a", "content a", false, None).unwrap();
        tracker::update_indexed(&conn, &id_a, Some("md5a")).unwrap();
        // b: indexed but content missing (no md5 row) → skip
        tracker::update_indexed(&conn, &id_b, Some("md5b")).unwrap();
        // c: indexed + content + embedding ALREADY present → skip
        tracker::store_content(&conn, "md5c", "content c", false, None).unwrap();
        tracker::update_indexed(&conn, &id_c, Some("md5c")).unwrap();
        tracker::upsert_embedding(&conn, "md5c", &[1.0, 2.0, 3.0], "fp").unwrap();

        let rows = missing_embedding_rows(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, id_a);
        assert_eq!(rows[0].1, "md5a");
        assert_eq!(rows[0].2, "content a");

        // 属于**别的模型空间**的向量不是缺口：自动回填不该顺手把整库重嵌
        // （用户选了"仅切换，语义检索暂停"就必须真暂停）。换空间走显式重建。
        conn.execute("UPDATE doc_embeddings SET model_fp='other-fp'", [])
            .unwrap();
        let rows = missing_embedding_rows(&conn).unwrap();
        assert_eq!(rows.len(), 1, "只剩真正没有向量的 md5a：{rows:?}");
        assert_eq!(rows[0].1, "md5a");
    }

    #[test]
    fn backfill_picks_files_whose_embedding_is_stale() {
        let conn = setup_conn();
        conn.execute("INSERT INTO dir_config (id,path,recursive,created_at,updated_at) VALUES ('d1','/tmp',1,0,0)", [])
            .unwrap();
        let id = tracker::upsert_file(&conn, "/s.txt", "d1", 1000, 10, Some("md5s")).unwrap();
        tracker::store_content(&conn, "md5s", "old content", false, None).unwrap();
        tracker::update_indexed(&conn, &id, Some("md5s")).unwrap();
        tracker::upsert_embedding(&conn, "md5s", &[1.0, 2.0], "fp").unwrap();

        assert!(
            missing_embedding_rows(&conn).unwrap().is_empty(),
            "fresh embedding must not be selected"
        );

        conn.execute(
            "UPDATE content_index SET indexed_at = indexed_at + 10 WHERE md5 = 'md5s'",
            [],
        )
        .unwrap();

        let rows = missing_embedding_rows(&conn).unwrap();
        assert_eq!(
            rows.len(),
            1,
            "content re-extracted after the embedding must be selected"
        );
        assert_eq!(rows[0].0, id);
    }

    /// verify 会**先删掉**旧 Tantivy 文档再重建；若重建失败而 DB 仍留在 indexed=1，
    /// 索引里就永远没有这份文档 —— 实测这是 heal 每轮都报「缺失 1 份」的元凶。
    /// 重建失败必须降级为失败态。
    #[test]
    fn verify_core_downgrades_failed_retry() {
        use crate::search::IndexManager;
        use std::sync::Arc;

        let db_path =
            std::env::temp_dir().join(format!("verifydown_pool_{}.db", std::process::id()));
        let pool = crate::db::get_pool(db_path.to_str().unwrap()).unwrap();
        let (fid, indexer) = {
            let c = pool.get().unwrap();
            db::init_db(&c).unwrap();
            db::dir_config::add_dir(
                &c,
                isolated_temp_root().to_str().unwrap(),
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap();
            let d_id = db::dir_config::list_dirs(&c).unwrap().remove(0).id;
            // 磁盘上不存在 + 无内容行 → 命中「空内容」候选，且重建必然失败。
            let fid = tracker::upsert_file(&c, "verify_missing_on_disk.txt", &d_id, 100, 1, None)
                .unwrap();
            tracker::update_indexed(&c, &fid, Some("md5verify")).unwrap();
            drop(c);
            let im = Arc::new(std::sync::RwLock::new(IndexManager::create_in_ram()));
            (
                fid,
                Arc::new(crate::indexer::IndexerService::new(pool.clone(), im)),
            )
        };

        let rpt = run_verify_core(&pool, &indexer, false).unwrap();
        assert_eq!(rpt.failed, 1, "{rpt:?}");

        let state: i64 = {
            let c = pool.get().unwrap();
            c.query_row(
                "SELECT indexed FROM file_tracking WHERE id=?1",
                rusqlite::params![fid],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(state, 2, "重建失败后必须降级，否则索引里永远缺这份文档");

        // 不再被当作「空内容」候选反复重试。
        let c = pool.get().unwrap();
        assert!(
            tracker::find_empty_content_files(&c).unwrap().is_empty(),
            "降级后的记录不应再进入校验候选"
        );
        drop(c);
        let _ = std::fs::remove_file(&db_path);
    }

    /// **独占的临时根目录**（每次调用都不同）。
    ///
    /// 为什么必须有它：这些"对着某个目录做索引/自愈"的测试原本直接用 `std::env::temp_dir()`，
    /// 等于把**整个 `%TEMP%`** 注册成被索引目录 —— 并行跑时别的测试往 `%TEMP%` 写的文件会被
    /// 卷进本测试的扫描/统计，断言（`healed == 1` / `db_indexed == 2` …）随之间歇性失败，
    /// **单独跑却必过**（2026-10-15 实测：`integrity_heal_*` 就是这样红的）。
    /// 根本原因不是"测试写得不对"，而是**共享了外部可变状态**（AGENTS 门禁 ④ 那一类）。
    fn isolated_temp_root() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ls_isolated_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create isolated temp root");
        dir
    }

    /// End-to-end: run_verify_core re-extracts a file whose stored content is
    /// empty. A fixable file (real text on disk) recovers; an unfixable one
    /// (binary junk) stays empty and gets flagged dead_content.
    #[test]
    fn verify_core_recovers_or_marks_dead() {
        use crate::search::IndexManager;
        use std::sync::Arc;

        let db_path = std::env::temp_dir().join(format!("verify_pool_{}.db", std::process::id()));
        let pool = crate::db::get_pool(db_path.to_str().unwrap()).unwrap();
        {
            let c = pool.get().unwrap();
            db::init_db(&c).unwrap();
            let tmp_root = isolated_temp_root();
            db::dir_config::add_dir(&c, tmp_root.to_str().unwrap(), None, None, None, None, true)
                .unwrap();
            let d = db::dir_config::list_dirs(&c).unwrap().remove(0);
            let d_id = d.id.clone();

            // Fixable: real .txt with content, but stored content faked empty.
            let good = tmp_root.join(format!("verify_good_{}.txt", std::process::id()));
            std::fs::write(&good, "real recovery text").unwrap();
            let g_id = tracker::upsert_file(
                &c,
                good.file_name().unwrap().to_str().unwrap(),
                &d_id,
                100,
                10,
                None,
            )
            .unwrap();
            tracker::store_content(&c, "md5-good", "   ", false, None).unwrap();
            tracker::update_indexed(&c, &g_id, Some("md5-good")).unwrap();

            // Unfixable: binary junk .txt — any extraction yields empty.
            let bad = tmp_root.join(format!("verify_bad_{}.txt", std::process::id()));
            std::fs::write(&bad, "\u{0}\u{0}\u{0}\u{0}no text").unwrap();
            let b_id = tracker::upsert_file(
                &c,
                bad.file_name().unwrap().to_str().unwrap(),
                &d_id,
                100,
                10,
                None,
            )
            .unwrap();
            tracker::store_content(&c, "md5-bad", "", false, None).unwrap();
            tracker::update_indexed(&c, &b_id, Some("md5-bad")).unwrap();
            drop(c);

            let index = IndexManager::create_in_ram();
            let im = Arc::new(std::sync::RwLock::new(index));
            let indexer = Arc::new(crate::indexer::IndexerService::new(pool.clone(), im));

            let rpt = run_verify_core(&pool, &indexer, false).unwrap();
            assert_eq!(rpt.recovered, 1, "good.txt should recover: {rpt:?}");
            assert_eq!(rpt.dead, 1, "bad.txt should be marked dead: {rpt:?}");

            let c = pool.get().unwrap();
            let gr = tracker::get_file_by_id(&c, &g_id).unwrap().unwrap();
            assert_eq!(gr.dead_content, 0, "recovered file must not be dead");
            let content = tracker::get_content(&c, gr.md5.as_deref().unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(content.trim(), "real recovery text");

            let br = tracker::get_file_by_id(&c, &b_id).unwrap().unwrap();
            assert_eq!(br.dead_content, 1, "empty-after-retry must be flagged dead");
            let _ = std::fs::remove_file(&good);
            let _ = std::fs::remove_file(&bad);
            let _ = std::fs::remove_file(&db_path);
        }
    }

    /// DB↔Tantivy 脱节自愈：DB 标 indexed=1 但 Tantivy 缺失的文件被重灌
    /// （模拟 schema 重建清空索引后未重灌的场景）；两侧一致时无操作（幂等）。
    #[test]
    fn integrity_heal_reindexes_db_orphans() {
        use crate::search::IndexManager;
        use std::sync::Arc;

        let db_path = std::env::temp_dir().join(format!("heal_pool_{}.db", std::process::id()));
        let pool = crate::db::get_pool(db_path.to_str().unwrap()).unwrap();
        let tmp_root = isolated_temp_root();
        let (keep_a, keep_b, file_a, file_b, d_id, indexer) = {
            let c = pool.get().unwrap();
            db::init_db(&c).unwrap();
            let d = db::dir_config::add_dir(
                &c,
                tmp_root.to_str().unwrap(),
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap();
            let d_id = d.id.clone();

            let file_a = tmp_root.join(format!("heal_a_{}.txt", std::process::id()));
            let file_b = tmp_root.join(format!("heal_b_{}.txt", std::process::id()));
            std::fs::write(&file_a, "alpha 毛弟 辱骂 内容").unwrap();
            std::fs::write(&file_b, "bravo 聊天记录 内容").unwrap();
            let keep_a = tracker::upsert_file(
                &c,
                file_a.file_name().unwrap().to_str().unwrap(),
                &d_id,
                100,
                10,
                None,
            )
            .unwrap();
            let keep_b = tracker::upsert_file(
                &c,
                file_b.file_name().unwrap().to_str().unwrap(),
                &d_id,
                100,
                10,
                None,
            )
            .unwrap();
            drop(c);

            let im = Arc::new(std::sync::RwLock::new(IndexManager::create_in_ram()));
            let indexer = Arc::new(crate::indexer::IndexerService::new(pool.clone(), im));

            // a：正常走完整索引流程（DB=indexed 1 + Tantivy 有文档）。单文件
            // 不触发周期 commit，显式提交使其对 searcher 可见。
            indexer.index_file(&keep_a, &file_a, &d_id, None).unwrap();
            indexer.commit_now().unwrap();
            // b：模拟崩溃/重建把 Tantivy 写入丢了——DB 标 indexed=1 但索引里没有。
            let c = pool.get().unwrap();
            c.execute(
                "UPDATE file_tracking SET indexed=1 WHERE id=?1",
                rusqlite::params![keep_b],
            )
            .unwrap();
            drop(c);
            (keep_a, keep_b, file_a, file_b, d_id, indexer)
        };

        // 自愈：应补灌 b（磁盘文件在，走 md5 缓存/提取），a 不受影响。
        let rpt = run_index_integrity_heal(&pool, &indexer).unwrap();
        assert_eq!(rpt.db_indexed, 2, "{rpt:?}");
        assert_eq!(rpt.tantivy_docs, 1, "heal 前 tantivy 只有 a: {rpt:?}");
        assert_eq!(rpt.healed, 1, "b 应被补灌: {rpt:?}");
        assert_eq!(rpt.failed, 0, "{rpt:?}");

        // 幂等：reader_fresh 强制 reload 后，第二轮应看到刚提交的文档，
        // 不再把 b 判为缺失。
        let rpt2 = run_index_integrity_heal(&pool, &indexer).unwrap();
        assert_eq!(rpt2.healed, 0, "两侧一致后应无操作: {rpt2:?}");

        // b 现在真正可被 Tantivy 检索到，且无重复文档。
        {
            let im = indexer
                .index_manager
                .read()
                .unwrap_or_else(|p| p.into_inner());
            let reader = im.reader_fresh().unwrap();
            assert_eq!(
                reader.searcher().num_docs(),
                2,
                "a + 补灌后的 b 都应在索引且不重复"
            );
        }

        let _ = std::fs::remove_file(&file_a);
        let _ = std::fs::remove_file(&file_b);
        let _ = std::fs::remove_file(&db_path);
        let _ = (&keep_a, &keep_b, &d_id);
    }

    /// 无法恢复的记录必须**离开**"indexed=1 但 Tantivy 缺失"的候选集，否则每次
    /// 启动/扫描都会重试并再次失败（实测：同一份文档反复报 `缺失 1 份, 成功 0, 失败 1`）。
    #[test]
    fn integrity_heal_downgrades_unrecoverable_rows() {
        use crate::search::IndexManager;
        use std::sync::Arc;

        let db_path = std::env::temp_dir().join(format!("healdown_pool_{}.db", std::process::id()));
        let pool = crate::db::get_pool(db_path.to_str().unwrap()).unwrap();
        let (fid, indexer) = {
            let c = pool.get().unwrap();
            db::init_db(&c).unwrap();
            let d = db::dir_config::add_dir(
                &c,
                isolated_temp_root().to_str().unwrap(),
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap();
            // 磁盘上不存在，但 DB 标为已索引 → heal 无论如何都重灌不了。
            let fid =
                tracker::upsert_file(&c, "definitely_not_on_disk_xyz.pdf", &d.id, 100, 10, None)
                    .unwrap();
            c.execute(
                "UPDATE file_tracking SET indexed=1, md5='deadbeef' WHERE id=?1",
                rusqlite::params![fid],
            )
            .unwrap();
            drop(c);
            let im = Arc::new(std::sync::RwLock::new(IndexManager::create_in_ram()));
            (
                fid,
                Arc::new(crate::indexer::IndexerService::new(pool.clone(), im)),
            )
        };

        let rpt = run_index_integrity_heal(&pool, &indexer).unwrap();
        assert_eq!(rpt.healed, 0, "{rpt:?}");
        assert_eq!(rpt.failed, 1, "无法恢复的文件应计入失败: {rpt:?}");

        let state: i64 = {
            let c = pool.get().unwrap();
            c.query_row(
                "SELECT indexed FROM file_tracking WHERE id=?1",
                rusqlite::params![fid],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(state, 2, "应降级为失败态，否则每轮 heal 都会重试同一份");

        // 收敛：第二轮不再把它当作缺失项。
        let rpt2 = run_index_integrity_heal(&pool, &indexer).unwrap();
        assert_eq!(rpt2.db_indexed, 0, "失败态行不再计入 indexed=1: {rpt2:?}");
        assert_eq!(rpt2.failed, 0, "{rpt2:?}");

        let _ = std::fs::remove_file(&db_path);
    }

    /// 同一 file_id 在 Tantivy 出现多份（heal 与在途批量索引竞争所致）→
    /// heal 删除全部副本并补写一份，最终每文件唯一。
    #[test]
    fn integrity_heal_collapses_duplicates() {
        use crate::search::IndexManager;
        use std::sync::Arc;

        let db_path = std::env::temp_dir().join(format!("healdup_pool_{}.db", std::process::id()));
        let pool = crate::db::get_pool(db_path.to_str().unwrap()).unwrap();
        let tmp_root = isolated_temp_root();
        let (file_a, d_id, indexer) = {
            let c = pool.get().unwrap();
            db::init_db(&c).unwrap();
            let d = db::dir_config::add_dir(
                &c,
                tmp_root.to_str().unwrap(),
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap();
            let d_id = d.id.clone();
            let file_a = tmp_root.join(format!("healdup_a_{}.txt", std::process::id()));
            std::fs::write(&file_a, "dup 内容 alpha").unwrap();
            let keep_a = tracker::upsert_file(
                &c,
                file_a.file_name().unwrap().to_str().unwrap(),
                &d_id,
                100,
                10,
                None,
            )
            .unwrap();
            drop(c);

            let im = Arc::new(std::sync::RwLock::new(IndexManager::create_in_ram()));
            let indexer = Arc::new(crate::indexer::IndexerService::new(pool.clone(), im));
            indexer.index_file(&keep_a, &file_a, &d_id, None).unwrap();
            indexer.commit_now().unwrap();
            // 模拟竞争重复写入同一文件 → 索引里出现 2 份。
            indexer.index_file(&keep_a, &file_a, &d_id, None).unwrap();
            indexer.commit_now().unwrap();

            let im = indexer
                .index_manager
                .read()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                im.reader_fresh().unwrap().searcher().num_docs(),
                2,
                "先制造重复文档"
            );
            drop(im);
            (file_a, d_id, indexer)
        };

        let rpt = run_index_integrity_heal(&pool, &indexer).unwrap();
        assert_eq!(rpt.deduped, 1, "{rpt:?}");
        assert_eq!(rpt.healed, 0, "{rpt:?}");

        {
            let im = indexer
                .index_manager
                .read()
                .unwrap_or_else(|p| p.into_inner());
            let reader = im.reader_fresh().unwrap();
            assert_eq!(reader.searcher().num_docs(), 1, "去重后只剩一份");
        }

        let _ = std::fs::remove_file(&file_a);
        let _ = std::fs::remove_file(&db_path);
        let _ = &d_id;
    }

    /// P1-B: missing_chunk_embedding_md5s 应返回"有缺块的 md5"，且缺得少的
    /// 优先（部分收敛的文档先补完，尽快产生完整可检索的向量集）。
    #[test]
    fn missing_chunk_embedding_prefers_partial_docs() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init_db(&conn).unwrap();
        // md5-a: 3 块全缺向量（缺 3）
        let long_a = format!(
            "{}。{}。{}。",
            "甲".repeat(5000),
            "乙".repeat(5000),
            "丙".repeat(5000)
        );
        crate::db::tracker::store_content(&conn, "md5-a", &long_a, false, None).unwrap();
        let wa = crate::db::chunks::chunk_text(&long_a);
        assert!(
            wa.len() >= 3,
            "expected >=3 chunks for long_a, got {}",
            wa.len()
        );
        crate::db::chunks::replace_chunks(&conn, "md5-a", &wa).unwrap();

        // md5-b: 3 块但已有 2 块向量（缺 1）
        let long_b = format!(
            "{}。{}。{}。",
            "子".repeat(5000),
            "丑".repeat(5000),
            "寅".repeat(5000)
        );
        crate::db::tracker::store_content(&conn, "md5-b", &long_b, false, None).unwrap();
        let wb = crate::db::chunks::chunk_text(&long_b);
        assert!(wb.len() >= 3);
        crate::db::chunks::replace_chunks(&conn, "md5-b", &wb).unwrap();
        let chunks_b = crate::db::chunks::get_chunks(&conn, "md5-b").unwrap();
        assert!(chunks_b.len() >= 3);
        // 给 md5-b 前 2 块补向量（用 DB 里的真实 chunk_index）
        for c in chunks_b.iter().take(2) {
            crate::db::tracker::upsert_chunk_embedding(
                &conn,
                "md5-b",
                c.chunk_index,
                &[1.0, 2.0, 3.0],
                "fp",
            )
            .unwrap();
        }

        let rows = missing_chunk_embedding_md5s(&conn, 10).unwrap();
        // 缺得少的 md5-b（缺 1）应排在 md5-a（缺 3）前面
        assert_eq!(rows.len(), 2, "both docs have missing chunks: {rows:?}");
        assert_eq!(
            rows[0], "md5-b",
            "fewest-missing should come first: {rows:?}"
        );
        assert_eq!(rows[1], "md5-a");

        // existing_chunk_indexes 只返回已嵌块
        let ex = existing_chunk_indexes(&conn, "md5-b").unwrap();
        assert_eq!(ex.len(), 2);
        assert!(!ex.contains(&chunks_b[2].chunk_index));
    }

    #[test]
    fn next_reextract_state_exhausted_when_improvement_tiny() {
        let (count, exhausted) = next_reextract_state(1, Some(0.3), Some(0.35));
        assert_eq!(count, 3);
        assert!(exhausted);
    }

    #[test]
    fn next_reextract_state_advances_when_improvement_significant() {
        let (count, exhausted) = next_reextract_state(1, Some(0.3), Some(0.5));
        assert_eq!(count, 2);
        assert!(!exhausted);
    }

    #[test]
    fn next_reextract_state_caps_count_at_3() {
        let (count, exhausted) = next_reextract_state(3, Some(0.3), Some(0.5));
        assert_eq!(count, 3);
        assert!(!exhausted);
    }

    #[test]
    fn next_reextract_state_handles_none_old_score() {
        let (count, exhausted) = next_reextract_state(1, None, Some(0.5));
        assert_eq!(count, 2);
        assert!(!exhausted);
    }

    #[test]
    fn next_reextract_state_handles_none_new_score() {
        let (count, exhausted) = next_reextract_state(1, Some(0.3), None);
        assert_eq!(count, 2);
        assert!(!exhausted);
    }

    #[test]
    fn next_reextract_state_handles_both_none() {
        let (count, exhausted) = next_reextract_state(2, None, None);
        assert_eq!(count, 3);
        assert!(!exhausted);
    }

    #[test]
    fn backfill_quality_scores_text_without_file_access() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::run_migrations(&conn).unwrap();
        crate::db::dir_config::add_dir(&conn, "/nonexistent", None, None, None, None, true)
            .unwrap();
        let d = crate::db::dir_config::list_dirs(&conn).unwrap().remove(0);

        let fid_a =
            crate::db::tracker::upsert_file(&conn, "a.txt", &d.id, 100, 10, Some("md5_a")).unwrap();
        crate::db::tracker::update_indexed(&conn, &fid_a, Some("md5_a")).unwrap();
        crate::db::tracker::store_content(
            &conn,
            "md5_a",
            "Hello World 你好世界 test text 12345",
            false,
            None,
        )
        .unwrap();

        let fid_b =
            crate::db::tracker::upsert_file(&conn, "b.pdf", &d.id, 100, 10, Some("md5_b")).unwrap();
        crate::db::tracker::update_indexed(&conn, &fid_b, Some("md5_b")).unwrap();
        crate::db::tracker::store_content(
            &conn,
            "md5_b",
            "PDF extracted text content here with enough chars",
            false,
            None,
        )
        .unwrap();

        let missing = crate::db::tracker::get_content_missing_quality(&conn, 100).unwrap();
        assert_eq!(missing.len(), 2);

        for row in &missing {
            let ext = row
                .rel_path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).extension())
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let meta = crate::extractor::quality::ExtractMeta {
                ocr_used: row.ocr_used,
                mean_confidence: None,
                page_count: None,
                image_dims: None,
                pre_sanitize_fffd_ratio: None,
                file_size: None,
                ..Default::default()
            };
            let quality =
                crate::extractor::quality::compute_quality(&row.text_content, &meta, &ext);
            let flags_json = crate::extractor::quality::flags_to_json(&quality.flags);
            crate::db::tracker::update_content_quality(
                &conn,
                &row.md5,
                quality.score as f64,
                &flags_json,
            )
            .unwrap();
        }

        let still_missing = crate::db::tracker::get_content_missing_quality(&conn, 100).unwrap();
        assert_eq!(still_missing.len(), 0, "all rows should be scored");

        let (score_a, _, _) = crate::db::tracker::get_content_quality(&conn, "md5_a")
            .unwrap()
            .unwrap();
        assert!(score_a.unwrap() > 0.5, "score_a={score_a:?}");
        let (score_b, _, _) = crate::db::tracker::get_content_quality(&conn, "md5_b")
            .unwrap()
            .unwrap();
        assert!(score_b.unwrap() > 0.5, "score_b={score_b:?}");
    }

    #[test]
    fn run_quality_backfill_scores_missing_rows_via_shared_helper() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::run_migrations(&conn).unwrap();
        crate::db::dir_config::add_dir(&conn, "/nonexistent", None, None, None, None, true)
            .unwrap();
        let d = crate::db::dir_config::list_dirs(&conn).unwrap().remove(0);

        let fid =
            crate::db::tracker::upsert_file(&conn, "a.txt", &d.id, 100, 10, Some("md5_a")).unwrap();
        crate::db::tracker::update_indexed(&conn, &fid, Some("md5_a")).unwrap();
        crate::db::tracker::store_content(
            &conn,
            "md5_a",
            "Hello World 你好世界 test text 12345",
            false,
            None,
        )
        .unwrap();

        let (processed, scored) = run_quality_backfill(&conn, 100).unwrap();
        assert_eq!(processed, 1);
        assert_eq!(scored, 1);

        let still_missing = crate::db::tracker::get_content_missing_quality(&conn, 100).unwrap();
        assert_eq!(still_missing.len(), 0);

        let (score, _, _) = crate::db::tracker::get_content_quality(&conn, "md5_a")
            .unwrap()
            .unwrap();
        assert!(score.unwrap() > 0.5);
    }
}
#[cfg(test)]
mod clear_index_tables_tests {
    use super::clear_index_tables;

    fn setup_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::run_migrations(&conn).unwrap();
        conn
    }

    #[test]
    fn clears_tracking_embeddings_and_summaries() {
        let conn = setup_conn();
        crate::db::dir_config::add_dir(&conn, "/d", None, None, None, None, true).unwrap();
        let d = crate::db::dir_config::list_dirs(&conn).unwrap().remove(0);
        let id = crate::db::tracker::upsert_file(&conn, "a.txt", &d.id, 1, 10, None).unwrap();
        crate::db::tracker::upsert_embedding(&conn, "clear-md5", &[0.1, 0.2, 0.3, 0.4], "fp")
            .unwrap();
        crate::db::tracker::upsert_summary(&conn, &id, "summary").unwrap();

        let _ = clear_index_tables(&conn);

        assert_eq!(
            crate::db::tracker::get_files_by_dir(&conn, &d.id)
                .unwrap()
                .len(),
            0
        );
        assert_eq!(crate::db::tracker::count_embeddings(&conn).unwrap(), 0);
        assert!(
            crate::db::tracker::get_summary(&conn, &id)
                .unwrap()
                .is_none()
        );
    }
}
