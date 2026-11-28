use std::collections::HashSet;

pub const MAX_QUERIES: usize = 4;

/// Tiny, deterministic synonym table. Deliberately not an LLM call.
const SYNONYMS: &[(&str, &[&str])] = &[
    ("年龄", &["出生日期", "生日"]),
    ("多大", &["出生日期"]),
    ("工资", &["薪资"]),
    ("薪酬", &["薪资"]),
    ("收入", &["薪资"]),
    ("电话", &["手机号", "联系方式"]),
    ("手机", &["手机号"]),
    ("住址", &["地址", "住所"]),
    ("地址", &["住所"]),
    ("身份证", &["身份证号"]),
    ("公司", &["单位"]),
    ("什么时候", &["日期"]),
];

const QUESTION_WORDS: &[&str] = &[
    "请问一下",
    "请问",
    "是多少",
    "是什么",
    "什么时候",
    "是谁",
    "多少",
    "什么",
    "怎么",
    "为什么",
    "吗",
    "呢",
];

fn normalize(raw: &str, strip_question_words: bool) -> String {
    let mut text = raw.trim().to_string();
    if strip_question_words {
        for word in QUESTION_WORDS {
            text = text.replace(word, " ");
        }
        for punct in ['？', '?', '。', '！', '!'] {
            text = text.replace(punct, " ");
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn push_unique(out: &mut Vec<String>, candidate: String) -> bool {
    let key = candidate.to_lowercase();
    if candidate.is_empty() || out.iter().any(|q| q.to_lowercase() == key) {
        return false;
    }
    out.push(candidate);
    true
}

/// Build the effective sub-query set.
///
/// Order: primary → user `queries` → synonyms (fill remaining slots only).
/// More than [`MAX_QUERIES`] after dedupe is a hard error (never truncate).
pub fn build_queries(
    primary: &str,
    extra: &[String],
    expand: bool,
    strip_question_words: bool,
) -> Result<Vec<String>, String> {
    let primary = normalize(primary, strip_question_words);
    if primary.is_empty() {
        return Err("query must contain at least one keyword".to_string());
    }

    let mut out = vec![primary.clone()];
    for q in extra {
        let q = normalize(q, strip_question_words);
        push_unique(&mut out, q);
    }
    if out.len() > MAX_QUERIES {
        return Err(format!(
            "子查询最多 {MAX_QUERIES} 个，当前 {} 个；请减少 queries，或设置 expand=false 并只保留主查询",
            out.len()
        ));
    }

    if expand {
        'outer: for (needle, replacements) in SYNONYMS {
            if !primary.contains(needle) {
                continue;
            }
            for replacement in *replacements {
                if out.len() >= MAX_QUERIES {
                    break 'outer;
                }
                let candidate = normalize(&primary.replace(needle, replacement), false);
                push_unique(&mut out, candidate);
            }
        }
    }

    debug_assert!(out.len() <= MAX_QUERIES);
    let mut seen = HashSet::new();
    out.retain(|q| seen.insert(q.to_lowercase()));
    Ok(out)
}

#[test]
fn primary_wins_and_user_queries_come_before_synonyms() {
    let qs = build_queries(
        "张三 年龄",
        &["张三 生日".to_string()],
        true,
        true,
    )
    .unwrap();
    assert_eq!(qs[0], "张三 年龄");
    assert_eq!(qs[1], "张三 生日");
    assert!(qs.len() <= MAX_QUERIES);
}

#[test]
fn more_than_four_effective_queries_is_an_error() {
    let extra = vec![
        "b".to_string(),
        "c".to_string(),
        "d".to_string(),
        "e".to_string(),
    ];
    assert!(build_queries("a", &extra, false, false).is_err());
}

#[test]
fn synonyms_never_exceed_the_cap() {
    let qs = build_queries("张三 年龄 工资 电话", &[], true, false).unwrap();
    assert!(qs.len() <= MAX_QUERIES);
    assert_eq!(qs[0], "张三 年龄 工资 电话");
}

#[test]
fn question_words_are_stripped_independently() {
    assert_eq!(normalize("张三的年龄是多少？", true), "张三的年龄");
    assert_eq!(normalize("张三的年龄是多少？", false), "张三的年龄是多少？");
}
