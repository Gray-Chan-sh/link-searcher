use crate::api::{SearchQuery, SearchResponse};

const MAX_OUTPUT_CHARS: usize = 6_000;

/// Convert Tantivy's `<b>…</b>` snippet HTML into plain Markdown-ish text.
///
/// The API returns `SnippetGenerator::to_html()`, so anything that is not the
/// highlight tag is escaped text; we strip unknown tags to avoid feeding markup
/// to the model and unescape the entities Tantivy emits.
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
            // Unterminated '<': keep the remainder as text.
            out.push_str(tail);
            rest = "";
        }
    }
    out.push_str(rest);

    unescape_entities(&out)
        .replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn unescape_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Format a search response for the model.
///
/// `total` is the server's exact total (single-query P0 path).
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
        text.push_str(
            "没有命中的文件。建议：\n\
             - 换用更短、更具体的关键词（2–5 个词，不要整句）\n\
             - 如果怀疑是说法差异，尝试 semantic=true（需应用已配置 Embedding）\n\
             - 用 get_index_status 检查索引覆盖情况\n\
             - 用 check_terms 验证关键词是否真的出现在库里\n",
        );
        return clip(text);
    }

    for (i, hit) in resp.hits.iter().enumerate() {
        let path = if hit.path.contains('`') {
            hit.path.replace('`', "'")
        } else {
            hit.path.clone()
        };
        text.push_str(&format!(
            "{}. `{}` ｜ file_id={} ｜ {} ｜ {:.2} 分\n   {}\n",
            i + 1,
            path,
            hit.file_id,
            if hit.file_ext.is_empty() { "?" } else { &hit.file_ext },
            hit.score,
            sanitize_snippet(&hit.snippet)
        ));
    }

    text.push_str(
        "\n提示：片段不够时用 read_document 取原文；需要更精确的排序可调整 sort。\n",
    );
    clip(text)
}

fn clip(text: String) -> String {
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
        assert_eq!(
            sanitize_snippet(raw),
            "姓名 **张三** & 部门 <财务> x"
        );
        assert_eq!(
            sanitize_snippet("…鉴定<em>报告</em>:(2019)"),
            "…鉴定**报告**:(2019)"
        );
    }

    #[test]
    fn plain_text_is_unchanged_except_whitespace() {
        assert_eq!(sanitize_snippet("  hello\nworld  "), "hello world");
    }
}
