//! File-tracking and content-index CRUD.

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::Serialize;
use uuid::Uuid;

/// Indexed state stored in `file_tracking.indexed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexedState {
    Pending = 0,
    Indexed = 1,
    Failed = 2,
    /// Phase-1 extraction complete; Tantivy write pending (mark_extracted).
    Extracted = 3,
}

impl std::fmt::Display for IndexedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::Indexed => write!(f, "indexed"),
            Self::Failed => write!(f, "failed"),
            Self::Extracted => write!(f, "extracted"),
        }
    }
}

/// File status stored in `file_tracking.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Active,
    Deleted,
}

impl std::fmt::Display for FileStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Active => write!(f, "active"),
            Self::Deleted => write!(f, "deleted"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileRecord {
    pub id: String,
    pub path: String,
    pub dir_id: String,
    pub mtime: i64,
    pub size: u64,
    pub md5: Option<String>,
    pub status: String,
    pub indexed: i64,
    pub error_msg: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub dead_content: i64,
}

#[derive(Debug, Clone)]
pub struct IndexStats {
    pub total: u64,
    pub indexed: u64,
    pub pending: u64,
    pub errors: u64,
}

#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    pub md5: String,
    pub count: u64,
    pub paths: Vec<String>,
    pub file_ids: Vec<String>,
}

// -- file_tracking --

pub fn upsert_file(
    conn: &Connection,
    path: &str,
    dir_id: &str,
    mtime: i64,
    size: u64,
    md5: Option<&str>,
) -> Result<String> {
    let now = chrono::Utc::now().timestamp();
    let id = Uuid::new_v4().to_string();
    let file_ext = extension_of(path);
    conn.query_row(
         "INSERT INTO file_tracking (id,path,file_ext,dir_id,mtime,size,md5,status,indexed,error_msg,created_at,updated_at)
          VALUES (?1,?2,?3,?4,?5,?6,?7,'active',0,NULL,?8,?8)
          ON CONFLICT(path) DO UPDATE SET
              file_ext=excluded.file_ext,
              mtime=excluded.mtime, size=excluded.size, md5=excluded.md5,
              status='active',
              indexed=CASE WHEN file_tracking.mtime!=excluded.mtime OR file_tracking.size!=excluded.size THEN 0 ELSE file_tracking.indexed END,
              error_msg=NULL, updated_at=excluded.updated_at
          RETURNING id",
        rusqlite::params![id, path, file_ext, dir_id, mtime, size as i64, md5, now],
        |row| row.get::<_, String>(0),
    )
    .context("upsert_file failed")
}

pub fn mark_deleted(conn: &Connection, file_id: &str) -> Result<()> {
    let n = conn
        .execute(
            "UPDATE file_tracking SET status='deleted', updated_at=?1 WHERE id=?2",
            rusqlite::params![chrono::Utc::now().timestamp(), file_id],
        )
        .context("mark_deleted failed")?;
    if n == 0 {
        anyhow::bail!("file not found: {file_id}");
    }
    Ok(())
}

/// Permanently remove a tracked row (releases its UNIQUE path). Used when a
/// freshly-walked record is superseded by a moved file's original record.
pub fn hard_delete_file(conn: &Connection, file_id: &str) -> Result<()> {
    let n = conn
        .execute(
            "DELETE FROM file_tracking WHERE id=?1",
            rusqlite::params![file_id],
        )
        .context("hard_delete_file failed")?;
    if n == 0 {
        anyhow::bail!("file not found: {file_id}");
    }
    Ok(())
}

pub fn update_file_path(
    conn: &Connection,
    file_id: &str,
    new_path: &str,
    new_dir_id: &str,
) -> Result<()> {
    let file_ext = extension_of(new_path);
    let n = conn
        .execute(
            "UPDATE file_tracking SET path=?1, dir_id=?2, file_ext=?3, updated_at=?4 WHERE id=?5",
            rusqlite::params![
                new_path,
                new_dir_id,
                file_ext,
                chrono::Utc::now().timestamp(),
                file_id
            ],
        )
        .context("update_file_path failed")?;
    if n == 0 {
        anyhow::bail!("file not found: {file_id}");
    }
    Ok(())
}

fn extension_of(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
}

pub(crate) fn backfill_file_ext(conn: &Connection) -> Result<()> {
    let mut stmt = conn
        .prepare("SELECT id, path FROM file_tracking WHERE file_ext IS NULL OR file_ext = ''")
        .context("prepare ext backfill")?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .context("query ext backfill rows")?;
    for row in rows {
        let (id, path) = row.context("read ext backfill row")?;
        let file_ext = extension_of(&path);
        conn.execute(
            "UPDATE file_tracking SET file_ext=?1 WHERE id=?2",
            rusqlite::params![file_ext, id],
        )
        .context("update ext backfill")?;
    }
    Ok(())
}

fn row_to_record(row: &rusqlite::Row) -> rusqlite::Result<FileRecord> {
    Ok(FileRecord {
        id: row.get("id")?,
        path: row.get("path")?,
        dir_id: row.get("dir_id")?,
        mtime: row.get("mtime")?,
        size: row.get::<_, i64>("size")? as u64,
        md5: row.get("md5")?,
        status: row.get("status")?,
        indexed: row.get("indexed")?,
        error_msg: row.get("error_msg")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        dead_content: row.get("dead_content")?,
    })
}

const SEL: &str = "SELECT id,path,dir_id,mtime,size,md5,status,indexed,error_msg,created_at,updated_at,dead_content FROM file_tracking";

pub fn get_file_by_id(conn: &Connection, file_id: &str) -> Result<Option<FileRecord>> {
    let mut s = conn
        .prepare(&format!("{SEL} WHERE id=?1"))
        .context("prepare get_file_by_id")?;
    let mut rows = s.query_map(rusqlite::params![file_id], row_to_record)?;
    Ok(rows.next().transpose()?)
}

/// Batch `get_file_by_id`: one query for a list of ids, preserving input order.
/// Falls back to per-id lookups when the id list is empty (query_map over empty
/// params is not allowed by rusqlite).
pub fn get_files_by_ids(conn: &Connection, ids: &[String]) -> Result<Vec<Option<FileRecord>>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("{SEL} WHERE id IN ({placeholders})");
    let mut s = conn.prepare(&sql).context("prepare get_files_by_ids")?;
    let param_refs: Vec<&dyn rusqlite::types::ToSql> = ids
        .iter()
        .map(|s| s as &dyn rusqlite::types::ToSql)
        .collect();
    let rows = s
        .query_map(param_refs.as_slice(), row_to_record)
        .context("query get_files_by_ids")?;
    let mut by_id: std::collections::HashMap<String, FileRecord> = std::collections::HashMap::new();
    for rec in rows.flatten() {
        by_id.insert(rec.id.clone(), rec);
    }
    Ok(ids.iter().map(|id| by_id.get(id).cloned()).collect())
}

pub fn get_file_by_path(conn: &Connection, path: &str) -> Result<Option<FileRecord>> {
    let mut s = conn
        .prepare(&format!("{SEL} WHERE path=?1"))
        .context("prepare get_file_by_path")?;
    let mut rows = s.query_map(rusqlite::params![path], row_to_record)?;
    Ok(rows.next().transpose()?)
}

/// Escape SQLite LIKE metacharacters `%`, `_` and the escape character `\`.
pub fn escape_like(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '\\' | '%' | '_' => vec!['\\', c],
            _ => vec![c],
        })
        .collect()
}

/// Search files by path fragment (LIKE %path%). Returns at most `limit` file IDs.
pub fn search_file_ids_by_path_fragment(
    conn: &Connection,
    fragment: &str,
    limit: usize,
) -> Result<Vec<String>> {
    let like = format!("%{}%", escape_like(fragment));
    let mut s = conn.prepare(
        "SELECT id FROM file_tracking WHERE lower(path) LIKE ?1 ESCAPE '\\' AND status='active' ORDER BY path LIMIT ?2"
    ).context("prepare search_file_ids_by_path_fragment")?;
    let rows = s.query_map(rusqlite::params![like, limit as i64], |row| {
        row.get::<_, String>(0)
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect search_file_ids_by_path_fragment")
}

pub fn get_files_by_dir(conn: &Connection, dir_id: &str) -> Result<Vec<FileRecord>> {
    let mut s = conn
        .prepare(&format!("{SEL} WHERE dir_id=?1 ORDER BY path"))
        .context("prepare get_files_by_dir")?;
    let rows = s.query_map(rusqlite::params![dir_id], row_to_record)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect files_by_dir")
}

pub fn count_files_by_dir(conn: &Connection, dir_id: &str) -> Result<u64> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_tracking WHERE dir_id=?1",
            rusqlite::params![dir_id],
            |r| r.get(0),
        )
        .context("count_files_by_dir failed")?;
    Ok(count as u64)
}

pub fn delete_files_by_dir(conn: &Connection, dir_id: &str) -> Result<u64> {
    let n = conn
        .execute(
            "DELETE FROM file_tracking WHERE dir_id=?1",
            rusqlite::params![dir_id],
        )
        .context("delete_files_by_dir failed")?;
    Ok(n as u64)
}

/// How many *active* files other than `exclude_file_id` share the same content
/// hash. Content is deduplicated by md5 across directories, so callers must not
/// drop md5-keyed rows (e.g. `chunk_embeddings`) while another active file still
/// references that md5.
pub fn count_other_active_files_with_md5(
    conn: &Connection,
    md5: &str,
    exclude_file_id: &str,
) -> Result<u64> {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_tracking \
             WHERE md5=?1 AND status='active' AND id<>?2",
            rusqlite::params![md5, exclude_file_id],
            |r| r.get(0),
        )
        .context("count_other_active_files_with_md5 failed")?;
    Ok(n as u64)
}

pub fn migrate_paths_to_relative(conn: &Connection) -> Result<u64> {
    let dirs =
        crate::db::dir_config::list_dirs(conn).context("failed to list dirs for migration")?;
    let mut count = 0u64;
    for dir in &dirs {
        // Norm 相对化必须分隔符无关：Windows 老库里 dir.path 可能是反斜杠或
        // \\?\ 前缀、file_tracking.path 可能是绝对反斜杠——LIKE 前缀 + String
        // strip_prefix 在这种混配下全部失配（历史上在 Windows 静默迁移 0 条）。
        // 改为按 dir_id 全量取行、Rust 侧统一归一化后再剥前缀。
        let root_norm = crate::scanner::helpers::normalize_os_path(&dir.path);
        let prefix = format!("{}/", root_norm.trim_end_matches('/'));
        let mut stmt = conn
            .prepare("SELECT id, path FROM file_tracking WHERE dir_id=?1")
            .context("prepare migration select")?;
        let rows = stmt
            .query_map(rusqlite::params![dir.id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .context("query migration rows")?;
        for row in rows {
            let (id, path) = row.context("read migration row")?;
            let norm = crate::scanner::helpers::normalize_os_path(&path);
            let Some(rel) = norm.strip_prefix(&prefix).map(str::to_string) else {
                continue;
            };
            if rel == path {
                continue; // already canonical
            }
            let file_ext = extension_of(&rel);
            conn.execute(
                "UPDATE file_tracking SET path=?1, file_ext=?2 WHERE id=?3",
                rusqlite::params![rel, file_ext, id],
            )
            .context("update migrated path")?;
            count += 1;
        }
    }
    log::info!("[DB] 路径迁移: {} 条记录", count);
    Ok(count)
}

/// One-time normalization of `dir_config.path` rows stored before
/// normalize-on-write existed (Windows: backslashes / `\\?\` prefixes).
/// Runs inside the schema-migration window alongside
/// `migrate_paths_to_relative`; returns the number of rewritten rows.
pub fn migrate_dir_paths_to_forward_slash(conn: &Connection) -> Result<u64> {
    let dirs = crate::db::dir_config::list_dirs(conn)
        .context("failed to list dirs for dir-path migration")?;
    let mut count = 0u64;
    for dir in dirs {
        let normalized = crate::scanner::helpers::normalize_os_path(&dir.path);
        if normalized == dir.path {
            continue;
        }
        conn.execute(
            "UPDATE dir_config SET path=?1 WHERE id=?2",
            rusqlite::params![normalized, dir.id],
        )
        .context("update dir_config path")?;
        count += 1;
    }
    if count > 0 {
        log::info!("[DB] dir_config 路径归一化: {} 条", count);
    }
    Ok(count)
}

/// Absorb a sub-directory's file records into its parent directory:
/// re-roots `path` under the parent and reassigns `dir_id`. Runs in one
/// transaction; `sub_rel` is the sub-directory's path relative to the parent
/// (e.g. `B` for parent `A`, yielding new paths like `B/foo.txt`).
///
/// Also resets the `indexed` flag so a re-scan of the parent rebuilds the
/// Tantivy documents with the new paths (extraction is skipped via the
/// MD5/content dedup, so this is cheap).
pub fn absorb_subdir(
    conn: &Connection,
    sub_dir_id: &str,
    parent_dir_id: &str,
    sub_rel: &str,
) -> Result<u64> {
    let prefix = format!("{sub_rel}/");

    let rows = conn
        .prepare("SELECT id, path, md5 FROM file_tracking WHERE dir_id=?1")
        .context("prepare absorb select")?
        .query_map(rusqlite::params![sub_dir_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("collect absorb rows")?;

    let count = rows.len();
    for (id, path, md5) in rows {
        let new_path = format!("{prefix}{path}");
        let file_ext = extension_of(&new_path);
        conn.execute(
            "UPDATE file_tracking SET path=?1, file_ext=?2, dir_id=?3, indexed=0, md5=?4, error_msg=NULL WHERE id=?5",
            rusqlite::params![new_path, file_ext, parent_dir_id, md5, id],
        )
        .context("absorb update row")?;
    }

    Ok(count as u64)
}

/// Automatic extraction retries before a failed file is left alone. A
/// permanently corrupt/encrypted file should not be re-extracted on every
/// scan; the user can still force a re-index manually.
pub const MAX_EXTRACT_ATTEMPTS: i64 = 3;

pub fn get_files_needing_index(conn: &Connection, limit: usize) -> Result<Vec<FileRecord>> {
    let mut s = conn
        .prepare(&format!(
            "{SEL} WHERE indexed IN (0,3) OR (indexed=2 AND fail_count < {MAX_EXTRACT_ATTEMPTS}) \
             ORDER BY updated_at ASC LIMIT ?1"
        ))
        .context("prepare get_files_needing_index")?;
    let rows = s.query_map(rusqlite::params![limit as i64], row_to_record)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect needing_index")
}

/// Files marked indexed but whose extracted content is empty (trimmed length
/// 0) — candidates for validity re-check. `dead_content=0` keeps previously
/// confirmed-empty files out of automatic verification.
pub fn find_empty_content_files(conn: &Connection) -> Result<Vec<FileRecord>> {
    let mut s = conn
        .prepare(&format!(
            "{SEL} WHERE indexed=1 AND dead_content=0 AND status='active' \
             AND COALESCE(length(trim((SELECT text_content FROM content_index WHERE md5=file_tracking.md5))),0)=0"
        ))
        .context("prepare find_empty_content_files")?;
    let rows = s.query_map([], row_to_record)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect find_empty_content_files")
}

/// Files confirmed empty-content (dead_content=1) — only reachable via
/// manual force re-verify.
pub fn find_dead_files(conn: &Connection) -> Result<Vec<FileRecord>> {
    let mut s = conn
        .prepare(&format!("{SEL} WHERE dead_content=1 AND status='active'"))
        .context("prepare find_dead_files")?;
    let rows = s.query_map([], row_to_record)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect find_dead_files")
}

pub fn update_indexed(conn: &Connection, file_id: &str, md5: Option<&str>) -> Result<()> {
    let n = conn
        .execute(
            "UPDATE file_tracking SET indexed=1, md5=?1, error_msg=NULL, dead_content=0, fail_count=0, updated_at=?2 WHERE id=?3",
            rusqlite::params![md5, chrono::Utc::now().timestamp(), file_id],
        )
        .context("update_indexed failed")?;
    if n == 0 {
        anyhow::bail!("file not found: {file_id}");
    }
    Ok(())
}

/// Bulk-update indexing status in a single transaction. `batch` is
/// `(file_id, md5)` pairs. One commit instead of N autocommits.
pub fn update_indexed_batch(conn: &Connection, batch: &[(String, String)]) -> Result<()> {
    let tx = conn
        .unchecked_transaction()
        .context("update_indexed_batch tx start failed")?;
    {
        let mut stmt = tx
            .prepare(
                "UPDATE file_tracking SET indexed=1, md5=?1, error_msg=NULL, dead_content=0, fail_count=0, updated_at=?2 WHERE id=?3",
            )
            .context("update_indexed_batch prepare failed")?;
        let now = chrono::Utc::now().timestamp();
        for (file_id, md5) in batch {
            stmt.execute(rusqlite::params![md5, now, file_id])
                .context("update_indexed_batch exec failed")?;
        }
    }
    tx.commit().context("update_indexed_batch commit failed")?;
    Ok(())
}

/// Mark a file as having content that verified empty even after a retry.
/// Such files are skipped by future automatic verification (manual re-verify
/// can still force them); any successful re-index clears the flag.
pub fn mark_dead_content(conn: &Connection, file_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE file_tracking SET dead_content=1, updated_at=?1 WHERE id=?2",
        rusqlite::params![chrono::Utc::now().timestamp(), file_id],
    )
    .context("mark_dead_content failed")?;
    Ok(())
}

/// Clear the dead-content flag after any successful extraction.
pub fn clear_dead_content(conn: &Connection, file_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE file_tracking SET dead_content=0, updated_at=?1 WHERE id=?2",
        rusqlite::params![chrono::Utc::now().timestamp(), file_id],
    )
    .context("clear_dead_content failed")?;
    Ok(())
}

pub fn mark_failed(conn: &Connection, file_id: &str, error: &str) -> Result<()> {
    let n = conn
        .execute(
            "UPDATE file_tracking SET indexed=2, error_msg=?1, fail_count=fail_count+1, updated_at=?2 WHERE id=?3",
            rusqlite::params![error, chrono::Utc::now().timestamp(), file_id],
        )
        .context("mark_failed failed")?;
    if n == 0 {
        anyhow::bail!("file not found: {file_id}");
    }
    Ok(())
}

/// [`mark_failed`] with one retry.
///
/// The indexer, the embedding keepers and the integrity heal all write
/// concurrently, so a single `SQLITE_BUSY` would leave the row in the wrong
/// state — observed in the field as `标记失败态失败: mark_failed failed`, which
/// cost a whole extra heal round. Mirrors the retry `mark_extracted` already has.
pub fn mark_failed_retry(conn: &Connection, file_id: &str, error: &str) -> Result<()> {
    match mark_failed(conn, file_id, error) {
        Ok(()) => Ok(()),
        Err(first) => {
            log::warn!("[DB] mark_failed retry for {file_id}: {first}");
            std::thread::sleep(std::time::Duration::from_millis(120));
            mark_failed(conn, file_id, error)
                .map_err(|second| anyhow::anyhow!("mark_failed failed twice: {first}; {second}"))
        }
    }
}

pub fn mark_extracted(conn: &Connection, file_id: &str, md5: Option<&str>) -> Result<()> {
    let n = conn
        .execute(
            "UPDATE file_tracking SET indexed=3, md5=?1, fail_count=0, updated_at=?2 WHERE id=?3",
            rusqlite::params![md5, chrono::Utc::now().timestamp(), file_id],
        )
        .context("mark_extracted failed")?;
    if n == 0 {
        anyhow::bail!("file not found: {file_id}");
    }
    Ok(())
}

fn run_stats_query(conn: &Connection, clause: &str, param: Option<&str>) -> Result<IndexStats> {
    let sql = format!(
        "SELECT COUNT(*) t, \
                COALESCE(SUM(CASE WHEN indexed=1 THEN 1 ELSE 0 END),0) i, \
                COALESCE(SUM(CASE WHEN indexed IN (0,3) THEN 1 ELSE 0 END),0) p, \
                COALESCE(SUM(CASE WHEN indexed=2 THEN 1 ELSE 0 END),0) e \
         FROM file_tracking {clause}"
    );
    let mut s = conn.prepare(&sql).context("prepare stats")?;
    match param {
        Some(p) => s.query_row(rusqlite::params![p], |row| {
            Ok(IndexStats {
                total: row.get::<_, i64>(0)? as u64,
                indexed: row.get::<_, i64>(1)? as u64,
                pending: row.get::<_, i64>(2)? as u64,
                errors: row.get::<_, i64>(3)? as u64,
            })
        }),
        None => s.query_row([], |row| {
            Ok(IndexStats {
                total: row.get::<_, i64>(0)? as u64,
                indexed: row.get::<_, i64>(1)? as u64,
                pending: row.get::<_, i64>(2)? as u64,
                errors: row.get::<_, i64>(3)? as u64,
            })
        }),
    }
    .context("stats query failed")
}

pub fn get_stats(conn: &Connection, dir_id: Option<&str>) -> Result<IndexStats> {
    match dir_id {
        Some(d) => run_stats_query(conn, "WHERE dir_id=?1 AND status='active'", Some(d)),
        None => run_stats_query(conn, "WHERE status='active'", None),
    }
}

pub fn get_duplicates(conn: &Connection) -> Result<Vec<DuplicateGroup>> {
    let mut s = conn
        .prepare(
            "SELECT md5, COUNT(*) cnt, GROUP_CONCAT(path) paths, GROUP_CONCAT(id) ids \
             FROM file_tracking WHERE md5 IS NOT NULL AND status='active' \
             GROUP BY md5 HAVING COUNT(*) > 1",
        )
        .context("prepare duplicates")?;
    let groups = s.query_map([], |row| {
        Ok(DuplicateGroup {
            md5: row.get("md5")?,
            count: row.get::<_, i64>("cnt")? as u64,
            paths: row
                .get::<_, String>("paths")?
                .split(',')
                .map(String::from)
                .collect(),
            file_ids: row
                .get::<_, String>("ids")?
                .split(',')
                .map(String::from)
                .collect(),
        })
    })?;
    groups
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("collect duplicates")
}

mod content;
pub use content::{
    LowQualityRow, MissingQualityRow, QualitySummary, count_reextractable, delete_content,
    get_audio_timeline, get_content, get_content_missing_quality, get_content_ocr_used,
    get_content_quality, get_content_window, get_contents, get_low_quality_files,
    get_quality_summary, store_audio_timeline, store_content, store_content_with_quality,
    store_content_with_quality_and_reextract_count, update_content_quality, update_reextract_state,
};

pub fn get_total_image_files(conn: &Connection) -> Result<u64> {
    conn.query_row(
        "SELECT COUNT(*) FROM file_tracking WHERE status = 'active' AND file_ext IN ('png','jpg','jpeg','gif','bmp','webp','tiff')",
        [],
        |row| row.get(0),
    )
    .map(|c: i64| c as u64)
    .map_err(Into::into)
}

pub fn get_ocred_count(conn: &Connection) -> Result<u64> {
    conn.query_row(
        "SELECT COUNT(DISTINCT ft.md5) FROM file_tracking ft \
         JOIN content_index ci ON ft.md5 = ci.md5 \
         WHERE ft.status = 'active' AND ft.file_ext IN ('png','jpg','jpeg','gif','bmp','webp','tiff') \
         AND ci.char_count > 10",
        [],
        |row| row.get(0),
    )
    .map(|c: i64| c as u64)
    .map_err(Into::into)
}

// -- index_errors --

#[derive(Debug, Serialize)]
pub struct IndexError {
    pub id: i64,
    pub file_id: String,
    pub file_path: String,
    pub error_type: String,
    pub error_msg: String,
    pub created_at: i64,
}

pub fn log_index_error(
    conn: &Connection,
    file_id: &str,
    file_path: &str,
    error_type: &str,
    error_msg: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO index_errors (file_id, file_path, error_type, error_msg, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![file_id, file_path, error_type, error_msg, chrono::Utc::now().timestamp()],
    )?;
    Ok(())
}

pub fn get_index_errors(conn: &Connection, limit: usize) -> Result<Vec<IndexError>> {
    let mut stmt = conn.prepare(
        "SELECT id, file_id, file_path, error_type, error_msg, created_at FROM index_errors ORDER BY created_at DESC LIMIT ?1"
    )?;
    let rows = stmt.query_map(rusqlite::params![limit as i64], |row| {
        Ok(IndexError {
            id: row.get(0)?,
            file_id: row.get(1)?,
            file_path: row.get(2)?,
            error_type: row.get(3)?,
            error_msg: row.get(4)?,
            created_at: row.get(5)?,
        })
    })?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row?);
    }
    Ok(result)
}

pub fn get_hotwords(conn: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut s = conn.prepare("SELECT word FROM hotword_counts ORDER BY count DESC LIMIT ?1")?;
    let rows = s.query_map(rusqlite::params![limit as i64], |row| {
        row.get::<_, String>(0)
    })?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row?);
    }
    Ok(result)
}

/// Increment the seen-count of a file extension that exists on disk but is
/// not in the extractor whitelist. `dir_id` is the scan root that saw it.
pub fn bump_unsupported_ext(conn: &Connection, ext: &str, dir_id: &str) {
    if ext.is_empty() {
        return;
    }
    let _ = conn.execute(
        "INSERT INTO unsupported_ext_stats (ext, count, dir_id, updated_at)
         VALUES (?1, 1, ?2, ?3)
         ON CONFLICT(ext) DO UPDATE SET count = count + 1, updated_at = ?3",
        rusqlite::params![ext, dir_id, chrono::Utc::now().timestamp()],
    );
}

/// Clear stats for one directory before a scan walk begins, so the table
/// reflects the current disk state after the run rather than cumulative totals.
pub fn reset_unsupported_ext(conn: &Connection, dir_id: &str) {
    let _ = conn.execute(
        "DELETE FROM unsupported_ext_stats WHERE dir_id = ?1",
        rusqlite::params![dir_id],
    );
}

pub struct UnsupportedExtStat {
    pub ext: String,
    pub count: u64,
    pub dir_id: String,
    pub updated_at: i64,
}

pub fn get_unsupported_ext_stats(conn: &Connection) -> Result<Vec<UnsupportedExtStat>> {
    let mut s = conn.prepare(
        "SELECT ext, count, dir_id, updated_at FROM unsupported_ext_stats ORDER BY count DESC",
    )?;
    let rows = s.query_map([], |row| {
        Ok(UnsupportedExtStat {
            ext: row.get(0)?,
            count: row.get(1)?,
            dir_id: row.get(2)?,
            updated_at: row.get(3)?,
        })
    })?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row?);
    }
    Ok(result)
}

mod embeddings;
pub use embeddings::{
    count_by_model_fp, count_chunk_embeddings, delete_chunk_embeddings,
    delete_embedding_unreferenced, get_all_chunk_embeddings, get_all_embeddings,
    get_chunk_embeddings_by_md5s, upsert_chunk_embedding, upsert_embedding,
};

/// All active file ids sharing a content md5 (dedup duplicates).
pub fn get_files_by_md5(conn: &Connection, md5: &str) -> Result<Vec<String>> {
    let mut s =
        conn.prepare("SELECT id FROM file_tracking WHERE md5 = ?1 AND status = 'active'")?;
    let rows = s.query_map(rusqlite::params![md5], |row| row.get::<_, String>(0))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect files by md5")
}

/// Match active files whose relative path contains ANY of the given
/// keywords (OR). An empty keyword list matches nothing.
///
/// 排序（2026-10-16 起确定性）：返回名次直接决定路径通道在 RRF 里的权重，
/// 而此前依赖 SQLite 行序 —— 无 ORDER BY 时行序随 VACUUM/重建漂移，同一查询的
/// 注入结果不稳定。规则：① 文件名（basename）命中的检索词数多者在前（"文件名
/// 本身就是答案线索"时信号最强，如 `一审判决书.pdf`）；② 路径任意位置命中的
/// 检索词数；③ 路径字典序兜底（路径唯一，保证全序）。
pub fn path_match_files(conn: &Connection, keywords: &[String]) -> Result<Vec<(String, String)>> {
    if keywords.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = String::from("SELECT id, path FROM file_tracking WHERE status = 'active' AND (");
    let mut params: Vec<String> = Vec::with_capacity(keywords.len());
    for (i, kw) in keywords.iter().enumerate() {
        if i > 0 {
            sql.push_str(" OR ");
        }
        sql.push_str(&format!("path LIKE ?{} ESCAPE '\\'", i + 1));
        params.push(format!("%{}%", escape_like(kw)));
    }
    sql.push(')');
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row?);
    }
    let hit_counts = |path: &str| -> (usize, usize) {
        let file_name = path
            .rsplit(|c| c == '/' || c == '\\')
            .next()
            .unwrap_or(path);
        let base = keywords
            .iter()
            .filter(|k| file_name.contains(k.as_str()))
            .count();
        let total = keywords
            .iter()
            .filter(|k| path.contains(k.as_str()))
            .count();
        (base, total)
    };
    result.sort_by(|a, b| {
        let (ba, ta) = hit_counts(&a.1);
        let (bb, tb) = hit_counts(&b.1);
        bb.cmp(&ba)
            .then_with(|| tb.cmp(&ta))
            .then_with(|| a.1.cmp(&b.1))
    });
    Ok(result)
}

pub fn count_active_files(conn: &Connection) -> Result<u64> {
    conn.query_row(
        "SELECT COUNT(*) FROM file_tracking WHERE status = 'active'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n as u64)
    .context("count active files")
}

/// Number of stored embeddings (for the AI status panel).
pub fn count_embeddings(conn: &Connection) -> Result<u64> {
    conn.query_row("SELECT COUNT(*) FROM doc_embeddings", [], |r| {
        r.get::<_, i64>(0)
    })
    .map(|n| n as u64)
    .context("count embeddings")
}

/// Store (or replace) a document's LLM-generated summary.
pub fn upsert_summary(conn: &Connection, file_id: &str, summary: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO doc_summaries (file_id, summary, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(file_id) DO UPDATE SET summary=excluded.summary, updated_at=excluded.updated_at",
        rusqlite::params![file_id, summary, chrono::Utc::now().timestamp()],
    )?;
    Ok(())
}

/// Load a stored summary by file id, if one exists.
pub fn get_summary(conn: &Connection, file_id: &str) -> Result<Option<String>> {
    let mut s = conn
        .prepare("SELECT summary FROM doc_summaries WHERE file_id = ?1")
        .context("prepare get_summary")?;
    let mut rows = s
        .query_map(rusqlite::params![file_id], |row| row.get::<_, String>(0))
        .context("query get_summary")?;
    match rows.next().transpose()? {
        Some(v) => Ok(Some(v)),
        None => Ok(None),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct QualityReport {
    pub total_active: u64,
    pub failed_count: u64,
    pub failed_samples: Vec<String>,
    pub errors_by_type: Vec<ErrorTypeCount>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorTypeCount {
    pub error_msg: String,
    pub count: u64,
}

pub fn get_quality_report(conn: &Connection) -> Result<QualityReport> {
    let total_active: u64 = count_active_files(conn)?;

    let failed_count: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_tracking WHERE status='active' AND indexed=2",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n as u64)
        .context("count failed")?;

    let mut stmt = conn
        .prepare("SELECT path FROM file_tracking WHERE status='active' AND indexed=2 LIMIT 10")
        .context("prepare failed samples")?;
    let failed_samples: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .context("query failed samples")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("collect failed samples")?;

    let mut err_stmt = conn
        .prepare(
            "SELECT COALESCE(error_msg, 'unknown') AS err, COUNT(*) AS cnt \
             FROM file_tracking WHERE status='active' AND indexed=2 \
             GROUP BY err ORDER BY cnt DESC LIMIT 20",
        )
        .context("prepare error types")?;
    let errors_by_type: Vec<ErrorTypeCount> = err_stmt
        .query_map([], |row| {
            Ok(ErrorTypeCount {
                error_msg: row.get::<_, String>(0)?,
                count: row.get::<_, i64>(1)? as u64,
            })
        })
        .context("query error types")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("collect error types")?;

    Ok(QualityReport {
        total_active,
        failed_count,
        failed_samples,
        errors_by_type,
    })
}

pub fn mark_failed_for_reindex(conn: &Connection) -> Result<u64> {
    let n = conn
        .execute(
            "UPDATE file_tracking SET indexed=0, error_msg=NULL, updated_at=?1 \
             WHERE status='active' AND indexed=2",
            rusqlite::params![chrono::Utc::now().timestamp()],
        )
        .context("mark_failed_for_reindex")?;
    log::info!("[Quality] reset {} failed files for re-indexing", n);
    Ok(n as u64)
}

pub fn mark_file_for_reindex(conn: &Connection, file_id: &str) -> Result<()> {
    let n = conn
        .execute(
            "UPDATE file_tracking SET indexed=0, error_msg=NULL, updated_at=?1 WHERE id=?2",
            rusqlite::params![chrono::Utc::now().timestamp(), file_id],
        )
        .context("mark_file_for_reindex")?;
    if n == 0 {
        anyhow::bail!("file not found: {file_id}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        crate::db::run_migrations(&c).unwrap();
        c
    }

    fn insert_raw_dir(conn: &Connection, id: &str, path: &str) {
        conn.execute(
            "INSERT INTO dir_config (id, path, alias, ocr_lang, exclude_patterns, include_exts, recursive, created_at, updated_at) \
             VALUES (?1, ?2, NULL, 'eng', NULL, NULL, 1, 0, 0)",
            rusqlite::params![id, path],
        ).unwrap();
    }

    fn insert_raw_file(conn: &Connection, path: &str, dir_id: &str) {
        conn.execute(
            "INSERT INTO file_tracking (id, path, dir_id, mtime, size, md5, status, indexed, error_msg, created_at, updated_at, dead_content) \
             VALUES (lower(hex(randomblob(16))), ?1, ?2, 0, 0, NULL, 'active', 1, NULL, 0, 0, 0)",
            rusqlite::params![path, dir_id],
        ).unwrap();
    }

    #[test]
    fn test_migrate_normalizes_legacy_separator_mix() {
        let conn = db();
        insert_raw_dir(&conn, "d1", r"D:\我的目录");
        insert_raw_dir(&conn, "d2", r"\\?\D:\unc");
        insert_raw_file(&conn, r"D:\我的目录\二审\a.pdf", "d1");
        insert_raw_file(&conn, r"\\?\D:\我的目录\b.txt", "d1");
        insert_raw_file(&conn, r"D:\unc\sub\c.md", "d2");
        insert_raw_file(&conn, "already/relative.txt", "d1");

        let normed = migrate_dir_paths_to_forward_slash(&conn).unwrap();
        assert_eq!(normed, 2);

        let migrated = migrate_paths_to_relative(&conn).unwrap();
        assert_eq!(migrated, 3);

        let rows = |id: &str| -> Vec<String> {
            let mut stmt = conn
                .prepare("SELECT path FROM file_tracking WHERE dir_id=?1 ORDER BY path")
                .unwrap();
            stmt.query_map([id], |r| r.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(
            rows("d1"),
            vec!["already/relative.txt", "b.txt", "二审/a.pdf"]
        );
        assert_eq!(rows("d2"), vec!["sub/c.md"]);

        // Idempotent: second pass is a no-op.
        assert_eq!(migrate_dir_paths_to_forward_slash(&conn).unwrap(), 0);
        assert_eq!(migrate_paths_to_relative(&conn).unwrap(), 0);
    }

    #[test]
    fn test_absorb_subdir_reroots_paths_and_dir_id() {
        let conn = db();
        // file_tracking.path is stored relative to the dir root (see
        // scanner to_relative), so sub-dir rows look like "foo.txt".
        let foo_id = upsert_file(&conn, "foo.txt", "sub", 1000, 10, Some("md5foo")).unwrap();
        upsert_file(&conn, "bar.pdf", "sub", 1000, 20, Some("md5bar")).unwrap();

        let n = absorb_subdir(&conn, "sub", "parent", "B").unwrap();
        assert_eq!(n, 2);

        let foo = get_file_by_id(&conn, &foo_id).unwrap().unwrap();
        assert_eq!(foo.path, "B/foo.txt");
        assert_eq!(foo.dir_id, "parent");
        assert_eq!(foo.md5.as_deref(), Some("md5foo"));
        assert_eq!(foo.indexed, 0);

        // old dir no longer holds the rows
        assert_eq!(get_files_by_dir(&conn, "sub").unwrap().len(), 0);
        assert_eq!(get_files_by_dir(&conn, "parent").unwrap().len(), 2);
    }

    #[test]
    fn test_upsert_and_retrieve() {
        let conn = db();
        let id = upsert_file(&conn, "/a.txt", "d1", 1000, 42, None).unwrap();
        let r = get_file_by_id(&conn, &id).unwrap().unwrap();
        assert_eq!(r.path, "/a.txt");
        assert_eq!(r.size, 42);
        assert_eq!(r.status, "active");
    }

    #[test]
    fn test_upsert_updates_existing() {
        let conn = db();
        let id1 = upsert_file(&conn, "/a.txt", "d1", 1000, 42, None).unwrap();
        let id2 = upsert_file(&conn, "/a.txt", "d1", 2000, 99, Some("abc")).unwrap();
        assert_eq!(id1, id2);
        let r = get_file_by_path(&conn, "/a.txt").unwrap().unwrap();
        assert_eq!(r.mtime, 2000);
        assert_eq!(r.md5, Some("abc".into()));
        assert_eq!(r.indexed, 0);
    }

    #[test]
    fn test_mark_deleted() {
        let conn = db();
        let id = upsert_file(&conn, "/a.txt", "d1", 1000, 1, None).unwrap();
        mark_deleted(&conn, &id).unwrap();
        assert_eq!(
            get_file_by_id(&conn, &id).unwrap().unwrap().status,
            "deleted"
        );
        assert!(mark_deleted(&conn, "/nope.txt").is_err());
    }

    #[test]
    fn test_files_by_dir() {
        let conn = db();
        upsert_file(&conn, "/d1/a.txt", "d1", 1000, 1, None).unwrap();
        upsert_file(&conn, "/d1/b.txt", "d1", 1000, 2, None).unwrap();
        upsert_file(&conn, "/d2/c.txt", "d2", 1000, 3, None).unwrap();
        assert_eq!(get_files_by_dir(&conn, "d1").unwrap().len(), 2);
        assert_eq!(get_files_by_dir(&conn, "d2").unwrap().len(), 1);
    }

    #[test]
    fn test_indexing_workflow() {
        let conn = db();
        upsert_file(&conn, "/a.txt", "d1", 1000, 1, None).unwrap();
        let id = upsert_file(&conn, "/b.txt", "d1", 1000, 2, None).unwrap();
        update_indexed(&conn, &id, Some("md5b")).unwrap();
        assert_eq!(get_files_needing_index(&conn, 10).unwrap().len(), 1);

        mark_failed(&conn, &id, "timeout").unwrap();
        let r = get_file_by_id(&conn, &id).unwrap().unwrap();
        assert_eq!(r.indexed, 2);
        assert_eq!(r.error_msg, Some("timeout".into()));
        assert_eq!(get_files_needing_index(&conn, 10).unwrap().len(), 2);
    }

    /// 「重试失败文件」的核心：把 active 的 `indexed=2` 重置为待索引并清空错误，
    /// 其它状态（已索引、已删除）不受影响。普通扫描对 `indexed=2` 会跳过
    /// （`needs_reindex` 返回 false），所以没有这一步「重试」就是空操作。
    #[test]
    fn test_mark_failed_for_reindex_resets_only_active_failures() {
        let conn = db();
        let failed = upsert_file(&conn, "/failed.txt", "d1", 1000, 1, None).unwrap();
        mark_failed(&conn, &failed, "boom").unwrap();
        let ok = upsert_file(&conn, "/ok.txt", "d1", 1000, 2, None).unwrap();
        update_indexed(&conn, &ok, Some("m-ok")).unwrap();
        let deleted = upsert_file(&conn, "/gone.txt", "d1", 1000, 3, None).unwrap();
        mark_failed(&conn, &deleted, "boom").unwrap();
        mark_deleted(&conn, &deleted).unwrap();

        let n = mark_failed_for_reindex(&conn).unwrap();
        assert_eq!(n, 1, "只有 active 的失败记录应被重置");

        let r = get_file_by_id(&conn, &failed).unwrap().unwrap();
        assert_eq!(r.indexed, 0, "失败记录应回到待索引");
        assert_eq!(r.error_msg, None, "错误信息应清空");
        let r = get_file_by_id(&conn, &ok).unwrap().unwrap();
        assert_eq!(r.indexed, 1, "已索引记录不受影响");
        let r = get_file_by_id(&conn, &deleted).unwrap().unwrap();
        assert_eq!(r.indexed, 2, "已删除记录不参与重试");
    }

    #[test]
    fn test_dead_content_lifecycle() {
        let conn = db();
        let id = upsert_file(&conn, "/d.doc", "d1", 1000, 1, None).unwrap();
        update_indexed(&conn, &id, Some("m1")).unwrap();
        assert_eq!(get_file_by_id(&conn, &id).unwrap().unwrap().dead_content, 0);

        // Mark dead -> flag set, excluded from auto-verify, in dead list.
        mark_dead_content(&conn, &id).unwrap();
        assert_eq!(get_file_by_id(&conn, &id).unwrap().unwrap().dead_content, 1);
        assert!(
            find_empty_content_files(&conn).unwrap().is_empty(),
            "dead file must be excluded from auto candidates"
        );
        assert_eq!(find_dead_files(&conn).unwrap().len(), 1);

        // Successful re-index -> flag cleared (Q6-A).
        update_indexed(&conn, &id, Some("m2")).unwrap();
        assert_eq!(get_file_by_id(&conn, &id).unwrap().unwrap().dead_content, 0);
        assert!(find_dead_files(&conn).unwrap().is_empty());
    }

    #[test]
    fn test_find_empty_content_files_picks_truthy_empty() {
        let conn = db();
        // a: indexed with real text -> NOT a candidate
        let a = upsert_file(&conn, "/a.txt", "d1", 1000, 1, None).unwrap();
        update_indexed(&conn, &a, Some("m-a")).unwrap();
        store_content(&conn, "m-a", "real text", false, None).unwrap();

        // b: indexed with empty text (LO fake-success) -> candidate
        let b = upsert_file(&conn, "/b.txt", "d1", 1000, 1, None).unwrap();
        update_indexed(&conn, &b, Some("m-b")).unwrap();
        store_content(&conn, "m-b", "   ", false, None).unwrap();

        // c: indexed but NO content row -> candidate (missing content)
        let c = upsert_file(&conn, "/c.txt", "d1", 1000, 1, None).unwrap();
        update_indexed(&conn, &c, Some("m-c")).unwrap();

        let candidates = find_empty_content_files(&conn).unwrap();
        let ids: Vec<String> = candidates.iter().map(|r| r.id.clone()).collect();
        assert!(
            ids.contains(&b),
            "empty-text file should be candidate: {ids:?}"
        );
        assert!(
            ids.contains(&c),
            "missing-content file should be candidate: {ids:?}"
        );
        assert!(
            !ids.contains(&a),
            "real-text file must NOT be candidate: {ids:?}"
        );
    }

    #[test]
    fn test_stats() {
        let conn = db();
        let a = upsert_file(&conn, "/a.txt", "d1", 1000, 1, None).unwrap();
        let b = upsert_file(&conn, "/b.txt", "d2", 1000, 2, None).unwrap();
        update_indexed(&conn, &a, Some("m_a")).unwrap();
        mark_failed(&conn, &b, "err").unwrap();
        let all = get_stats(&conn, None).unwrap();
        assert_eq!(all.total, 2);
        assert_eq!(all.indexed, 1);
        assert_eq!(all.pending, 0);
        assert_eq!(all.errors, 1);
        assert_eq!(get_stats(&conn, Some("d1")).unwrap().indexed, 1);
    }

    #[test]
    fn test_duplicates() {
        let conn = db();
        upsert_file(&conn, "/a.txt", "d1", 1000, 1, Some("dup")).unwrap();
        upsert_file(&conn, "/b.txt", "d1", 1000, 2, Some("dup")).unwrap();
        upsert_file(&conn, "/c.txt", "d1", 1000, 3, Some("uniq")).unwrap();
        let dups = get_duplicates(&conn).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].count, 2);
    }

    #[test]
    fn test_unsupported_ext_stats_accumulate() {
        let conn = db();
        bump_unsupported_ext(&conn, "wps", "d1");
        bump_unsupported_ext(&conn, "wps", "d1");
        bump_unsupported_ext(&conn, "xyz", "d2");
        bump_unsupported_ext(&conn, "", "d1");
        let stats = get_unsupported_ext_stats(&conn).unwrap();
        assert_eq!(stats.len(), 2);
        let wps = stats.iter().find(|s| s.ext == "wps").unwrap();
        assert_eq!(wps.count, 2);
        assert_eq!(wps.dir_id, "d1");
        let xyz = stats.iter().find(|s| s.ext == "xyz").unwrap();
        assert_eq!(xyz.count, 1);
    }

    #[test]
    fn test_unsupported_ext_reset_per_dir() {
        let conn = db();
        bump_unsupported_ext(&conn, "wps", "d1");
        bump_unsupported_ext(&conn, "xyz", "d2");
        reset_unsupported_ext(&conn, "d1");
        let stats = get_unsupported_ext_stats(&conn).unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].ext, "xyz");
        assert_eq!(stats[0].dir_id, "d2");
    }

    #[test]
    fn test_content_roundtrip() {
        let conn = db();
        store_content(&conn, "m1", "hello", false, None).unwrap();
        assert_eq!(get_content(&conn, "m1").unwrap().unwrap(), "hello");
        assert!(get_content(&conn, "mX").unwrap().is_none());
    }

    /// Insert a minimal active tracking row (needed because `get_all_embeddings`
    /// 按 md5 展开成 file_id)。
    fn track(conn: &Connection, id: &str, md5: &str) {
        conn.execute(
            "INSERT INTO file_tracking (id,path,dir_id,mtime,size,md5,status,indexed,created_at,updated_at) \
             VALUES (?1,?1,'d1',0,0,?2,'active',1,0,0)",
            rusqlite::params![id, md5],
        )
        .unwrap();
    }

    #[test]
    fn test_embedding_roundtrip() {
        let conn = db();
        track(&conn, "f1", "m1");
        track(&conn, "f2", "m2");
        upsert_embedding(&conn, "m1", &[0.5, -1.0, 2.0], "test-fp").unwrap();
        upsert_embedding(&conn, "m2", &[1.0, 2.0], "test-fp").unwrap();
        let all = get_all_embeddings(&conn, None).unwrap();
        assert_eq!(all.len(), 2);
        let v = all.iter().find(|(id, _)| id == "f1").unwrap();
        assert_eq!(v.1, vec![0.5, -1.0, 2.0]);

        // 同内容再覆盖（md5 冲突 → 更新，不新增行）。
        upsert_embedding(&conn, "m1", &[9.0], "test-fp").unwrap();
        let all = get_all_embeddings(&conn, None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all.iter().find(|(id, _)| id == "f1").unwrap().1, vec![9.0]);

        // 排除集只排除"自己"：没有**其它**活跃文件引用 m1 → 该内容确已消失 → 删。
        assert_eq!(delete_embedding_unreferenced(&conn, "m1", "f1").unwrap(), 1);
        assert_eq!(count_embeddings(&conn).unwrap(), 1);
        // 仍被 f2 引用 → 不删（共享内容感知）。
        assert_eq!(delete_embedding_unreferenced(&conn, "m2", "f1").unwrap(), 0);
        assert_eq!(count_embeddings(&conn).unwrap(), 1);
        // 无人引用 m2（排除它唯一的持有者 f2）→ 删。
        assert_eq!(delete_embedding_unreferenced(&conn, "m2", "f2").unwrap(), 1);
        assert_eq!(count_embeddings(&conn).unwrap(), 0);
    }

    /// 同内容的多个文件共享**一份**向量，但读回来要按 file_id 各出一行
    /// （检索侧按 file_id 对上 BM25 名单）。
    #[test]
    fn test_duplicate_content_shares_one_vector_row() {
        let conn = db();
        track(&conn, "a", "md5-dup");
        track(&conn, "b", "md5-dup");
        upsert_embedding(&conn, "md5-dup", &[1.0], "test-fp").unwrap();
        assert_eq!(count_embeddings(&conn).unwrap(), 1, "同内容只存一份");
        let all = get_all_embeddings(&conn, None).unwrap();
        assert_eq!(all.len(), 2, "读侧按 file_id 展开");
        assert_eq!(all.iter().filter(|(_, v)| v == &vec![1.0]).count(), 2);
        // 删掉 a 后 b 还在引用 → 向量保留。
        conn.execute("UPDATE file_tracking SET status='deleted' WHERE id='a'", [])
            .unwrap();
        assert_eq!(
            delete_embedding_unreferenced(&conn, "md5-dup", "").unwrap(),
            0
        );
        assert_eq!(count_embeddings(&conn).unwrap(), 1);
        // 非活跃文件不再出现在候选里。
        assert_eq!(get_all_embeddings(&conn, None).unwrap().len(), 1);
    }

    #[test]
    fn test_chunk_embedding_roundtrip() {
        let conn = db();
        upsert_chunk_embedding(&conn, "m1", 0, &[0.5, -1.0, 2.0], "test-fp").unwrap();
        upsert_chunk_embedding(&conn, "m1", 1, &[1.0, 2.0], "test-fp").unwrap();
        upsert_chunk_embedding(&conn, "m2", 0, &[3.0], "test-fp").unwrap();
        let all = get_all_chunk_embeddings(&conn, None).unwrap();
        assert_eq!(all.len(), 3);
        let v = all.iter().find(|(m, i, _)| m == "m1" && *i == 0).unwrap();
        assert_eq!(v.2, vec![0.5, -1.0, 2.0]);

        // upsert replaces the same (md5, chunk_index) row.
        upsert_chunk_embedding(&conn, "m1", 0, &[9.0], "test-fp").unwrap();
        let all = get_all_chunk_embeddings(&conn, None).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(
            all.iter().find(|(m, i, _)| m == "m1" && *i == 0).unwrap().2,
            vec![9.0]
        );

        // delete by md5 removes only that md5's chunks.
        delete_chunk_embeddings(&conn, "m1").unwrap();
        assert_eq!(count_chunk_embeddings(&conn).unwrap(), 1);
        assert_eq!(get_all_chunk_embeddings(&conn, None).unwrap()[0].0, "m2");
    }

    /// 切换模型后，旧指纹的行必须**结构性地**不参与检索 —— 不是靠"维度恰好
    /// 不同"来碰运气。v14 之前这条只能靠日志推断。
    #[test]
    fn test_embeddings_filtered_by_model_fp() {
        let conn = db();
        track(&conn, "f1", "m1");
        track(&conn, "f2", "m2");
        upsert_embedding(&conn, "m1", &[1.0, 0.0], "fp-old").unwrap();
        upsert_embedding(&conn, "m2", &[0.0, 1.0], "fp-new").unwrap();

        let only_new = get_all_embeddings(&conn, Some("fp-new")).unwrap();
        assert_eq!(only_new.len(), 1);
        assert_eq!(only_new[0].0, "f2");

        let only_old = get_all_embeddings(&conn, Some("fp-old")).unwrap();
        assert_eq!(only_old.len(), 1);
        assert_eq!(only_old[0].0, "f1");

        assert!(
            get_all_embeddings(&conn, Some("fp-missing"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(get_all_embeddings(&conn, None).unwrap().len(), 2);

        upsert_chunk_embedding(&conn, "m1", 0, &[1.0], "fp-old").unwrap();
        upsert_chunk_embedding(&conn, "m2", 0, &[1.0], "fp-new").unwrap();
        let chunks = get_all_chunk_embeddings(&conn, Some("fp-new")).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].0, "m2");

        // 指纹统计是"混空间"的直接事实来源。
        let counts = count_by_model_fp(&conn).unwrap();
        assert_eq!(
            counts,
            vec![("fp-new".to_string(), 1, 1), ("fp-old".to_string(), 1, 1)]
        );
    }

    #[test]
    fn test_files_by_md5() {
        let conn = db();
        upsert_file(&conn, "/a.txt", "d1", 1000, 1, Some("shared")).unwrap();
        let b = upsert_file(&conn, "/b.txt", "d1", 1000, 2, Some("shared")).unwrap();
        upsert_file(&conn, "/c.txt", "d1", 1000, 3, Some("uniq")).unwrap();
        let ids = get_files_by_md5(&conn, "shared").unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&b));
        assert!(get_files_by_md5(&conn, "nope").unwrap().is_empty());
    }

    #[test]
    fn test_hard_delete_releases_unique_path() {
        let conn = db();
        let dir_id = "d1";
        let id_a = upsert_file(&conn, "a.txt", dir_id, 1, 10, None).unwrap();
        let id_b = upsert_file(&conn, "b.txt", dir_id, 1, 10, None).unwrap();

        // Hard-deleting b frees its path so a's path can be moved onto it.
        hard_delete_file(&conn, &id_b).unwrap();
        assert!(get_file_by_path(&conn, "b.txt").unwrap().is_none());
        update_file_path(&conn, &id_a, "b.txt", dir_id).unwrap();

        let moved = get_file_by_path(&conn, "b.txt")
            .unwrap()
            .expect("a now owns b.txt");
        assert_eq!(moved.id, id_a);
    }

    fn quality_result(
        score: f32,
        flags: Vec<crate::extractor::quality::QualityFlag>,
    ) -> crate::extractor::quality::QualityResult {
        crate::extractor::quality::QualityResult {
            score,
            printable_ratio: 0.9,
            fffd_ratio: 0.0,
            confidence: None,
            density_norm: 0.5,
            lexicon_hit_rate: 0.8,
            flags,
        }
    }

    #[test]
    fn test_store_content_with_quality_roundtrip() {
        let conn = db();
        let qr = quality_result(0.82, vec![]);
        store_content_with_quality(&conn, "q1", "good text", false, None, Some(&qr)).unwrap();

        let (score, reext_count, _conf) = get_content_quality(&conn, "q1").unwrap().unwrap();
        assert!(
            (score.unwrap() - 0.82).abs() < 0.01,
            "score should be ~0.82, got {score:?}"
        );
        assert_eq!(reext_count, 0);
    }

    #[test]
    fn test_store_content_with_quality_none() {
        let conn = db();
        store_content_with_quality(&conn, "q2", "plain text", true, Some(50), None).unwrap();

        let (score, reext_count, _conf) = get_content_quality(&conn, "q2").unwrap().unwrap();
        assert!(score.is_none(), "no quality → NULL score");
        assert_eq!(reext_count, 0);
        assert_eq!(get_content(&conn, "q2").unwrap().unwrap(), "plain text");
    }

    #[test]
    fn test_get_quality_summary_buckets() {
        let conn = db();
        let g = quality_result(0.9, vec![]);
        store_content_with_quality(&conn, "g1", "aaa", false, None, Some(&g)).unwrap();
        store_content_with_quality(&conn, "g2", "bbb", false, None, Some(&g)).unwrap();
        let y = quality_result(0.6, vec![]);
        store_content_with_quality(&conn, "y1", "ccc", false, None, Some(&y)).unwrap();
        let r = quality_result(0.3, vec![]);
        store_content_with_quality(&conn, "r1", "ddd", false, None, Some(&r)).unwrap();
        store_content_with_quality(&conn, "u1", "eee", false, None, None).unwrap();

        let s = get_quality_summary(&conn).unwrap();
        assert_eq!(s.green, 2);
        assert_eq!(s.yellow, 1);
        assert_eq!(s.red, 1);
        assert_eq!(s.unevaluated, 1);
        assert_eq!(s.total, 5);
    }

    #[test]
    fn test_get_low_quality_files_ordering() {
        let conn = db();
        insert_raw_dir(&conn, "qd1", "/docs");
        insert_raw_file(&conn, "a.txt", "qd1");
        insert_raw_file(&conn, "b.txt", "qd1");

        let qr_bad = quality_result(0.2, vec![]);
        let qr_ok = quality_result(0.9, vec![]);
        store_content_with_quality(&conn, "md5_a", "bad content here for preview test. extra text to exceed 200 chars pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad pad", false, None, Some(&qr_bad)).unwrap();
        store_content_with_quality(&conn, "md5_b", "good content", false, None, Some(&qr_ok))
            .unwrap();

        let rows = get_low_quality_files(&conn, 0.5, 10).unwrap();
        assert_eq!(rows.len(), 1, "only md5_a is below 0.5");
        assert_eq!(rows[0].md5, "md5_a");
        assert!((rows[0].quality_score.unwrap() - 0.2).abs() < 0.01);
        assert!(rows[0].preview.len() <= 200, "preview capped at 200 chars");
        assert_eq!(rows[0].reextract_count, 0);
    }

    #[test]
    fn test_update_reextract_state() {
        let conn = db();
        store_content_with_quality(&conn, "rx1", "text", false, None, None).unwrap();

        update_reextract_state(&conn, "rx1", 2, "[\"low_printable\"]").unwrap();
        let (score, count, _conf) = get_content_quality(&conn, "rx1").unwrap().unwrap();
        assert_eq!(count, 2);
        assert!(score.is_none());

        update_reextract_state(&conn, "rx1", 3, "[\"high_fffd\"]").unwrap();
        let (_, count, _conf) = get_content_quality(&conn, "rx1").unwrap().unwrap();
        assert_eq!(count, 3);
    }

    #[test]
    fn test_count_reextractable() {
        let conn = db();
        let qr_low = quality_result(0.3, vec![]);
        let qr_high = quality_result(0.9, vec![]);
        store_content_with_quality(&conn, "cr1", "a", false, None, Some(&qr_low)).unwrap();
        store_content_with_quality(&conn, "cr2", "b", false, None, Some(&qr_low)).unwrap();
        store_content_with_quality(&conn, "cr3", "c", false, None, Some(&qr_high)).unwrap();

        let count = count_reextractable(&conn, 0.5, 10).unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn test_get_content_missing_quality_returns_null_score_rows() {
        let conn = db();
        insert_raw_dir(&conn, "bqd1", "/docs");
        insert_raw_file_with_md5(&conn, "a.txt", "bqd1", "md5_a");
        insert_raw_file_with_md5(&conn, "b.txt", "bqd1", "md5_b");

        // md5_a: NULL quality → should be returned
        store_content(&conn, "md5_a", "hello world", false, None).unwrap();
        // md5_b: has quality → should NOT be returned
        let qr = quality_result(0.8, vec![]);
        store_content_with_quality(&conn, "md5_b", "good text", false, None, Some(&qr)).unwrap();

        let rows = get_content_missing_quality(&conn, 100).unwrap();
        assert_eq!(rows.len(), 1, "only md5_a has NULL quality: {rows:?}");
        assert_eq!(rows[0].md5, "md5_a");
        assert_eq!(rows[0].text_content, "hello world");
        assert_eq!(rows[0].rel_path.as_deref(), Some("a.txt"));
    }

    #[test]
    fn test_get_content_missing_quality_deduplicates_by_md5() {
        let conn = db();
        insert_raw_dir(&conn, "bqd2", "/docs");
        // Two file_tracking rows sharing the same md5
        insert_raw_file_with_md5(&conn, "a.txt", "bqd2", "shared_md5");
        insert_raw_file_with_md5(&conn, "b.txt", "bqd2", "shared_md5");
        store_content(&conn, "shared_md5", "shared content", false, None).unwrap();

        let rows = get_content_missing_quality(&conn, 100).unwrap();
        assert_eq!(rows.len(), 1, "shared md5 must be deduped: {rows:?}");
        assert_eq!(rows[0].md5, "shared_md5");
    }

    #[test]
    fn test_get_content_missing_quality_respects_limit() {
        let conn = db();
        insert_raw_dir(&conn, "bqd3", "/docs");
        insert_raw_file_with_md5(&conn, "a.txt", "bqd3", "m1");
        insert_raw_file_with_md5(&conn, "b.txt", "bqd3", "m2");
        insert_raw_file_with_md5(&conn, "c.txt", "bqd3", "m3");
        store_content(&conn, "m1", "text1", false, None).unwrap();
        store_content(&conn, "m2", "text2", false, None).unwrap();
        store_content(&conn, "m3", "text3", false, None).unwrap();

        let rows = get_content_missing_quality(&conn, 2).unwrap();
        assert_eq!(rows.len(), 2, "limit=2 should return at most 2");
    }

    #[test]
    fn test_update_content_quality_sets_score_and_flags() {
        let conn = db();
        store_content(&conn, "ucq1", "test", false, None).unwrap();
        assert!(
            get_content_quality(&conn, "ucq1")
                .unwrap()
                .unwrap()
                .0
                .is_none()
        );

        update_content_quality(&conn, "ucq1", 0.85, r#"["low_printable"]"#).unwrap();

        let (score, _count, _conf) = get_content_quality(&conn, "ucq1").unwrap().unwrap();
        assert!((score.unwrap() - 0.85).abs() < 0.01);
    }

    #[test]
    fn test_update_content_quality_makes_row_disappear_from_missing() {
        let conn = db();
        insert_raw_dir(&conn, "bqd4", "/docs");
        insert_raw_file_with_md5(&conn, "a.txt", "bqd4", "ucq2");
        store_content(&conn, "ucq2", "text", false, None).unwrap();

        assert_eq!(get_content_missing_quality(&conn, 100).unwrap().len(), 1);

        update_content_quality(&conn, "ucq2", 0.9, "[]").unwrap();
        assert_eq!(get_content_missing_quality(&conn, 100).unwrap().len(), 0);
    }

    fn insert_raw_file_with_md5(conn: &Connection, path: &str, dir_id: &str, md5: &str) {
        conn.execute(
            "INSERT INTO file_tracking (id,path,dir_id,mtime,size,md5,status,indexed,error_msg,created_at,updated_at,dead_content) \
             VALUES (lower(hex(randomblob(16))), ?1, ?2, 0, 0, ?3, 'active', 1, NULL, 0, 0, 0)",
            rusqlite::params![path, dir_id, md5],
        ).unwrap();
    }

    /// A permanently failing file must stop being retried after
    /// `MAX_EXTRACT_ATTEMPTS`, so corrupt/encrypted files are not re-extracted
    /// on every scan.
    #[test]
    fn failed_files_stop_after_max_attempts() {
        let conn = db();
        let id = upsert_file(&conn, "/bad.pdf", "d1", 1000, 1, None).unwrap();

        // First failure: still a retry candidate.
        mark_failed(&conn, &id, "boom").unwrap();
        assert!(
            get_files_needing_index(&conn, 100)
                .unwrap()
                .iter()
                .any(|r| r.id == id),
            "first failure should still be retried"
        );

        // Exhaust the cap.
        for _ in 1..MAX_EXTRACT_ATTEMPTS {
            mark_failed(&conn, &id, "boom").unwrap();
        }
        assert!(
            !get_files_needing_index(&conn, 100)
                .unwrap()
                .iter()
                .any(|r| r.id == id),
            "file must become terminal after {MAX_EXTRACT_ATTEMPTS} failures"
        );

        // A later success clears the counter.
        mark_extracted(&conn, &id, Some("md5")).unwrap();
        mark_failed(&conn, &id, "boom").unwrap();
        assert!(
            get_files_needing_index(&conn, 100)
                .unwrap()
                .iter()
                .any(|r| r.id == id),
            "success must reset the retry counter"
        );
    }

    #[test]
    fn path_match_files_prefers_filename_hits_and_is_deterministic() {
        let conn = db();
        insert_raw_file(&conn, "案件/WJY 汪均益/身份证明/身份证/汪均益.jpg", "d1");
        insert_raw_file(&conn, "案件/WJY 汪均益/行政诉讼/一审/一审判决书.pdf", "d1");
        insert_raw_file(&conn, "案件/ZZZ 结案/匹配结果.txt", "d1");
        insert_raw_file(&conn, "无关/普通文件.txt", "d1");

        let kws = vec!["汪均益".to_string(), "结果".to_string()];
        let paths: Vec<String> = path_match_files(&conn, &kws)
            .unwrap()
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        // 不命中任何关键词的文件被排除
        assert!(
            !paths.iter().any(|p| p.contains("普通文件")),
            "got: {paths:?}"
        );
        // 文件名命中（汪均益.jpg）优先于仅目录命中（一审判决书.pdf 只在目录里命中"汪均益"）
        let jpg = paths
            .iter()
            .position(|p| p.ends_with("汪均益.jpg"))
            .expect("jpg hit");
        let judge = paths
            .iter()
            .position(|p| p.ends_with("一审判决书.pdf"))
            .expect("judgment hit");
        assert!(jpg < judge, "文件名命中应排在仅目录命中之前: {paths:?}");
        // 同一库多次调用顺序一致（此前依赖 SQLite 行序，随重建/VACUUM 漂移）
        let again: Vec<String> = path_match_files(&conn, &kws)
            .unwrap()
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        assert_eq!(paths, again, "路径通道名次必须确定性");
    }
}
