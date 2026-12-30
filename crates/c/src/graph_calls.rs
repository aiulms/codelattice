//! Header-aware, function-level `CALLS` edge resolution for C graphs.
//!
//! Resolves direct calls to real `FunctionDefinition` (or unique header
//! `FunctionDeclaration`) nodes while strictly isolating file-local `static`
//! functions and filtering standard library noise.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::extractors::call::{is_c_stdlib_function, CCall};
use crate::extractors::symbol::{CSymbolKind, CVisibility};
use crate::graph::{CEdgeKind, CGraphEdge};

/// 同文件直接调用置信度。
const CONFIDENCE_DIRECT_SAME_FILE: f64 = 0.92;
/// 被包含头文件中内联定义调用置信度。
const CONFIDENCE_HEADER_INLINE_DEF: f64 = 0.90;
/// 经头文件声明并唯一匹配到外部定义置信度。
const CONFIDENCE_HEADER_DECLARED_DEF: f64 = 0.85;
/// 经头文件声明但工程内无实现定义时连向声明节点置信度。
const CONFIDENCE_HEADER_DECL_ONLY: f64 = 0.75;
/// 无头文件直接关联时的全仓唯一非 static 定义兜底置信度。
const CONFIDENCE_UNIQUE_GLOBAL_DEF: f64 = 0.65;

/// 头文件传递闭包最大 BFS 深度，防止大型头文件网络退化且规避循环 include。
const MAX_INCLUDE_DEPTH: usize = 4;

#[derive(Debug, Clone)]
pub(crate) struct CSymEntry {
    pub id: String,
    pub file: PathBuf,
    pub name: String,
    pub kind: CSymbolKind,
    pub start_line: usize,
    pub end_line: usize,
    pub visibility: CVisibility,
}

struct CallEdgeAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum CCallResolution {
    Resolved {
        target_id: String,
        confidence: f64,
        reason: &'static str,
    },
    Ambiguous {
        count: usize,
        reason: &'static str,
    },
    Unresolved,
}

/// 基于已解析的 `(source_file, included_header)` 关系构建有界传递闭包。
fn build_include_closure(
    include_pairs: &[(PathBuf, PathBuf)],
) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
    let mut direct: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for (src, tgt) in include_pairs {
        direct.entry(src.clone()).or_default().push(tgt.clone());
    }

    let mut closure: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for start in direct.keys() {
        let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
        let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
        queue.push_back((start.clone(), 0));

        while let Some((cur, depth)) = queue.pop_front() {
            if depth >= MAX_INCLUDE_DEPTH {
                continue;
            }
            if let Some(neighbors) = direct.get(&cur) {
                for next in neighbors {
                    if next != start && visited.insert(next.clone()) {
                        queue.push_back((next.clone(), depth + 1));
                    }
                }
            }
        }
        closure.insert(start.clone(), visited);
    }

    closure
}

/// 将函数调用列表解析为函数级 `CALLS` 边并追加到 `edges` 与 `diagnostics`。
pub(crate) fn append_c_call_edges(
    file_ids: &BTreeMap<PathBuf, String>,
    file_rels: &BTreeMap<PathBuf, String>,
    entries: &[CSymEntry],
    include_pairs: &[(PathBuf, PathBuf)],
    calls_by_file: &BTreeMap<PathBuf, Vec<CCall>>,
    edges: &mut Vec<CGraphEdge>,
    diagnostics: &mut Vec<serde_json::Value>,
) {
    if calls_by_file.is_empty() {
        return;
    }

    let include_closure = build_include_closure(include_pairs);

    // 分别索引同文件定义、全局非 static 定义、文件内声明，严格隔离 static 私有符号。
    let mut defs_by_file: BTreeMap<PathBuf, Vec<&CSymEntry>> = BTreeMap::new();
    let mut defs_by_file_name: BTreeMap<(&Path, &str), Vec<&CSymEntry>> = BTreeMap::new();
    let mut decls_by_file_name: BTreeMap<(&Path, &str), Vec<&CSymEntry>> = BTreeMap::new();
    let mut global_defs_by_name: BTreeMap<&str, Vec<&CSymEntry>> = BTreeMap::new();

    for entry in entries {
        match entry.kind {
            CSymbolKind::FunctionDefinition => {
                defs_by_file
                    .entry(entry.file.clone())
                    .or_default()
                    .push(entry);
                defs_by_file_name
                    .entry((entry.file.as_path(), entry.name.as_str()))
                    .or_default()
                    .push(entry);
                if entry.visibility != CVisibility::Static {
                    global_defs_by_name
                        .entry(entry.name.as_str())
                        .or_default()
                        .push(entry);
                }
            }
            CSymbolKind::FunctionDeclaration => {
                decls_by_file_name
                    .entry((entry.file.as_path(), entry.name.as_str()))
                    .or_default()
                    .push(entry);
            }
            _ => {}
        }
    }

    let mut resolved_calls: BTreeMap<(String, String), CallEdgeAgg> = BTreeMap::new();
    let mut unresolved_calls: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();

    for (file, calls) in calls_by_file {
        let Some(file_id) = file_ids.get(file) else {
            continue;
        };
        let file_rel = file_rels
            .get(file)
            .cloned()
            .unwrap_or_else(|| file.to_string_lossy().to_string());
        let file_defs = defs_by_file.get(file).map(Vec::as_slice).unwrap_or(&[]);
        let included = include_closure.get(file);

        for call in calls {
            let source_id = resolve_caller_id(file_defs, call).unwrap_or_else(|| file_id.clone());

            match resolve_c_callee(
                file,
                &call.callee_name,
                included,
                &include_closure,
                &defs_by_file_name,
                &decls_by_file_name,
                &global_defs_by_name,
            ) {
                CCallResolution::Resolved {
                    target_id,
                    confidence,
                    reason,
                } => {
                    let agg = resolved_calls
                        .entry((source_id, target_id))
                        .or_insert_with(|| CallEdgeAgg {
                            first_line: call.line,
                            lines: Vec::new(),
                            call_count: 0,
                            callee: call.callee_name.clone(),
                            confidence,
                            reason,
                        });
                    agg.call_count += 1;
                    if call.line < agg.first_line {
                        agg.first_line = call.line;
                    }
                    if !agg.lines.contains(&call.line) {
                        agg.lines.push(call.line);
                    }
                    // 同一 (caller, callee) 存在多处调用时保留最高置信度及其原因。
                    if confidence > agg.confidence {
                        agg.confidence = confidence;
                        agg.reason = reason;
                    }
                }
                CCallResolution::Ambiguous { count, reason } => {
                    diagnostics.push(serde_json::json!({
                        "severity": "info",
                        "kind": "c-call-ambiguous",
                        "code": "c-call-ambiguous",
                        "sourcePath": file_rel,
                        "caller": source_id,
                        "callee": call.callee_name,
                        "line": call.line,
                        "candidateCount": count,
                        "reason": reason,
                    }));
                }
                CCallResolution::Unresolved => {
                    if !is_c_stdlib_function(&call.callee_name) {
                        let entry = unresolved_calls
                            .entry((file_rel.clone(), call.callee_name.clone()))
                            .or_insert((call.line, 0));
                        if call.line < entry.0 {
                            entry.0 = call.line;
                        }
                        entry.1 += 1;
                    }
                }
            }
        }
    }

    for ((source_id, target_id), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        edges.push(CGraphEdge {
            kind: CEdgeKind::Calls,
            source: Some(source_id),
            target: target_id,
            properties: Some(serde_json::json!({
                "confidence": agg.confidence,
                "reason": agg.reason,
                "line": agg.first_line,
                "lines": agg.lines,
                "callCount": agg.call_count,
                "callee": agg.callee,
            })),
        });
    }

    for ((file_rel, callee), (first_line, count)) in unresolved_calls {
        diagnostics.push(serde_json::json!({
            "severity": "info",
            "kind": "c-call-unresolved",
            "code": "c-call-unresolved",
            "sourcePath": file_rel,
            "callee": callee,
            "line": first_line,
            "callCount": count,
        }));
    }
}

/// 定位调用所属的函数定义节点；仅文件级调用（如宏展开残余）回退到 `file_id`。
fn resolve_caller_id(file_defs: &[&CSymEntry], call: &CCall) -> Option<String> {
    if let Some(ref caller_name) = call.caller_name {
        if let Some(exact) = file_defs
            .iter()
            .find(|e| {
                e.name == *caller_name && e.start_line <= call.line && call.line <= e.end_line
            })
            .or_else(|| file_defs.iter().find(|e| e.name == *caller_name))
        {
            return Some(exact.id.clone());
        }
    }
    file_defs
        .iter()
        .filter(|e| e.start_line <= call.line && call.line <= e.end_line)
        .min_by_key(|e| e.end_line.saturating_sub(e.start_line))
        .map(|e| e.id.clone())
}

fn resolve_c_callee(
    file: &Path,
    callee_name: &str,
    included: Option<&BTreeSet<PathBuf>>,
    include_closure: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    defs_by_file_name: &BTreeMap<(&Path, &str), Vec<&CSymEntry>>,
    decls_by_file_name: &BTreeMap<(&Path, &str), Vec<&CSymEntry>>,
    global_defs_by_name: &BTreeMap<&str, Vec<&CSymEntry>>,
) -> CCallResolution {
    // 1. 同文件定义优先（包含本文件 static 私有辅助函数）。
    if let Some(same_file_defs) = defs_by_file_name.get(&(file, callee_name)) {
        if same_file_defs.len() == 1 {
            return CCallResolution::Resolved {
                target_id: same_file_defs[0].id.clone(),
                confidence: CONFIDENCE_DIRECT_SAME_FILE,
                reason: "same-file-function-definition-call",
            };
        }
        if same_file_defs.len() > 1 {
            return CCallResolution::Ambiguous {
                count: same_file_defs.len(),
                reason: "multiple-same-file-definitions",
            };
        }
    }

    // 2. 通过已解析的 `#include` 传递闭包匹配头文件内联定义或声明 -> 外部定义。
    if let Some(headers) = included {
        let mut header_defs: Vec<&CSymEntry> = Vec::new();
        let mut matched_headers: Vec<&PathBuf> = Vec::new();
        let mut header_decls: Vec<&CSymEntry> = Vec::new();

        for h in headers {
            if let Some(hdefs) = defs_by_file_name.get(&(h.as_path(), callee_name)) {
                header_defs.extend(hdefs.iter().copied());
            }
            if let Some(hdecls) = decls_by_file_name.get(&(h.as_path(), callee_name)) {
                matched_headers.push(h);
                header_decls.extend(hdecls.iter().copied());
            }
        }

        if header_defs.len() == 1 {
            return CCallResolution::Resolved {
                target_id: header_defs[0].id.clone(),
                confidence: CONFIDENCE_HEADER_INLINE_DEF,
                reason: "included-header-inline-definition-call",
            };
        }
        if header_defs.len() > 1 {
            return CCallResolution::Ambiguous {
                count: header_defs.len(),
                reason: "multiple-included-header-definitions",
            };
        }

        if !matched_headers.is_empty() {
            if let Some(defs) = global_defs_by_name.get(callee_name) {
                if defs.len() == 1 {
                    return CCallResolution::Resolved {
                        target_id: defs[0].id.clone(),
                        confidence: CONFIDENCE_HEADER_DECLARED_DEF,
                        reason: "header-declared-definition-call",
                    };
                }
                // 多个同名全局定义时，收窄到同样 include 了该声明头文件的 .c 实现。
                let narrowed: Vec<&CSymEntry> = defs
                    .iter()
                    .copied()
                    .filter(|d| {
                        include_closure
                            .get(&d.file)
                            .is_some_and(|inc| matched_headers.iter().any(|h| inc.contains(*h)))
                    })
                    .collect();
                if narrowed.len() == 1 {
                    return CCallResolution::Resolved {
                        target_id: narrowed[0].id.clone(),
                        confidence: CONFIDENCE_HEADER_DECLARED_DEF,
                        reason: "header-declared-definition-call",
                    };
                }
                return CCallResolution::Ambiguous {
                    count: if narrowed.is_empty() {
                        defs.len()
                    } else {
                        narrowed.len()
                    },
                    reason: "multiple-definitions-for-header-declaration",
                };
            }
            if header_decls.len() == 1 {
                return CCallResolution::Resolved {
                    target_id: header_decls[0].id.clone(),
                    confidence: CONFIDENCE_HEADER_DECL_ONLY,
                    reason: "included-header-declaration-call",
                };
            }
            return CCallResolution::Ambiguous {
                count: header_decls.len(),
                reason: "multiple-included-header-declarations",
            };
        }
    }

    // 3. 标准库函数不跨文件盲配到项目符号。
    if is_c_stdlib_function(callee_name) {
        return CCallResolution::Unresolved;
    }

    // 4. 全仓唯一非 static 函数定义兜底（严禁跨文件匹配其他文件的 static 私有函数）。
    if let Some(defs) = global_defs_by_name.get(callee_name) {
        return match defs.len() {
            1 => CCallResolution::Resolved {
                target_id: defs[0].id.clone(),
                confidence: CONFIDENCE_UNIQUE_GLOBAL_DEF,
                reason: "unique-project-function-definition-call",
            },
            n if n > 1 => CCallResolution::Ambiguous {
                count: n,
                reason: "multiple-project-function-definitions",
            },
            _ => CCallResolution::Unresolved,
        };
    }

    CCallResolution::Unresolved
}
