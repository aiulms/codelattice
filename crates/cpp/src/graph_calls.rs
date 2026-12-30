//! Overload-safe, header-aware, function-level `CALLS` edge resolution for C++.
//!
//! Resolves `this->m()`, typed receivers (`Logger logger; logger.log()`),
//! qualified calls (`MathUtils::add()`), implicit `this` calls inside member
//! functions, and header-declared free functions while strictly isolating
//! `static` / anonymous-namespace helpers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::extractors::call::{is_cpp_stdlib_or_builtin, CppCall};
use crate::extractors::symbol::CppSymbolKind;
use crate::graph::{CppEdgeKind, CppGraphEdge};

const CONFIDENCE_THIS_OR_IMPLICIT_MEMBER: f64 = 0.90;
const CONFIDENCE_SAME_FILE: f64 = 0.90;
const CONFIDENCE_QUALIFIED: f64 = 0.88;
const CONFIDENCE_TYPED_RECEIVER: f64 = 0.85;
const CONFIDENCE_HEADER_DECLARED_DEF: f64 = 0.85;
const CONFIDENCE_HEADER_DECL_ONLY: f64 = 0.75;
const CONFIDENCE_UNIQUE_PROJECT_FREE: f64 = 0.65;
const CONFIDENCE_UNIQUE_METHOD_HEURISTIC: f64 = 0.45;

const MAX_INCLUDE_DEPTH: usize = 4;

#[derive(Debug, Clone)]
pub(crate) struct CppSymEntry {
    pub id: String,
    pub file: PathBuf,
    pub name: String,
    pub qualified_name: String,
    pub kind: CppSymbolKind,
    pub start_line: usize,
    pub end_line: usize,
    pub is_definition: bool,
    pub is_static: bool,
}

impl CppSymEntry {
    fn is_callable(&self) -> bool {
        matches!(
            self.kind,
            CppSymbolKind::FunctionDefinition
                | CppSymbolKind::FunctionDeclaration
                | CppSymbolKind::MethodDefinition
                | CppSymbolKind::MethodDeclaration
                | CppSymbolKind::ConstructorDefinition
                | CppSymbolKind::ConstructorDeclaration
                | CppSymbolKind::DestructorDefinition
                | CppSymbolKind::DestructorDeclaration
        )
    }

    fn is_free_fn(&self) -> bool {
        matches!(
            self.kind,
            CppSymbolKind::FunctionDefinition | CppSymbolKind::FunctionDeclaration
        )
    }

    fn is_method(&self) -> bool {
        matches!(
            self.kind,
            CppSymbolKind::MethodDefinition | CppSymbolKind::MethodDeclaration
        )
    }
}

struct CallEdgeAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum CppCallResolution {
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

/// 从同限定名候选集（如 `.hpp` 声明与 `.cpp` 定义）中优先挑选实现定义；
/// 若出现多个同名定义且无法按优先文件消歧，则保守返回 Ambiguous。
fn pick_preferred_entry<'a>(
    entries: &[&'a CppSymEntry],
    preferred_files: Option<&BTreeSet<PathBuf>>,
    caller_file: &Path,
) -> CppCallResolution {
    let visible: Vec<&'a CppSymEntry> = entries
        .iter()
        .copied()
        .filter(|e| !e.is_static || e.file == caller_file)
        .collect();
    if visible.is_empty() {
        return CppCallResolution::Unresolved;
    }

    let defs: Vec<&'a CppSymEntry> = visible
        .iter()
        .copied()
        .filter(|e| e.is_definition)
        .collect();
    if defs.len() == 1 {
        return CppCallResolution::Resolved {
            target_id: defs[0].id.clone(),
            confidence: 0.0,
            reason: "",
        };
    }
    if defs.len() > 1 {
        let same_file: Vec<&'a CppSymEntry> = defs
            .iter()
            .copied()
            .filter(|e| e.file == caller_file)
            .collect();
        if same_file.len() == 1 {
            return CppCallResolution::Resolved {
                target_id: same_file[0].id.clone(),
                confidence: 0.0,
                reason: "",
            };
        }
        if let Some(pref) = preferred_files {
            let narrowed: Vec<&'a CppSymEntry> = defs
                .iter()
                .copied()
                .filter(|e| pref.contains(&e.file))
                .collect();
            if narrowed.len() == 1 {
                return CppCallResolution::Resolved {
                    target_id: narrowed[0].id.clone(),
                    confidence: 0.0,
                    reason: "",
                };
            }
        }
        return CppCallResolution::Ambiguous {
            count: defs.len(),
            reason: "multiple-definitions-match-callee",
        };
    }

    // 仅存在声明节点：优先选用同文件或已 include 头文件中的声明。
    if visible.len() == 1 {
        return CppCallResolution::Resolved {
            target_id: visible[0].id.clone(),
            confidence: 0.0,
            reason: "",
        };
    }
    if let Some(pref) = preferred_files {
        let narrowed: Vec<&'a CppSymEntry> = visible
            .iter()
            .copied()
            .filter(|e| e.file == caller_file || pref.contains(&e.file))
            .collect();
        if narrowed.len() == 1 {
            return CppCallResolution::Resolved {
                target_id: narrowed[0].id.clone(),
                confidence: 0.0,
                reason: "",
            };
        }
    }
    CppCallResolution::Ambiguous {
        count: visible.len(),
        reason: "multiple-declarations-match-callee",
    }
}

fn with_confidence(
    res: CppCallResolution,
    confidence: f64,
    reason: &'static str,
) -> CppCallResolution {
    match res {
        CppCallResolution::Resolved { target_id, .. } => CppCallResolution::Resolved {
            target_id,
            confidence,
            reason,
        },
        other => other,
    }
}

pub(crate) fn append_cpp_call_edges(
    file_ids: &BTreeMap<PathBuf, String>,
    file_rels: &BTreeMap<PathBuf, String>,
    entries: &[CppSymEntry],
    include_pairs: &[(PathBuf, PathBuf)],
    calls_by_file: &BTreeMap<PathBuf, Vec<CppCall>>,
    edges: &mut Vec<CppGraphEdge>,
    diagnostics: &mut Vec<serde_json::Value>,
) {
    if calls_by_file.is_empty() {
        return;
    }

    let include_closure = build_include_closure(include_pairs);

    // 多值索引：避免同名重载函数或 .hpp 声明 / .cpp 定义互相覆盖。
    let mut by_qualified: BTreeMap<&str, Vec<&CppSymEntry>> = BTreeMap::new();
    let mut by_simple_free: BTreeMap<&str, Vec<&CppSymEntry>> = BTreeMap::new();
    let mut by_method_name: BTreeMap<&str, Vec<&CppSymEntry>> = BTreeMap::new();
    let mut callables_by_file: BTreeMap<&Path, Vec<&CppSymEntry>> = BTreeMap::new();

    for entry in entries {
        if !entry.is_callable() {
            continue;
        }
        by_qualified
            .entry(entry.qualified_name.as_str())
            .or_default()
            .push(entry);
        if entry.is_free_fn() {
            by_simple_free
                .entry(entry.name.as_str())
                .or_default()
                .push(entry);
        }
        if entry.is_method() {
            by_method_name
                .entry(entry.name.as_str())
                .or_default()
                .push(entry);
        }
        callables_by_file
            .entry(entry.file.as_path())
            .or_default()
            .push(entry);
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
        let file_callables = callables_by_file
            .get(file.as_path())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let included = include_closure.get(file);

        for call in calls {
            let source_id =
                resolve_caller_id(file_callables, call).unwrap_or_else(|| file_id.clone());

            match resolve_cpp_callee(
                file,
                call,
                included,
                &by_qualified,
                &by_simple_free,
                &by_method_name,
            ) {
                CppCallResolution::Resolved {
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
                    if confidence > agg.confidence {
                        agg.confidence = confidence;
                        agg.reason = reason;
                    }
                }
                CppCallResolution::Ambiguous { count, reason } => {
                    diagnostics.push(serde_json::json!({
                        "severity": "info",
                        "kind": "cpp-call-ambiguous",
                        "code": "cpp-call-ambiguous",
                        "sourcePath": file_rel,
                        "caller": source_id,
                        "callee": call.callee_name,
                        "line": call.line,
                        "candidateCount": count,
                        "reason": reason,
                    }));
                }
                CppCallResolution::Unresolved => {
                    let is_std = call
                        .callee_qualified
                        .as_deref()
                        .is_some_and(|q| q.starts_with("std::"));
                    if !is_std && !is_cpp_stdlib_or_builtin(&call.callee_name) {
                        let callee_display = call
                            .callee_qualified
                            .clone()
                            .unwrap_or_else(|| call.callee_name.clone());
                        let entry = unresolved_calls
                            .entry((file_rel.clone(), callee_display))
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
        edges.push(CppGraphEdge {
            kind: CppEdgeKind::Calls,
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

    for ((file_rel, callee_display), (first_line, count)) in unresolved_calls {
        diagnostics.push(serde_json::json!({
            "severity": "info",
            "kind": "cpp-call-unresolved",
            "code": "cpp-call-unresolved",
            "sourcePath": file_rel,
            "callee": callee_display,
            "line": first_line,
            "callCount": count,
        }));
    }
}

/// 匹配调用所属的函数/构造/析构/方法定义节点；
/// 优先按 `caller_qualified` + 行号区间精确区分同名重载构造函数。
fn resolve_caller_id(file_callables: &[&CppSymEntry], call: &CppCall) -> Option<String> {
    if let Some(ref qname) = call.caller_qualified {
        if let Some(exact) = file_callables
            .iter()
            .filter(|e| {
                e.is_definition
                    && e.qualified_name == *qname
                    && e.start_line <= call.line
                    && call.line <= e.end_line
            })
            .min_by_key(|e| e.end_line.saturating_sub(e.start_line))
        {
            return Some(exact.id.clone());
        }
        if let Some(any_def) = file_callables
            .iter()
            .find(|e| e.is_definition && e.qualified_name == *qname)
        {
            return Some(any_def.id.clone());
        }
    }

    file_callables
        .iter()
        .filter(|e| e.is_definition && e.start_line <= call.line && call.line <= e.end_line)
        .min_by_key(|e| e.end_line.saturating_sub(e.start_line))
        .map(|e| e.id.clone())
}

fn scope_candidates(call: &CppCall, suffix: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ref ns) = call.caller_namespace {
        out.push(format!("{ns}::{suffix}"));
    }
    for uns in &call.using_namespaces {
        let cand = format!("{uns}::{suffix}");
        if !out.contains(&cand) {
            out.push(cand);
        }
    }
    let plain = suffix.to_string();
    if !out.contains(&plain) {
        out.push(plain);
    }
    out
}

fn resolve_cpp_callee(
    file: &Path,
    call: &CppCall,
    included: Option<&BTreeSet<PathBuf>>,
    by_qualified: &BTreeMap<&str, Vec<&CppSymEntry>>,
    by_simple_free: &BTreeMap<&str, Vec<&CppSymEntry>>,
    by_method_name: &BTreeMap<&str, Vec<&CppSymEntry>>,
) -> CppCallResolution {
    // 1. this->foo()：仅在当前所属类内解析。
    if call.receiver.as_deref() == Some("this") {
        if let Some(ref cls) = call.caller_class {
            let key = format!("{cls}::{}", call.callee_name);
            if let Some(entries) = by_qualified.get(key.as_str()) {
                return with_confidence(
                    pick_preferred_entry(entries, included, file),
                    CONFIDENCE_THIS_OR_IMPLICIT_MEMBER,
                    "this-pointer-class-method-call",
                );
            }
        }
        return CppCallResolution::Unresolved;
    }

    // 2. obj.foo() / ptr->foo()：优先使用显式声明类型提示，否则仅在全仓唯一逻辑方法时低置信度兜底。
    if call.receiver.is_some() {
        if let Some(ref ty) = call.receiver_type_hint {
            let suffix = format!("{ty}::{}", call.callee_name);
            for cand in scope_candidates(call, &suffix) {
                if let Some(entries) = by_qualified.get(cand.as_str()) {
                    let res = pick_preferred_entry(entries, included, file);
                    if !matches!(res, CppCallResolution::Unresolved) {
                        return with_confidence(
                            res,
                            CONFIDENCE_TYPED_RECEIVER,
                            "typed-receiver-method-call",
                        );
                    }
                }
            }
        }

        if let Some(entries) = by_method_name.get(call.callee_name.as_str()) {
            // 将同一方法的 .hpp 声明和 .cpp 定义视为 1 个逻辑方法，防止误判歧义。
            let logical_methods: BTreeSet<&str> =
                entries.iter().map(|e| e.qualified_name.as_str()).collect();
            return match logical_methods.len() {
                1 => with_confidence(
                    pick_preferred_entry(entries, included, file),
                    CONFIDENCE_UNIQUE_METHOD_HEURISTIC,
                    "unique-project-method-name-heuristic",
                ),
                n if n > 1 => CppCallResolution::Ambiguous {
                    count: n,
                    reason: "multiple-classes-define-method",
                },
                _ => CppCallResolution::Unresolved,
            };
        }
        return CppCallResolution::Unresolved;
    }

    // 3. 限定调用 Scope::fn()：跳过 std::*，其余结合命名空间与 using namespace 匹配。
    if let Some(ref q) = call.callee_qualified {
        if q.starts_with("std::") {
            return CppCallResolution::Unresolved;
        }
        let mut candidates = vec![q.clone()];
        for scoped in scope_candidates(call, q) {
            if !candidates.contains(&scoped) {
                candidates.push(scoped);
            }
        }
        for cand in candidates {
            if let Some(entries) = by_qualified.get(cand.as_str()) {
                let res = pick_preferred_entry(entries, included, file);
                if !matches!(res, CppCallResolution::Unresolved) {
                    return with_confidence(res, CONFIDENCE_QUALIFIED, "qualified-cpp-call");
                }
            }
        }
        return CppCallResolution::Unresolved;
    }

    // 4. 未限定调用 foo()：
    // 4a. 类成员函数内隐式 this 调用（如 Logger::~Logger() 调 log(...)）。
    if let Some(ref cls) = call.caller_class {
        let member_key = format!("{cls}::{}", call.callee_name);
        if let Some(entries) = by_qualified.get(member_key.as_str()) {
            let res = pick_preferred_entry(entries, included, file);
            if !matches!(res, CppCallResolution::Unresolved) {
                return with_confidence(
                    res,
                    CONFIDENCE_THIS_OR_IMPLICIT_MEMBER,
                    "implicit-this-class-method-call",
                );
            }
        }
    }

    // 4b. 同文件自由函数定义优先（含 static 及匿名命名空间辅助函数）。
    let cands = scope_candidates(call, &call.callee_name);
    for cand in &cands {
        if let Some(entries) = by_qualified.get(cand.as_str()) {
            let same_defs: Vec<&CppSymEntry> = entries
                .iter()
                .copied()
                .filter(|e| e.is_free_fn() && e.is_definition && e.file == file)
                .collect();
            if same_defs.len() == 1 {
                return CppCallResolution::Resolved {
                    target_id: same_defs[0].id.clone(),
                    confidence: CONFIDENCE_SAME_FILE,
                    reason: "same-file-function-call",
                };
            }
        }
    }

    // 4c. 通过已解析的 `#include` 传递闭包匹配头文件声明 -> 全局非 static 定义。
    if let Some(headers) = included {
        for cand in &cands {
            if let Some(entries) = by_qualified.get(cand.as_str()) {
                let declared_in_header = entries
                    .iter()
                    .any(|e| e.is_free_fn() && headers.contains(&e.file));
                if declared_in_header {
                    let res = pick_preferred_entry(entries, included, file);
                    if let CppCallResolution::Resolved { target_id, .. } = res {
                        let is_def = entries.iter().any(|e| e.id == target_id && e.is_definition);
                        return CppCallResolution::Resolved {
                            target_id,
                            confidence: if is_def {
                                CONFIDENCE_HEADER_DECLARED_DEF
                            } else {
                                CONFIDENCE_HEADER_DECL_ONLY
                            },
                            reason: if is_def {
                                "header-declared-definition-call"
                            } else {
                                "included-header-declaration-call"
                            },
                        };
                    }
                    return res;
                }
            }
        }
    }

    // 4d. 标准库/内建函数不做跨文件盲配。
    if is_cpp_stdlib_or_builtin(&call.callee_name) {
        return CppCallResolution::Unresolved;
    }

    // 4e. 命名空间 / 全仓唯一非 static 自由函数定义兜底。
    for cand in &cands {
        if let Some(entries) = by_qualified.get(cand.as_str()) {
            let visible_defs: Vec<&CppSymEntry> = entries
                .iter()
                .copied()
                .filter(|e| e.is_free_fn() && e.is_definition && (!e.is_static || e.file == file))
                .collect();
            if visible_defs.len() == 1 {
                return CppCallResolution::Resolved {
                    target_id: visible_defs[0].id.clone(),
                    confidence: CONFIDENCE_UNIQUE_PROJECT_FREE,
                    reason: "unique-project-function-call",
                };
            }
            if visible_defs.len() > 1 {
                return CppCallResolution::Ambiguous {
                    count: visible_defs.len(),
                    reason: "multiple-project-function-definitions",
                };
            }
        }
    }

    if let Some(entries) = by_simple_free.get(call.callee_name.as_str()) {
        let visible_defs: Vec<&CppSymEntry> = entries
            .iter()
            .copied()
            .filter(|e| e.is_definition && (!e.is_static || e.file == file))
            .collect();
        return match visible_defs.len() {
            1 => CppCallResolution::Resolved {
                target_id: visible_defs[0].id.clone(),
                confidence: CONFIDENCE_UNIQUE_PROJECT_FREE,
                reason: "unique-project-function-call",
            },
            n if n > 1 => CppCallResolution::Ambiguous {
                count: n,
                reason: "multiple-project-function-definitions",
            },
            _ => CppCallResolution::Unresolved,
        };
    }

    CppCallResolution::Unresolved
}
