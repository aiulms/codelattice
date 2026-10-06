//! Call Site 提取与解析 — tree-sitter extractor + resolver
//!
//! 第五刀 intermediate output，不直接进入 graph emitter。
//! 从 .rs 文件中提取 call_expression 节点，分类为 8 种 CallKind，
//! 并使用 SymbolIndex + ImportBindingTable 进行 callee 解析。
//!
//! 核心策略：
//! - tree-sitter 优先提取 call_expression 节点
//! - 分类：free-function / qualified-path / self-path / super-path /
//!   associated-function / method-call / external-crate / unknown
//! - 解析策略：same-module → import-binding → crate-path → self/super → associated-fn
//! - method-call：blind method name resolution（confidence 0.65）
//! - external-crate：crate name classification only，不解析 crate 内 symbol（confidence 0.60）
//! - caller context 从 Symbol span overlap 推断（最小 enclosing function）
//!
//! 已知限制：
//! - 不做 type inference，method dispatch 无法验证 receiver type（stop-line）
//! - 不索引 external crate API symbol（stop-line）
//! - 不处理 closure / function pointer / macro expansion（stop-line）

use std::collections::HashSet;
use std::path::Path;

use rayon::prelude::*;

use crate::calls_index::*;
// resolve_call_site 仅被 cfg(feature = "tree-sitter-extraction") 的 process_* 调用
#[cfg(feature = "tree-sitter-extraction")]
use crate::calls_resolve::resolve_call_site;
use crate::calls_text_fallback::extract_calls_text_fallback;
use crate::model::*;

/// call site 提取结果
pub struct CallExtractionResult {
    pub calls: Vec<CallSite>,
    pub diagnostics: Vec<CallDiagnostic>,
}

/// 从多个 .rs 文件提取并解析 call site
pub fn extract_and_resolve_calls(
    repo_root: &Path,
    source_ownership: &[SourceOwnership],
    targets: &[TargetModel],
    packages: &[PackageModel],
    module_path_map: &crate::module_path::ModulePathMap,
    symbols: &[Symbol],
    imports: &[ImportUse],
) -> CallExtractionResult {
    let trace_timings = std::env::var_os("CODELATTICE_CALLS_TRACE").is_some();
    let trace_start = std::time::Instant::now();
    let mut symbol_index = build_callee_index(symbols, source_ownership);
    let import_bindings = build_import_binding_table(imports);
    let caller_index = build_caller_index(symbols);
    // 构建 wildcard import 源模块映射：caller source_path → wildcard-imported module paths
    // 用于 crate-wide search 多 match 时的源模块感知消歧
    symbol_index.set_wildcard_modules(build_wildcard_module_map(imports));

    // 构建已知外部 crate 名称集合（来自所有 package 的 [dependencies]）
    let dependency_names: HashSet<String> = packages
        .iter()
        .flat_map(|p| p.dependency_names.iter().cloned())
        .collect();

    let mut all_calls = Vec::new();
    let all_diagnostics = Vec::new();

    // 并行 per-file 提取：CalleeIndex / ImportBindingTable / CallerIndex 均为只读索引
    // （Send+Sync 的纯 HashMap），逐文件提取相互独立，最后统一排序保证输出稳定。
    // 栈尺寸（2026-08-26 调用边修复）：遍历白名单加入 field_expression/
    // reference_expression 等包裹节点透传后，collect_call_expressions 的
    // 递归深度随方法链/CST 深度增长，rayon 全局池默认 2MB 栈会击穿
    // （open-nwe/backend 实测溢出）。与 item.rs 同口径建 16MB 局部池。
    let pool = rayon::ThreadPoolBuilder::new()
        .stack_size(16 * 1024 * 1024)
        .num_threads(std::cmp::min(
            8,
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4),
        ))
        .build()
        .unwrap();
    all_calls.extend(pool.install(|| {
        source_ownership
            .par_iter()
            .filter(|so| so.package.is_some())
            .flat_map(|so| {
                let file_start = if trace_timings {
                    Some(std::time::Instant::now())
                } else {
                    None
                };

                let abs_path = repo_root.join(&so.source_path);
                let source_text = match std::fs::read_to_string(&abs_path) {
                    Ok(content) => content,
                    Err(_) => return Vec::new(),
                };

                let target_name = match &so.target {
                    Some(t) => t.clone(),
                    None => return Vec::new(),
                };
                let target = match targets.iter().find(|t| t.name == target_name) {
                    Some(t) => t,
                    None => return Vec::new(),
                };
                let crate_root_rel = &target.crate_root_file;
                let crate_root_abs = repo_root.join(crate_root_rel);

                let module_path = module_path_map.get(&so.source_path).to_string();

                let calls = extract_calls_from_file(
                    &source_text,
                    &so.source_path,
                    &module_path,
                    &crate_root_abs,
                    repo_root,
                    &symbol_index,
                    &import_bindings,
                    &caller_index,
                    &dependency_names,
                );

                if let Some(file_start) = file_start {
                    let elapsed_ms = file_start.elapsed().as_millis();
                    if elapsed_ms >= 100 {
                        eprintln!(
                            "[calls-trace] file={} calls={} elapsed_ms={}",
                            so.source_path,
                            calls.len(),
                            elapsed_ms
                        );
                    }
                }
                calls
            })
            .collect::<Vec<_>>()
    }));

    if trace_timings {
        eprintln!(
            "[calls-trace] total_files={} total_calls={} elapsed_ms={}",
            source_ownership.len(),
            all_calls.len(),
            trace_start.elapsed().as_millis()
        );
    }

    all_calls.sort_by(|a, b| {
        a.source_path
            .cmp(&b.source_path)
            .then(a.span.line_start.cmp(&b.span.line_start))
            .then(a.callee_name.cmp(&b.callee_name))
    });

    CallExtractionResult {
        calls: all_calls,
        diagnostics: all_diagnostics,
    }
}

/// 增量 delta call 提取：在缓存过期时，仅对 modified/added 文件提取 call site。
///
/// 与 `extract_and_resolve_calls` 的区别：
/// - 不读磁盘文件，由调用方提供 `(relative_path, file_content)` 对
/// - 使用 baseline + delta 合并符号进行 callee 解析
/// - 无 import binding 信息，delta call 的 confidence 会偏低
/// - module_path 简化为 "crate"（不做完整 module path resolution）
pub fn extract_delta_calls(
    delta_symbols: &[Symbol],
    baseline_symbols: &[Symbol],
    files: &[(String, String)],
) -> Vec<CallSite> {
    let all_symbols: Vec<&Symbol> = baseline_symbols
        .iter()
        .chain(delta_symbols.iter())
        .collect();

    let empty_ownership: Vec<SourceOwnership> = Vec::new();
    let callee_index = build_callee_index(
        &all_symbols.iter().map(|s| (*s).clone()).collect::<Vec<_>>(),
        &empty_ownership,
    );

    let import_bindings = ImportBindingTable::empty();

    let caller_index = build_caller_index(delta_symbols);

    let dependency_names: HashSet<String> = HashSet::new();

    let mut all_calls = Vec::new();

    for (source_path, source_text) in files {
        let calls = extract_calls_text_fallback(
            source_text,
            source_path,
            "crate",
            &callee_index,
            &import_bindings,
            &caller_index,
            &dependency_names,
        );

        all_calls.extend(calls);
    }

    all_calls
}

// ============================================================
// tree-sitter 提取
// ============================================================

#[cfg(feature = "tree-sitter-extraction")]
struct LineIndex {
    starts: Vec<usize>,
}

#[cfg(feature = "tree-sitter-extraction")]
impl LineIndex {
    fn new(source_text: &str) -> Self {
        let mut starts = vec![0];
        for (idx, byte) in source_text.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(idx + 1);
            }
        }
        Self { starts }
    }

    fn line_for_byte(&self, byte_offset: usize) -> u32 {
        self.starts.partition_point(|start| *start <= byte_offset) as u32
    }

    /// 返回某行（1-indexed）的起始字节偏移。用于把 CallerIndex 的 fn line_start
    /// 转成 byte offset，供 scan_variable_type_annotation 精确定位 func_scope。
    fn byte_for_line(&self, line_1indexed: u32) -> Option<usize> {
        if line_1indexed == 0 {
            return Some(0);
        }
        self.starts.get((line_1indexed - 1) as usize).copied()
    }
}

fn extract_calls_from_file(
    source_text: &str,
    source_path: &str,
    module_path: &str,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
    caller_index: &CallerIndex,
    dependency_names: &HashSet<String>,
) -> Vec<CallSite> {
    #[cfg(feature = "tree-sitter-extraction")]
    {
        if let Some(calls) = extract_calls_tree_sitter(
            source_text,
            source_path,
            module_path,
            crate_root_abs,
            repo_root,
            symbol_index,
            import_bindings,
            caller_index,
            dependency_names,
        ) {
            return calls;
        }
    }

    extract_calls_text_fallback(
        source_text,
        source_path,
        module_path,
        symbol_index,
        import_bindings,
        caller_index,
        dependency_names,
    )
}

/// 已知 stdlib enum variant constructor 解析结果
struct KnownEnumVariant {
    symbol_id: String,
    enum_path: String,
}

/// 将已知 stdlib enum variant constructor 名称解析到对应 enum variant symbol ID
///
/// 当前支持：
/// - Some/None → std::option::Option::{Some,None}
/// - Ok/Err → std::result::Result::{Ok,Err}
///
/// 返回 None 表示不是已知 enum constructor（调用方应走正常 CallSite 创建路径）
fn resolve_known_enum_constructor(name: &str) -> Option<KnownEnumVariant> {
    match name {
        "Some" => Some(KnownEnumVariant {
            symbol_id: "std::option::Option::Some".to_string(),
            enum_path: "std::option::Option::Some".to_string(),
        }),
        "None" => Some(KnownEnumVariant {
            symbol_id: "std::option::Option::None".to_string(),
            enum_path: "std::option::Option::None".to_string(),
        }),
        "Ok" => Some(KnownEnumVariant {
            symbol_id: "std::result::Result::Ok".to_string(),
            enum_path: "std::result::Result::Ok".to_string(),
        }),
        "Err" => Some(KnownEnumVariant {
            symbol_id: "std::result::Result::Err".to_string(),
            enum_path: "std::result::Result::Err".to_string(),
        }),
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-extraction")]
fn extract_calls_tree_sitter(
    source_text: &str,
    source_path: &str,
    module_path: &str,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
    caller_index: &CallerIndex,
    dependency_names: &HashSet<String>,
) -> Option<Vec<CallSite>> {
    let mut parser = tree_sitter::Parser::new();
    let language = tree_sitter_rust::LANGUAGE;
    parser.set_language(&language.into()).ok()?;

    let trace_timings = std::env::var_os("CODELATTICE_CALLS_TRACE").is_some();
    let parse_start = if trace_timings {
        Some(std::time::Instant::now())
    } else {
        None
    };
    let tree = parser.parse(source_text, None)?;
    let parse_ms = parse_start
        .map(|start| start.elapsed().as_millis())
        .unwrap_or(0);
    let root = tree.root_node();
    let source_bytes = source_text.as_bytes();
    let line_index = LineIndex::new(source_text);

    let mut calls = Vec::new();
    let collect_start = if trace_timings {
        Some(std::time::Instant::now())
    } else {
        None
    };
    collect_call_expressions(
        &root,
        source_bytes,
        source_path,
        module_path,
        crate_root_abs,
        repo_root,
        symbol_index,
        import_bindings,
        caller_index,
        dependency_names,
        &line_index,
        &mut calls,
    );
    if let Some(collect_start) = collect_start {
        let collect_ms = collect_start.elapsed().as_millis();
        if parse_ms + collect_ms >= 100 {
            eprintln!(
                "[calls-trace] tree_sitter file={} calls={} parse_ms={} collect_ms={}",
                source_path,
                calls.len(),
                parse_ms,
                collect_ms
            );
        }
    }

    Some(calls)
}

#[cfg(feature = "tree-sitter-extraction")]
fn collect_call_expressions<'a>(
    node: &tree_sitter::Node<'a>,
    source_bytes: &[u8],
    source_path: &str,
    module_path: &str,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
    caller_index: &CallerIndex,
    dependency_names: &HashSet<String>,
    line_index: &LineIndex,
    calls: &mut Vec<CallSite>,
) {
    if node.kind() == "call_expression" {
        if let Some(call_site) = process_call_expression(
            node,
            source_bytes,
            source_path,
            module_path,
            crate_root_abs,
            repo_root,
            symbol_index,
            import_bindings,
            caller_index,
            dependency_names,
            line_index,
        ) {
            calls.push(call_site);
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            let inner_kind = child.kind();
            // 包裹节点透传（2026-08-26 调用边修复）：`&fn(..).method()`、
            // `(fn(..)).await`、闭包体内调用等形态下，内层 call_expression
            // 外面套着 reference_expression / parenthesized_expression /
            // await_expression / closure_expression。只下钻三种直接子节点
            // 会把这些内层调用点整个丢掉（stock-core main.rs:43 实测）。
            if inner_kind == "call_expression"
                || inner_kind == "method_call_expression"
                || inner_kind == "arguments"
                || inner_kind == "reference_expression"
                || inner_kind == "parenthesized_expression"
                || inner_kind == "await_expression"
                || inner_kind == "closure_expression"
                || inner_kind == "try_expression"
                || inner_kind == "field_expression"
            {
                collect_call_expressions(
                    &child,
                    source_bytes,
                    source_path,
                    module_path,
                    crate_root_abs,
                    repo_root,
                    symbol_index,
                    import_bindings,
                    caller_index,
                    dependency_names,
                    line_index,
                    calls,
                );
            }
        }
        return;
    }

    if node.kind() == "method_call_expression" {
        if let Some(call_site) = process_method_call_expression(
            node,
            source_bytes,
            source_path,
            module_path,
            caller_index,
            crate_root_abs,
            repo_root,
            symbol_index,
            import_bindings,
            line_index,
        ) {
            calls.push(call_site);
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            let inner_kind = child.kind();
            // 包裹节点透传（2026-08-26 调用边修复）：`&fn(..).method()`、
            // `(fn(..)).await`、闭包体内调用等形态下，内层 call_expression
            // 外面套着 reference_expression / parenthesized_expression /
            // await_expression / closure_expression。只下钻三种直接子节点
            // 会把这些内层调用点整个丢掉（stock-core main.rs:43 实测）。
            if inner_kind == "call_expression"
                || inner_kind == "method_call_expression"
                || inner_kind == "arguments"
                || inner_kind == "reference_expression"
                || inner_kind == "parenthesized_expression"
                || inner_kind == "await_expression"
                || inner_kind == "closure_expression"
                || inner_kind == "try_expression"
                || inner_kind == "field_expression"
            {
                collect_call_expressions(
                    &child,
                    source_bytes,
                    source_path,
                    module_path,
                    crate_root_abs,
                    repo_root,
                    symbol_index,
                    import_bindings,
                    caller_index,
                    dependency_names,
                    line_index,
                    calls,
                );
            }
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_call_expressions(
            &child,
            source_bytes,
            source_path,
            module_path,
            crate_root_abs,
            repo_root,
            symbol_index,
            import_bindings,
            caller_index,
            dependency_names,
            line_index,
            calls,
        );
    }
}

#[cfg(feature = "tree-sitter-extraction")]
fn process_call_expression(
    node: &tree_sitter::Node,
    source_bytes: &[u8],
    source_path: &str,
    module_path: &str,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
    caller_index: &CallerIndex,
    dependency_names: &HashSet<String>,
    line_index: &LineIndex,
) -> Option<CallSite> {
    let line_start = line_index.line_for_byte(node.start_byte());
    let line_end = line_index.line_for_byte(node.end_byte());
    let raw_text = node.utf8_text(source_bytes).unwrap_or("").to_string();

    let mut cursor = node.walk();
    let children: Vec<tree_sitter::Node> = node.children(&mut cursor).collect();

    let func_node = children.iter().find(|c| {
        let k = c.kind();
        k == "identifier"
            || k == "scoped_identifier"
            || k == "field_expression"
            || k == "generic_function"
            || k == "parenthesized_expression"
    })?;

    let func_node = if func_node.kind() == "generic_function" {
        let mut gc = func_node.walk();
        let children: Vec<tree_sitter::Node> = func_node.children(&mut gc).collect();
        children
            .into_iter()
            .find(|c| c.kind() == "identifier" || c.kind() == "scoped_identifier")?
    } else {
        *func_node
    };

    let (callee_path, callee_name, call_kind, known_crate) =
        classify_callee(&func_node, source_bytes, module_path, dependency_names);

    // Rust enum variant constructor 解析：Some/Ok/Err → 已知 stdlib enum variant
    // tree-sitter 把 Some(x) 解析为 call_expression，但 Rust 语义中这些是 enum variant constructors
    // 已知 stdlib enum variants 可以解析到对应 enum 类型的 variant symbol ID
    if let Some(resolved) = resolve_known_enum_constructor(&callee_name) {
        let caller_info = caller_index.find_enclosing(source_path, line_start);
        return Some(CallSite {
            id: format!("{}::call::{}::{}", source_path, line_start, callee_name),
            caller_symbol_id: caller_info.map(|c| c.id.clone()),
            caller_name: caller_info.map(|c| c.name.clone()),
            source_path: source_path.to_string(),
            module_path: Some(module_path.to_string()),
            span: CallSpan {
                line_start,
                line_end,
                byte_start: node.start_byte(),
                byte_end: node.end_byte(),
            },
            raw_text,
            known_crate: Some("std".to_string()),
            callee_path: resolved.enum_path.clone(),
            callee_name: callee_name.clone(),
            call_kind: "enum-constructor".to_string(),
            resolved_symbol_id: Some(resolved.symbol_id.clone()),
            resolved_symbol_kind: Some("enum-variant".to_string()),
            confidence: 0.80,
            reason: CallResolutionReason::CallKnownEnumConstructor
                .as_str()
                .to_string(),
            diagnostics: vec![],
        });
    }

    let caller_info = caller_index.find_enclosing(source_path, line_start);

    let mut call_site = CallSite {
        id: format!("{}::call::{}::{}", source_path, line_start, callee_name),
        caller_symbol_id: caller_info.map(|c| c.id.clone()),
        caller_name: caller_info.map(|c| c.name.clone()),
        source_path: source_path.to_string(),
        module_path: Some(module_path.to_string()),
        span: CallSpan {
            line_start,
            line_end,
            byte_start: node.start_byte(),
            byte_end: node.end_byte(),
        },
        raw_text,
        known_crate,
        callee_path: callee_path.clone(),
        callee_name: callee_name.clone(),
        call_kind: call_kind.as_str().to_string(),
        resolved_symbol_id: None,
        resolved_symbol_kind: None,
        confidence: 0.0,
        reason: String::new(),
        diagnostics: vec![],
    };

    let source_text = std::str::from_utf8(source_bytes).unwrap_or("");

    // 算 enclosing fn 的字节起点：用 CallerIndex 精确定位 func_scope，
    // 替代 scan_variable_type_annotation 内部的 rfind("fn ") 启发式
    // （后者会被注释/字符串里的 "fn " 干扰，导致漏解）。
    let enclosing = caller_index.find_enclosing(source_path, line_start);
    let func_start_hint = enclosing.and_then(|ci| line_index.byte_for_line(ci.line_start));
    // 算 enclosing fn 的 impl_target（用于 self 方法解析，B）：
    // 从 enclosing fn 的 symbol id 查 CalleeIndex 拿 impl_details。
    let enclosing_impl_target = enclosing.and_then(|ci| {
        symbol_index
            .lookup_by_id(&ci.id)
            .and_then(|m| m.impl_details.as_ref())
            .map(|d| d.impl_target.as_str())
    });

    resolve_call_site(
        &mut call_site,
        crate_root_abs,
        repo_root,
        symbol_index,
        import_bindings,
        source_text,
        func_start_hint,
        enclosing_impl_target,
    );

    Some(call_site)
}

#[cfg(feature = "tree-sitter-extraction")]
fn process_method_call_expression(
    node: &tree_sitter::Node,
    source_bytes: &[u8],
    source_path: &str,
    module_path: &str,
    caller_index: &CallerIndex,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
    line_index: &LineIndex,
) -> Option<CallSite> {
    let line_start = line_index.line_for_byte(node.start_byte());
    let line_end = line_index.line_for_byte(node.end_byte());
    let raw_text = node.utf8_text(source_bytes).unwrap_or("").to_string();

    let mut cursor = node.walk();
    let children: Vec<tree_sitter::Node> = node.children(&mut cursor).collect();

    let method_name_node = children.iter().find(|c| c.kind() == "identifier")?;
    let method_name = method_name_node
        .utf8_text(source_bytes)
        .unwrap_or("")
        .to_string();

    let caller_info = caller_index.find_enclosing(source_path, line_start);

    let source_text = std::str::from_utf8(source_bytes).unwrap_or("");

    let mut call_site = CallSite {
        id: format!("{}::call::{}::{}", source_path, line_start, method_name),
        caller_symbol_id: caller_info.map(|c| c.id.clone()),
        caller_name: caller_info.map(|c| c.name.clone()),
        source_path: source_path.to_string(),
        module_path: Some(module_path.to_string()),
        span: CallSpan {
            line_start,
            line_end,
            byte_start: node.start_byte(),
            byte_end: node.end_byte(),
        },
        raw_text,
        known_crate: None,
        callee_path: method_name.clone(),
        callee_name: method_name,
        call_kind: CallKind::MethodCall.as_str().to_string(),
        resolved_symbol_id: None,
        resolved_symbol_kind: None,
        confidence: 0.0,
        reason: String::new(),
        diagnostics: vec![],
    };

    // 算 enclosing fn 的字节起点 + impl_target（同 process_call_expression）。
    let enclosing = caller_index.find_enclosing(source_path, line_start);
    let func_start_hint = enclosing.and_then(|ci| line_index.byte_for_line(ci.line_start));
    let enclosing_impl_target = enclosing.and_then(|ci| {
        symbol_index
            .lookup_by_id(&ci.id)
            .and_then(|m| m.impl_details.as_ref())
            .map(|d| d.impl_target.as_str())
    });

    resolve_call_site(
        &mut call_site,
        crate_root_abs,
        repo_root,
        symbol_index,
        import_bindings,
        source_text,
        func_start_hint,
        enclosing_impl_target,
    );

    Some(call_site)
}

#[cfg(feature = "tree-sitter-extraction")]
fn classify_callee(
    func_node: &tree_sitter::Node,
    source_bytes: &[u8],
    _module_path: &str,
    dependency_names: &HashSet<String>,
) -> (String, String, CallKind, Option<String>) {
    match func_node.kind() {
        "identifier" => {
            let name = func_node.utf8_text(source_bytes).unwrap_or("").to_string();
            (name.clone(), name, CallKind::FreeFunction, None)
        }
        "scoped_identifier" => {
            let path_text = func_node.utf8_text(source_bytes).unwrap_or("").to_string();
            let segments: Vec<&str> = path_text.split("::").collect();
            let name = segments.last().unwrap_or(&"").to_string();

            if segments.len() >= 2 {
                let first = segments[0];
                let second_last = segments[segments.len() - 2];

                // external crate 检测：第一个 segment 是已知 dependency name
                // 必须在 AssociatedFunction 检测之前，否则 std::vec::Vec::new() 会因 Vec 大写被误判为 AssociatedFunction
                // std / core / alloc 是隐式依赖（不在 Cargo.toml [dependencies] 中），已在 manifest.rs 硬编码补充
                if dependency_names.contains(first) {
                    return (
                        path_text.clone(),
                        name,
                        CallKind::ExternalCrate,
                        Some(first.to_string()),
                    );
                }

                if first == "crate" {
                    // crate:: 路径需区分 QualifiedPath（自由函数）和 AssociatedFunction（类型方法）
                    // 如 crate::module::Type::method() 应有 >=4 段且倒数第二段首字母大写
                    if segments.len() >= 4
                        && second_last
                            .chars()
                            .next()
                            .map(|c| c.is_uppercase())
                            .unwrap_or(false)
                    {
                        // Enum::Variant 模式：最后一段也大写时是 enum variant constructor
                        // 如 crate::module::CangjieParseError::ParseFailed()
                        let is_enum_variant = name
                            .chars()
                            .next()
                            .map(|c| c.is_uppercase())
                            .unwrap_or(false);
                        if is_enum_variant {
                            (path_text.clone(), name, CallKind::FreeFunction, None)
                        } else {
                            (path_text.clone(), name, CallKind::AssociatedFunction, None)
                        }
                    } else {
                        (path_text.clone(), name, CallKind::QualifiedPath, None)
                    }
                } else if first == "self" {
                    (path_text.clone(), name, CallKind::SelfPath, None)
                } else if first == "super" {
                    (path_text.clone(), name, CallKind::SuperPath, None)
                } else if second_last
                    .chars()
                    .next()
                    .map(|c| c.is_uppercase())
                    .unwrap_or(false)
                    && segments.len() >= 3
                {
                    // >=3 段路径中区分 Type::method()（AssociatedFunction）和 Enum::Variant()（FreeFunction）
                    let is_enum_variant = name
                        .chars()
                        .next()
                        .map(|c| c.is_uppercase())
                        .unwrap_or(false);
                    if is_enum_variant {
                        (path_text.clone(), name, CallKind::FreeFunction, None)
                    } else {
                        (path_text.clone(), name, CallKind::AssociatedFunction, None)
                    }
                } else if first
                    .chars()
                    .next()
                    .map(|c| c.is_uppercase())
                    .unwrap_or(false)
                    && segments.len() == 2
                {
                    // 2 段路径中区分 Type::method() 和 Enum::Variant()
                    // Rust 命名约定：associated function 是 snake_case，enum variant 是 PascalCase
                    let is_enum_variant = name
                        .chars()
                        .next()
                        .map(|c| c.is_uppercase())
                        .unwrap_or(false);
                    if is_enum_variant {
                        (path_text.clone(), name, CallKind::FreeFunction, None)
                    } else {
                        (path_text.clone(), name, CallKind::AssociatedFunction, None)
                    }
                } else {
                    (path_text.clone(), name, CallKind::QualifiedPath, None)
                }
            } else {
                (path_text.clone(), name, CallKind::Unknown, None)
            }
        }
        "field_expression" => {
            let text = func_node.utf8_text(source_bytes).unwrap_or("").to_string();
            let name = text.split('.').last().unwrap_or("").to_string();
            (text, name, CallKind::MethodCall, None)
        }
        _ => {
            let text = func_node.utf8_text(source_bytes).unwrap_or("").to_string();
            (text.clone(), text, CallKind::Unknown, None)
        }
    }
}
