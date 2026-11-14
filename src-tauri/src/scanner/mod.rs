//! Directory scanner — full and incremental scans with progress reporting.
//!
//! Also provides [`handle_event`] for the real-time file watcher to consume
//! [`FileChangeEvent`]s.

pub mod helpers;
pub mod watcher;

use self::helpers::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result};
use md5::Digest;
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use std::collections::HashMap;

use crate::db::dir_config;
use crate::db::tracker::{self, FileRecord};
use crate::indexer::{BatchJob, IndexerService};

pub use watcher::{ChangeKind, FileChangeEvent, FileWatcher, WatcherCommand};

/// Jobs accumulated during a walk before an in-place [`Scanner::flush_jobs`].
const FLUSH_EVERY: usize = 250;

/// Progress snapshot emitted during a scan.
#[derive(Debug, Clone)]
pub struct ScanProgress {
    pub total: u64,
    pub processed: u64,
    pub errors: u64,
    pub current_file: String,
    pub phase: &'static str, // "scan" | "index"
}

/// Summary returned after a scan completes.
#[derive(Debug, Clone)]
pub struct ScanResult {
    pub total_files: u64,
    pub indexed: u64,
    pub added: u64,
    pub deleted: u64,
    pub modified: u64,
    pub errors: u64,
    pub duration_ms: u64,
}

/// Skip when already indexed and unchanged — spurious Modify events (e.g.
/// Finder QuickLook atime bump) must not trigger re-indexing.
fn should_skip_watcher_event(rec: &FileRecord, mtime: i64, size: u64) -> bool {
    rec.indexed == 1 && rec.mtime == mtime && rec.size == size
}

/// Marks the indexer as "indexing" for the lifetime of a scan so the embedding
/// keepers stay alive across long extraction batches (one batch can run for
/// minutes with nothing newly eligible for embedding). Restores the previous
/// value on drop, so nested scans and early returns (cancellation) are safe.
struct IndexingScope<'a> {
    indexer: &'a IndexerService,
    previous: bool,
}

impl<'a> IndexingScope<'a> {
    fn new(indexer: &'a IndexerService) -> Self {
        let previous = indexer.is_indexing();
        indexer.begin_indexing();
        // Start embedding with the scan rather than after it: the keepers poll
        // while indexing and drain each freshly-committed batch as it lands.
        indexer.ensure_embedding_keepers();
        Self { indexer, previous }
    }
}

impl Drop for IndexingScope<'_> {
    fn drop(&mut self) {
        self.indexer.end_indexing();
        // 嵌套扫描：只有最外层 scope 结束时 previous 才为 false；
        // 但 keeper 应持续运行到所有 scope 都结束，因此不需要在这里重置。
        let _ = self.previous;
    }
}

/// Runs batches of extraction/indexing on background threads so the directory
/// walk keeps feeding work while a slow file is being processed.
///
/// Without this, `batch_index` blocked the walk for the whole batch: one
/// pathological scanned PDF (measured: 88 pages, 489 s) left the other 13
/// extractor threads idle, because no further work could be handed out until
/// that batch finished (observed batch rates: 0.5 files/s stalled vs 9.5 files/s
/// normal). Here the walk submits the next batch while the previous one is still
/// finishing, and both share the same Rayon pool — so total extraction
/// concurrency still stays at the configured cap.
struct BatchPipeline {
    indexer: Arc<IndexerService>,
    inflight: Vec<std::thread::JoinHandle<(u64, u64)>>,
    progress_tx: std::sync::mpsc::Sender<(u64, u64)>,
    progress_rx: std::sync::mpsc::Receiver<(u64, u64)>,
}

impl BatchPipeline {
    /// Max batches in flight. Two is enough to keep the pool busy while one
    /// batch is stuck on a slow file; a deeper window only adds DB write
    /// contention (the writer mutex serialises the Tantivy phase anyway).
    const DEPTH: usize = 2;

    fn new(indexer: Arc<IndexerService>) -> Self {
        let (progress_tx, progress_rx) = std::sync::mpsc::channel();
        Self {
            indexer,
            inflight: Vec::new(),
            progress_tx,
            progress_rx,
        }
    }

    /// Submit one batch for background indexing. Returns the counters of any
    /// batch that had to be joined to make room (backpressure at [`Self::DEPTH`]).
    fn submit(&mut self, jobs: Vec<BatchJob>) -> (u64, u64) {
        let mut finished = (0u64, 0u64);
        if jobs.is_empty() {
            return finished;
        }
        while self.inflight.len() >= Self::DEPTH {
            let handle = self.inflight.remove(0);
            let (ok, errs) = handle.join().unwrap_or((0, 0));
            finished.0 += ok;
            finished.1 += errs;
        }

        let indexer = self.indexer.clone();
        let tx = self.progress_tx.clone();
        self.inflight.push(std::thread::spawn(move || {
            let results = match indexer.batch_index(jobs, |done, total| {
                let _ = tx.send((done, total));
            }) {
                Ok(r) => r,
                Err(e) => {
                    log::error!("[SCAN] 后台批次索引失败: {e}");
                    return (0, 0);
                }
            };
            let ok = results.iter().filter(|r| r.success).count() as u64;
            (ok, results.len() as u64 - ok)
        }));
        finished
    }

    /// Forward buffered per-batch progress to the scan's progress callback.
    fn drain_progress(&self, progress: &impl Fn(ScanProgress)) {
        while let Ok((done, total)) = self.progress_rx.try_recv() {
            progress(ScanProgress {
                total,
                processed: done,
                errors: 0,
                current_file: String::new(),
                phase: "index",
            });
        }
    }

    /// Join every in-flight batch and return the total counters.
    fn finish(&mut self) -> (u64, u64) {
        let mut total = (0u64, 0u64);
        for handle in self.inflight.drain(..) {
            let (ok, errs) = handle.join().unwrap_or((0, 0));
            total.0 += ok;
            total.1 += errs;
        }
        total
    }
}

impl Drop for BatchPipeline {
    fn drop(&mut self) {
        // Never leave a batch writing to the index after the scan returned
        // (early returns on cancellation rely on this).
        let _ = self.finish();
    }
}

/// Walks a directory tree, discovers files, and indexes them via
/// [`IndexerService`].
pub struct Scanner {
    db: Pool<SqliteConnectionManager>,
    indexer: Arc<IndexerService>,
    cancel_scan: Arc<AtomicBool>,
}

impl Scanner {
    pub fn new(db: Pool<SqliteConnectionManager>, indexer: Arc<IndexerService>) -> Self {
        Self::with_cancel(db, indexer, Arc::new(AtomicBool::new(false)))
    }

    /// Same as [`new`], but shares the app-wide cancel flag so the
    /// `cancel_scan` command interrupts the walk and batch index.
    pub fn with_cancel(
        db: Pool<SqliteConnectionManager>,
        indexer: Arc<IndexerService>,
        cancel_scan: Arc<AtomicBool>,
    ) -> Self {
        Self {
            db,
            indexer,
            cancel_scan,
        }
    }

    /// Hand the accumulated jobs to the background pipeline (see
    /// [`BatchPipeline`]), returning the counters of any batch that had to be
    /// joined to make room. The walk no longer waits for a whole batch.
    ///
    /// Called mid-walk every 250 discovered jobs (and once at the end) so
    /// extraction starts while the tree is still being traversed.
    fn flush_jobs(
        &self,
        jobs: &mut Vec<BatchJob>,
        pipeline: &mut BatchPipeline,
        progress: &impl Fn(ScanProgress),
    ) -> Result<(u64, u64)> {
        if jobs.is_empty() || self.cancel_scan.load(Ordering::Acquire) {
            return Ok((0, 0));
        }
        let (ok, errs) = pipeline.submit(std::mem::take(jobs));
        pipeline.drain_progress(progress);
        Ok((ok, errs))
    }

    /// Full scan of a single directory — walk every file, index
    /// new/changed files, and mark files absent from disk as deleted.
    ///
    /// Jobs are flushed in batches of 250 during the walk so indexing
    /// starts while the directory tree is still being traversed.
    pub fn full_scan(&self, dir_id: &str, progress: impl Fn(ScanProgress)) -> Result<ScanResult> {
        let start = Instant::now();
        let _indexing = IndexingScope::new(&self.indexer);
        let mut pipeline = BatchPipeline::new(self.indexer.clone());
        let conn = self.db.get().context("failed to get DB connection")?;

        let config = dir_config::get_dir(&conn, dir_id)?
            .ok_or_else(|| anyhow::anyhow!("dir_config not found: {dir_id}"))?;

        let dir_root = &config.path;
        log::info!("[SCAN] 开始扫描: {}", config.path);
        let exclude = parse_exclude_patterns(&config.exclude_patterns);
        let include_exts = parse_include_exts(&config.include_exts);

        // Record last scan time BEFORE walking — prevents missing files
        // that are modified during the scan.
        record_last_scan(&conn, dir_id)?;
        tracker::reset_unsupported_ext(&conn, dir_id);

        // Phase 1: Count files for the progress bar.
        //
        // Two passes are intentional — the first gives the frontend a `total`
        // so the progress bar renders determinate.  The second does the real
        // indexing.
        //
        // walkdir calls `stat` internally on every entry (it needs the full
        // `stat` struct for descent decisions), so we cannot avoid the syscall
        // entirely.  This first pass is still cheaper because it **only** does
        // the count — no DB queries, no mtime parsing, no indexing.  For very
        // large directories the count itself can take seconds, so we time-box
        // it at 3 s.  When it times out we report total=0 (unknown) and let
        // the frontend show indeterminate progress.
        let total: u64 = {
            let (tx, rx) = std::sync::mpsc::channel();
            let path = config.path.clone();
            let excl = exclude.clone();
            let exts = include_exts.clone();
            std::thread::spawn(move || {
                let n = walkdir::WalkDir::new(&path)
                    .follow_links(false)
                    .into_iter()
                    .filter_entry(|e| !is_excluded(e.path(), &excl))
                    .filter_map(|e| match e {
                        Ok(e) => Some(e),
                        Err(err) => {
                            log::warn!("[SCAN] walk entry error during count: {err}");
                            None
                        }
                    })
                    .filter(|e| e.file_type().is_file())
                    .filter(|e| extension_allowed(e.path(), &exts))
                    .count() as u64;
                let _ = tx.send(n);
            });
            match rx.recv_timeout(std::time::Duration::from_secs(3)) {
                Ok(n) => n,
                Err(_) => {
                    log::warn!(
                        "[SCAN] count phase timed out (>3 s), showing indeterminate progress"
                    );
                    0
                }
            }
        };

        progress(ScanProgress {
            total,
            processed: 0,
            errors: 0,
            current_file: String::new(),
            phase: "scan",
        });

        let mut indexed = 0u64;
        let mut errors = 0u64;
        let mut processed = 0u64;
        let mut on_disk: Vec<DiskEntry> = Vec::new();
        let mut jobs: Vec<BatchJob> = Vec::new();
        let mut added = 0u64;
        let mut modified = 0u64;
        let mut deleted = 0u64;

        // Bulk-load tracked records once instead of a per-file indexed SELECT.
        let records: HashMap<String, FileRecord> = tracker::get_files_by_dir(&conn, dir_id)?
            .into_iter()
            .map(|r| (r.path.clone(), r))
            .collect();

        for entry in walkdir::WalkDir::new(&config.path)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !is_excluded(e.path(), &exclude))
        {
            let Ok(entry) = entry else {
                errors += 1;
                continue;
            };
            if !entry.file_type().is_file() {
                continue;
            }
            if self.cancel_scan.load(Ordering::Acquire) {
                log::info!("[SCAN] 扫描已取消, 停止遍历");
                break;
            }
            let path = entry.path().to_path_buf();
            let path_str = path.to_string_lossy().to_string();
            let rel_path = to_relative(dir_root, &path)?;
            if !extension_allowed(&path, &include_exts) {
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    tracker::bump_unsupported_ext(&conn, &ext.to_lowercase(), dir_id);
                }
                continue;
            }

            processed += 1;
            let name = entry.file_name().to_string_lossy().to_string();

            let meta = match crate::scanner::helpers::metadata_timeout(
                entry.path(),
                std::time::Duration::from_secs(15),
            ) {
                Ok(m) => m,
                Err(e) => {
                    log::warn!("[SCAN] metadata error: {e}");
                    errors += 1;
                    continue;
                }
            };
            let mtime = mtime_micros(&meta).unwrap_or(0);
            let size = meta.len();
            let existing = records.get(&rel_path).cloned();
            let needs_index = needs_reindex(&existing, mtime);
            if let Some(r) = &existing {
                if r.mtime != mtime {
                    modified += 1;
                }
            } else {
                added += 1;
            };

            if needs_index {
                let file_id = tracker::upsert_file(&conn, &rel_path, dir_id, mtime, size, None)?;
                jobs.push(BatchJob {
                    file_id,
                    file_path: path,
                    rel_path: rel_path.clone(),
                    dir_id: dir_id.to_string(),
                });
                if jobs.len() >= FLUSH_EVERY {
                    let (ok, errs) = self.flush_jobs(&mut jobs, &mut pipeline, &progress)?;
                    indexed += ok;
                    errors += errs;
                }
            }

            on_disk.push(DiskEntry {
                abs_path: path_str,
                rel_path,
                size,
                name,
            });

            if processed.is_multiple_of(100) {
                let elapsed = start.elapsed().as_secs_f64();
                let rate = processed as f64 / elapsed.max(0.001);
                let eta = (total - processed) as f64 / rate.max(0.001);
                log::info!(
                    "[SCAN] 进度 [{processed}/{total}] {:.1}s, {:.0} f/s, ETA {:.0}s",
                    elapsed,
                    rate,
                    eta
                );
            }
            progress(ScanProgress {
                total,
                processed,
                errors,
                current_file: String::new(),
                phase: "scan",
            });
        }

        // 遍历阶段结束：连接在「等后台 OCR/提取 worker 完成」期间完全闲置，
        // 释放它以避免占用连接池；后续删除检测需要时再短时重借。
        drop(conn);

        let (ok, errs) = self.flush_jobs(&mut jobs, &mut pipeline, &progress)?;
        indexed += ok;
        errors += errs;
        // 等所有后台批次写完再往下走：删除检测/返回前必须看到最终的 tracking 状态。
        let (ok, errs) = pipeline.finish();
        indexed += ok;
        errors += errs;
        pipeline.drain_progress(&progress);

        // Cancelled — skip the delete-detection pass, commit partial results.
        if self.cancel_scan.load(Ordering::Acquire) {
            log::info!("[SCAN] 已取消, 提交部分结果并返回");
            self.indexer
                .commit()
                .context("failed to commit index after cancelled scan")?;
            let duration_ms = start.elapsed().as_millis() as u64;
            return Ok(ScanResult {
                total_files: total,
                indexed,
                added,
                deleted,
                modified,
                errors,
                duration_ms,
            });
        }

        // Mark files in DB but absent from disk as deleted.
        // 遍历出现错误（目录瞬断/权限/IO）时磁盘清单可能不完整，据此标删会把
        // 仍存在的文件误标 deleted——跳过本轮删除检测，等下次无错扫描再回收。
        if errors > 0 {
            log::warn!("[SCAN] 遍历发生 {errors} 个错误，跳过删除检测以防目录瞬断误标删除");
        } else {
            let conn = self
                .db
                .get()
                .context("failed to get DB connection for delete detection")?;
            let disk_set: std::collections::HashSet<&str> =
                on_disk.iter().map(|e| e.rel_path.as_str()).collect();
            for rec in &tracker::get_files_by_dir(&conn, dir_id)? {
                if rec.status == "active" && !disk_set.contains(rec.path.as_str()) {
                    // ext 被 include_exts 过滤但仍在磁盘：保留记录，非删除。
                    if include_exts.is_some()
                        && !extension_allowed(std::path::Path::new(&rec.path), &include_exts)
                        && to_absolute(dir_root, &rec.path).exists()
                    {
                        continue;
                    }
                    let _ = self.indexer.delete_file(&rec.id);
                    deleted += 1;
                }
            }
            drop(conn);
        }

        self.indexer
            .commit()
            .context("failed to commit index after full scan")?;
        let duration_ms = start.elapsed().as_millis() as u64;
        log::info!(
            "[SCAN] 扫描完成: {total} files, {indexed} indexed, {errors} errors in {duration_ms}ms"
        );
        Ok(ScanResult {
            total_files: total,
            indexed,
            added,
            deleted,
            modified,
            errors,
            duration_ms,
        })
    }

    /// Incremental scan — only processes files whose mtime is newer than
    /// the last recorded scan time.  Falls back to a full scan when no
    /// previous scan time exists.  Also detects deleted files.
    pub fn incremental_scan(
        &self,
        dir_id: &str,
        progress: impl Fn(ScanProgress),
    ) -> Result<ScanResult> {
        let start = Instant::now();
        let _indexing = IndexingScope::new(&self.indexer);
        let mut pipeline = BatchPipeline::new(self.indexer.clone());
        let conn = self.db.get().context("failed to get DB connection")?;

        let last_scan = get_last_scan_time(&conn, dir_id)?;
        if last_scan == 0 {
            return self.full_scan(dir_id, |_| {});
        }

        let config = dir_config::get_dir(&conn, dir_id)?
            .ok_or_else(|| anyhow::anyhow!("dir_config not found: {dir_id}"))?;

        let dir_root = &config.path;
        let exclude = parse_exclude_patterns(&config.exclude_patterns);
        let include_exts = parse_include_exts(&config.include_exts);

        let walker = walkdir::WalkDir::new(&config.path)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !is_excluded(e.path(), &exclude));

        // Record last scan time BEFORE walking the main loop.
        record_last_scan(&conn, dir_id)?;
        tracker::reset_unsupported_ext(&conn, dir_id);

        // Load all tracked records once. The old mtime gate skipped every
        // unchanged file's DB lookup; we now need the record for every file
        // to retry previously-failed ones, so a single bulk query + in-memory
        // lookup beats a per-file indexed SELECT.
        let records: HashMap<String, crate::db::tracker::FileRecord> =
            tracker::get_files_by_dir(&conn, dir_id)?
                .into_iter()
                .map(|r| (r.path.clone(), r))
                .collect();

        let mut on_disk: Vec<DiskEntry> = Vec::new();
        let mut indexed = 0u64;
        let mut errors = 0u64;
        let mut jobs: Vec<BatchJob> = Vec::new();
        let mut added = 0u64;
        let mut modified = 0u64;
        let mut processed = 0u64;

        for entry in walker {
            let Ok(entry) = entry else {
                errors += 1;
                continue;
            };
            if !entry.file_type().is_file() {
                continue;
            }
            if !extension_allowed(entry.path(), &include_exts) {
                if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
                    tracker::bump_unsupported_ext(&conn, &ext.to_lowercase(), dir_id);
                }
                continue;
            }
            if self.cancel_scan.load(Ordering::Acquire) {
                log::info!("[SCAN] 扫描已取消, 停止遍历");
                break;
            }
            let meta = match crate::scanner::helpers::metadata_timeout(
                entry.path(),
                std::time::Duration::from_secs(15),
            ) {
                Ok(m) => m,
                Err(e) => {
                    log::warn!("[SCAN] metadata error: {e}");
                    errors += 1;
                    continue;
                }
            };
            let path = entry.path().to_path_buf();
            let path_str = path.to_string_lossy().to_string();
            let rel_path = to_relative(dir_root, &path)?;
            let name = entry.file_name().to_string_lossy().to_string();
            processed += 1;
            progress(ScanProgress {
                total: 0,
                processed,
                errors: 0,
                current_file: path_str.clone(),
                phase: "scan",
            });
            on_disk.push(DiskEntry {
                abs_path: path_str,
                rel_path: rel_path.clone(),
                size: meta.len(),
                name,
            });

            let mtime = mtime_micros(&meta).unwrap_or(0);
            let existing = records.get(&rel_path).cloned();
            let needs_index = needs_reindex(&existing, mtime);
            if let Some(r) = &existing {
                if r.mtime != mtime {
                    modified += 1;
                }
            } else {
                added += 1;
            };
            // Skip only when mtime unchanged AND no reindex needed — this
            // excludes failed files (handled via manual re-index only).
            if mtime <= last_scan && !needs_index {
                continue;
            }

            if needs_index {
                let file_id =
                    tracker::upsert_file(&conn, &rel_path, dir_id, mtime, meta.len(), None)?;
                jobs.push(BatchJob {
                    file_id,
                    file_path: path,
                    rel_path: rel_path.clone(),
                    dir_id: dir_id.to_string(),
                });
                if jobs.len() >= FLUSH_EVERY {
                    let (ok, errs) = self.flush_jobs(&mut jobs, &mut pipeline, &progress)?;
                    indexed += ok;
                    errors += errs;
                }
            }
        }

        // 遍历阶段结束：连接在「等后台 OCR/提取 worker 完成」期间完全闲置，
        // 释放它以避免占用连接池；后续统计与删除检测需要时再短时重借。
        drop(conn);

        let (ok, errs) = self.flush_jobs(&mut jobs, &mut pipeline, &progress)?;
        indexed += ok;
        errors += errs;
        // 等所有后台批次写完再往下走：删除检测/返回前必须看到最终的 tracking 状态。
        let (ok, errs) = pipeline.finish();
        indexed += ok;
        errors += errs;
        pipeline.drain_progress(&progress);

        // Cancelled — skip the delete-detection pass, commit partial results.
        if self.cancel_scan.load(Ordering::Acquire) {
            log::info!("[SCAN] 已取消, 提交部分结果并返回");
            let conn = self
                .db
                .get()
                .context("failed to get DB connection for cancelled scan stats")?;
            let total_files = tracker::get_files_by_dir(&conn, dir_id)?.len() as u64;
            drop(conn);
            self.indexer
                .commit()
                .context("failed to commit index after cancelled scan")?;
            let duration_ms = start.elapsed().as_millis() as u64;
            return Ok(ScanResult {
                total_files,
                indexed,
                added,
                deleted: 0,
                modified,
                errors,
                duration_ms,
            });
        }

        // Detect and remove deleted files. 遍历出错时同样跳过（磁盘清单不完整，
        // 据此标删会把仍存在的文件误标 deleted）。
        let mut deleted = 0u64;
        let conn = self
            .db
            .get()
            .context("failed to get DB connection for delete detection")?;
        if errors > 0 {
            log::warn!("[SCAN] 遍历发生 {errors} 个错误，跳过删除检测以防目录瞬断误标删除");
        } else {
            let disk_set: std::collections::HashSet<&str> =
                on_disk.iter().map(|e| e.rel_path.as_str()).collect();
            for rec in &tracker::get_files_by_dir(&conn, dir_id)? {
                if rec.status == "active" && !disk_set.contains(rec.path.as_str()) {
                    // ext 被 include_exts 过滤但仍在磁盘：保留记录，非删除。
                    if include_exts.is_some()
                        && !extension_allowed(std::path::Path::new(&rec.path), &include_exts)
                        && to_absolute(dir_root, &rec.path).exists()
                    {
                        continue;
                    }
                    let _ = self.indexer.delete_file(&rec.id);
                    deleted += 1;
                }
            }
        }

        let total_files = tracker::get_files_by_dir(&conn, dir_id)?.len() as u64;
        drop(conn);

        self.indexer
            .commit()
            .context("failed to commit index after incremental scan")?;
        let duration_ms = start.elapsed().as_millis() as u64;
        Ok(ScanResult {
            total_files,
            indexed,
            added,
            deleted,
            modified,
            errors,
            duration_ms,
        })
    }

    pub fn startup_scan(
        &self,
        dir_id: &str,
        progress: impl Fn(ScanProgress),
    ) -> Result<ScanResult> {
        let start = Instant::now();
        let _indexing = IndexingScope::new(&self.indexer);
        let mut pipeline = BatchPipeline::new(self.indexer.clone());
        let conn = self.db.get().context("failed to get DB connection")?;

        let config = dir_config::get_dir(&conn, dir_id)?
            .ok_or_else(|| anyhow::anyhow!("dir_config not found: {dir_id}"))?;

        let dir_root = &config.path;
        log::info!("[STARTUP] 启动扫描: {}", config.path);
        let exclude = parse_exclude_patterns(&config.exclude_patterns);
        let include_exts = parse_include_exts(&config.include_exts);

        let walker = walkdir::WalkDir::new(&config.path)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !is_excluded(e.path(), &exclude));

        // Record last scan time BEFORE walking the main loop.
        record_last_scan(&conn, dir_id)?;
        tracker::reset_unsupported_ext(&conn, dir_id);

        let mut on_disk: Vec<DiskEntry> = Vec::new();
        let mut indexed = 0u64;
        let mut errors = 0u64;
        let mut moved = 0u64;
        let mut added = 0u64;
        let mut modified = 0u64;
        let mut deleted = 0u64;
        let mut jobs: Vec<BatchJob> = Vec::new();
        let mut processed = 0u64;

        for entry in walker {
            let Ok(entry) = entry else {
                errors += 1;
                continue;
            };
            if !entry.file_type().is_file() {
                continue;
            }
            if !extension_allowed(entry.path(), &include_exts) {
                if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
                    tracker::bump_unsupported_ext(&conn, &ext.to_lowercase(), dir_id);
                }
                continue;
            }
            if self.cancel_scan.load(Ordering::Acquire) {
                log::info!("[SCAN] 启动扫描已取消, 停止遍历");
                break;
            }
            let meta = match crate::scanner::helpers::metadata_timeout(
                entry.path(),
                std::time::Duration::from_secs(15),
            ) {
                Ok(m) => m,
                Err(e) => {
                    log::warn!("[SCAN] metadata error: {e}");
                    errors += 1;
                    continue;
                }
            };
            let path = entry.path().to_path_buf();
            let path_str = path.to_string_lossy().to_string();
            let rel_path = to_relative(dir_root, &path)?;
            let name = entry.file_name().to_string_lossy().to_string();
            processed += 1;
            progress(ScanProgress {
                total: 0,
                processed,
                errors: 0,
                current_file: path_str.clone(),
                phase: "scan",
            });

            let mtime = mtime_micros(&meta).unwrap_or(0);
            let size = meta.len();

            let existing = tracker::get_file_by_path(&conn, &rel_path)?;
            let needs_index = needs_reindex(&existing, mtime);
            if let Some(r) = &existing {
                if r.mtime != mtime {
                    modified += 1;
                }
            } else {
                added += 1;
            };

            if needs_index {
                let file_id = tracker::upsert_file(&conn, &rel_path, dir_id, mtime, size, None)?;
                jobs.push(BatchJob {
                    file_id,
                    file_path: path,
                    rel_path: rel_path.clone(),
                    dir_id: dir_id.to_string(),
                });
                if jobs.len() >= FLUSH_EVERY {
                    let (ok, errs) = self.flush_jobs(&mut jobs, &mut pipeline, &progress)?;
                    indexed += ok;
                    errors += errs;
                }
            }

            on_disk.push(DiskEntry {
                abs_path: path_str,
                rel_path,
                size,
                name,
            });
        }

        // 遍历阶段结束：连接在「等后台 OCR/提取 worker 完成」期间完全闲置，释放它。
        drop(conn);

        let (ok, errs) = self.flush_jobs(&mut jobs, &mut pipeline, &progress)?;
        indexed += ok;
        errors += errs;
        // 等所有后台批次写完再往下走：删除检测/返回前必须看到最终的 tracking 状态。
        let (ok, errs) = pipeline.finish();
        indexed += ok;
        errors += errs;
        pipeline.drain_progress(&progress);

        // Cancelled — skip cleanup/move detection, commit partial results.
        if self.cancel_scan.load(Ordering::Acquire) {
            log::info!("[SCAN] 启动扫描已取消, 提交部分结果并返回");
            self.indexer
                .commit()
                .context("failed to commit index after cancelled scan")?;
            let duration_ms = start.elapsed().as_millis() as u64;
            return Ok(ScanResult {
                total_files: 0,
                indexed,
                added,
                deleted: 0,
                modified,
                errors,
                duration_ms,
            });
        }

        // 后台 worker 完成后短时重借连接，做排除文件清理与移位检测。
        let conn = self
            .db
            .get()
            .context("failed to get DB connection for startup cleanup")?;

        let disk_set: std::collections::HashSet<String> =
            on_disk.iter().map(|e| e.rel_path.clone()).collect();

        let mut cleaned = 0u64;
        for rec in &tracker::get_files_by_dir(&conn, dir_id)? {
            if rec.status != "active" {
                continue;
            }
            if is_excluded(std::path::Path::new(&rec.path), &exclude) {
                self.indexer.delete_file(&rec.id)?;
                cleaned += 1;
                deleted += 1;
            }
        }
        if cleaned > 0 {
            log::info!("[STARTUP] 清理排除文件: {} 个", cleaned);
        }

        // Build HashMap index: (name, size) -> Vec<DiskEntry> for O(1) move detection.
        let mut by_name_size: HashMap<(String, u64), Vec<DiskEntry>> = HashMap::new();
        for entry in &on_disk {
            by_name_size
                .entry((entry.name.clone(), entry.size))
                .or_default()
                .push(entry.clone());
        }

        if errors > 0 {
            log::warn!("[STARTUP] 遍历发生 {errors} 个错误，跳过删除检测以防目录瞬断误标删除");
        }

        for rec in &tracker::get_files_by_dir(&conn, dir_id)? {
            if rec.status != "active" || disk_set.contains(&rec.path) {
                continue;
            }

            let old_name = std::path::Path::new(&rec.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();

            let candidate = by_name_size
                .get(&(old_name, rec.size))
                .and_then(|candidates| candidates.iter().find(|e| e.rel_path != rec.path));

            if let Some(found) = candidate {
                // MD5 校验限 ≤10MB（大文件避免整体读入内存 OOM）。大文件候选
                // 视为"已移动"处理：不比对内容，直接删旧记录——新路径的记录
                // B 已由 walk 建立并索引，旧记录不再保留（防幽灵残留）。
                let is_move = found.size <= 10 * 1024 * 1024
                    && rec.md5.as_deref().is_some_and(|expected_md5| {
                        std::fs::read(&found.abs_path)
                            .map(|raw| format!("{:x}", md5::Md5::digest(&raw)) == expected_md5)
                            .unwrap_or(false)
                    });
                if is_move {
                    // 移位：walk 已为新路径建了记录 B（含 Tantivy 文档）。
                    // 硬删 B，让原记录 A 接管新路径——A 保留 md5/内容，不重提取。
                    // file_tracking.path 是 STORED 非 indexed，Tantivy 无需重写。
                    if let Ok(Some(new_rec)) = tracker::get_file_by_path(&conn, &found.rel_path) {
                        tracker::hard_delete_file(&conn, &new_rec.id)?;
                        let _ = self.indexer.delete_document_only(&new_rec.id);
                        // The tracking row is gone for good: drop its per-file
                        // vector too, otherwise it lingers forever. doc 向量按
                        // **md5** 键（v12）：这里 A 与 B 内容相同（同 md5），
                        // 而 A 正接管新路径 —— 所以排除集传空、由"是否还有人
                        // 引用该 md5"决定，向量会被正确保留。
                        if let Some(md5) = new_rec.md5.as_deref()
                            && let Err(e) = tracker::delete_embedding_unreferenced(&conn, md5, "")
                        {
                            log::warn!("[STARTUP] 移位清理 doc 向量失败 {md5}: {e}");
                        }
                        tracker::update_file_path(&conn, &rec.id, &found.rel_path, dir_id)?;
                        log::info!(
                            "[STARTUP] 移位(MD5匹配): {} -> {}",
                            rec.path,
                            found.abs_path
                        );
                        moved += 1;
                        continue;
                    }
                }
            }

            // ext 被 include_exts 过滤但仍在磁盘：保留记录，非删除。
            if include_exts.is_some()
                && !extension_allowed(std::path::Path::new(&rec.path), &include_exts)
                && to_absolute(&config.path, &rec.path).exists()
            {
                continue;
            }

            // 遍历出错（目录瞬断/权限/IO）时磁盘清单不完整，不能据此判定文件
            // 缺失——保留记录，等下次无错扫描再回收，避免批量误标 deleted。
            if errors > 0 {
                continue;
            }

            self.indexer.delete_file(&rec.id)?;
            log::info!("[STARTUP] 删除: {}", rec.path);
            deleted += 1;
        }

        let total_files = tracker::get_files_by_dir(&conn, dir_id)?.len() as u64;
        drop(conn);

        self.indexer
            .commit()
            .context("failed to commit index after startup scan")?;
        let duration_ms = start.elapsed().as_millis() as u64;
        log::info!(
            "[STARTUP] {} 完成: {} files, {} indexed, {} moved, {} errors in {}ms",
            config.path,
            total_files,
            indexed,
            moved,
            errors,
            duration_ms
        );
        Ok(ScanResult {
            total_files,
            indexed,
            added,
            deleted,
            modified,
            errors,
            duration_ms,
        })
    }
}

// ---------------------------------------------------------------------------
// Event-processing helpers for the real-time watcher
// ---------------------------------------------------------------------------

/// Handle a single file change event from the watcher: index or delete.
impl Scanner {
    pub fn handle_event(&self, event: FileChangeEvent) -> Result<()> {
        let conn = self.db.get().context("failed to get DB connection")?;
        let file_path = &event.path;

        // Get directory root for this dir_id
        let dir_config = dir_config::get_dir(&conn, &event.dir_id)?
            .ok_or_else(|| anyhow::anyhow!("dir config not found: {}", event.dir_id))?;

        let dir_root = &dir_config.path;

        // Compute relative path
        let rel_path = to_relative(dir_root, file_path)?;
        let path_str = file_path.to_string_lossy().to_string();

        match event.kind {
            ChangeKind::Create | ChangeKind::Modify => {
                let exclude = parse_exclude_patterns(&dir_config.exclude_patterns);
                if is_excluded(file_path, &exclude) {
                    return Ok(());
                }
                let meta = crate::scanner::helpers::metadata_timeout(
                    file_path,
                    std::time::Duration::from_secs(10),
                )
                .with_context(|| format!("failed to stat {path_str}"))?;
                // 目录事件（notify 对 Folder Create/Modify 也触发）不能当文件登记，
                // 否则 upsert 后 index_file 读目录 → EISDIR (os error 21)
                if !meta.is_file() {
                    return Ok(());
                }
                let mtime = mtime_micros(&meta).unwrap_or(0);
                let size = meta.len();

                // Skip files already marked as failed — soffice side-effects
                // (mtime bump, lock-file create/delete) would otherwise
                // trigger an infinite re-index loop on broken docs.
                let existing = tracker::get_file_by_path(&conn, &rel_path)?;
                if let Some(rec) = &existing
                    && rec.indexed == 2
                {
                    // Failed — skip to avoid infinite re-index loop
                    return Ok(());
                }

                let file_id =
                    tracker::upsert_file(&conn, &rel_path, &event.dir_id, mtime, size, None)?;

                // Compare against the PRE-upsert record: upsert_file
                // overwrites mtime, so a post-upsert lookup always matches
                // and would swallow every Create/Modify event.
                let skip = existing
                    .as_ref()
                    .is_some_and(|rec| should_skip_watcher_event(rec, mtime, size));
                drop(conn);
                if skip {
                    return Ok(());
                }
                match self
                    .indexer
                    .index_file(&file_id, file_path, &event.dir_id, None)
                {
                    Ok(()) => log::info!("[WATCHER] indexed: {path_str}"),
                    Err(e) => log::error!("[WATCHER] failed to index {path_str}: {e}"),
                }
            }
            ChangeKind::Delete => {
                // Look up by relative path since that's how it's stored in DB
                if let Some(record) = tracker::get_file_by_path(&conn, &rel_path)? {
                    self.indexer.delete_file(&record.id)?;
                    log::info!("[WATCHER] deleted: {path_str}");
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::search::IndexManager;
    use std::sync::Arc;
    use tantivy::Index;

    fn setup_env() -> (Pool<SqliteConnectionManager>, Arc<IndexerService>, String) {
        let pool = r2d2::Pool::builder()
            .max_size(2)
            .build(SqliteConnectionManager::memory())
            .unwrap();
        {
            let c = pool.get().unwrap();
            db::run_migrations(&c).unwrap();
        }
        let schema = crate::search::schema::build_schema();
        let _index = Index::create_in_ram(schema);
        crate::search::schema::register_tokenizers(&_index);
        let im = Arc::new(std::sync::RwLock::new(IndexManager::create_in_ram()));
        let svc = Arc::new(IndexerService::new(pool.clone(), im));
        let dir_id = {
            let c = pool.get().unwrap();
            dir_config::add_dir(
                &c,
                std::env::temp_dir().to_str().unwrap(),
                Some("test"),
                None,
                None,
                None,
                true,
            )
            .unwrap()
            .id
        };
        (pool, svc, dir_id)
    }

    #[test]
    fn test_full_scan_empty_dir() {
        let dir = std::env::temp_dir().join(format!("scan_empty_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (pool, svc, dir_id) = setup_env();
        {
            let c = pool.get().unwrap();
            c.execute(
                "UPDATE dir_config SET path=?1 WHERE id=?2",
                rusqlite::params![dir.to_str().unwrap(), dir_id],
            )
            .unwrap();
        }
        let result = Scanner::new(pool, svc).full_scan(&dir_id, |_| {}).unwrap();
        assert_eq!(result.total_files, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_full_scan_indexes_files() {
        let dir = std::env::temp_dir().join(format!("scan_files_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        std::fs::write(dir.join("b.txt"), "world").unwrap();

        let (pool, svc, dir_id) = setup_env();
        {
            let c = pool.get().unwrap();
            c.execute(
                "UPDATE dir_config SET path=?1 WHERE id=?2",
                rusqlite::params![dir.to_str().unwrap(), dir_id],
            )
            .unwrap();
        }
        let result = Scanner::new(pool, svc.clone())
            .full_scan(&dir_id, |_| {})
            .unwrap();
        assert_eq!(result.total_files, 2);
        assert_eq!(result.indexed, 2);
        assert_eq!(result.errors, 0);

        svc.commit().unwrap();
        let mgr = svc.index_manager.read().unwrap(); // nosemgrep: rust-rwlock-read-unwrap
        let reader = mgr.reader().unwrap();
        let searcher = reader.searcher();
        let schema = crate::search::schema::build_schema();
        let cf = schema.get_field("content").unwrap();
        let parser = tantivy::query::QueryParser::for_index(mgr.index(), vec![cf]);
        let top = searcher
            .search(
                &parser.parse_query("hello").unwrap(),
                &tantivy::collector::TopDocs::with_limit(10),
            )
            .unwrap();
        assert_eq!(top.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 走查不再被批次阻塞：一次扫描会跨多个批次（`FLUSH_EVERY` = 250），后台窗口
    /// 提交 + `finish()` 汇总必须不丢计数、不漏文件。
    #[test]
    fn test_full_scan_pipelines_multiple_batches() {
        let dir = std::env::temp_dir().join(format!("scan_pipe_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        const N: usize = 600;
        for i in 0..N {
            std::fs::write(
                dir.join(format!("f{i:04}.txt")),
                format!("pipeline fixture content {i}"),
            )
            .unwrap();
        }

        let (pool, svc, dir_id) = setup_env();
        {
            let c = pool.get().unwrap();
            c.execute(
                "UPDATE dir_config SET path=?1 WHERE id=?2",
                rusqlite::params![dir.to_str().unwrap(), dir_id],
            )
            .unwrap();
        }

        let result = Scanner::new(pool, svc.clone())
            .full_scan(&dir_id, |_| {})
            .unwrap();
        assert_eq!(result.total_files, N as u64);
        assert_eq!(result.indexed, N as u64, "跨批次不应丢计数: {result:?}");
        assert_eq!(result.errors, 0, "{result:?}");

        svc.commit().unwrap();
        let mgr = svc.index_manager.read().unwrap(); // nosemgrep: rust-rwlock-read-unwrap
        let searcher = mgr.reader_fresh().unwrap();
        assert_eq!(
            searcher.searcher().num_docs(),
            N as u64,
            "所有文件都应写入索引"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_incremental_scan_detects_new_file() {
        let dir = std::env::temp_dir().join(format!("scan_incr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("existing.txt"), "existing content").unwrap();

        let (pool, svc, dir_id) = setup_env();
        {
            let c = pool.get().unwrap();
            c.execute(
                "UPDATE dir_config SET path=?1 WHERE id=?2",
                rusqlite::params![dir.to_str().unwrap(), dir_id],
            )
            .unwrap();
        }

        let scanner = Scanner::new(pool, svc.clone());
        scanner.full_scan(&dir_id, |_| {}).unwrap();
        svc.commit().unwrap();

        // Add a new file after the full scan.
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(dir.join("new.txt"), "new file content").unwrap();

        let r2 = scanner.incremental_scan(&dir_id, |_| {}).unwrap();
        assert_eq!(r2.indexed, 1);
        svc.commit().unwrap();

        let mgr = svc.index_manager.read().unwrap(); // nosemgrep: rust-rwlock-read-unwrap
        let reader = mgr.reader().unwrap();
        let searcher = reader.searcher();
        let schema = crate::search::schema::build_schema();
        let cf = schema.get_field("content").unwrap();
        let parser = tantivy::query::QueryParser::for_index(mgr.index(), vec![cf]);
        let top = searcher
            .search(
                &parser.parse_query("existing").unwrap(),
                &tantivy::collector::TopDocs::with_limit(10),
            )
            .unwrap();
        assert_eq!(top.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod watcher_skip_tests {
    use crate::db::tracker::FileRecord;

    fn rec(indexed: i64) -> FileRecord {
        FileRecord {
            id: "id".into(),
            path: "p".into(),
            dir_id: "d".into(),
            mtime: 100,
            size: 5,
            md5: None,
            status: "active".into(),
            indexed,
            error_msg: None,
            created_at: 0,
            updated_at: 0,
            dead_content: 0,
        }
    }

    #[test]
    fn skip_only_when_indexed_and_unchanged() {
        assert!(super::should_skip_watcher_event(&rec(1), 100, 5));
        assert!(!super::should_skip_watcher_event(&rec(1), 101, 5));
        assert!(!super::should_skip_watcher_event(&rec(1), 100, 6));
        assert!(!super::should_skip_watcher_event(&rec(0), 100, 5));
        assert!(!super::should_skip_watcher_event(&rec(3), 100, 5));
    }
}
#[cfg(test)]
mod watcher_dir_tests {
    use super::*;
    use crate::db;
    use crate::scanner::watcher::{ChangeKind, FileChangeEvent};
    use crate::search::IndexManager;
    use std::sync::Arc;
    use tantivy::Index;

    fn setup_env() -> (Pool<SqliteConnectionManager>, Arc<IndexerService>, String) {
        let pool = r2d2::Pool::builder()
            .max_size(2)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap();
        {
            let c = pool.get().unwrap();
            db::run_migrations(&c).unwrap();
        }
        let schema = crate::search::schema::build_schema();
        let _index = Index::create_in_ram(schema);
        crate::search::schema::register_tokenizers(&_index);
        let im = Arc::new(std::sync::RwLock::new(IndexManager::create_in_ram()));
        let svc = Arc::new(IndexerService::new(pool.clone(), im));
        let dir_id = {
            let c = pool.get().unwrap();
            dir_config::add_dir(
                &c,
                std::env::temp_dir().to_str().unwrap(),
                Some("test-wd"),
                None,
                None,
                None,
                true,
            )
            .unwrap()
            .id
        };
        (pool, svc, dir_id)
    }

    /// 缺陷回归：watcher 对 Folder Create/Modify 也触发事件，目录曾被当文件
    /// 登记进 file_tracking（size=256）后 index_file 读目录 → EISDIR。
    /// handle_event 必须跳过目录，不产生任何追踪行。
    #[test]
    fn handle_event_ignores_directory_events() {
        let dir = std::env::temp_dir().join(format!("watcher_dir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let subdir = dir.join("新加坡");
        std::fs::create_dir_all(&subdir).unwrap();
        std::fs::write(subdir.join("x.txt"), "hello").unwrap();

        let (pool, svc, dir_id) = setup_env();
        {
            let c = pool.get().unwrap();
            c.execute(
                "UPDATE dir_config SET path=?1 WHERE id=?2",
                rusqlite::params![dir.to_str().unwrap(), dir_id],
            )
            .unwrap();
        }
        let scanner = Scanner::new(pool.clone(), svc);

        for kind in [ChangeKind::Create, ChangeKind::Modify] {
            scanner
                .handle_event(FileChangeEvent {
                    dir_id: dir_id.clone(),
                    path: subdir.clone(),
                    kind,
                })
                .unwrap();
        }

        let c = pool.get().unwrap();
        let gone = crate::db::tracker::get_file_by_path(&c, "新加坡").unwrap();
        assert!(
            gone.is_none(),
            "directory must not be tracked: {:?}",
            gone.map(|r| (r.path, r.size))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
