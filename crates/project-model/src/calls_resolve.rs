//! Call site 解析子系统 — resolution dispatcher + 6 个 strategy
//!
//! calls.rs 第四刀拆分（2026-10-06）：resolution 子系统整体迁出，行为等价纯移动。
//! 职责：
//! - `resolve_call_site`：按 call_kind 分发的 resolution dispatcher
//! - 6 个 strategy：free-function / qualified-path / self-path /
//!   super-path / associated-function / type-module 查找
//! stop-line：不做 type inference / trait solving；method dispatch 仅
//! blind method-name 匹配与显式 receiver-type 注解启发式（继承 calls.rs 策略）。

use std::path::Path;

use crate::calls_index::*;
use crate::model::*;
use crate::root_resolution::{self, ModuleResolveResult};
use crate::stdlib_index;
use crate::stdlib_tables::*;

// ============================================================
// 解析逻辑
// ============================================================

pub(crate) fn resolve_call_site(
    call: &mut CallSite,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
    source_text: &str,
    func_start_hint: Option<usize>,
    enclosing_impl_target: Option<&str>,
) {
    match call.call_kind.as_str() {
        "free-function" => resolve_free_function(call, symbol_index, import_bindings),
        "qualified-path" => resolve_qualified_path(call, crate_root_abs, repo_root, symbol_index),
        "self-path" => resolve_self_path(call, crate_root_abs, repo_root, symbol_index),
        "super-path" => resolve_super_path(call, crate_root_abs, repo_root, symbol_index),
        "associated-function" => resolve_associated_function(call, symbol_index, import_bindings),
        "method-call" => {
            // blind method name resolution：查找 crate 内所有同名 method symbol
            // 不验证 receiver type（type inference stop-line），唯一匹配时才解析
            // confidence 0.65：低于所有现有 resolution path，因为 receiver type 未验证
            let methods = symbol_index.lookup_method_by_name(&call.callee_name);
            match methods.as_slice() {
                [single] => {
                    call.resolved_symbol_id = Some(single.id.clone());
                    call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                    call.confidence = 0.65;
                    call.reason = CallResolutionReason::CallMethodNameResolved
                        .as_str()
                        .to_string();
                }
                [] => {
                    // Phase 2: receiver-type-aware resolution（优先于 stdlib trait fallback）
                    // 当 receiver type 可静态确定时，用更高 confidence (0.65)，
                    // 优于仅按 method name 匹配 trait 的 fallback (0.55)。
                    // 从 raw_text 提取 receiver variable name（e.g., "x.push(1)" → "x"）
                    // 扫描 same-function let 绑定/参数类型注解，查 STDLIB_TYPE_METHODS 表
                    if is_known_receiver_type_method(&call.callee_name) {
                        if let Some(dot_pos) = call.raw_text.find('.') {
                            let receiver = &call.raw_text[..dot_pos];
                            // 只处理简单 identifier receiver（不是 literal 或 path）
                            if receiver.chars().all(|c| c.is_alphanumeric() || c == '_') {
                                if let Some(base_type) = scan_variable_type_annotation(
                                    source_text,
                                    call.span.byte_start,
                                    receiver,
                                    func_start_hint,
                                ) {
                                    if let Some(resolved_path) =
                                        lookup_receiver_type_method(&base_type, &call.callee_name)
                                    {
                                        call.resolved_symbol_id = Some(resolved_path);
                                        call.confidence = 0.65;
                                        call.reason =
                                            CallResolutionReason::CallReceiverTypeMethodResolved
                                                .as_str()
                                                .to_string();
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    // Phase 1 extended: stdlib trait method fallback
                    // receiver type 无法静态确定时，按 method name 匹配唯一定义的 stdlib trait
                    // e.g., to_string() → std::string::ToString::to_string
                    // confidence 0.55：低于 receiver-type (0.65)，因为 receiver type 未验证
                    if let Some(trait_path) = lookup_stdlib_trait_method(&call.callee_name) {
                        call.resolved_symbol_id = Some(trait_path.to_string());
                        call.confidence = 0.55;
                        call.reason = CallResolutionReason::CallStdlibTraitMethodResolved
                            .as_str()
                            .to_string();
                        return;
                    }
                    call.reason = CallResolutionReason::CallTargetUnresolved
                        .as_str()
                        .to_string();
                }
                _multiple => {
                    // Phase 2d (B): self 方法解析。
                    // 当 receiver 是 self（self.foo() / &self.foo() / &mut self.foo()）
                    // 且已知 enclosing fn 的 impl_target 时，在多个同名 method 里
                    // 按 impl_target 过滤，若唯一匹配则解析。
                    // 这是静态可解的（impl 块上下文），不需 type inference。
                    if let Some(dot_pos) = call.raw_text.find('.') {
                        let receiver = call.raw_text[..dot_pos]
                            .trim_start_matches('&')
                            .trim_start_matches("mut ")
                            .trim();
                        if receiver == "self" {
                            if let Some(impl_target) = enclosing_impl_target {
                                let candidates: Vec<_> = methods
                                    .iter()
                                    .filter(|m| {
                                        m.impl_details
                                            .as_ref()
                                            .map(|d| d.impl_target == impl_target)
                                            .unwrap_or(false)
                                    })
                                    .collect();
                                if candidates.len() == 1 {
                                    let single = candidates[0];
                                    call.resolved_symbol_id = Some(single.id.clone());
                                    call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                                    call.confidence = 0.70;
                                    call.reason = CallResolutionReason::CallSelfMethodResolved
                                        .as_str()
                                        .to_string();
                                    return;
                                }
                            }
                        }
                    }
                    // Phase 2c: 多个 crate 内同名 method 时也尝试 stdlib trait fallback。
                    // 常见 method（clone/len/push/to_string 等）在 crate 内有多个 impl，
                    // 但 method name 对应 known-unique stdlib trait 时仍可安全解析。
                    // 不验证 receiver type，confidence 0.55 保持。
                    if let Some(trait_path) = lookup_stdlib_trait_method(&call.callee_name) {
                        call.resolved_symbol_id = Some(trait_path.to_string());
                        call.confidence = 0.55;
                        call.reason = CallResolutionReason::CallStdlibTraitMethodResolved
                            .as_str()
                            .to_string();
                        return;
                    }
                    // Phase 2c: receiver type scan（与 [] 分支对称），
                    // 从 raw_text 提取 receiver variable name，扫描类型注解查 STDLIB_TYPE_METHODS 表
                    if is_known_receiver_type_method(&call.callee_name) {
                        if let Some(dot_pos) = call.raw_text.find('.') {
                            let receiver = &call.raw_text[..dot_pos];
                            if receiver.chars().all(|c| c.is_alphanumeric() || c == '_') {
                                if let Some(base_type) = scan_variable_type_annotation(
                                    source_text,
                                    call.span.byte_start,
                                    receiver,
                                    func_start_hint,
                                ) {
                                    if let Some(resolved_path) =
                                        lookup_receiver_type_method(&base_type, &call.callee_name)
                                    {
                                        call.resolved_symbol_id = Some(resolved_path);
                                        call.confidence = 0.65;
                                        call.reason =
                                            CallResolutionReason::CallReceiverTypeMethodResolved
                                                .as_str()
                                                .to_string();
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    call.reason = CallResolutionReason::CallTargetAmbiguous
                        .as_str()
                        .to_string();
                }
            }
        }
        "external-crate" => {
            // Phase 1: direct path resolution for std/core/alloc
            // 代码已通过 rustc 编译 → 路径正确（compiler implied guarantee）
            // 不验证 symbol 存在性，直接构造 resolved_symbol_id
            // confidence 0.80：高于 classified(0.60)，低于 same-module(0.90) / import(0.85)
            if let Some(ref krate) = call.known_crate {
                if krate == "std" || krate == "core" || krate == "alloc" {
                    let clean_path = strip_generics(&call.callee_path);
                    // Phase 2: 查 stdlib symbol index，命中则升级 confidence 0.80→0.85
                    let confidence = if stdlib_index::is_known_stdlib_symbol(&clean_path) {
                        0.85
                    } else {
                        0.80
                    };
                    call.resolved_symbol_id = Some(clean_path);
                    call.confidence = confidence;
                    call.reason = CallResolutionReason::CallExternalCratePathResolved
                        .as_str()
                        .to_string();
                    return;
                }
            }
            // third-party crate：只分类 crate name，不解析 crate 内 symbol
            // confidence 0.60：crate name known (from [dependencies] 或隐式 std/core/alloc)，
            // 但 crate 内 symbol 未索引，低于 method-name-resolved (0.65)
            call.confidence = 0.60;
            call.reason = CallResolutionReason::CallExternalCrateClassified
                .as_str()
                .to_string();
        }
        _ => {
            if call.reason.is_empty() {
                call.reason = CallResolutionReason::CallTargetUnresolved
                    .as_str()
                    .to_string();
            }
        }
    }
}

/// 解析 free function：same-module → import binding
pub(crate) fn resolve_free_function(
    call: &mut CallSite,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
) {
    let module_path = call.module_path.as_deref().unwrap_or("crate");

    // 1. same-module lookup
    let same_module = symbol_index.lookup(module_path, &call.callee_name);
    match same_module {
        [single] => {
            call.resolved_symbol_id = Some(single.id.clone());
            call.resolved_symbol_kind = Some(single.symbol_kind.clone());
            call.confidence = 0.90;
            call.reason = CallResolutionReason::CallSameModuleResolved
                .as_str()
                .to_string();
            return;
        }
        multiple if !multiple.is_empty() => {
            // Slice A1：同模块多候选时同文件优先 —— 恰好一个同文件 function 候选则解析。
            // kind 限定 function（防 tuple-struct 构造函数误判）；0/≥2 个同文件候选仍走原 ambiguous。
            // confidence 0.85：低于 same-module exact(0.90)，高于 same-crate(0.80)。
            let same_file: Vec<_> = multiple
                .iter()
                .filter(|m| m.symbol_kind == "function" && m.source_path == call.source_path)
                .collect();
            if let [single] = same_file.as_slice() {
                call.resolved_symbol_id = Some(single.id.clone());
                call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                call.confidence = 0.85;
                call.reason = CallResolutionReason::CallSameFilePreferredResolved
                    .as_str()
                    .to_string();
                return;
            }
            call.reason = CallResolutionReason::CallTargetAmbiguous
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-target-ambiguous".to_string(),
                severity: "warning".to_string(),
                message: format!(
                    "multiple symbols match {}::{}",
                    module_path, call.callee_name
                ),
                target_name: Some(call.callee_name.clone()),
            });
            return;
        }
        _ => {}
    }

    // 2. import binding lookup
    let bindings = import_bindings.lookup(module_path, &call.callee_name);
    match bindings {
        [single] => {
            if let Some(ref sym_id) = single.resolved_symbol_id {
                call.resolved_symbol_id = Some(sym_id.clone());
                call.resolved_symbol_kind = single.resolved_symbol_kind.clone();
                call.confidence = 0.85;
                call.reason = CallResolutionReason::CallImportResolved
                    .as_str()
                    .to_string();
            } else {
                call.reason = CallResolutionReason::CallTargetUnresolved
                    .as_str()
                    .to_string();
                call.diagnostics.push(CallDiagnostic {
                    code: "call-target-unresolved".to_string(),
                    severity: "warning".to_string(),
                    message: format!("import {} 未解析到 symbol", call.callee_name),
                    target_name: Some(call.callee_name.clone()),
                });
            }
            return;
        }
        multiple if !multiple.is_empty() => {
            let resolved: Vec<_> = multiple
                .iter()
                .filter(|b| b.resolved_symbol_id.is_some())
                .collect();
            if resolved.len() == 1 {
                if let Some(ref sym_id) = resolved[0].resolved_symbol_id {
                    call.resolved_symbol_id = Some(sym_id.clone());
                    call.resolved_symbol_kind = resolved[0].resolved_symbol_kind.clone();
                    call.confidence = 0.85;
                    call.reason = CallResolutionReason::CallImportResolved
                        .as_str()
                        .to_string();
                }
                return;
            }
            if resolved.len() > 1 {
                // 多个 binding 全部解析到同一 symbol 时，不是歧义
                // 例：两个函数各自 import 同一符号，两者解析到相同 target
                let first_id = resolved[0].resolved_symbol_id.as_ref();
                let all_same = resolved
                    .iter()
                    .all(|b| b.resolved_symbol_id.as_ref() == first_id);
                if all_same && first_id.is_some() {
                    call.resolved_symbol_id = first_id.cloned();
                    call.resolved_symbol_kind = resolved[0].resolved_symbol_kind.clone();
                    call.confidence = 0.85;
                    call.reason = CallResolutionReason::CallImportResolved
                        .as_str()
                        .to_string();
                    return;
                }
            }
            // 多于 1 个不同 target，或无 resolved binding → 歧义
            call.reason = CallResolutionReason::CallTargetAmbiguous
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-target-ambiguous".to_string(),
                severity: "warning".to_string(),
                message: format!("multiple import bindings for {}", call.callee_name),
                target_name: Some(call.callee_name.clone()),
            });
            return;
        }
        _ => {}
    }

    // 2.5. 跨文件 same-crate function 搜索
    // 当 same-module 和 import binding 都失败时，在 caller 所在 crate 的其他文件中查找
    // 仅当 crate 内唯一匹配时解析（no-edge 策略：多个 match 时不解析）
    let same_crate = symbol_index.lookup_crate_wide_function(&call.source_path, &call.callee_name);
    match same_crate.as_slice() {
        [single] => {
            call.resolved_symbol_id = Some(single.id.clone());
            call.resolved_symbol_kind = Some(single.symbol_kind.clone());
            call.confidence = 0.80;
            call.reason = CallResolutionReason::CallSameCrateResolved
                .as_str()
                .to_string();
            return;
        }
        // 2.5b. wildcard import 源模块感知消歧
        // 多个 match 时，利用 caller 的 wildcard import 信息消歧：
        // 若仅一个 match 来自 wildcard-imported 模块，则解析该 match
        multiple if !multiple.is_empty() => {
            if let Some(wildcard_imported) = symbol_index.wildcard_modules_for(&call.source_path) {
                let preferred: Vec<_> = multiple
                    .iter()
                    .filter(|m| wildcard_imported.contains(&m.module_path))
                    .collect();
                if preferred.len() == 1 {
                    let single = preferred[0];
                    call.resolved_symbol_id = Some(single.id.clone());
                    call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                    call.confidence = 0.80;
                    call.reason = CallResolutionReason::CallSameCrateResolved
                        .as_str()
                        .to_string();
                    return;
                }
            }
        }
        _ => {}
    }

    // 3. same-file unique-name fallback
    // heuristic 只在 same-module 和 import-binding 都失败后触发
    // 查找同 source file 内唯一同名 Function symbol（限制 symbol_kind == "function"）
    // 不触发于 method-call / associated-function / qualified-path 等 call form
    let same_file_functions =
        symbol_index.lookup_by_source_file(&call.source_path, &call.callee_name, "function");
    match same_file_functions.as_slice() {
        [single] => {
            call.resolved_symbol_id = Some(single.id.clone());
            call.resolved_symbol_kind = Some(single.symbol_kind.clone());
            call.confidence = 0.70;
            call.reason = CallResolutionReason::CallSameFileUniqueName
                .as_str()
                .to_string();
            return;
        }
        multiple if !multiple.is_empty() => {
            // 同文件内多个同名 Function — ambiguous，不产 fake target（no-edge 策略）
            call.reason = CallResolutionReason::CallTargetAmbiguous
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-same-file-ambiguous".to_string(),
                severity: "warning".to_string(),
                message: format!(
                    "多个同名函数 {} 在 {} 中，无法唯一匹配",
                    call.callee_name, call.source_path
                ),
                target_name: Some(call.callee_name.clone()),
            });
            return;
        }
        _ => {
            // 0 matches — 落入 unresolved
        }
    }

    // 4. unresolved（原 step 3）
    call.reason = CallResolutionReason::CallTargetUnresolved
        .as_str()
        .to_string();
    call.diagnostics.push(CallDiagnostic {
        code: "call-target-unresolved".to_string(),
        severity: "info".to_string(),
        message: format!(
            "free function {} 未在当前 module 或 import 中找到",
            call.callee_name
        ),
        target_name: Some(call.callee_name.clone()),
    });
}

/// 解析 crate:: qualified path
pub(crate) fn resolve_qualified_path(
    call: &mut CallSite,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
) {
    let path = &call.callee_path;

    let (prefix, name) = split_last_segment(path);

    if prefix == "crate" {
        let matches = symbol_index.lookup("crate", &name);
        if let [single] = matches {
            call.resolved_symbol_id = Some(single.id.clone());
            call.resolved_symbol_kind = Some(single.symbol_kind.clone());
            call.confidence = 0.90;
            call.reason = CallResolutionReason::CallCratePathResolved
                .as_str()
                .to_string();
            return;
        }
    }

    let segments = root_resolution::parse_crate_path(&prefix);

    // Bare module name fallback：Rust 中 module::func() 是 crate-relative
    // parse_crate_path 仅处理 crate:: 前缀，bare name 返回空 segments
    // 此 fallback 在 segments 为空且 prefix 非空时触发，尝试 crate::{prefix} 查找
    if segments.is_empty() && !prefix.is_empty() {
        let target_mp = format!("crate::{}", prefix);
        let matches = symbol_index.lookup(&target_mp, &name);
        match matches {
            [single] => {
                call.resolved_symbol_id = Some(single.id.clone());
                call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                call.confidence = 0.85;
                call.reason = CallResolutionReason::CallModulePathResolved
                    .as_str()
                    .to_string();
                return;
            }
            _ => {
                // 未找到唯一匹配，fall through 到现有 file-based resolution
            }
        }
    }

    let result = root_resolution::resolve_module_chain(repo_root, crate_root_abs, &segments);

    match result {
        ModuleResolveResult::Resolved { .. } => {
            let target_mp = if segments.is_empty() {
                "crate".to_string()
            } else {
                format!("crate::{}", segments.join("::"))
            };

            let matches = symbol_index.lookup(&target_mp, &name);
            match matches {
                [single] => {
                    call.resolved_symbol_id = Some(single.id.clone());
                    call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                    call.confidence = 0.90;
                    call.reason = CallResolutionReason::CallCratePathResolved
                        .as_str()
                        .to_string();
                }
                [] => {
                    call.reason = CallResolutionReason::CallTargetUnresolved
                        .as_str()
                        .to_string();
                    call.diagnostics.push(CallDiagnostic {
                        code: "call-target-unresolved".to_string(),
                        severity: "warning".to_string(),
                        message: format!("symbol {} not found in {}", name, target_mp),
                        target_name: Some(name),
                    });
                }
                _ => {
                    call.reason = CallResolutionReason::CallTargetAmbiguous
                        .as_str()
                        .to_string();
                    call.diagnostics.push(CallDiagnostic {
                        code: "call-target-ambiguous".to_string(),
                        severity: "warning".to_string(),
                        message: format!("multiple symbols match {}::{}", target_mp, name),
                        target_name: Some(name),
                    });
                }
            }
        }
        _ => {
            // 模块链解析失败，但尝试直接在 CalleeIndex 中查找
            // CalleeIndex 从实际 symbol extraction 构建，不需要文件系统验证
            let target_mp = if segments.is_empty() {
                "crate".to_string()
            } else {
                format!("crate::{}", segments.join("::"))
            };
            let matches = symbol_index.lookup(&target_mp, &name);
            match matches {
                [single] => {
                    call.resolved_symbol_id = Some(single.id.clone());
                    call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                    call.confidence = 0.90;
                    call.reason = CallResolutionReason::CallCratePathResolved
                        .as_str()
                        .to_string();
                    return;
                }
                [] => {
                    call.reason = CallResolutionReason::CallTargetUnresolved
                        .as_str()
                        .to_string();
                    call.diagnostics.push(CallDiagnostic {
                        code: "call-target-unresolved".to_string(),
                        severity: "warning".to_string(),
                        message: format!("crate path 无法解析: {}", prefix),
                        target_name: Some(name),
                    });
                }
                _ => {
                    call.reason = CallResolutionReason::CallTargetAmbiguous
                        .as_str()
                        .to_string();
                }
            }
        }
    }
}

/// 解析 self:: 路径
pub(crate) fn resolve_self_path(
    call: &mut CallSite,
    crate_root_abs: &Path,
    repo_root: &Path,
    symbol_index: &CalleeIndex,
) {
    let module_path = call.module_path.as_deref().unwrap_or("crate");

    let self_rest = call
        .callee_path
        .strip_prefix("self::")
        .unwrap_or(&call.callee_path);

    let expanded = if module_path == "crate" {
        format!("crate::{}", self_rest)
    } else {
        format!("{}::{}", module_path, self_rest)
    };

    let (prefix, name) = split_last_segment(&expanded);

    let matches = symbol_index.lookup(&prefix, &name);
    match matches {
        [single] => {
            call.resolved_symbol_id = Some(single.id.clone());
            call.resolved_symbol_kind = Some(single.symbol_kind.clone());
            call.confidence = 0.80;
            call.reason = CallResolutionReason::CallSelfPathResolved
                .as_str()
                .to_string();
        }
        [] => {
            let segments = root_resolution::parse_crate_path(&expanded);
            let result =
                root_resolution::resolve_module_chain(repo_root, crate_root_abs, &segments);
            match result {
                ModuleResolveResult::Resolved { .. } => {
                    call.reason = CallResolutionReason::CallTargetUnresolved
                        .as_str()
                        .to_string();
                    call.diagnostics.push(CallDiagnostic {
                        code: "call-target-unresolved".to_string(),
                        severity: "info".to_string(),
                        message: format!(
                            "self path resolved to module but symbol {} not found",
                            name
                        ),
                        target_name: Some(name),
                    });
                }
                _ => {
                    call.reason = CallResolutionReason::CallTargetUnresolved
                        .as_str()
                        .to_string();
                    call.diagnostics.push(CallDiagnostic {
                        code: "call-target-unresolved".to_string(),
                        severity: "warning".to_string(),
                        message: format!("self path 无法解析: {} → {}", call.callee_path, expanded),
                        target_name: Some(name),
                    });
                }
            }
        }
        _ => {
            call.reason = CallResolutionReason::CallTargetAmbiguous
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-target-ambiguous".to_string(),
                severity: "warning".to_string(),
                message: format!("multiple symbols match {}::{}", prefix, name),
                target_name: Some(name),
            });
        }
    }
}

/// 解析 super:: 路径
pub(crate) fn resolve_super_path(
    call: &mut CallSite,
    _crate_root_abs: &Path,
    _repo_root: &Path,
    symbol_index: &CalleeIndex,
) {
    let module_path = call.module_path.as_deref().unwrap_or("crate");

    let mut super_count = 0usize;
    let mut rest = call.callee_path.as_str();
    while let Some(r) = rest.strip_prefix("super::") {
        super_count += 1;
        rest = r;
    }

    let mut base_parts: Vec<&str> = module_path.split("::").collect();
    for _ in 0..super_count {
        if base_parts.len() <= 1 {
            call.reason = CallResolutionReason::CallTargetUnresolved
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-target-unresolved".to_string(),
                severity: "info".to_string(),
                message: format!("super:: 在 crate root 使用: {}", call.callee_path),
                target_name: Some(call.callee_name.clone()),
            });
            return;
        }
        base_parts.pop();
    }

    let expanded = if rest.is_empty() {
        base_parts.join("::")
    } else {
        format!("{}::{}", base_parts.join("::"), rest)
    };

    let (prefix, name) = split_last_segment(&expanded);

    let matches = symbol_index.lookup(&prefix, &name);
    match matches {
        [single] => {
            call.resolved_symbol_id = Some(single.id.clone());
            call.resolved_symbol_kind = Some(single.symbol_kind.clone());
            call.confidence = 0.80;
            call.reason = CallResolutionReason::CallSuperPathResolved
                .as_str()
                .to_string();
        }
        [] => {
            call.reason = CallResolutionReason::CallTargetUnresolved
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-target-unresolved".to_string(),
                severity: "warning".to_string(),
                message: format!("super path symbol {} not found in {}", name, prefix),
                target_name: Some(name),
            });
        }
        _ => {
            call.reason = CallResolutionReason::CallTargetAmbiguous
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-target-ambiguous".to_string(),
                severity: "warning".to_string(),
                message: format!("multiple symbols match {}::{}", prefix, name),
                target_name: Some(name),
            });
        }
    }
}

/// 解析 associated function：Type::method / crate::module::Type::method
pub(crate) fn resolve_associated_function(
    call: &mut CallSite,
    symbol_index: &CalleeIndex,
    import_bindings: &ImportBindingTable,
) {
    let path = &call.callee_path;
    let module_path = call.module_path.as_deref().unwrap_or("crate");

    let (type_and_module, method_name) = split_last_segment(path);
    let (type_prefix, type_name) = split_last_segment(&type_and_module);

    let type_module = if type_prefix.is_empty() || type_prefix == "crate" {
        resolve_type_module(
            &type_name,
            module_path,
            &call.source_path,
            import_bindings,
            symbol_index,
        )
    } else if type_prefix.starts_with("crate::")
        || type_prefix.starts_with("self::")
        || type_prefix.starts_with("super::")
    {
        let clean_prefix = type_prefix
            .strip_prefix("crate::")
            .or_else(|| type_prefix.strip_prefix("self::"))
            .or_else(|| type_prefix.strip_prefix("super::"))
            .unwrap_or(&type_prefix);
        resolve_type_module(
            &type_name,
            clean_prefix,
            &call.source_path,
            import_bindings,
            symbol_index,
        )
    } else {
        resolve_type_module(
            &type_name,
            &type_prefix,
            &call.source_path,
            import_bindings,
            symbol_index,
        )
    };

    call.callee_name = method_name.clone();

    match type_module {
        Some(mp) => {
            let matches = symbol_index.lookup(&mp, &method_name);
            let impl_matches: Vec<_> = matches
                .iter()
                .filter(|m| {
                    m.parent_id.is_some()
                        || m.impl_details.is_some()
                        || m.symbol_kind == "method"
                        || m.symbol_kind == "associated-function"
                })
                // 按 type_name 过滤：若 impl_details 已知且 impl_target 不匹配，排除该匹配
                // 解决同模块多类型同名方法导致的误判歧义（如 SameFileIndex::build vs CrossFileSymbolIndex::build）
                .filter(|m| {
                    if let Some(ref details) = m.impl_details {
                        details.impl_target == type_name
                    } else {
                        true // 无 impl_details 时保守保留
                    }
                })
                .collect();

            match impl_matches.as_slice() {
                [single] => {
                    call.resolved_symbol_id = Some(single.id.clone());
                    call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                    call.confidence = 0.75;
                    call.reason = CallResolutionReason::CallAssociatedFnResolved
                        .as_str()
                        .to_string();
                }
                [] => {
                    let all_matches = symbol_index.lookup(&mp, &method_name);
                    if let [single] = all_matches {
                        call.resolved_symbol_id = Some(single.id.clone());
                        call.resolved_symbol_kind = Some(single.symbol_kind.clone());
                        call.confidence = 0.70;
                        call.reason = CallResolutionReason::CallAssociatedFnResolved
                            .as_str()
                            .to_string();
                    } else {
                        call.reason = CallResolutionReason::CallTargetUnresolved
                            .as_str()
                            .to_string();
                        call.diagnostics.push(CallDiagnostic {
                            code: "call-target-unresolved".to_string(),
                            severity: "info".to_string(),
                            message: format!(
                                "associated fn {} not found on type {} in {}",
                                method_name, type_name, mp
                            ),
                            target_name: Some(method_name),
                        });
                    }
                }
                _ => {
                    call.reason = CallResolutionReason::CallTargetAmbiguous
                        .as_str()
                        .to_string();
                    call.diagnostics.push(CallDiagnostic {
                        code: "call-target-ambiguous".to_string(),
                        severity: "warning".to_string(),
                        message: format!("multiple impl methods match {}::{}", mp, method_name),
                        target_name: Some(method_name),
                    });
                }
            }
        }
        None => {
            // Phase 1 extended: type not found locally — check if imported from external crate
            // or is a known prelude/stdlib type
            if let Some(external_path) =
                import_bindings.lookup_external_type(module_path, &type_name)
            {
                let clean_path = strip_generics(&format!("{}::{}", external_path, method_name));
                call.resolved_symbol_id = Some(clean_path);
                call.confidence = 0.80;
                call.reason = CallResolutionReason::CallExternalCratePathResolved
                    .as_str()
                    .to_string();
                return;
            }
            // Also check prelude types (Vec, String, Box, Option, Result) —
            // these are implicitly available without explicit `use` imports
            if let Some(prelude_path) = lookup_prelude_type_path(&type_name) {
                let clean_path = strip_generics(&format!("{}::{}", prelude_path, method_name));
                call.resolved_symbol_id = Some(clean_path);
                call.confidence = 0.80;
                call.reason = CallResolutionReason::CallExternalCratePathResolved
                    .as_str()
                    .to_string();
                return;
            }
            call.reason = CallResolutionReason::CallTargetUnresolved
                .as_str()
                .to_string();
            call.diagnostics.push(CallDiagnostic {
                code: "call-associated-fn-unsupported".to_string(),
                severity: "info".to_string(),
                message: format!(
                    "associated fn type {} 未解析，无法查找 {}",
                    type_name, method_name
                ),
                target_name: Some(method_name),
            });
        }
    }
}

/// 尝试查找 type 所在的 module path
pub(crate) fn resolve_type_module(
    type_name: &str,
    current_module: &str,
    caller_source_path: &str,
    import_bindings: &ImportBindingTable,
    symbol_index: &CalleeIndex,
) -> Option<String> {
    // 1. same-module lookup
    let same_module = symbol_index.lookup(current_module, type_name);
    if !same_module.is_empty() {
        return Some(current_module.to_string());
    }

    // 2. import binding lookup
    let bindings = import_bindings.lookup(current_module, type_name);
    if let [single] = bindings {
        if single.resolved_symbol_id.is_some() {
            // 从 symbol id 反查 module path
            let sym = symbol_index.lookup_by_id(&single.resolved_symbol_id.as_ref().unwrap());
            if let Some(s) = sym {
                return Some(s.module_path.clone());
            }
        }
    }

    // 3. 跨文件 same-crate type 搜索
    // 在 caller 所在 crate 的其他文件中查找唯一匹配的 type symbol
    let same_crate_types = symbol_index.lookup_crate_wide_type(caller_source_path, type_name);
    match same_crate_types.as_slice() {
        [single] => Some(single.module_path.clone()),
        _ => None,
    }
}
