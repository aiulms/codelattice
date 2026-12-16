//! MCP JSON output / error helpers
//!
//! 来源：mcp_server.rs 原 lines 1334-1491（2026-07-26 行为等价提取，Wave 1 第一刀）。
//! 与 stdlib_tables / calls_index 提取遵循相同 playbook：纯搬运，保留原 doc 注释，
//! 所有项可见性统一为 `pub(crate)`，供 mcp_server.rs 内部消费，不对外暴露。
//!
//! 本模块收录 MCP tool 结果包装与错误构造的纯函数：
//! - `mcp_error` / `mcp_error_detail` / `mcp_error_with_hint`：统一错误 JSON 结构。
//! - `tool_result` / `tool_result_cached` / `tool_error`：把 data 包装成 MCP
//!   `content` envelope，可选注入 cache hit/miss 信号。
//! - `inject_cache_meta` / `merge_cache_and_result`：向 tool result 注入缓存元数据。
//! - `read_source_snippet`：按符号行号区间读取源码片段（带上下文窗口与 50 行上限）。
//!
//! 这些函数仅依赖 `serde_json::Value` / `json!` 宏与文件系统，不依赖 GraphView /
//! McpCache 等枢纽类型。

use serde_json::{json, Value};

// ============================================================
// Error helpers
// ============================================================

/// Unified error structure with code, message, details, and hint.
pub(crate) fn mcp_error(code: &str, message: &str) -> Value {
    json!({
        "error": code,
        "message": message
    })
}

pub(crate) fn mcp_error_detail(code: &str, message: &str, details: &str) -> Value {
    json!({
        "error": code,
        "message": message,
        "details": details
    })
}

pub(crate) fn mcp_error_with_hint(code: &str, message: &str, details: &str, hint: &str) -> Value {
    json!({
        "error": code,
        "message": message,
        "details": details,
        "hint": hint
    })
}

#[allow(dead_code)]
pub(crate) fn tool_error(code: &str, message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": serde_json::to_string(&mcp_error(code, message)).unwrap_or_default() }],
        "isError": true
    })
}

pub(crate) fn tool_result(data: &Value) -> Value {
    json!({
        "content": [{ "type": "text", "text": serde_json::to_string(data).unwrap_or_default() }]
    })
}

/// Like tool_result but injects cache hit/miss signal.
#[allow(dead_code)]
pub(crate) fn tool_result_cached(data: &Value, cache_hit: bool, duration_ms: u64) -> Value {
    let mut enriched = data.clone();
    inject_cache_meta(&mut enriched, cache_hit, duration_ms);
    tool_result(&enriched)
}

/// Helper: inject cache hit/miss signal into a tool result Value.
pub(crate) fn inject_cache_meta(data: &mut Value, cache_hit: bool, duration_ms: u64) {
    if let Some(obj) = data.as_object_mut() {
        obj.insert("cacheHit".to_string(), json!(cache_hit));
        if !cache_hit {
            obj.insert("analysisDurationMs".to_string(), json!(duration_ms));
        }
    }
}

/// Merge cache_meta into a json output and wrap in tool_result.
pub(crate) fn merge_cache_and_result(data: &Value, cache_meta: &Value) -> Value {
    let mut enriched = data.clone();
    if let (Some(obj), Some(meta)) = (enriched.as_object_mut(), cache_meta.as_object()) {
        for (k, v) in meta {
            obj.insert(k.clone(), v.clone());
        }
    }
    tool_result(&enriched)
}

// 有界行起始偏移缓存：同一文件多次 snippet 只构建一次行索引；文件变化按
// (len, mtime) 重建。最多缓存 4 个文件、每个文件最多 200k 行，避免无界内存。
struct LineIndexEntry {
    len: u64,
    modified: Option<std::time::SystemTime>,
    offsets: std::sync::Arc<Vec<u64>>,
}

fn line_index_for(
    path: &std::path::Path,
    meta: &std::fs::Metadata,
) -> Option<std::sync::Arc<Vec<u64>>> {
    use std::io::Read;
    use std::sync::{Arc, Mutex, OnceLock};
    const MAX_INDEX_LINES: usize = 200_000;
    const MAX_CACHED_FILES: usize = 4;
    static CACHE: OnceLock<Mutex<std::collections::HashMap<std::path::PathBuf, LineIndexEntry>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let modified = meta.modified().ok();
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(path) {
            if entry.len == meta.len() && entry.modified == modified {
                return Some(entry.offsets.clone());
            }
        }
    }
    if meta.len() == 0 {
        return Some(Arc::new(Vec::new()));
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut offsets = vec![0u64];
    let mut pos = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        for (i, b) in buf[..n].iter().enumerate() {
            if *b == b'\n' {
                let next = pos + i as u64 + 1;
                if next < meta.len() {
                    offsets.push(next);
                    if offsets.len() > MAX_INDEX_LINES {
                        return None;
                    }
                }
            }
        }
        pos += n as u64;
    }
    let offsets = Arc::new(offsets);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_CACHED_FILES {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            LineIndexEntry {
                len: meta.len(),
                modified,
                offsets: offsets.clone(),
            },
        );
    }
    Some(offsets)
}

fn read_snippet_lines_indexed(
    path: &std::path::Path,
    offsets: &[u64],
    file_len: u64,
    snippet_start: usize,
    desired_end: usize,
) -> (Vec<String>, bool) {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_SNIPPET_LINE_BYTES: usize = 4096;
    const MAX_SNIPPET_TOTAL_BYTES: usize = 16 * 1024;
    let total_lines = offsets.len();
    if snippet_start >= total_lines {
        return (Vec::new(), false);
    }
    let end_line = desired_end.min(total_lines);
    let Ok(mut file) = std::fs::File::open(path) else {
        return (Vec::new(), true);
    };
    let mut lines = Vec::new();
    let mut mutated = false;
    let mut total_bytes = 0usize;
    for line_no in snippet_start..end_line {
        let start = offsets[line_no];
        let end = if line_no + 1 < offsets.len() {
            offsets[line_no + 1]
        } else {
            file_len
        };
        if end < start {
            continue;
        }
        let raw_len = (end - start) as usize;
        let read_len = raw_len.min(MAX_SNIPPET_LINE_BYTES + 2);
        let mut buf = vec![0u8; read_len];
        if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut buf).is_err() {
            mutated = true;
            break;
        }
        while buf.last().is_some_and(|b| matches!(*b, b'\n' | b'\r')) {
            buf.pop();
        }
        let line_truncated =
            raw_len > MAX_SNIPPET_LINE_BYTES + 2 || buf.len() > MAX_SNIPPET_LINE_BYTES;
        if buf.len() > MAX_SNIPPET_LINE_BYTES {
            buf.truncate(MAX_SNIPPET_LINE_BYTES);
        }
        let mut text = String::from_utf8_lossy(&buf).into_owned();
        if line_truncated {
            text.push('…');
            mutated = true;
        }
        total_bytes += text.len();
        if total_bytes > MAX_SNIPPET_TOTAL_BYTES {
            mutated = true;
            break;
        }
        lines.push(text);
    }
    (lines, mutated)
}

/// Read a source code snippet from a file relative to root.
/// Returns a JSON object with `lines`, `startLine`, `endLine`, and optional `warning`.
/// Context lines: number of lines before/after the symbol.
/// Max snippet size: 50 lines to avoid huge outputs.
pub(crate) fn read_source_snippet(
    root: &str,
    relative_path: &str,
    symbol_start: u64,
    symbol_end: u64,
    context_lines: usize,
) -> Value {
    let max_lines = 50usize;
    let ctx = context_lines.min(10); // cap context at 10 lines each side

    let full_path = std::path::Path::new(root).join(relative_path);

    let meta = match full_path.symlink_metadata() {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            return json!({
                "warning": format!("Not a regular file: {}", relative_path),
                "lines": Value::Null,
                "startLine": Value::Null,
                "endLine": Value::Null,
                "truncated": true,
                "reason": "not_regular_file"
            });
        }
        Err(_) => {
            return json!({
                "warning": format!("File not found: {}", relative_path),
                "lines": Value::Null,
                "startLine": Value::Null,
                "endLine": Value::Null
            });
        }
    };
    const MAX_SNIPPET_FILE_BYTES: u64 = 8 * 1024 * 1024;
    let max_file = std::env::var("CODELATTICE_SNIPPET_MAX_FILE_BYTES")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(MAX_SNIPPET_FILE_BYTES);
    if meta.len() > max_file {
        return json!({
            "warning": format!(
                "File exceeds snippet size limit ({} > {} bytes); not read",
                meta.len(),
                max_file
            ),
            "lines": Value::Null,
            "startLine": Value::Null,
            "endLine": Value::Null,
            "truncated": true,
            "reason": "file_size_limit"
        });
    }

    // Convert 1-based to 0-based, with bounds checking
    let sym_start = if symbol_start > 0 {
        (symbol_start as usize).saturating_sub(1)
    } else {
        0
    };
    let sym_end = if symbol_end > 0 {
        (symbol_end as usize).saturating_sub(1)
    } else {
        sym_start
    };
    let snippet_start = sym_start.saturating_sub(ctx);
    let desired_end = sym_end
        .saturating_add(ctx + 1)
        .min(snippet_start.saturating_add(max_lines));

    let (lines, total_lines, mutated) = if meta.len() == 0 {
        (Vec::new(), 0usize, false)
    } else if let Some(offsets) = line_index_for(&full_path, &meta) {
        let total = offsets.len();
        let (lines, mutated) = read_snippet_lines_indexed(
            &full_path,
            &offsets,
            meta.len(),
            snippet_start,
            desired_end,
        );
        (lines, total, mutated)
    } else {
        // 极端多行文件回退到流式扫描，仍然不把整份源码/整行超长文本复制进内存。
        const MAX_SNIPPET_LINE_BYTES: usize = 4096;
        const MAX_SNIPPET_TOTAL_BYTES: usize = 16 * 1024;
        let file = match std::fs::File::open(&full_path) {
            Ok(f) => f,
            Err(e) => {
                return json!({
                    "warning": format!("Cannot read file {}: {}", relative_path, e),
                    "lines": Value::Null,
                    "startLine": Value::Null,
                    "endLine": Value::Null
                });
            }
        };
        let mut reader = std::io::BufReader::new(file);
        let mut line_no = 0usize;
        let mut lines: Vec<String> = Vec::new();
        let mut mutated = false;
        let mut total_bytes = 0usize;
        loop {
            let mut buf = Vec::new();
            let n = match std::io::BufRead::read_until(&mut reader, b'\n', &mut buf) {
                Ok(n) => n,
                Err(_) => break,
            };
            if n == 0 {
                break;
            }
            let mut end = buf.len();
            while end > 0 && matches!(buf[end - 1], b'\n' | b'\r') {
                end -= 1;
            }
            let raw = &buf[..end];
            let line_truncated = raw.len() > MAX_SNIPPET_LINE_BYTES;
            if line_no >= snippet_start && line_no < desired_end {
                let slice = &raw[..raw.len().min(MAX_SNIPPET_LINE_BYTES)];
                let mut text = String::from_utf8_lossy(slice).into_owned();
                if line_truncated {
                    text.push('…');
                    mutated = true;
                }
                total_bytes += text.len();
                if total_bytes > MAX_SNIPPET_TOTAL_BYTES {
                    mutated = true;
                    break;
                }
                lines.push(text);
            }
            line_no += 1;
        }
        (lines, line_no, mutated)
    };
    if total_lines == 0 {
        return json!({
            "warning": "Empty file",
            "lines": "",
            "startLine": 1,
            "endLine": 1,
            "totalLines": 0
        });
    }
    let snippet_end = desired_end.min(total_lines);
    let mut out = json!({
        "lines": lines.join("\n"),
        "startLine": snippet_start + 1,
        "endLine": snippet_end,
        "totalLines": total_lines
    });
    if mutated {
        out["truncated"] = json!(true);
        out["reason"] = json!("line_or_byte_limit");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn snippet_streaming_caps_long_lines_and_is_utf8_safe() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("long.cj");
        let long_line = format!("public func x(): Unit {{ // {} }}", "汉".repeat(5000));
        std::fs::write(
            &file,
            format!("{long_line}\npublic func tail(): Unit {{}}\n"),
        )
        .unwrap();
        let snippet = read_source_snippet(dir.path().to_str().unwrap(), "long.cj", 1, 1, 1);
        assert_eq!(snippet["truncated"], true);
        assert_eq!(snippet["reason"], "line_or_byte_limit");
        let text = snippet["lines"].as_str().unwrap();
        assert!(text.len() <= 4096 + 128, "line cap failed: {}", text.len());
        assert!(text.contains("tail"));
        assert!(snippet.get("warning").is_none());
    }

    #[test]
    fn snippet_rejects_oversized_file_without_reading() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.cj");
        let content = "x".repeat(9 * 1024 * 1024);
        std::fs::write(&file, content).unwrap();
        let snippet = read_source_snippet(dir.path().to_str().unwrap(), "big.cj", 1, 1, 1);
        assert_eq!(snippet["truncated"], true);
        assert_eq!(snippet["reason"], "file_size_limit");
        assert!(snippet["lines"].is_null());
        let _ = json!({});
    }
}
