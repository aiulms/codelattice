//! parse-failed 文件的有界文本调用点回退。
//!
//! 只提取高把握的“标识符/成员链 + (”文本位置，不解析参数、不猜测 receiver、
//! 不生成 CALLS；调用方必须标注 `basis=parse_failed_syntax_only` 并保留 failedFiles。
use serde_json::{json, Value};

fn is_decl_keyword(word: &str) -> bool {
    matches!(
        word,
        "func"
            | "class"
            | "struct"
            | "interface"
            | "enum"
            | "init"
            | "extend"
            | "foreign"
            | "operator"
            | "macro"
            | "package"
            | "import"
            | "type"
            | "where"
            | "if"
            | "for"
            | "while"
            | "match"
            | "catch"
            | "synchronized"
    )
}

fn line_col(source: &str, offset: usize) -> (u64, u64) {
    let before = &source[..offset];
    let line = before.bytes().filter(|b| *b == b'\n').count() as u64 + 1;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let column = source[line_start..offset].chars().count() as u64 + 1;
    (line, column)
}

/// 有界、确定性的 syntax-only 调用点提取；不读取参数、不推断 receiver。
pub(crate) fn extract_call_sites(file: &str, source: &str, limit: usize) -> Vec<Value> {
    let bytes = source.as_bytes();
    let mut out: Vec<Value> = Vec::new();
    let mut i = 0usize;
    let mut last_word: Option<String> = None;
    while i < bytes.len() {
        if out.len() >= limit {
            break;
        }
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                if c == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if c == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            last_word = None;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &source[start..i];
            let mut j = i;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                j += 1;
            }
            let is_call = j < bytes.len() && bytes[j] == b'(';
            let followed_by_decl = |w: Option<&str>| w.is_some_and(is_decl_keyword);
            if is_call && !followed_by_decl(last_word.as_deref()) {
                let mut expr_start = start;
                let mut p = start;
                loop {
                    let mut k = p;
                    while k > 0 && matches!(bytes[k - 1], b' ' | b'\t') {
                        k -= 1;
                    }
                    if k > 0 && bytes[k - 1] == b'.' {
                        let dot = k - 1;
                        let mut q = dot;
                        while q > 0 && matches!(bytes[q - 1], b' ' | b'\t') {
                            q -= 1;
                        }
                        let mut e = q;
                        while e > 0
                            && (bytes[e - 1].is_ascii_alphanumeric()
                                || bytes[e - 1] == b'_'
                                || bytes[e - 1] == b'.')
                        {
                            e -= 1;
                        }
                        if e < q {
                            expr_start = e;
                            p = e;
                            continue;
                        }
                    }
                    break;
                }
                let (line, column) = line_col(source, expr_start);
                let end = i;
                let expression: String = source[expr_start..end]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join("")
                    .chars()
                    .take(160)
                    .collect();
                out.push(json!({
                    "file": file,
                    "line": line,
                    "column": column,
                    "expression": expression,
                    "member": word,
                    "basis": "parse_failed_syntax_only",
                    "reason": "parse_failed_syntax_only",
                    "parseFailed": true,
                    "confirmed": false,
                    "receiverInferred": false,
                    "kind": "call-site",
                }));
            }
            last_word = Some(word.to_string());
            continue;
        }
        if !b.is_ascii_whitespace() && b != b'.' {
            last_word = None;
        }
        i += 1;
    }
    out.sort_by(|a, b| {
        (
            a["line"].as_u64().unwrap_or(0),
            a["column"].as_u64().unwrap_or(0),
            a["member"].as_str().unwrap_or(""),
        )
            .cmp(&(
                b["line"].as_u64().unwrap_or(0),
                b["column"].as_u64().unwrap_or(0),
                b["member"].as_str().unwrap_or(""),
            ))
    });
    out.dedup_by(|a, b| {
        a["line"] == b["line"] && a["column"] == b["column"] && a["member"] == b["member"]
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_dotted_and_bare_calls_but_skips_comments_strings_and_declarations() {
        let src = r#"
package demo
func bindRangeTextSession(x: Int64): Unit {}
func run(window: W): Unit {
    // window.bindRangeTextSession(1)
    let s = "window.bindRangeTextSession(2)"
    let a = window.bindRangeTextSession(3,
        limit: 4)
    other(5)
}
"#;
        let sites = extract_call_sites("src/main.cj", src, 100);
        let members: Vec<&str> = sites.iter().filter_map(|s| s["member"].as_str()).collect();
        assert!(members.contains(&"bindRangeTextSession"));
        assert!(members.contains(&"other"));
        assert!(!members.contains(&"run"));
        let call = sites
            .iter()
            .find(|s| s["member"] == "bindRangeTextSession")
            .unwrap();
        assert_eq!(call["basis"], "parse_failed_syntax_only");
        assert_eq!(call["expression"], "window.bindRangeTextSession");
        assert_eq!(call["line"], 7);
        assert_eq!(call["confirmed"], false);
        assert!(sites.len() <= 2);
    }
}
