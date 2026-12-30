//! ArkTS top-level decorated function extraction (`@Builder`, `@Extend`,
//! `@Styles`, `@Concurrent`) plus shared comment/string-safe brace helpers.

use crate::extractors::state::normalize_decorator_name;
use crate::extractors::ui::extract_arkui_calls_from_slice;

/// Kind of top-level ArkTS decorated function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArkTsDecoratedFnKind {
    Builder,
    Extend,
    Styles,
    Concurrent,
}

impl std::fmt::Display for ArkTsDecoratedFnKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Builder => write!(f, "builder"),
            Self::Extend => write!(f, "extend"),
            Self::Styles => write!(f, "styles"),
            Self::Concurrent => write!(f, "concurrent"),
        }
    }
}

/// A top-level ArkTS function annotated with `@Builder`/`@Extend`/`@Styles`/`@Concurrent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArkTsDecoratedFn {
    pub name: String,
    pub kind: ArkTsDecoratedFnKind,
    /// Target component name for `@Extend(Text)` (None for other kinds).
    pub extend_target: Option<String>,
    pub decorators: Vec<String>,
    pub is_exported: bool,
    pub start_line: usize,
    pub end_line: usize,
    pub ui_calls: Vec<String>,
}

/// 剥离行内 `/* ... */` 与行尾 `//` 注释（跳过引号字符串内部），
/// 避免 `/* package */ field: Type = ...` 之类的修饰性块注释遮挡字段解析。
pub(crate) fn strip_inline_comments(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch_end = i + 2;
                out.push_str(&line[i..ch_end]);
                i = ch_end;
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(end_rel) = line[i + 2..].find("*/") {
                out.push(' ');
                i = i + 2 + end_rel + 2;
                continue;
            }
            break;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 剥离行尾 `//` 注释（跳过引号字符串内部，避免误截断 URL 等字面量）。
pub(crate) fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

/// 统计一行代码的净大括号变化（跳过字符串与 `//`、`/* */` 注释），同步更新块注释状态。
pub(crate) fn brace_delta_in_line(line: &str, in_block_comment: &mut bool) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut opens = 0usize;
    let mut closes = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if *in_block_comment {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'{' {
            opens += 1;
        } else if b == b'}' {
            closes += 1;
        }
        i += 1;
    }

    (opens, closes)
}

/// 从包含首个 `{` 的行索引开始，匹配对应的闭合 `}` 所在行索引（0-based）。
pub(crate) fn find_matching_brace_line(lines: &[&str], start_line_idx: usize) -> usize {
    let mut depth: i32 = 0;
    let mut saw_open = false;
    let mut in_block_comment = false;

    for (idx, line) in lines.iter().enumerate().skip(start_line_idx) {
        let (opens, closes) = brace_delta_in_line(line, &mut in_block_comment);
        if opens > 0 {
            saw_open = true;
        }
        depth += opens as i32;
        depth -= closes as i32;
        if saw_open && depth <= 0 {
            return idx;
        }
    }

    lines.len().saturating_sub(1)
}

/// 提取 ArkTS 顶层装饰器函数（`@Builder` / `@Extend(Target)` / `@Styles` / `@Concurrent`）。
pub fn extract_arkts_decorated_fns(source: &str) -> Vec<ArkTsDecoratedFn> {
    let lines: Vec<&str> = source.lines().collect();
    let mut result = Vec::new();
    let mut depth: i32 = 0;
    let mut in_block_comment = false;
    let mut pending_decorators: Vec<(String, usize)> = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = strip_line_comment(raw_line).trim();

        if depth == 0 && !in_block_comment {
            if trimmed.is_empty() {
                i += 1;
                continue;
            }
            if trimmed.starts_with('@') {
                // 处理同行写法，例如 `@Builder function header() {`
                if let Some((dec, rest)) = split_leading_decorator(trimmed) {
                    pending_decorators.push((dec.to_string(), i + 1));
                    let rest_trim = rest.trim();
                    if rest_trim.is_empty() {
                        i += 1;
                        continue;
                    }
                    if let Some((fn_name, is_exported)) = parse_function_decl(rest_trim) {
                        if let Some((kind, extend_target)) =
                            classify_decorators(&pending_decorators)
                        {
                            let end_idx = find_matching_brace_line(&lines, i);
                            let start_line =
                                pending_decorators.first().map(|(_, l)| *l).unwrap_or(i + 1);
                            let body_slice = lines[i..=end_idx].join("\n");
                            let ui_calls = if kind == ArkTsDecoratedFnKind::Builder {
                                extract_arkui_calls_from_slice(&body_slice)
                            } else {
                                vec![]
                            };
                            result.push(ArkTsDecoratedFn {
                                name: fn_name,
                                kind,
                                extend_target,
                                decorators: pending_decorators
                                    .iter()
                                    .map(|(d, _)| d.clone())
                                    .collect(),
                                is_exported,
                                start_line,
                                end_line: end_idx + 1,
                                ui_calls,
                            });
                            pending_decorators.clear();
                            i = end_idx + 1;
                            continue;
                        }
                    }
                }
            } else if let Some((fn_name, is_exported)) = parse_function_decl(trimmed) {
                if let Some((kind, extend_target)) = classify_decorators(&pending_decorators) {
                    let end_idx = find_matching_brace_line(&lines, i);
                    let start_line = pending_decorators.first().map(|(_, l)| *l).unwrap_or(i + 1);
                    let body_slice = lines[i..=end_idx].join("\n");
                    let ui_calls = if kind == ArkTsDecoratedFnKind::Builder {
                        extract_arkui_calls_from_slice(&body_slice)
                    } else {
                        vec![]
                    };
                    result.push(ArkTsDecoratedFn {
                        name: fn_name,
                        kind,
                        extend_target,
                        decorators: pending_decorators.iter().map(|(d, _)| d.clone()).collect(),
                        is_exported,
                        start_line,
                        end_line: end_idx + 1,
                        ui_calls,
                    });
                    pending_decorators.clear();
                    i = end_idx + 1;
                    continue;
                }
                pending_decorators.clear();
            } else {
                pending_decorators.clear();
            }
        }

        let (opens, closes) = brace_delta_in_line(raw_line, &mut in_block_comment);
        depth = (depth + opens as i32 - closes as i32).max(0);
        i += 1;
    }

    result
}

pub(crate) fn split_leading_decorator(trimmed: &str) -> Option<(&str, &str)> {
    if !trimmed.starts_with('@') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 1usize;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
    {
        i += 1;
    }
    if i == 1 {
        return None;
    }
    if i < bytes.len() && bytes[i] == b'(' {
        let mut paren = 0i32;
        while i < bytes.len() {
            if bytes[i] == b'(' {
                paren += 1;
            } else if bytes[i] == b')' {
                paren -= 1;
                if paren == 0 {
                    i += 1;
                    break;
                }
            }
            i += 1;
        }
    }
    Some((&trimmed[..i], &trimmed[i..]))
}

fn classify_decorators(
    decorators: &[(String, usize)],
) -> Option<(ArkTsDecoratedFnKind, Option<String>)> {
    for (dec, _) in decorators {
        match normalize_decorator_name(dec) {
            "@Builder" => return Some((ArkTsDecoratedFnKind::Builder, None)),
            "@Extend" => {
                let target = dec
                    .split_once('(')
                    .and_then(|(_, rest)| rest.split_once(')'))
                    .map(|(inner, _)| inner.trim().to_string())
                    .filter(|s| !s.is_empty());
                return Some((ArkTsDecoratedFnKind::Extend, target));
            }
            "@Styles" => return Some((ArkTsDecoratedFnKind::Styles, None)),
            "@Concurrent" => return Some((ArkTsDecoratedFnKind::Concurrent, None)),
            _ => {}
        }
    }
    None
}

fn parse_function_decl(trimmed: &str) -> Option<(String, bool)> {
    let mut rest = trimmed;
    let mut is_exported = false;
    if let Some(after) = rest.strip_prefix("export ") {
        is_exported = true;
        rest = after.trim_start();
        if let Some(after_default) = rest.strip_prefix("default ") {
            rest = after_default.trim_start();
        }
    }
    if let Some(after_async) = rest.strip_prefix("async ") {
        rest = after_async.trim_start();
    }
    let after_fn = rest.strip_prefix("function ")?.trim_start();
    let name_len = after_fn
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name_len == 0 {
        return None;
    }
    Some((after_fn[..name_len].to_string(), is_exported))
}
