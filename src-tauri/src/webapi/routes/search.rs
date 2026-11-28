use axum::{
    extract::{Query, State},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use tauri::Manager;

use crate::commands::search;
use crate::search::searcher::{SearchParams, SortField, SearcherWrap};
use crate::state::AppState;
use crate::webapi::state::ApiState;

use super::{default_page, default_page_size, ApiError};

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: String,
    #[serde(default = "default_page")]
    pub page: usize,
    #[serde(default = "default_page_size")]
    pub page_size: usize,
    #[serde(default, deserialize_with = "super::deserialize_string_list")]
    pub dir_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "super::deserialize_string_list")]
    pub dir_paths: Option<Vec<String>>,
    #[serde(default, deserialize_with = "super::deserialize_string_list")]
    pub ext_filter: Option<Vec<String>>,
    pub date_from: Option<i64>,
    pub date_to: Option<i64>,
    pub fuzzy: Option<bool>,
    pub semantic: Option<bool>,
    /// 排序字段 / 方向（与桌面命令同语义：`sort=score|date|name`，`sort_order=asc|desc`）。
    ///
    /// 2026-10-17 补：此前 webapi 路由**写死** `Score`/`desc`，而 WebUI 一直在发
    /// 这两个参数 → 浏览器模式下排序控件静默无效（与 `semantic` 同一类缺陷）。
    pub sort: Option<SortField>,
    pub sort_order: Option<String>,
}

pub fn router(_state: ApiState) -> Router<ApiState> {
    Router::new()
        .route("/api/search", get(search_handler))
        .route("/api/suggest", get(suggest_handler))
        .route("/api/search/paths", get(search_paths_handler))
        .route("/api/search/tree-prune", get(tree_prune_handler))
        .route("/api/search/file-ids", get(file_ids_handler))
        .route("/api/search/term-freq", post(term_freq_handler))
        .route("/api/search/refine", post(refine_handler))
        .route("/api/search/history", get(history_handler).delete(clear_history_handler))
        .route("/api/search/export", post(export_handler))
        .route("/api/stats/file-types", get(file_type_stats_handler))
        .route("/api/stats/browse-types", get(browse_types_handler))
}

async fn search_handler(
    State(state): State<ApiState>,
    Query(params): Query<SearchQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();

    if let Err(e) = crate::pagination::checked_search_window(params.page, params.page_size) {
        return Err(ApiError { error: e });
    }

    // Resolve dir_paths to file_ids via SQLite path prefix matching.
    let file_ids: Option<Vec<String>> = if let Some(paths) = &params.dir_paths {
        if paths.is_empty() {
            None
        } else {
            let conn = app_state.db.get().map_err(|e| ApiError { error: e.to_string() })?;
            let ids = search::resolve_dir_paths(&conn, paths).map_err(|e| ApiError { error: e })?;
            ids
        }
    } else {
        None
    };

    let search_params = SearchParams {
        query: crate::search::schema::split_query_terms(&params.q.to_lowercase()),
        dir_ids: params.dir_ids,
        file_ids,
        ext_filter: params.ext_filter,
        path_prefixes: None,
        date_from: params.date_from,
        date_to: params.date_to,
        sort: params.sort.unwrap_or_default(),
        sort_order: params.sort_order.unwrap_or_else(|| "desc".to_string()),
        page: params.page,
        page_size: params.page_size,
        fuzzy: params.fuzzy.unwrap_or(false),
        semantic: params.semantic.unwrap_or(false),
        dedupe: true,
    };

    // ⚠️ 与桌面命令**共用同一实现**（含语义 RRF 融合）—— 见
    // `commands::search::search_with_semantic` 的注释：此前这里只把 `semantic`
    // 塞进 SearchParams 而没人读，导致 WebUI 的「✦ 语义」开关静默无效。
    let result = crate::commands::search::search_with_semantic(&app_state, search_params)
        .map_err(|e| ApiError { error: e })?;
    Ok(Json(serde_json::json!({
        "hits": result.hits,
        "total": result.total,
        "page": result.page,
        "page_size": result.page_size,
        "took_ms": result.took_ms,
        "semantic_applied": result.semantic_applied,
    })))
}

async fn suggest_handler(
    State(state): State<ApiState>,
    Query(params): Query<serde_json::Value>,
) -> Result<Json<Vec<String>>, ApiError> {
    let prefix = params
        .get("prefix")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let app_state = state.app_handle.state::<AppState>();
    let mgr = app_state
        .index_manager
        .read()
        .map_err(|e| ApiError {
            error: e.to_string(),
        })?;
    let reader = mgr.reader().map_err(|e| ApiError {
        error: e.to_string(),
    })?;
    let searcher = SearcherWrap::new(reader.clone(), mgr.index().as_ref().clone());
    drop(mgr);
    let suggestions = searcher
        .suggest(prefix, 10)
        .map_err(|e| ApiError {
            error: e.to_string(),
        })?;
    Ok(Json(suggestions))
}

#[derive(Deserialize)]
pub struct PathsQuery {
    pub prefix: String,
    pub limit: usize,
}

async fn search_paths_handler(
    State(state): State<ApiState>,
    Query(params): Query<PathsQuery>,
) -> Result<Json<Vec<String>>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let paths = search::search_file_paths_impl(&app_state, params.prefix, params.limit)
        .await
        .map_err(|e| ApiError { error: e })?;
    Ok(Json(paths))
}

#[derive(Deserialize)]
pub struct TreePruneQuery {
    pub term: String,
}

async fn tree_prune_handler(
    State(state): State<ApiState>,
    Query(params): Query<TreePruneQuery>,
) -> Result<Json<Vec<String>>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let nodes = search::search_tree_prune_impl(&app_state, params.term)
        .await
        .map_err(|e| ApiError { error: e })?;
    Ok(Json(nodes))
}

async fn history_handler(
    State(state): State<ApiState>,
) -> Result<Json<Vec<search::HistoryEntry>>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let entries = search::get_search_history_impl(&app_state)
        .await
        .map_err(|e| ApiError { error: e })?;
    Ok(Json(entries))
}

async fn clear_history_handler(
    State(state): State<ApiState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    search::clear_search_history_impl(&app_state)
        .await
        .map_err(|e| ApiError { error: e })?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ExportBody {
    pub query: String,
    pub dir_ids: Option<Vec<String>>,
    pub dir_paths: Option<Vec<String>>,
    pub ext_filter: Option<Vec<String>>,
    pub format: Option<String>,
}

async fn export_handler(
    State(state): State<ApiState>,
    Json(body): Json<ExportBody>,
) -> Result<Json<String>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let content = search::export_search_results_impl(
        &app_state,
        body.query,
        body.dir_ids,
        body.dir_paths,
        body.ext_filter,
        body.format.unwrap_or_else(|| "csv".to_string()),
    )
    .await
    .map_err(|e| ApiError { error: e })?;
    Ok(Json(content))
}

async fn file_type_stats_handler(
    State(state): State<ApiState>,
) -> Result<Json<Vec<search::FileTypeStat>>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let stats = search::get_file_type_stats_impl(&app_state)
        .await
        .map_err(|e| ApiError { error: e })?;
    Ok(Json(stats))
}

async fn browse_types_handler(
    State(state): State<ApiState>,
) -> Result<Json<Vec<String>>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let types = search::get_browse_file_types_impl(&app_state)
        .await
        .map_err(|e| ApiError { error: e })?;
    Ok(Json(types))
}

#[derive(Deserialize)]
pub struct FileIdsQuery {
    pub q: String,
    #[serde(default, deserialize_with = "super::deserialize_string_list")]
    pub dir_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "super::deserialize_string_list")]
    pub dir_paths: Option<Vec<String>>,
    #[serde(default, deserialize_with = "super::deserialize_string_list")]
    pub ext_filter: Option<Vec<String>>,
    pub semantic: Option<bool>,
}

async fn file_ids_handler(
    State(state): State<ApiState>,
    Query(params): Query<FileIdsQuery>,
) -> Result<Json<Vec<search::IdWithPath>>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let ids = search::search_file_ids_only_impl(
        &app_state,
        params.q,
        params.dir_ids,
        params.dir_paths,
        params.ext_filter,
        params.semantic,
    )
    .await
    .map_err(|e| ApiError { error: e })?;
    Ok(Json(ids))
}

#[derive(Deserialize)]
pub struct TermFreqBody {
    pub terms: Vec<String>,
}

/// 校验检索词是否真实存在于正文索引中（只读）。
///
/// 返回**完整词项**与 jieba 子词两段；子词命中不代表完整短语存在。
async fn term_freq_handler(
    State(state): State<ApiState>,
    Json(body): Json<TermFreqBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if body.terms.is_empty() || body.terms.len() > 20 {
        return Err(ApiError {
            error: "terms must contain 1..=20 items".into(),
        });
    }
    let mut cleaned = Vec::with_capacity(body.terms.len());
    for term in body.terms {
        let term = term.trim();
        if term.is_empty() {
            continue;
        }
        if term.chars().count() > 64 {
            return Err(ApiError {
                error: "term must be at most 64 characters".into(),
            });
        }
        cleaned.push(term.to_string());
    }
    if cleaned.is_empty() {
        return Err(ApiError {
            error: "terms must contain at least one non-empty item".into(),
        });
    }

    let app_state = state.app_handle.state::<AppState>();
    let mgr = app_state.index_manager.read().map_err(|e| ApiError {
        error: e.to_string(),
    })?;
    let reader = mgr.reader().map_err(|e| ApiError {
        error: e.to_string(),
    })?;
    let searcher = SearcherWrap::new(reader.clone(), mgr.index().as_ref().clone());
    drop(mgr);

    let details: Vec<_> = cleaned
        .iter()
        .map(|term| searcher.term_doc_freq_detail(term))
        .collect();
    Ok(Json(serde_json::json!({ "terms": details })))
}

#[derive(Deserialize)]
pub struct RefineBody {
    pub query: String,
    pub file_ids: Vec<String>,
    pub page: Option<usize>,
    pub page_size: Option<usize>,
}

async fn refine_handler(
    State(state): State<ApiState>,
    Json(body): Json<RefineBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let app_state = state.app_handle.state::<AppState>();
    let result = search::refine_search_impl(
        &app_state,
        body.query,
        body.file_ids,
        body.page,
        body.page_size,
    )
    .await
    .map_err(|e| ApiError { error: e })?;
    Ok(Json(serde_json::json!({
        "total": result.total,
        "hits": result.hits,
        "took_ms": result.took_ms,
    })))
}