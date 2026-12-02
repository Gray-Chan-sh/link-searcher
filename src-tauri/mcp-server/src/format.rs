use crate::api::{
    DirsResponse, FileListResponse, SearchQuery, SearchResponse, TermFreqResponse, TextWindow,
};
use crate::rrf::MergedHit;

use std::sync::LazyLock;

use regex::Regex;

/// Mask absolute paths that may appear inside provider error messages.
static ABS_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[a-z]:[\\/][^:\r\n]*|\\\\[^:\s]+|/(?:Users|home|Volumes|private|mnt|media|run/media)/[^:\s]+")
        .expect("valid path-masking regex")
});

pub fn sanitize_error_text(text: &str) -> String {
    ABS_PATH_RE.replace_all(text, "<path>").into_owned()
}

/// Remove or sanitise `recent_errors` before it reaches the model.
///
/// Default: delete the field entirely. With `include_errors`: keep at most 5
/// entries, basename only, error text path-masked and truncated.
pub fn sanitize_index_status(value: &serde_json::Value, include_errors: bool) -> serde_json::Value {
    let mut value = value.clone();
    let Some(obj) = value.as_object_mut() else {
        return value;
    };
    if !include_errors {
        obj.remove("recent_errors");
        return value;
    }
    if let Some(errors) = obj.get_mut("recent_errors").and_then(|v| v.as_array_mut()) {
        errors.truncate(5);
        for entry in errors.iter_mut() {
            let Some(entry) = entry.as_object_mut() else {
                continue;
            };
            if let Some(path) = entry.get("path").and_then(|v| v.as_str()) {
                let name = path
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(path)
                    .to_string();
                entry.insert("path".to_string(), serde_json::json!(name));
            }
            if let Some(err) = entry.get("error").and_then(|v| v.as_str()) {
                let err = sanitize_error_text(err);
                entry.insert(
                    "error".to_string(),
                    serde_json::json!(clip_chars(&err, 200)),
                );
            }
        }
    }
    value
}

const MAX_OUTPUT_CHARS: usize = 6_000;
const MAX_SNIPPET_CHARS: usize = 400;

/// Convert Tantivy's `<b>…</b>` / `<em>…</em>` snippet HTML into plain Markdown.
pub fn sanitize_snippet(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;

    while let Some(pos) = rest.find('<') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("<b>") {
            out.push_str("**");
            rest = after;
        } else if let Some(after) = tail.strip_prefix("</b>") {
            out.push_str("**");
            rest = after;
        } else if let Some(after) = tail.strip_prefix("<em>") {
            out.push_str("**");
            rest = after;
        } else if let Some(after) = tail.strip_prefix("</em>") {
            out.push_str("**");
            rest = after;
        } else if let Some(end) = tail.find('>') {
            rest = &tail[end + 1..];
        } else {
            out.push_str(tail);
            rest = "";
        }
    }
    out.push_str(rest);

    let text = unescape_entities(&out)
        .replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    clip_chars(&text, MAX_SNIPPET_CHARS)
}

fn unescape_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn safe_path(path: &str) -> String {
    if path.contains('`') {
        path.replace('`', "'")
    } else {
        path.to_string()
    }
}

fn hit_line(i: usize, hit: &crate::api::SearchHit) -> String {
    format!(
        "{}. `{}` ｜ file_id={} ｜ {} ｜ {:.2} 分\n   {}\n",
        i + 1,
        safe_path(&hit.path),
        hit.file_id,
        if hit.file_ext.is_empty() {
            "?"
        } else {
            &hit.file_ext
        },
        hit.score,
        sanitize_snippet(&hit.snippet)
    )
}

/// RRF rows must not present the raw per-query score as the merged relevance:
/// `hit.score` comes from whichever sub-query found the document, while the
/// ordering is driven by `rrf`. Label both so the model can tell them apart.
fn hit_line_rrf(i: usize, item: &MergedHit) -> String {
    format!(
        "{}. `{}` ｜ file_id={} ｜ {} ｜ 原始分 {:.2} ｜ RRF {:.4} ｜ 命中 {} 个查询\n   {}\n",
        i + 1,
        safe_path(&item.hit.path),
        item.hit.file_id,
        if item.hit.file_ext.is_empty() {
            "?"
        } else {
            &item.hit.file_ext
        },
        item.hit.score,
        item.rrf,
        item.matched_queries.len(),
        sanitize_snippet(&item.hit.snippet)
    )
}

pub fn format_search(query: &SearchQuery, resp: &SearchResponse) -> String {
    let semantic = match (query.semantic, resp.semantic_applied) {
        (true, true) => "已生效",
        (true, false) => "请求了但未生效（未配置 Embedding 或无向量）",
        (false, _) => "未启用",
    };

    let mut text = format!(
        "找到 {} 条（第 {} 页，每页 {}，耗时 {}ms，语义：{}）\n\n",
        resp.total, resp.page, resp.page_size, resp.took_ms, semantic
    );

    if resp.hits.is_empty() {
        text.push_str(empty_hint());
        return clip_output(text);
    }
    for (i, hit) in resp.hits.iter().enumerate() {
        text.push_str(&hit_line(i, hit));
    }
    text.push_str("\n提示：片段不够时用 read_document 取原文。\n");
    clip_output(text)
}

/// Multi-query RRF view. `total` is intentionally not reported as a corpus total.
pub fn format_rrf(
    merged: &[MergedHit],
    page: usize,
    limit: usize,
    pool_per_query: usize,
    queries_executed: &[String],
    failed_queries: &[(String, String)],
    semantic_applied: bool,
) -> String {
    let start = (page.saturating_sub(1)).saturating_mul(limit);
    let page_hits: Vec<&MergedHit> = merged.iter().skip(start).take(limit).collect();
    let mut text = format!(
        "合并候选 {} 条（估算，非全库总数；每个查询取 {} 条）\n\
         实际查询：{}\n语义：{}\n",
        merged.len(),
        pool_per_query,
        queries_executed
            .iter()
            .map(|q| format!("`{q}`"))
            .collect::<Vec<_>>()
            .join(" / "),
        if semantic_applied { "已生效" } else { "未启用" }
    );
    if !failed_queries.is_empty() {
        text.push_str(&format!(
            "失败查询 {} 个（结果不完整）：\n",
            failed_queries.len()
        ));
        for (query, error) in failed_queries {
            text.push_str(&format!("  - `{query}`：{}\n", clip_chars(error, 200)));
        }
    }
    text.push('\n');

    if page_hits.is_empty() {
        text.push_str(empty_hint());
        return clip_output(text);
    }
    for (i, item) in page_hits.iter().enumerate() {
        text.push_str(&hit_line_rrf(i, item));
        text.push_str(&format!(
            "   命中查询：{}\n",
            item.matched_queries.join(" / ")
        ));
    }
    text.push_str(
        "\n提示：多查询仅支持前 100 条窗口；需要深翻页请只传主查询、不要传 queries，并设置 expand=false。\n",
    );
    clip_output(text)
}

fn empty_hint() -> &'static str {
    "没有命中的文件。建议：\n\
     - 换用更短、更具体的关键词（2–5 个词，不要整句）\n\
     - 如果怀疑是说法差异，尝试 semantic=true（需应用已配置 Embedding）\n\
     - 用 get_index_status 检查索引覆盖情况\n\
     - 用 check_terms 验证关键词是否真的出现在库里\n"
}

pub fn format_text_window(w: &TextWindow) -> String {
    let mut text = format!(
        "文件：{}（file_id={}）\n字符范围：{}..{} / 总长 {}，{}\n\n",
        safe_path(&w.path),
        w.file_id,
        w.offset,
        w.offset + w.returned,
        w.total_chars,
        if w.truncated {
            match w.next_offset {
                Some(next) => format!("已截断，next_offset={next}"),
                None => "已截断".to_string(),
            }
        } else {
            "未截断".to_string()
        }
    );
    text.push_str(&w.content);
    clip_output(text)
}

pub fn format_libraries(resp: &DirsResponse) -> String {
    if resp.dirs.is_empty() {
        return "没有已注册的资料库。".to_string();
    }
    let mut text = format!("共 {} 个资料库：\n\n", resp.dirs.len());
    for d in &resp.dirs {
        text.push_str(&format!(
            "- `{}` ｜ id={} ｜ 递归={}\n",
            d.alias
                .as_deref()
                .filter(|a| !a.trim().is_empty())
                .unwrap_or("(未命名)"),
            d.id,
            if d.recursive { "是" } else { "否" }
        ));
    }
    clip_output(text)
}

pub fn format_files(resp: &FileListResponse) -> String {
    let mut text = format!(
        "共 {} 个文件（第 {} 页，每页 {}）\n\n",
        resp.total, resp.page, resp.page_size
    );
    if resp.items.is_empty() {
        text.push_str("本页没有文件。");
        return clip_output(text);
    }
    for (i, f) in resp.items.iter().enumerate() {
        text.push_str(&format!(
            "{}. `{}` ｜ file_id={} ｜ {} ｜ {} ｜ indexed={} ｜ {} B\n",
            i + 1,
            safe_path(&f.rel_path),
            f.file_id,
            if f.file_ext.is_empty() { "?" } else { &f.file_ext },
            if f.status.is_empty() { "?" } else { &f.status },
            f.indexed,
            f.file_size
        ));
    }
    clip_output(text)
}

pub fn format_index_status(value: &serde_json::Value, include_errors: bool) -> String {
    let n = |key: &str| value.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    let b = |key: &str| value.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    let mut text = format!(
        "索引状态：\n- 总文件：{}\n- 已索引：{}\n- 待处理：{}\n- 失败：{}\n- 扫描中：{}\n- 重建中：{}\n",
        n("total"),
        n("indexed"),
        n("pending"),
        n("failed"),
        if b("is_scanning") { "是" } else { "否" },
        if b("is_rebuilding") { "是" } else { "否" },
    );

    if include_errors {
        if let Some(errors) = value.get("recent_errors").and_then(|v| v.as_array()) {
            if !errors.is_empty() {
                text.push_str("\n最近失败（最多 5 条，仅文件名）：\n");
                for e in errors.iter().take(5) {
                    let path = e.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let name = path.rsplit('/').next().unwrap_or(path);
                    let err = e.get("error").and_then(|v| v.as_str()).unwrap_or("");
                    text.push_str(&format!(
                        "- `{}`：{}\n",
                        safe_path(name),
                        clip_chars(err, 200)
                    ));
                }
            }
        }
    }
    clip_output(text)
}

pub fn format_terms(resp: &TermFreqResponse) -> String {
    let mut text = String::new();
    for detail in &resp.terms {
        text.push_str(&format!("查询词：{}\n", detail.term));
        text.push_str(&format!("完整词项：{} 篇\n", detail.exact_doc_freq));
        if detail.mode == "subwords" {
            text.push_str("Jieba 子词：\n");
            for sub in &detail.subwords {
                text.push_str(&format!("  {}：{} 篇\n", sub.word, sub.doc_freq));
            }
            text.push_str("说明：子词命中不代表完整短语存在。\n");
        } else if detail.exact_doc_freq == 0 {
            text.push_str("说明：完整词项与子词都没有命中，建议换词。\n");
        }
        text.push('\n');
    }
    clip_output(text)
}

fn clip_output(text: String) -> String {
    if text.chars().count() <= MAX_OUTPUT_CHARS {
        return text;
    }
    let mut out: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
    out.push_str("\n…（已截断；请减小 limit 或收窄查询）");
    out
}

#[cfg(test)]
mod tests {
    use super::sanitize_snippet;

    #[test]
    fn highlight_tags_become_markdown_and_entities_are_decoded() {
        let raw = "姓名 <b>张三</b> &amp; 部门 &lt;财务&gt; <script>x</script>";
        assert_eq!(sanitize_snippet(raw), "姓名 **张三** & 部门 <财务> x");
        assert_eq!(
            sanitize_snippet("…鉴定<em>报告</em>:(2019)"),
            "…鉴定**报告**:(2019)"
        );
    }

    #[test]
    fn plain_text_is_unchanged_except_whitespace() {
        assert_eq!(sanitize_snippet("  hello\nworld  "), "hello world");
    }

    #[test]
    fn error_text_masks_absolute_paths() {
        let raw = "校验失败: D:/Syncthing/XC 小城/BL 保利/合同.docx: bad zip";
        let masked = super::sanitize_error_text(raw);
        assert!(!masked.contains("D:/"), "{masked}");
        assert!(masked.contains("<path>"), "{masked}");
        assert!(masked.contains("bad zip"), "{masked}");
    }

    #[test]
    fn index_status_hides_errors_by_default_and_sanitises_when_asked() {
        let value = serde_json::json!({
            "total": 1, "indexed": 0, "pending": 1, "failed": 0,
            "recent_errors": [{"path": "a/b.pdf", "error": "D:/x/y.pdf: boom"}]
        });
        let without = super::sanitize_index_status(&value, false);
        assert!(without.get("recent_errors").is_none());

        let with = super::sanitize_index_status(&value, true);
        let err = &with["recent_errors"][0];
        assert_eq!(err["path"], "b.pdf");
        assert!(!err["error"].as_str().unwrap().contains("D:/"));
    }

    #[test]
    fn masks_macos_and_linux_volume_paths() {
        for raw in [
            "/Volumes/External/secret.pdf",
            "/private/var/folders/x/y.pdf",
            "/mnt/data/x.pdf",
            "/media/usb/x.pdf",
            "/run/media/usb/x.pdf",
        ] {
            assert_eq!(super::sanitize_error_text(raw), "<path>", "{raw}");
        }
    }

    #[test]
    fn leaves_dates_and_urls_alone() {
        assert_eq!(super::sanitize_error_text("2024/05/01"), "2024/05/01");
        assert_eq!(
            super::sanitize_error_text("https://example.com/a"),
            "https://example.com/a"
        );
    }

    fn rrf_hit() -> crate::rrf::MergedHit {
        crate::rrf::MergedHit {
            hit: crate::api::SearchHit {
                file_id: "f1".into(),
                file_name: "x.pdf".into(),
                file_ext: "pdf".into(),
                path: "a/x.pdf".into(),
                snippet: "hello".into(),
                score: 12.34,
                mtime: 0,
                file_size: 0,
                duplicate_count: 1,
                duplicate_paths: vec![],
            },
            rrf: 0.032,
            best_rank: 1,
            matched_queries: vec!["q1".into(), "q2".into()],
        }
    }

    #[test]
    fn rrf_view_labels_raw_and_fused_scores() {
        let text = super::format_rrf(
            &[rrf_hit()],
            1,
            10,
            20,
            &["q1".into(), "q2".into()],
            &[],
            false,
        );
        assert!(text.contains("原始分 12.34"), "{text}");
        assert!(text.contains("RRF 0.0320"), "{text}");
        assert!(text.contains("命中 2 个查询"), "{text}");
        assert!(!text.contains("｜ 12.34 分"), "{text}");
    }

    #[test]
    fn rrf_view_reports_failed_sub_queries() {
        let text = super::format_rrf(
            &[],
            1,
            10,
            20,
            &["ok".into()],
            &[("bad".into(), "boom".into())],
            false,
        );
        assert!(text.contains("失败查询 1 个"), "{text}");
        assert!(text.contains("`bad`"), "{text}");
    }
}
