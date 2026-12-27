//! 仓颉 FFI 与 native 的静态绑定索引（foreign↔native 双向证据）。
//!
//! 只接受唯一绑定、externalName/签名/平台条件/链接可核验的条目；header 声明不能
//! 自动当 definition；static/internal linkage、未知链接输入、宏生成调用保持
//! unverified；不执行宏展开，不声称运行时链接成功。索引与 GraphView 快照同生命周期，
//! 并带 native 文件/清单元数据 stamp，避免跨工作树状态混用。
//!
//! 第三轮：项目角色优先发现（manifest/declared/project native），预算可配置且
//! 缺口显式；FFI 节点不整体预计算笛卡尔积，native 文件按需/惰性解析并建立
//! 有界名称索引；单个 native 文件的 parse error 只阻断与它相关的名称。
use super::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const DEFAULT_MAX_NATIVE_FILES: usize = 512;
const DEFAULT_MAX_FFI_NODES: usize = 4096;
const DEFAULT_MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_DISCOVERY_ENTRIES: usize = 20_000;
const NATIVE_EXTS: [&str; 10] = ["c", "h", "m", "mm", "cpp", "cc", "cxx", "hpp", "hh", "hxx"];
const HEADER_EXTS: [&str; 4] = ["h", "hpp", "hh", "hxx"];
const SKIP_DIRS: [&str; 10] = [
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".codelattice",
    "out",
    "vendor",
    "third_party",
    "tmp",
];
const EXCLUDED_NATIVE_SCOPES: &[(&str, &str)] = &[
    ("examples", "independent_example_not_primary_native"),
    ("templates", "template_not_primary_native"),
    ("probe", "probe_not_primary_native"),
    (
        "platforms",
        "platform_overlay_snapshot_or_evidence_not_primary_native",
    ),
    ("artifacts", "artifacts_not_primary_native"),
    (
        "shared_operation_core",
        "path_dependency_not_primary_native",
    ),
    (
        "independent_consumer_tmp_20260913",
        "temporary_consumer_not_primary_native",
    ),
];

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}
fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

fn native_ext(name: &str) -> bool {
    name.rsplit('.')
        .next()
        .is_some_and(|ext| NATIVE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
fn native_available() -> bool {
    true
}
#[cfg(not(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
)))]
fn native_available() -> bool {
    false
}

#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
fn macro_names(source: &str) -> Vec<String> {
    crate::native_bindings::collect_macro_names(source)
}
#[cfg(not(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
)))]
fn macro_names(_: &str) -> Vec<String> {
    Vec::new()
}
#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
fn parse_native_index(
    root: &Path,
    file: &str,
    source: &str,
    names: &HashSet<String>,
    reference_names: &HashSet<String>,
    shared_macros: &HashMap<String, usize>,
) -> Result<
    (
        HashMap<String, Vec<Value>>,
        HashMap<String, Vec<Value>>,
        HashMap<String, String>,
        Vec<Value>,
        usize,
    ),
    String,
> {
    let outcome = crate::native_bindings::native_index_with_macros(
        file,
        source,
        names,
        reference_names,
        shared_macros,
        Some(root),
    )?;
    Ok((
        outcome.facts,
        outcome.references,
        outcome.name_errors,
        outcome.parse_errors,
        outcome.parse_error_count,
    ))
}
#[cfg(not(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
)))]
fn parse_native_index(
    _root: &Path,
    _file: &str,
    _source: &str,
    _names: &HashSet<String>,
    _reference_names: &HashSet<String>,
    _shared_macros: &HashMap<String, usize>,
) -> Result<
    (
        HashMap<String, Vec<Value>>,
        HashMap<String, Vec<Value>>,
        HashMap<String, String>,
        Vec<Value>,
        usize,
    ),
    String,
> {
    Err("native parser feature unavailable".into())
}

#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
fn included_typedef_headers_for_stamp(root: &Path, scan_files: &[String]) -> (Vec<String>, bool) {
    // 把本地 include 闭包中的头文件内容（含尚不存在的候选路径）一并纳入 native 快照 stamp：
    // 即使 types.h 不在 bindings.json files 中，创建/编辑/删除 typedef 头也会使旧 FFI 快照 stale。
    // 闭包触及预算时返回 limited=true，调用方必须阻止确认而不是静默丢弃依赖。
    crate::native_bindings::collect_local_typedef_headers(root, scan_files)
}
#[cfg(not(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
)))]
fn included_typedef_headers_for_stamp(_: &Path, _: &[String]) -> (Vec<String>, bool) {
    (Vec::new(), false)
}

#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
fn expected_cangjie_signature(props: &Value) -> Option<String> {
    let (params, ret) = props["signature"].as_str()?.split_once(')')?;
    crate::native_bindings::signature(
        ret.trim().strip_prefix(':')?.trim(),
        &format!("{params})"),
        true,
    )
}
#[cfg(not(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
)))]
fn expected_cangjie_signature(_props: &Value) -> Option<String> {
    None
}

fn clean_rel(path: &str) -> Option<String> {
    let p = path.trim().replace('\\', "/");
    let p = p.trim_start_matches("./").trim_end_matches('/');
    if p.is_empty() || p.starts_with('/') || p.split('/').any(|s| s == ".." || s.is_empty()) {
        return None;
    }
    Some(p.to_string())
}

fn is_header(path: &str) -> bool {
    path.rsplit('.')
        .next()
        .is_some_and(|ext| HEADER_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn abi_marker(node: &Value) -> Option<&str> {
    node["properties"]["abiMarker"]
        .as_str()
        .filter(|m| matches!(*m, "foreign" | "@C"))
}

fn walk_native_dir(root: &Path, rel: &str, entries: &mut usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::from(rel)];
    while let Some(cur) = stack.pop() {
        if *entries == 0 {
            break;
        }
        *entries -= 1;
        let dir = if cur.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&cur)
        };
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<_> = read.flatten().map(|e| e.file_name()).collect();
        names.sort();
        let mut dirs = Vec::new();
        for name in names {
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') {
                continue;
            }
            let child = if cur.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                cur.join(&name)
            };
            let child_abs = root.join(&child);
            let Ok(meta) = child_abs.symlink_metadata() else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if SKIP_DIRS.contains(&name_str.as_ref()) {
                    continue;
                }
                dirs.push(child);
            } else if meta.is_file() && native_ext(&name_str) {
                if let Some(clean) = clean_rel(&child.to_string_lossy()) {
                    out.push(clean);
                }
            }
        }
        for d in dirs.into_iter().rev() {
            stack.push(d);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn parse_cjpm_ffi_paths(text: &str) -> Vec<String> {
    let mut in_ffi = false;
    let mut paths = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let section = line
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .to_ascii_lowercase();
            in_ffi = section == "ffi" || section.starts_with("ffi.");
            continue;
        }
        if !in_ffi {
            continue;
        }
        let bytes = line.as_bytes();
        let mut pos = 0usize;
        while pos + 4 <= bytes.len() {
            let Some(found) = line[pos..].find("path") else {
                break;
            };
            let at = pos + found;
            let before_ok =
                at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
            let after = &line[at + 4..];
            let trimmed = after.trim_start();
            if before_ok && trimmed.starts_with('=') {
                let value = trimmed[1..].trim_start();
                let quote = value.chars().next();
                if matches!(quote, Some('"') | Some('\'')) {
                    let q = quote.unwrap();
                    if let Some(end) = value[1..].find(q) {
                        let raw_path = &value[1..1 + end];
                        if let Some(clean) = clean_rel(raw_path) {
                            paths.push(clean);
                        }
                    }
                }
            }
            pos = at + 4;
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

/// 变更对比使用的 native 快照身份：有界扫描范围内 native 文件清单 + 内容 +
/// bindings.json/cjpm.toml 的指纹。native-only 编辑也会改变该值，用于基线版本管理。
pub(super) fn native_snapshot_stamp(root: &Path) -> String {
    if root.as_os_str().is_empty() {
        return String::new();
    }
    scan_plan(root).stamp
}

struct ScanPlan {
    files: Vec<String>,
    stamp: String,
    scan_incomplete: bool,
    manifest_valid: bool,
    manifest_entries: BTreeMap<String, Vec<Value>>,
    gaps: Vec<Value>,
    scan_info: Value,
}

// 建索引、缓存复核和基线必须使用同一份候选清单和预算规则。
fn scan_plan(root: &Path) -> ScanPlan {
    scan_plan_with_budget(root, None)
}

fn scan_plan_with_budget(root: &Path, stamp_byte_budget: Option<u64>) -> ScanPlan {
    // 统一 canonical root，保证以非 canonical 路径调用 native_snapshot_stamp 与 Index 内部自校验结果一致。
    let root_canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let root = root_canonical.as_path();
    let manifest_path = root.join("bindings.json");
    let manifest_exists = manifest_path.is_file();
    let mut gaps = Vec::new();
    let max_native_files = env_usize("CODELATTICE_FFI_MAX_NATIVE_FILES", DEFAULT_MAX_NATIVE_FILES);
    let max_nodes = env_usize("CODELATTICE_FFI_MAX_NODES", DEFAULT_MAX_FFI_NODES);
    let max_total_bytes = env_u64("CODELATTICE_FFI_MAX_TOTAL_BYTES", DEFAULT_MAX_TOTAL_BYTES);
    let max_manifest_bytes = env_u64(
        "CODELATTICE_FFI_MAX_MANIFEST_BYTES",
        DEFAULT_MAX_MANIFEST_BYTES,
    );
    // 清单也受独立字节上限约束，解析和快照使用同一次读取的内容。
    let read_config = |path: &str| {
        let mut remaining = max_manifest_bytes;
        root.join(path)
            .is_file()
            .then(|| read_native(root, path, &mut remaining))
    };
    let bindings = read_config("bindings.json");
    let cjpm = read_config("cjpm.toml");
    if !manifest_exists && matches!(cjpm, Some(Err(_))) {
        gaps.push(json!({"kind":"ffiManifestUnreadable","file":"cjpm.toml","blocking":true}));
    }
    let mut manifest_valid = false;
    let mut manifest_entries: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut manifest_files: Vec<String> = Vec::new();
    if manifest_exists {
        match std::fs::metadata(&manifest_path) {
            Ok(m) if m.len() > max_manifest_bytes => gaps.push(json!({
                "kind": "ffiManifestTooLarge",
                "file": "bindings.json",
                "blocking": true,
            })),
            _ => match bindings
                .as_ref()
                .and_then(|v| v.as_ref().ok())
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
            {
                Some(raw) if raw["project"] == "." => {
                    // 文件和所有权同时校验，任何错误条目都不能被静默跳过。
                    let files = raw["files"].as_array().and_then(|files| {
                        files
                            .iter()
                            .map(|f| clean_rel(f.as_str()?))
                            .collect::<Option<Vec<_>>>()
                    });
                    let entries = raw["bindings"].as_array().and_then(|bindings| {
                        bindings
                            .iter()
                            .map(|b| {
                                let name = b["name"].as_str().filter(|n| !n.trim().is_empty())?;
                                Some((name, b))
                            })
                            .collect::<Option<Vec<_>>>()
                    });
                    match (files, entries) {
                        (Some(files), Some(entries)) => {
                            manifest_valid = true;
                            for file in files {
                                if !manifest_files.contains(&file) {
                                    manifest_files.push(file);
                                }
                            }
                            for (name, binding) in entries {
                                manifest_entries.entry(name.to_string()).or_default().push(binding.clone());
                            }
                        }
                        (None, _) if !raw["files"].is_array() => gaps.push(json!({"kind":"ffiManifestMissingFiles","blocking":true})),
                        (None, _) => gaps.push(json!({"kind":"ffiManifestInvalidPath","file":"bindings.json","blocking":true})),
                        _ => gaps.push(json!({"kind":"ffiManifestInvalid","file":"bindings.json","blocking":true})),
                    }
                }
                Some(_) => gaps.push(json!({
                    "kind": "ffiManifestProjectMismatch",
                    "reason": "bindings.json project must be . for this root",
                    "blocking": true,
                })),
                None => gaps.push(json!({
                    "kind": "ffiManifestInvalid",
                    "file": "bindings.json",
                    "blocking": true,
                })),
            },
        }
    }

    // ── role-based native file discovery + configurable budget ──
    let mut candidates = Vec::new();
    let mut scan_files: Vec<String> = Vec::new();
    let mut roles_json: Vec<Value> = Vec::new();
    let mut excluded_json: Vec<Value> = Vec::new();
    let mut excluded_count = 0usize;
    let mut selected_bytes = 0u64;
    let mut budget_truncated = false;
    if manifest_valid && !manifest_files.is_empty() {
        let mut scanned = 0usize;
        let mut role_bytes = 0u64;
        for file in &manifest_files {
            candidates.push(file.clone());
            let size = file_size(root, file);
            if scan_files.len() >= max_native_files
                || selected_bytes.saturating_add(size) > max_total_bytes
            {
                budget_truncated = true;
                continue;
            }
            scan_files.push(file.clone());
            scanned += 1;
            role_bytes += size;
            selected_bytes += size;
        }
        roles_json.push(json!({
            "role": "manifest",
            "paths": ["bindings.json"],
            "files": manifest_files.len(),
            "scanned": scanned,
            "bytes": role_bytes,
            "status": if scanned < manifest_files.len() { "truncated" } else { "scanned" },
        }));
    } else if manifest_exists {
        // 损坏/缺文件清单时不退回自动猜测，避免误确认。
        roles_json.push(json!({
            "role": "manifest",
            "paths": ["bindings.json"],
            "files": 0,
            "scanned": 0,
            "bytes": 0,
            "status": "manifest_only",
            "reason": "manifest exists; automatic native discovery disabled",
        }));
    } else {
        let (roles, excluded, excluded_files, discovery_limited) = discover_auto_roles(
            root,
            cjpm.as_ref().and_then(|v| v.as_deref().ok()).unwrap_or(""),
        );
        if discovery_limited {
            gaps.push(json!({"kind":"ffiNativeDiscoveryLimited","blocking":true,"limit":MAX_DISCOVERY_ENTRIES}));
        }
        excluded_json = excluded;
        excluded_count = excluded_files;
        for role in roles {
            let discovered = role.files.len();
            let mut scanned = 0usize;
            let mut role_bytes = 0u64;
            for file in role.files {
                candidates.push(file.clone());
                let size = file_size(root, &file);
                if scan_files.len() >= max_native_files
                    || selected_bytes.saturating_add(size) > max_total_bytes
                {
                    budget_truncated = true;
                    continue;
                }
                scan_files.push(file);
                scanned += 1;
                role_bytes += size;
                selected_bytes += size;
            }
            let status = if discovered == 0 {
                role.empty_status
            } else if scanned < discovered {
                "truncated"
            } else {
                "scanned"
            };
            let mut entry = json!({
                "role": role.role,
                "paths": role.paths,
                "files": discovered,
                "scanned": scanned,
                "bytes": role_bytes,
                "status": status,
            });
            if discovered == 0 {
                if let Some(reason) = role.empty_reason {
                    entry["reason"] = json!(reason);
                }
            }
            roles_json.push(entry);
        }
    }
    if budget_truncated {
        let discovered_files = roles_json
            .iter()
            .map(|r| r["files"].as_u64().unwrap_or(0) as usize)
            .sum::<usize>();
        gaps.push(json!({
            "kind": "ffiNativeFileBudgetExhausted",
            "limitFiles": max_native_files,
            "limitBytes": max_total_bytes,
            "discoveredFiles": discovered_files,
            "scannedFiles": scan_files.len(),
            "blocking": true,
        }));
        gaps.push(json!({
                "kind": "ffiPrimaryNativeScanIncomplete",
                "reason": "primary native files exceeded configured FFI file/byte budget; results are partial",
                "limitFiles": max_native_files,
                "limitBytes": max_total_bytes,
                "discoveredFiles": discovered_files,
                "scannedFiles": scan_files.len(),
                "blocking": true,
            }));
    }
    scan_files.sort();
    scan_files.dedup();
    let native_files_total = roles_json
        .iter()
        .map(|r| r["files"].as_u64().unwrap_or(0) as usize)
        .sum::<usize>();
    let scan_info = json!({
        "roles": roles_json,
        "excludedScopes": excluded_json,
        "nativeFilesTotalEligible": native_files_total,
        "nativeFilesScanned": scan_files.len(),
        "nativeBytesScanned": selected_bytes,
        "excludedNativeFiles": excluded_count,
        "budget": {
            "maxNativeFiles": max_native_files,
            "maxTotalBytes": max_total_bytes,
            "maxFfiNodes": max_nodes,
            "maxManifestBytes": max_manifest_bytes,
            "configurableEnv": [
                "CODELATTICE_FFI_MAX_NATIVE_FILES",
                "CODELATTICE_FFI_MAX_TOTAL_BYTES",
                "CODELATTICE_FFI_MAX_NODES",
                "CODELATTICE_FFI_MAX_MANIFEST_BYTES"
            ]
        }
    });

    // typedef/宏解析会读取本地 `#include "..."`/`#import "..."` 头文件；把这些依赖的内容指纹
    // （含尚不存在的候选路径的 missing 标记）纳入 stamp，保证创建/编辑/删除 typedef 头后旧索引必判 stale。
    // 一旦依赖闭包或 stamp 字节预算耗尽，标记 scan_incomplete/limited 阻止确认，绝不静默丢弃依赖。
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let (extra_typedef_headers, dep_collect_limited) =
        included_typedef_headers_for_stamp(&canonical_root, &scan_files);
    let scan_set: HashSet<&str> = scan_files.iter().map(String::as_str).collect();
    let extra_only: Vec<String> = extra_typedef_headers
        .into_iter()
        .filter(|f| !scan_set.contains(f.as_str()))
        .collect();

    let max_stamp_bytes = stamp_byte_budget
        .unwrap_or_else(|| env_u64("CODELATTICE_FFI_MAX_TOTAL_BYTES", DEFAULT_MAX_TOTAL_BYTES));
    let mut stamp_remaining = max_stamp_bytes;
    let mut probe_hash = Sha256::new();
    let scan_stamp_budget = hash_files_into(
        &canonical_root,
        &scan_files,
        &mut stamp_remaining,
        false,
        &mut probe_hash,
    );
    let dep_stamp_budget = hash_files_into(
        &canonical_root,
        &extra_only,
        &mut stamp_remaining,
        true,
        &mut probe_hash,
    );
    let dep_stamp_limited = dep_collect_limited || scan_stamp_budget || dep_stamp_budget;
    if dep_stamp_limited {
        gaps.push(json!({
            "kind": "ffiDependencyStampLimited",
            "reason": "included header dependency stamp exceeded file or byte budget; refusing FFI confirmation",
            "limitBytes": max_stamp_bytes,
            "blocking": true,
        }));
    }

    let scan_incomplete =
        budget_truncated || dep_stamp_limited || gaps.iter().any(|g| g["blocking"] == true);
    let mut hash = Sha256::new();
    hash.update([scan_incomplete as u8]);
    hash.update([dep_stamp_limited as u8]);
    for path in &candidates {
        hash.update(path.as_bytes());
        hash.update([0]);
    }
    for config in [&bindings, &cjpm] {
        match config {
            Some(Ok(text)) => {
                hash.update([1]);
                hash.update(text.as_bytes());
            }
            Some(Err(_)) => hash.update([2]),
            None => hash.update([0]),
        }
        hash.update([0]);
    }
    // 用与预算探测相同的顺序和剩余字节预算正式写入哈希。
    let mut remaining_for_hash = max_stamp_bytes;
    hash_files_into(
        &canonical_root,
        &scan_files,
        &mut remaining_for_hash,
        false,
        &mut hash,
    );
    hash_files_into(
        &canonical_root,
        &extra_only,
        &mut remaining_for_hash,
        true,
        &mut hash,
    );
    ScanPlan {
        files: scan_files,
        stamp: format!("{:x}", hash.finalize()),
        scan_incomplete,
        manifest_entries,
        manifest_valid,
        scan_info,
        gaps,
    }
}

enum StampFileRead {
    Content(String),
    Missing,
    Budget,
    Error(String),
}

fn read_for_stamp(root: &Path, file: &str, remaining: &mut u64) -> StampFileRead {
    let path = root.join(file);
    let real = match path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return StampFileRead::Missing,
        Err(e) => return StampFileRead::Error(format!("canon: {e}")),
    };
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if !real.starts_with(&canonical_root) {
        return StampFileRead::Error("path outside project root".into());
    }
    let meta = match real.metadata() {
        Ok(m) => m,
        Err(e) => return StampFileRead::Error(format!("meta: {e}")),
    };
    if !meta.is_file() {
        return StampFileRead::Missing;
    }
    if meta.len() > *remaining {
        return StampFileRead::Budget;
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    if std::fs::File::open(&real)
        .and_then(|f| f.take(remaining.saturating_add(1)).read_to_end(&mut bytes))
        .is_err()
    {
        return StampFileRead::Error("read failed".into());
    }
    if bytes.len() as u64 > *remaining {
        return StampFileRead::Budget;
    }
    *remaining = remaining.saturating_sub(bytes.len() as u64);
    match String::from_utf8(bytes) {
        Ok(s) => StampFileRead::Content(s),
        Err(_) => StampFileRead::Error("not utf-8".into()),
    }
}

/// 把文件路径与内容（或缺失/预算标记）写入哈希。返回是否发生预算耗尽（预算耗尽时内容未入指纹，必须阻止确认）。
fn hash_files_into(
    root: &Path,
    files: &[String],
    remaining: &mut u64,
    domain: bool,
    h: &mut Sha256,
) -> bool {
    let mut budget_hit = false;
    h.update([domain as u8]);
    h.update((files.len() as u64).to_le_bytes());
    for f in files {
        h.update((f.len() as u64).to_le_bytes());
        h.update(f.as_bytes());
        match read_for_stamp(root, f, remaining) {
            StampFileRead::Content(source) => {
                h.update([1u8]);
                h.update((source.len() as u64).to_le_bytes());
                h.update(source.as_bytes());
            }
            StampFileRead::Missing => {
                h.update([0u8]);
            }
            StampFileRead::Budget => {
                h.update([3u8]);
                if let Ok(meta) = std::fs::metadata(root.join(f)) {
                    h.update(meta.len().to_le_bytes());
                }
                budget_hit = true;
            }
            StampFileRead::Error(reason) => {
                h.update([2u8]);
                h.update(reason.as_bytes());
            }
        }
    }
    budget_hit
}

fn read_native(root: &Path, file: &str, remaining: &mut u64) -> Result<String, String> {
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let path = canonical_root.join(file);
    let real = path.canonicalize().map_err(|e| e.to_string())?;
    if !real.starts_with(&canonical_root) {
        return Err("path outside project root".into());
    }
    let meta = real.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("expected regular native file".into());
    }
    if meta.len() > *remaining {
        return Err("native read budget exhausted".into());
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(&real)
        .and_then(|f| f.take(remaining.saturating_add(1)).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > *remaining {
        return Err("native read budget exhausted".into());
    }
    *remaining = remaining.saturating_sub(bytes.len() as u64);
    String::from_utf8(bytes).map_err(|_| "native file is not UTF-8".into())
}

fn location(fact: &Value) -> Value {
    json!({
        "file": fact["file"],
        "line": fact["line"],
        "role": fact["role"],
        "signature": fact["signature"],
        "externC": fact["externC"],
    })
}

/// 解析 canonical 签名的参数个数：ret 可能是 `ptr(T)`/`cptr(T)`，参数列表是
/// 最后一个顶层平衡括号组（而不是第一个括号组）。
fn signature_arity(sig: &str) -> Option<usize> {
    let bytes = sig.as_bytes();
    let mut depth = 0usize;
    let mut group_start: Option<usize> = None;
    let mut last_group: Option<(usize, usize)> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => {
                if depth == 0 {
                    group_start = Some(i);
                }
                depth += 1;
            }
            b')' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    if let Some(start) = group_start.take() {
                        last_group = Some((start, i));
                    }
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let (start, end) = last_group?;
    if end + 1 != bytes.len() {
        return None;
    }
    let inner = sig[start + 1..end].trim();
    if inner.is_empty() {
        return Some(0);
    }
    let mut commas = 0usize;
    let mut depth = 0usize;
    for b in inner.bytes() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => commas += 1,
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    Some(commas + 1)
}
fn one<'a>(v: &[&'a Value]) -> Option<&'a Value> {
    if let [x] = v {
        Some(*x)
    } else {
        None
    }
}

#[derive(Clone)]
struct Prepared {
    node: Arc<Value>,
    marker: String,
    name: String,
    external: String,
    external_valid: bool,
    platforms: Option<Vec<String>>,
    condition: Option<String>,
    platform_err: Option<String>,
    signature: Option<String>,
}

fn platform_fields(
    props: &Value,
) -> Result<(Option<Vec<String>>, Option<String>, Option<String>), String> {
    let Some(condition) = props["condition"].as_str().map(str::to_string) else {
        return Ok((None, None, None));
    };
    match props["platformStatus"].as_str() {
        Some("known") => {
            let mut platforms: Vec<String> = props["platforms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            platforms.sort();
            platforms.dedup();
            if platforms.is_empty() {
                return Err("platform condition resolves to empty platform set".into());
            }
            Ok((Some(platforms), Some(condition), None))
        }
        _ => Err("platform condition unknown or complex".into()),
    }
}

struct RoleFiles {
    role: &'static str,
    paths: Vec<String>,
    files: Vec<String>,
    empty_status: &'static str,
    empty_reason: Option<&'static str>,
}

fn discover_auto_roles(root: &Path, cjpm: &str) -> (Vec<RoleFiles>, Vec<Value>, usize, bool) {
    let mut excluded_count = 0usize;
    let mut entries = MAX_DISCOVERY_ENTRIES;
    let mut roles: Vec<RoleFiles> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let add_files = |files: Vec<String>, seen: &mut HashSet<String>| {
        files
            .into_iter()
            .filter(|f| seen.insert(f.clone()))
            .collect::<Vec<_>>()
    };
    let declared_paths = parse_cjpm_ffi_paths(cjpm);
    if !declared_paths.is_empty() {
        let mut declared_files = Vec::new();
        for rel in &declared_paths {
            let full = root.join(rel);
            if full.is_file() && native_ext(rel) {
                declared_files.push(rel.clone());
            } else if full.is_dir() {
                declared_files.extend(walk_native_dir(root, rel, &mut entries));
            }
        }
        let files = add_files(declared_files, &mut seen);
        roles.push(RoleFiles {
            role: "declared_ffi_path",
            paths: declared_paths.clone(),
            files,
            empty_status: "declared_path_has_no_native_sources",
            empty_reason: Some("cjpm [ffi.*] path contains no native source/header files"),
        });
    }
    if root.join("native").is_dir() {
        let files = add_files(walk_native_dir(root, "native", &mut entries), &mut seen);
        roles.push(RoleFiles {
            role: "project_native",
            paths: vec!["native".into()],
            files,
            empty_status: "project_native_empty",
            empty_reason: None,
        });
    }
    let mut root_files = Vec::new();
    if let Ok(read) = std::fs::read_dir(root) {
        let mut names: Vec<_> = read.flatten().map(|e| e.file_name()).collect();
        names.sort();
        for name in names {
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') {
                continue;
            }
            let path = root.join(&name);
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            if native_ext(&name_str) {
                if let Some(clean) = clean_rel(&name_str) {
                    root_files.push(clean);
                }
            }
        }
    }
    let files = add_files(root_files, &mut seen);
    roles.push(RoleFiles {
        role: "project_root",
        paths: vec![".".into()],
        files,
        empty_status: "no_root_native_files",
        empty_reason: None,
    });
    let mut excluded = Vec::new();
    for (prefix, reason) in EXCLUDED_NATIVE_SCOPES {
        let dir = root.join(prefix);
        if !dir.is_dir() {
            continue;
        }
        let mut scope_entries = MAX_DISCOVERY_ENTRIES;
        let files = walk_native_dir(root, prefix, &mut scope_entries);
        let count = files.len();
        excluded_count += count;
        excluded.push(json!({
            "prefix": prefix,
            "reason": reason,
            "nativeFiles": count,
            "excluded": true,
        }));
    }
    (roles, excluded, excluded_count, entries == 0)
}

fn file_size(root: &Path, file: &str) -> u64 {
    std::fs::metadata(root.join(file))
        .map(|m| m.len())
        .unwrap_or(0)
}

struct ParsedNative {
    facts_by_name: HashMap<String, Vec<Value>>,
    references_by_name: HashMap<String, Vec<Value>>,
    file_errors: Vec<Value>,
    read_errors: Vec<Value>,
    name_errors: HashMap<String, Vec<String>>,
}

fn identifier_tokens_in(source: &str, names: &HashSet<String>) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if let Ok(tok) = std::str::from_utf8(&bytes[start..i]) {
                if names.contains(tok) && !out.iter().any(|v| v == tok) {
                    out.push(tok.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

pub(super) struct Index {
    root: PathBuf,
    pub available: bool,
    pub configured: bool,
    gaps: Vec<Value>,
    pub limited: bool,
    stamp: String,
    files: Vec<String>,
    scan_incomplete: bool,
    prepared: HashMap<String, Prepared>,
    target_names: HashSet<String>,
    /// 仅 @C 导出且签名可解析的函数名；用于 token 预过滤后的原生调用点证据。
    reference_names: HashSet<String>,
    manifest_exists: bool,
    manifest_valid: bool,
    manifest_entries: BTreeMap<String, Vec<Value>>,
    manifest_external_counts: BTreeMap<String, usize>,
    ext_counts: BTreeMap<String, usize>,
    scan_info: Value,
    parsed: OnceLock<ParsedNative>,
}

impl Index {
    pub(super) fn empty() -> Self {
        Self {
            root: PathBuf::new(),
            available: native_available(),
            configured: false,
            gaps: Vec::new(),
            limited: false,
            stamp: String::new(),
            files: Vec::new(),
            scan_incomplete: false,
            prepared: HashMap::new(),
            target_names: HashSet::new(),
            reference_names: HashSet::new(),
            manifest_exists: false,
            manifest_valid: false,
            manifest_entries: BTreeMap::new(),
            manifest_external_counts: BTreeMap::new(),
            ext_counts: BTreeMap::new(),
            scan_info: json!({
                "roles": [],
                "excludedScopes": [],
                "nativeFilesTotalEligible": 0,
                "nativeFilesScanned": 0,
                "nativeBytesScanned": 0,
            }),
            parsed: OnceLock::new(),
        }
    }

    fn is_current(&self) -> bool {
        self.root.as_os_str().is_empty() || native_snapshot_stamp(&self.root) == self.stamp
    }

    fn ensure_parsed(&self) -> &ParsedNative {
        self.parsed.get_or_init(|| {
            let mut facts_by_name: HashMap<String, Vec<Value>> = HashMap::new();
            let mut references_by_name: HashMap<String, Vec<Value>> = HashMap::new();
            let mut file_errors: Vec<Value> = Vec::new();
            let mut read_errors: Vec<Value> = Vec::new();
            let mut name_errors: HashMap<String, Vec<String>> = HashMap::new();
            // 先在扫描范围内做有界宏名预扫描：宏可定义在被包含的头文件中，
            // 必须共享标识符证据才能识别 DROP/PTR 等宏对声明/调用/参数的影响。
            let mut shared_macros = HashMap::new();
            {
                let mut macro_remaining =
                    env_u64("CODELATTICE_FFI_MAX_TOTAL_BYTES", DEFAULT_MAX_TOTAL_BYTES);
                for file in &self.files {
                    if let Ok(source) = read_native(&self.root, file, &mut macro_remaining) {
                        for name in macro_names(&source) {
                            *shared_macros.entry(name).or_insert(0) += 1;
                        }
                    }
                }
            }
            let mut remaining = env_u64("CODELATTICE_FFI_MAX_TOTAL_BYTES", DEFAULT_MAX_TOTAL_BYTES);
            for file in &self.files {
                match read_native(&self.root, file, &mut remaining) {
                    Ok(source) => match parse_native_index(
                        &self.root,
                        file,
                        &source,
                        &self.target_names,
                        &self.reference_names,
                        &shared_macros,
                    ) {
                        Ok((found, references, errors, parse_errors, parse_error_count)) => {
                            for (name, mut values) in found {
                                facts_by_name.entry(name).or_default().append(&mut values);
                            }
                            for (name, mut values) in references {
                                references_by_name
                                    .entry(name)
                                    .or_default()
                                    .append(&mut values);
                            }
                            for (name, reason) in errors {
                                name_errors
                                    .entry(name)
                                    .or_default()
                                    .push(format!("{file}: {reason}"));
                            }
                            if parse_error_count > 0 {
                                file_errors.push(json!({
                                    "file": file,
                                    "reason": format!(
                                        "partial parse: {} error node(s); isolated by target",
                                        parse_error_count
                                    ),
                                    "partial": true,
                                    "errorCount": parse_error_count,
                                    "errorSamples": parse_errors,
                                }));
                            }
                        }
                        Err(reason) => {
                            let msg = format!("{file}: {reason}");
                            file_errors.push(json!({"file": file, "reason": reason}));
                            for name in identifier_tokens_in(&source, &self.target_names) {
                                name_errors.entry(name).or_default().push(msg.clone());
                            }
                        }
                    },
                    Err(reason) => read_errors.push(json!({"file": file, "reason": reason})),
                }
            }
            // 仅直接包含且声明本身具有 C 链接的头文件能补足跨文件证据。
            for (name, refs) in &mut references_by_name {
                for site in refs {
                    if site["reason"] != "cpp_linkage_unproven" {
                        continue;
                    }
                    let headers = site
                        .as_object_mut()
                        .unwrap()
                        .remove("includedHeaders")
                        .unwrap_or_default();
                    if facts_by_name.get(name).is_some_and(|facts| {
                        facts.iter().any(|d| {
                            d["role"] == "declaration"
                                && d["externC"] == true
                                && headers.as_array().is_some_and(|h| h.contains(&d["file"]))
                        })
                    }) {
                        site["role"] = json!("call");
                        site.as_object_mut().unwrap().remove("reason");
                    }
                }
            }
            ParsedNative {
                facts_by_name,
                references_by_name,
                file_errors,
                read_errors,
                name_errors,
            }
        })
    }

    fn binding_json(
        &self,
        prep: &Prepared,
        parsed: &ParsedNative,
        current: bool,
        available: bool,
        boundary: Option<&ProjectSourceBoundary>,
    ) -> Value {
        let explicit_list = self.manifest_entries.get(&prep.name);
        let explicit = explicit_list.and_then(|l| one(&l.iter().collect::<Vec<_>>()));
        let mut reason: Option<String> = None;
        let mut basis: Vec<&'static str> = Vec::new();
        let source = if explicit.is_some() {
            "bindings.json"
        } else {
            "automatic"
        };
        if let Some(list) = explicit_list.filter(|l| l.len() > 1) {
            reason = Some(format!(
                "ambiguous manifest binding entries for {}: {}",
                prep.name,
                list.len()
            ));
        }
        if !prep.external_valid {
            reason.get_or_insert_with(|| "invalid external name".into());
        }
        if let Some(e) = &prep.platform_err {
            reason.get_or_insert_with(|| e.clone());
        }
        if prep.signature.is_none() {
            reason.get_or_insert_with(|| "unsupported Cangjie signature".into());
        }
        if self.ext_counts.get(&prep.external).copied().unwrap_or(0) > 1 {
            reason.get_or_insert_with(|| {
                "ambiguous external name across Cangjie declarations".into()
            });
        }
        if self
            .manifest_external_counts
            .get(&prep.external)
            .copied()
            .unwrap_or(0)
            > usize::from(explicit.is_some())
        {
            // 自动发现没有清单所有权，任何同名清单条目都与它冲突。
            reason.get_or_insert_with(|| "ambiguous external name in bindings.json".into());
        }
        if let Some(b) = explicit {
            // 可选字段只有缺省时允许自动发现，显式 null 或错误类型不能回退。
            if ["externalName", "header", "definition", "signature"]
                .iter()
                .any(|key| b.get(*key).is_some_and(|v| !v.is_string()))
            {
                reason.get_or_insert_with(|| "invalid manifest binding field type".into());
            }
            if b["marker"].as_str() != Some(prep.marker.as_str()) {
                reason.get_or_insert_with(|| "manifest marker mismatch".into());
            }
            // 显式 manifest signature 必须与仓颉签名一致；native 侧签名在下方
            // 与同一 expected_sig 逐项核对，冲突时保持 unverified。
            if let Some(raw) = b.get("signature") {
                let matches_cangjie =
                    raw.as_str().is_some() && raw.as_str() == prep.signature.as_deref();
                if !matches_cangjie {
                    reason.get_or_insert_with(|| {
                        "manifest signature does not match Cangjie signature".into()
                    });
                }
            }
        }
        let props = &prep.node["properties"];
        if prep.marker == "foreign" && props["declarationOnly"] != true {
            reason.get_or_insert_with(|| "foreign declaration unexpectedly has a body".into());
        }
        if prep.marker == "@C" {
            if let Some(definition) = explicit.and_then(|b| b.get("definition")) {
                if !definition.as_str().is_some_and(|path| {
                    Some(path) == props["sourcePath"].as_str() && self.root.join(path).is_file()
                }) {
                    reason.get_or_insert_with(|| {
                        "manifest definition does not match Cangjie source".into()
                    });
                }
            }
        }
        if prep.marker == "@C" && props["declarationOnly"] == true {
            reason.get_or_insert_with(|| "@C export must have a body".into());
        }
        if self.manifest_exists && !self.manifest_valid {
            reason = Some("bindings.json invalid or outside project scope".into());
        }
        // 目标相关 native parse/签名错误才阻止目标；无关坏文件不进入此列表。
        if let Some(errors) = parsed.name_errors.get(&prep.external) {
            if !errors.is_empty() && reason.is_none() {
                let joined = errors.join("; ");
                let short: String = joined.chars().take(240).collect();
                reason = Some(if joined.chars().count() > 240 {
                    format!("target native file rejected: {short}...")
                } else {
                    format!("target native file rejected: {short}")
                });
            }
        }
        // 原生索引跨请求共享，只裁剪当前请求的证据，不改写共享快照。
        let visible = |fact: &&Value| {
            !boundary.is_some_and(|b| b.excludes_path(fact["file"].as_str().unwrap_or("")))
        };
        let facts: Vec<Value> = parsed
            .facts_by_name
            .get(&prep.external)
            .into_iter()
            .flatten()
            .filter(visible)
            .cloned()
            .collect();
        let decls: Vec<&Value> = facts
            .iter()
            .filter(|f| f["role"] == "declaration")
            .collect();
        let defs: Vec<&Value> = facts.iter().filter(|f| f["role"] == "definition").collect();
        let reference_facts: Vec<Value> = parsed
            .references_by_name
            .get(&prep.external)
            .into_iter()
            .flatten()
            .filter(visible)
            .cloned()
            .collect();
        let call_refs: Vec<&Value> = reference_facts
            .iter()
            .filter(|r| r["role"] == "call")
            .collect();
        let extern_refs: Vec<&Value> = reference_facts
            .iter()
            .filter(|r| r["role"] == "externDeclaration")
            .collect();
        // @C 导出：源码文件里的 extern 声明（含 C++ extern "C" 源码声明）用作
        // caller 侧证据，不抢占唯一 header 声明；header 内声明仍按 header 处理。
        let header_decls: Vec<&Value> = if prep.marker == "@C" {
            decls
                .iter()
                .copied()
                .filter(|d| {
                    is_header(d["file"].as_str().unwrap_or(""))
                        || (d["externSpecified"] != true && d["externCSourceDeclaration"] != true)
                })
                .collect()
        } else {
            decls.clone()
        };
        // @C 导出没有 header 声明时，退回到唯一的源码侧 extern 声明作为静态证据；
        // 宏包装/签名不匹配仍由下方检查拒绝确认。
        let export_decls: Vec<&Value> = if prep.marker == "@C" && header_decls.is_empty() {
            extern_refs.clone()
        } else {
            header_decls.clone()
        };
        let expected_sig = prep.signature.as_deref();
        // 宏定义/宏调用/宏重定向一旦牵连目标，双向绑定都不展开宏，保守降级。
        if reason.is_none() && reference_facts.iter().any(|r| r["macroWrapped"] == true) {
            reason =
                Some("native reference is macro-wrapped; macro expansion is not performed".into());
        }
        if reason.is_none() {
            if prep.marker == "foreign" {
                let decl = one(&decls);
                let def = one(&defs);
                if decl.is_none() {
                    reason = Some(if decls.is_empty() {
                        "missing unique native header declaration".into()
                    } else {
                        "ambiguous native header declarations".into()
                    });
                }
                if let Some(def) = def.filter(|d| is_header(d["file"].as_str().unwrap_or(""))) {
                    let _ = def;
                    reason = Some("header-only declaration is not a native definition".into());
                }
                if defs.is_empty() {
                    reason.get_or_insert_with(|| "missing unique native definition".into());
                } else if defs.len() > 1 {
                    reason = Some("ambiguous native definitions".into());
                }
                if let Some(b) = explicit {
                    if let (Some(decl), Some(header)) = (decl, b["header"].as_str()) {
                        if decl["file"].as_str() != Some(header) {
                            reason =
                                Some("header declaration does not match manifest header".into());
                        }
                    }
                    if let (Some(def), Some(expected_def)) = (def, b["definition"].as_str()) {
                        if def["file"].as_str() != Some(expected_def) {
                            reason =
                                Some("native definition does not match manifest definition".into());
                        }
                    }
                }
                if let (Some(decl), Some(def)) = (decl, def) {
                    if decl["file"].as_str() == def["file"].as_str()
                        && is_header(decl["file"].as_str().unwrap_or(""))
                    {
                        reason = Some("header declaration cannot stand as definition".into());
                    }
                }
                if expected_sig.is_some()
                    && decls
                        .iter()
                        .chain(defs.iter())
                        .any(|f| f["signature"].as_str() != expected_sig)
                {
                    reason = Some("native signature does not match Cangjie signature".into());
                }
            } else {
                // @C：Cangjie 实现 + native header 声明；native 侧不得有定义。
                if export_decls.is_empty() {
                    reason = Some("missing unique native header declaration".into());
                } else if export_decls.len() > 1 {
                    reason = Some("ambiguous native header declarations".into());
                }
                if !defs.is_empty() {
                    reason = Some("native definition also present for @C export".into());
                }
                if let (Some(b), Some(decl)) = (explicit, one(&export_decls)) {
                    if let Some(header) = b["header"].as_str() {
                        if decl["file"].as_str() != Some(header) {
                            reason =
                                Some("header declaration does not match manifest header".into());
                        }
                    }
                }
                if expected_sig.is_some()
                    && export_decls
                        .iter()
                        .any(|f| f["signature"].as_str() != expected_sig)
                {
                    reason = Some("native signature does not match Cangjie signature".into());
                }
                // caller 侧 extern 声明必须与仓颉签名一致。
                if expected_sig.is_some()
                    && extern_refs
                        .iter()
                        .any(|f| f["signature"].as_str() != expected_sig)
                {
                    reason = Some("native signature does not match Cangjie signature".into());
                }
                // 间接调用 / 局部遮蔽 / 参数个数不匹配：无法证明直接绑定，保持 unverified。
                if reason.is_none() && reference_facts.iter().any(|r| r["role"] == "indirect") {
                    reason = Some(
                        "native call site is shadowed or indirect; direct binding is unproven"
                            .into(),
                    );
                }
                if reason.is_none() {
                    if let Some(expected_arity) = expected_sig.and_then(signature_arity) {
                        let arity_mismatch = call_refs.iter().any(|r| {
                            r["argumentCount"]
                                .as_u64()
                                .is_some_and(|count| count as usize != expected_arity)
                        });
                        if arity_mismatch {
                            reason = Some(
                                "native call site arity does not match Cangjie signature".into(),
                            );
                        }
                    }
                }
                // 无法求值的祖先条件、或双方平台集合已知且不相交时拒绝确认。
                let platform_refs: Vec<&Value> = reference_facts
                    .iter()
                    .filter(|r| {
                        matches!(
                            r["role"].as_str(),
                            Some("call" | "macro" | "indirect" | "externDeclaration")
                        )
                    })
                    .collect();
                if reason.is_none()
                    && platform_refs
                        .iter()
                        .any(|r| r["platformStatus"] == "unknown")
                {
                    reason = Some("native reference platform condition cannot be verified".into());
                }
                if reason.is_none() {
                    if let Some(cj_platforms) = prep.platforms.as_ref() {
                        let platform_mismatch = platform_refs.iter().any(|r| {
                            if r["platformStatus"] != "known" {
                                return false;
                            }
                            let Some(platforms) = r["platforms"].as_array() else {
                                return false;
                            };
                            !platforms
                                .iter()
                                .filter_map(Value::as_str)
                                .any(|p| cj_platforms.iter().any(|c| c == p))
                        });
                        if platform_mismatch {
                            reason = Some(
                                "native caller platform condition does not match Cangjie declaration platform"
                                    .into(),
                            );
                        }
                    }
                }
            }
            if let Some(b) = explicit {
                if let Some(mapping) = b.get("arkts") {
                    let imports: Vec<&Value> = facts
                        .iter()
                        .filter(|f| f["role"] == "namedImport")
                        .collect();
                    let proven = one(&imports).is_some_and(|i| {
                        i["module"] == mapping["module"] && i["file"] == mapping["file"]
                    });
                    if !proven {
                        reason = Some("ArkTS named import not proven".into());
                    }
                }
            }
        }
        if self.scan_incomplete || !parsed.read_errors.is_empty() {
            reason.get_or_insert_with(|| "native scan incomplete".into());
        }
        // 节点被截断时未扫描的声明仍可能占用同一外部名。
        if self.limited {
            reason.get_or_insert_with(|| "FFI index incomplete; uniqueness unproven".into());
        }
        let confirmed = reason.is_none() && available;
        if confirmed {
            basis.push(match prep.marker.as_str() {
                "foreign" => "foreign_declaration_to_native_definition",
                _ => "native_header_declaration_to_cangjie_definition",
            });
            basis.extend([
                "unique_binding",
                "external_name_checked",
                "signature_checked",
                "linkage_checked",
                "platform_condition_checked",
            ]);
        }
        let header_decls_output: &[&Value] = if prep.marker == "@C" {
            &export_decls
        } else {
            &decls
        };
        let header = one(header_decls_output).map(location);
        let definition = if prep.marker == "foreign" {
            one(&defs).map(location)
        } else {
            Some(json!({
                "file": props["sourcePath"],
                "line": props["lineStart"],
                "role": "cangjieDefinition",
                "signature": prep.signature,
            }))
        };
        let native_facts: Vec<Value> = facts.iter().take(8).cloned().collect();
        let status = if confirmed { "confirmed" } else { "unverified" };
        let mut item = json!({
            "cjSymbolId": prep.node["id"].as_str().unwrap_or(""),
            "cjName": prep.name,
            "cjFile": props["sourcePath"].as_str().unwrap_or(""),
            "cjLine": props["lineStart"],
            "externalName": prep.external,
            "marker": prep.marker,
            "direction": if prep.marker == "foreign" { "cj_to_native" } else { "native_to_cj" },
            "status": status,
            "platforms": prep.platforms,
            "condition": prep.condition,
            "signature": prep.signature,
            "header": header,
            "definition": definition,
            "basis": basis,
            "reason": reason,
            "nativeFacts": native_facts,
            "bindingSource": source,
            "runtimeVerified": false,
        });
        if prep.marker == "@C" {
            let native_callers: Vec<Value> = reference_facts
                .iter()
                .filter(|r| matches!(r["role"].as_str(), Some("call" | "macro" | "indirect")))
                .map(|r| {
                    json!({
                        "file": r["file"],
                        "line": r["line"],
                        "column": r["column"],
                        "role": r["role"],
                        "reason": r["reason"],
                        "argumentCount": r["argumentCount"],
                        "condition": r["condition"],
                        "platformStatus": r["platformStatus"],
                        "platforms": r["platforms"],
                        "macroWrapped": r["macroWrapped"],
                    })
                })
                .collect();
            let native_extern_declarations: Vec<Value> = reference_facts
                .iter()
                .filter(|r| r["role"] == "externDeclaration")
                .map(|r| {
                    json!({
                        "file": r["file"],
                        "line": r["line"],
                        "role": r["role"],
                        "signature": r["signature"],
                        "externC": r["externC"],
                        "condition": r["condition"],
                        "platformStatus": r["platformStatus"],
                        "platforms": r["platforms"],
                        "macroWrapped": r["macroWrapped"],
                    })
                })
                .collect();
            item["nativeCallers"] = json!(native_callers);
            item["nativeExternDeclarations"] = json!(native_extern_declarations);
        }
        if !current {
            item["status"] = json!("stale");
            item["reason"] = json!("ffiSnapshotStale");
        } else if !available {
            item["status"] = json!("unavailable");
        }
        item
    }

    pub(super) fn build(root: &Path, nodes: &HashMap<String, Arc<Value>>) -> Self {
        let root_owned = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let root = root_owned.as_path();
        let mut ffi_nodes: Vec<Arc<Value>> = nodes
            .values()
            .filter(|n| abi_marker(n).is_some())
            .cloned()
            .collect();
        ffi_nodes.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        let manifest_path = root.join("bindings.json");
        let manifest_exists = manifest_path.is_file();
        if root.as_os_str().is_empty() || (ffi_nodes.is_empty() && !manifest_exists) {
            return Self::empty();
        }
        let available = native_available();
        let max_nodes = env_usize("CODELATTICE_FFI_MAX_NODES", DEFAULT_MAX_FFI_NODES);
        let mut gaps: Vec<Value> = Vec::new();
        let mut limited = false;
        let configured = manifest_exists;
        if !available && !ffi_nodes.is_empty() {
            gaps.push(json!({
                "kind": "ffiNativeParserUnavailable",
                "reason": "native C/C++/ObjC parser features are not enabled",
                "blocking": true,
            }));
        }
        let total_ffi_nodes = ffi_nodes.len();
        if ffi_nodes.len() > max_nodes {
            limited = true;
            gaps.push(json!({
                "kind": "ffiCangjieNodeBudgetExhausted",
                "limitNodes": max_nodes,
                "totalNodes": total_ffi_nodes,
                "blocking": true,
            }));
            ffi_nodes.truncate(max_nodes);
        }

        let ScanPlan {
            stamp,
            files: scan_files,
            manifest_valid,
            manifest_entries,
            mut scan_info,
            scan_incomplete,
            gaps: scan_gaps,
        } = scan_plan(root);
        gaps.extend(scan_gaps);
        limited |= scan_incomplete;
        scan_info["ffiNodesTotal"] = json!(total_ffi_nodes);
        scan_info["ffiNodesPrepared"] = json!(ffi_nodes.len());
        // ── prepare all FFI nodes (bounded by configurable max_nodes); native facts lazily ──
        let mut prepared: HashMap<String, Prepared> = HashMap::new();
        let mut ext_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut target_names: HashSet<String> = HashSet::new();
        let mut reference_names: HashSet<String> = HashSet::new();
        for node in &ffi_nodes {
            let props = &node["properties"];
            let Some(marker) = abi_marker(node) else {
                continue;
            };
            let name = node["label"]
                .as_str()
                .or_else(|| props["name"].as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let explicit = manifest_entries
                .get(&name)
                .and_then(|list| one(&list.iter().collect::<Vec<_>>()));
            let external_raw = explicit
                .and_then(|b| b["externalName"].as_str())
                .unwrap_or(&name)
                .to_string();
            let external_valid = !external_raw.is_empty()
                && external_raw
                    .chars()
                    .all(|c| c == '_' || c.is_ascii_alphanumeric());
            let external = if external_valid {
                external_raw
            } else {
                name.clone()
            };
            if external_valid {
                *ext_counts.entry(external.clone()).or_insert(0) += 1;
            }
            let (platforms, condition, platform_err) = match platform_fields(props) {
                Ok((p, c, _)) => (p, c, None),
                Err(e) => (
                    None,
                    props["condition"].as_str().map(str::to_string),
                    Some(e),
                ),
            };
            let signature = expected_cangjie_signature(props);
            target_names.insert(external.clone());
            if marker == "@C" && props["symbolKind"] == "function" && signature.is_some() {
                reference_names.insert(external.clone());
            }
            if let Some(id) = node["id"].as_str() {
                prepared.insert(
                    id.to_string(),
                    Prepared {
                        node: node.clone(),
                        marker: marker.to_string(),
                        name,
                        external,
                        external_valid,
                        platforms,
                        condition,
                        platform_err,
                        signature,
                    },
                );
            }
        }
        let mut manifest_external_counts: BTreeMap<String, usize> = BTreeMap::new();
        for list in manifest_entries.values() {
            for b in list {
                if let Some(ext) = b["externalName"].as_str().or_else(|| b["name"].as_str()) {
                    *manifest_external_counts.entry(ext.to_string()).or_insert(0) += 1;
                }
            }
        }
        Self {
            root: root.to_path_buf(),
            available,
            configured,
            gaps,
            limited,
            stamp,
            files: scan_files,
            scan_incomplete,
            prepared,
            target_names,
            reference_names,
            manifest_exists,
            manifest_valid,
            manifest_entries,
            manifest_external_counts,
            ext_counts,
            scan_info,
            parsed: OnceLock::new(),
        }
    }

    /// 目标符号的 FFI 双向影响投影（按需核验；不构造所有节点×所有 native 文件笛卡尔积）。
    pub(super) fn evidence_for(&self, gv: &GraphView, node: &Value) -> Value {
        let id = node["id"].as_str().unwrap_or("");
        let direct_prep = self.prepared.get(id);
        let mut dep_preps: Vec<&Prepared> = Vec::new();
        let mut missing_foreign = false;
        for edge in gv.edges_from(id, Some("CALLS")) {
            if let Some(target) = edge["target"].as_str() {
                if let Some(prep) = self.prepared.get(target).filter(|p| p.marker == "foreign") {
                    dep_preps.push(prep);
                } else if self.limited
                    && gv
                        .nodes_by_id
                        .get(target)
                        .is_some_and(|n| abi_marker(n) == Some("foreign"))
                {
                    // 只给确实调用了未收录 foreign 的节点降级，避免无关查询触发全量原生扫描。
                    missing_foreign = true;
                }
            }
        }
        // 索引截断也会漏掉被调 foreign，必须把 blocking gap 传递给比较层。
        let relevant = missing_foreign
            || direct_prep.is_some()
            || !dep_preps.is_empty()
            || abi_marker(node).is_some()
            || self.configured;
        if !relevant {
            return json!({
                "schemaVersion": "codelattice.ffi.v1",
                "status": "not_applicable",
                "parserAvailable": self.available,
                "bindings": [],
                "dependencies": [],
                "directions": {"cjToNative": [], "nativeToCj": []},
                "gaps": [],
                "runtimeVerified": false,
                "macroExpansion": false,
                "staticOnly": true,
            });
        }
        let current = self.is_current();
        let parsed = self.ensure_parsed();
        let mut gaps = self.gaps.clone();
        if !current {
            gaps.push(json!({
                "kind": "ffiSnapshotStale",
                "reason": "native files or bindings.json changed after snapshot build; refusing cross-snapshot binding",
                "blocking": true,
            }));
        }
        if self.limited {
            gaps.push(json!({
                "kind": "ffiIndexLimited",
                "reason": "FFI scan hit a configured budget; results are partial",
                "blocking": true,
            }));
        }
        if !parsed.file_errors.is_empty() || !parsed.read_errors.is_empty() {
            gaps.push(json!({
                "kind": "ffiNativeParseDiagnostics",
                "blocking": false,
                "reason": "some native files could not be parsed/read; unrelated parse errors are diagnostics, target-related errors block the affected binding",
                "fileErrors": parsed.file_errors,
                "readErrors": parsed.read_errors,
                "fileErrorCount": parsed.file_errors.len(),
                "readErrorCount": parsed.read_errors.len(),
            }));
        }
        let direct_json: Vec<Value> = direct_prep
            .map(|prep| {
                self.binding_json(
                    prep,
                    parsed,
                    current,
                    self.available,
                    gv.source_boundary.as_ref(),
                )
            })
            .into_iter()
            .collect();
        let mut dependencies: Vec<Value> = Vec::new();
        for prep in dep_preps {
            let binding = self.binding_json(
                prep,
                parsed,
                current,
                self.available,
                gv.source_boundary.as_ref(),
            );
            dependencies.push(json!({
                "fromSymbolId": id,
                "foreignDeclarationId": prep.node["id"].as_str().unwrap_or(""),
                "externalName": prep.external,
                "direction": "cj_to_native_dependency",
                "binding": binding,
            }));
        }
        let mut cj_to_native: Vec<Value> = Vec::new();
        let mut native_to_cj: Vec<Value> = Vec::new();
        for item in &direct_json {
            if item["direction"] == "cj_to_native" {
                cj_to_native.push(item.clone());
            } else if item["direction"] == "native_to_cj" {
                native_to_cj.push(item.clone());
            }
        }
        let status = if !self.available && !direct_json.is_empty() {
            "unavailable"
        } else if !current {
            "stale"
        } else if !direct_json.is_empty() {
            if direct_json.iter().all(|b| b["status"] == "confirmed") && self.available {
                "confirmed"
            } else {
                "unverified"
            }
        } else if missing_foreign {
            "dependency_unverified"
        } else if !dependencies.is_empty() {
            let confirmed = dependencies
                .iter()
                .all(|d| d["binding"]["status"] == "confirmed");
            if confirmed && self.available && current {
                "dependency_confirmed"
            } else {
                "dependency_unverified"
            }
        } else if !gaps.is_empty() {
            "unverified"
        } else {
            "not_applicable"
        };
        json!({
            "schemaVersion": "codelattice.ffi.v1",
            "status": status,
            "parserAvailable": self.available,
            "snapshotCurrent": current,
            "configured": self.configured,
            "bindings": direct_json,
            "dependencies": dependencies,
            "directions": {"cjToNative": cj_to_native, "nativeToCj": native_to_cj},
            "gaps": gaps,
            "scan": self.scan_info,
            "nativeFilesScanned": self.scan_info["nativeFilesScanned"],
            "nativeFilesTotalEligible": self.scan_info["nativeFilesTotalEligible"],
            "runtimeVerified": false,
            "macroExpansion": false,
            "staticOnly": true,
        })
    }
}

#[cfg(all(
    test,
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
mod tests {
    use super::*;

    #[test]
    fn signature_arity_uses_last_top_level_parameter_list() {
        assert_eq!(signature_arity("ptr(u8)()"), Some(0));
        assert_eq!(signature_arity("ptr(u8)(i32)"), Some(1));
        assert_eq!(signature_arity("ptr(u8)(i32,i32)"), Some(2));
        assert_eq!(signature_arity("cptr(void)()"), Some(0));
        assert_eq!(signature_arity("i32(ptr(u64),ptr(u32))"), Some(2));
        assert_eq!(signature_arity("i32()"), Some(0));
        assert_eq!(signature_arity("i32(i32"), None);
    }

    #[test]
    fn pointer_return_arity_accepts_zero_two_and_rejects_mismatch() {
        let probe = |sig: &str, header: &str, body: &str| -> Value {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("native")).unwrap();
            std::fs::write(root.join("native/api.h"), header).unwrap();
            std::fs::write(root.join("native/host.c"), body).unwrap();
            let node = cj_node(
                "cj-push",
                "cj_push",
                "@C",
                "src/main.cj",
                9,
                json!({ "signature": sig }),
            );
            let gv = build_gv(root, vec![node], vec![]);
            gv.ffi
                .evidence_for(&gv, gv.nodes_by_id.get("cj-push").unwrap())["bindings"][0]
                .clone()
        };
        let valid_zero = probe(
            "(): CPointer<UInt8>",
            "uint8_t *cj_push(void);\n",
            "#include \"api.h\"\nuint8_t *host(void) { return cj_push(); }\n",
        );
        assert_eq!(valid_zero["status"], "confirmed", "{valid_zero:#}");
        let invalid_one = probe(
            "(): CPointer<UInt8>",
            "uint8_t *cj_push(void);\n",
            "#include \"api.h\"\nuint8_t *host(void) { return cj_push(1); }\n",
        );
        assert_eq!(invalid_one["status"], "unverified", "{invalid_one:#}");
        let valid_two = probe(
            "(x: Int32, y: Int32): CPointer<UInt8>",
            "uint8_t *cj_push(int32_t x, int32_t y);\n",
            "#include \"api.h\"\nuint8_t *host(void) { return cj_push(1, 2); }\n",
        );
        assert_eq!(valid_two["status"], "confirmed", "{valid_two:#}");
        let valid_one = probe(
            "(x: Int32): CPointer<UInt8>",
            "uint8_t *cj_push(int32_t x);\n",
            "#include \"api.h\"\nuint8_t *host(void) { return cj_push(1); }\n",
        );
        assert_eq!(valid_one["status"], "confirmed", "{valid_one:#}");
        let invalid_one_missing = probe(
            "(x: Int32): CPointer<UInt8>",
            "uint8_t *cj_push(int32_t x);\n",
            "#include \"api.h\"\nuint8_t *host(void) { return cj_push(); }\n",
        );
        assert_eq!(
            invalid_one_missing["status"], "unverified",
            "{invalid_one_missing:#}"
        );
        let invalid_two = probe(
            "(x: Int32, y: Int32): CPointer<UInt8>",
            "uint8_t *cj_push(int32_t x, int32_t y);\n",
            "#include \"api.h\"\nuint8_t *host(void) { return cj_push(1); }\n",
        );
        assert_eq!(invalid_two["status"], "unverified", "{invalid_two:#}");
    }

    fn cj_node(id: &str, name: &str, marker: &str, file: &str, line: u64, extra: Value) -> Value {
        let mut props = json!({
            "symbolKind": "function",
            "name": name,
            "sourcePath": file,
            "lineStart": line,
            "lineEnd": line + 2,
            "startLine": line,
            "endLine": line + 2,
            "visibility": "public",
            "abiMarker": marker,
            "declarationOnly": marker == "foreign",
            "signature": "(value: Int32): Int32",
        });
        if let (Some(dst), Some(src)) = (props.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        json!({"id": id, "kind": "symbol", "label": name, "properties": props})
    }

    fn build_gv(root: &Path, nodes: Vec<Value>, edges: Vec<Value>) -> GraphView {
        GraphView::build(&json!({
            "language": "cangjie",
            "root": root.to_string_lossy(),
            "graph": {"nodes": nodes, "edges": edges},
            "analysis": {"complete": true, "failedFiles": [], "reasons": []},
        }))
    }

    #[test]
    fn manifest_ffi_bidirectional_and_snapshot_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\nint32_t cj_push(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("bindings.json"),
            r#"{
              "project": ".",
              "files": ["native/gui.h", "native/display.c"],
              "bindings": [
                {"name":"measure","externalName":"gui_width","marker":"foreign","signature":"i32(i32)","header":"native/gui.h","definition":"native/display.c"},
                {"name":"pushCj","externalName":"cj_push","marker":"@C","signature":"i32(i32)","header":"native/gui.h"}
              ]
            }"#,
        )
        .unwrap();
        let measure = cj_node(
            "cj-measure",
            "measure",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let push = cj_node("cj-push", "pushCj", "@C", "src/main.cj", 9, json!({}));
        let render = json!({
            "id": "render", "kind": "symbol", "label": "render",
            "properties": {
                "symbolKind": "function", "name": "render", "sourcePath": "src/main.cj",
                "lineStart": 12, "lineEnd": 14, "startLine": 12, "endLine": 14
            }
        });
        let edge = json!({
            "type": "CALLS", "source": "render", "target": "cj-measure",
            "properties": {"reason": "cangjie-function-call", "confidence": 0.80, "line": 13}
        });
        let gv = build_gv(root, vec![measure, push, render, edge.clone()], vec![edge]);
        let target = gv.nodes_by_id.get("cj-measure").unwrap();
        let ffi = gv.ffi.evidence_for(&gv, target);
        assert!(ffi["status"] == "confirmed", "ffi={ffi:#}");
        assert_eq!(ffi["snapshotCurrent"], true);
        let binding = &ffi["bindings"][0];
        assert_eq!(binding["direction"], "cj_to_native");
        assert_eq!(binding["externalName"], "gui_width");
        assert_eq!(binding["status"], "confirmed");
        assert_eq!(binding["header"]["file"], "native/gui.h");
        assert_eq!(binding["definition"]["file"], "native/display.c");
        assert_eq!(binding["runtimeVerified"], false);
        assert_eq!(ffi["macroExpansion"], false);

        let push_node = gv.nodes_by_id.get("cj-push").unwrap();
        let ffi_push = gv.ffi.evidence_for(&gv, push_node);
        assert!(ffi_push["status"] == "confirmed", "ffi_push={ffi_push:#}");
        assert_eq!(ffi_push["bindings"][0]["direction"], "native_to_cj");
        assert_eq!(
            ffi_push["bindings"][0]["definition"]["role"],
            "cangjieDefinition"
        );
        assert_eq!(
            ffi_push["directions"]["nativeToCj"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // render 调用 foreign declaration：dependency 方向投影，不伪造 CALLS 跨语言边。
        let render_node = gv.nodes_by_id.get("render").unwrap();
        let dep = gv.ffi.evidence_for(&gv, render_node);
        assert!(dep["status"] == "dependency_confirmed", "dep={dep:#}");
        assert_eq!(
            dep["dependencies"][0]["direction"],
            "cj_to_native_dependency"
        );
        assert_eq!(dep["dependencies"][0]["externalName"], "gui_width");

        // 任一侧变化（native 文件）后旧索引拒绝确认。
        std::fs::write(
            root.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value + 1; }\n",
        )
        .unwrap();
        let stale = gv.ffi.evidence_for(&gv, target);
        assert_eq!(stale["status"], "stale");
        assert_eq!(stale["snapshotCurrent"], false);
        assert!(stale["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "ffiSnapshotStale" && g["blocking"] == true));
        assert_eq!(stale["bindings"][0]["status"], "stale");
    }

    #[test]
    fn header_declaration_is_not_definition_and_static_linkage_stays_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\nstatic int32_t internal_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(root.join("native/empty.c"), "/* no definition */\n").unwrap();
        std::fs::write(
            root.join("bindings.json"),
            r#"{
              "project": ".",
              "files": ["native/gui.h", "native/empty.c"],
              "bindings": [
                {"name":"measure","externalName":"gui_width","marker":"foreign","signature":"i32(i32)","header":"native/gui.h","definition":"native/empty.c"}
              ]
            }"#,
        )
        .unwrap();
        let measure = cj_node(
            "cj-measure",
            "measure",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let gv = build_gv(root, vec![measure], vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-measure").unwrap());
        assert!(ffi["status"] == "unverified", "ffi={ffi:#}");
        assert!(ffi["bindings"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("native definition"));

        // static/internal linkage 不允许确认。
        let dir2 = tempfile::tempdir().unwrap();
        let root2 = dir2.path();
        std::fs::create_dir_all(root2.join("native")).unwrap();
        std::fs::write(
            root2.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root2.join("native/display.c"),
            "static int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        std::fs::write(
            root2.join("bindings.json"),
            r#"{
              "project": ".",
              "files": ["native/gui.h", "native/display.c"],
              "bindings": [
                {"name":"measure","externalName":"gui_width","marker":"foreign","signature":"i32(i32)","header":"native/gui.h","definition":"native/display.c"}
              ]
            }"#,
        )
        .unwrap();
        let measure2 = cj_node(
            "cj-measure",
            "measure",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let gv2 = build_gv(root2, vec![measure2], vec![]);
        let ffi2 = gv2
            .ffi
            .evidence_for(&gv2, gv2.nodes_by_id.get("cj-measure").unwrap());
        assert!(ffi2["status"] == "unverified", "ffi2={ffi2:#}");
        let reason = ffi2["bindings"][0]["reason"].as_str().unwrap_or("");
        assert!(
            reason.contains("internal linkage") || reason.contains("native probe"),
            "{reason}"
        );
    }

    #[test]
    fn automatic_binding_without_manifest_and_platform_condition() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        let node = cj_node(
            "cj-measure",
            "gui_width",
            "foreign",
            "src/main.cj",
            5,
            json!({
                "condition": "@When[os == \"Linux\"]",
                "platformStatus": "known",
                "platforms": ["Linux"],
            }),
        );
        let gv = build_gv(root, vec![node], vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-measure").unwrap());
        assert!(ffi["status"] == "confirmed", "ffi={ffi:#}");
        let binding = &ffi["bindings"][0];
        assert_eq!(binding["bindingSource"], "automatic");
        assert_eq!(binding["platforms"], json!(["Linux"]));
        assert_eq!(binding["header"]["file"], "native/gui.h");
        assert_eq!(binding["definition"]["file"], "native/display.c");
    }

    #[test]
    fn ffi_zero_arg_signature_and_parse_error_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\nint32_t gui_zero(void);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value; }\nint32_t gui_zero(void) { return 1; }\n",
        )
        .unwrap();
        // unrelated malformed file: must not poison good bindings, but appears in diagnostics gap
        std::fs::write(
            root.join("native/broken_other.h"),
            "int32_t broken_symbol(\n",
        )
        .unwrap();
        let width = cj_node(
            "cj-width",
            "gui_width",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let zero = cj_node(
            "cj-zero",
            "gui_zero",
            "foreign",
            "src/main.cj",
            7,
            json!({"signature": "(): Int32"}),
        );
        let gv = build_gv(root, vec![width.clone(), zero.clone()], vec![]);
        let w = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-width").unwrap());
        assert!(w["status"] == "confirmed", "w={w:#}");
        assert_eq!(w["bindings"][0]["signature"], "i32(i32)");
        assert!(w["gaps"].as_array().unwrap().iter().any(|g| {
            g["kind"] == "ffiNativeParseDiagnostics"
                && g["blocking"] == false
                && g["fileErrorCount"].as_u64().unwrap_or(0) >= 1
        }));
        let z = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-zero").unwrap());
        assert!(z["status"] == "confirmed", "z={z:#}");
        assert_eq!(z["bindings"][0]["signature"], "i32()");

        // target-related bad file must still block confirmation
        let dir2 = tempfile::tempdir().unwrap();
        let root2 = dir2.path();
        std::fs::create_dir_all(root2.join("native")).unwrap();
        std::fs::write(
            root2.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root2.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        std::fs::write(
            root2.join("native/bad_related.h"),
            "int32_t gui_width(int32_t value;\n",
        )
        .unwrap();
        let node2 = cj_node(
            "cj-width",
            "gui_width",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let gv2 = build_gv(root2, vec![node2], vec![]);
        let blocked = gv2
            .ffi
            .evidence_for(&gv2, gv2.nodes_by_id.get("cj-width").unwrap());
        assert!(blocked["status"] == "unverified", "blocked={blocked:#}");
        let reason = blocked["bindings"][0]["reason"].as_str().unwrap_or("");
        assert!(reason.contains("target native file rejected"), "{reason}");
        assert!(reason.contains("bad_related.h"), "{reason}");
    }

    #[test]
    fn ffi_partial_parse_same_file_isolates_unrelated_errors_and_still_blocks_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        // 同一 header 内目标声明干净、另一个无关声明损坏：不能毒化目标，但错误仍进诊断。
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\nvoid broken_other( {\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        let node = cj_node(
            "cj-width",
            "gui_width",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let gv = build_gv(root, vec![node], vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-width").unwrap());
        assert!(ffi["status"] == "confirmed", "ffi={ffi:#}");
        assert!(ffi["gaps"].as_array().unwrap().iter().any(|g| {
            g["kind"] == "ffiNativeParseDiagnostics"
                && g["blocking"] == false
                && g["fileErrorCount"].as_u64().unwrap_or(0) >= 1
        }));

        // 同一文件内目标声明自身损坏：必须阻断该目标，并给出文件/行位置。
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value;\n",
        )
        .unwrap();
        let node2 = cj_node(
            "cj-width",
            "gui_width",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let gv2 = build_gv(root, vec![node2], vec![]);
        let blocked = gv2
            .ffi
            .evidence_for(&gv2, gv2.nodes_by_id.get("cj-width").unwrap());
        assert!(blocked["status"] == "unverified", "blocked={blocked:#}");
        let reason = blocked["bindings"][0]["reason"].as_str().unwrap_or("");
        assert!(reason.contains("target native file rejected"), "{reason}");
        assert!(reason.contains("native/gui.h"), "{reason}");
    }

    #[test]
    fn ffi_role_priority_excludes_examples_and_supports_declared_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::create_dir_all(root.join("examples/bad")).unwrap();
        std::fs::create_dir_all(root.join("platforms/ohos/snapshot")).unwrap();
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        // conflicting copies in independent example/platform snapshot must not steal budget/ambiguity
        std::fs::write(
            root.join("examples/bad/gui.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("examples/bad/display.c"),
            "int32_t gui_width(int32_t value) { return 2; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("platforms/ohos/snapshot/gui.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        let node = cj_node(
            "cj-width",
            "gui_width",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let gv = build_gv(root, vec![node.clone()], vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-width").unwrap());
        assert!(ffi["status"] == "confirmed", "ffi={ffi:#}");
        let roles = ffi["scan"]["roles"].as_array().unwrap();
        assert!(roles
            .iter()
            .any(|r| r["role"] == "project_native" && r["files"] == 2 && r["scanned"] == 2));
        let excluded = ffi["scan"]["excludedScopes"].as_array().unwrap();
        assert!(excluded
            .iter()
            .any(|e| e["prefix"] == "examples" && e["nativeFiles"] == 2));
        assert!(excluded.iter().any(|e| e["prefix"] == "platforms"));

        // explicit cjpm [ffi.c] path is scanned even outside native/
        let dir2 = tempfile::tempdir().unwrap();
        let root2 = dir2.path();
        std::fs::create_dir_all(root2.join("extra")).unwrap();
        std::fs::write(
            root2.join("cjpm.toml"),
            "[package]\nname=\"demo\"\n[ffi.c]\nextra = { path = \"./extra\" }\n",
        )
        .unwrap();
        std::fs::write(
            root2.join("extra/api.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root2.join("extra/api.c"),
            "int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        let gv2 = build_gv(root2, vec![node], vec![]);
        let ffi2 = gv2
            .ffi
            .evidence_for(&gv2, gv2.nodes_by_id.get("cj-width").unwrap());
        assert!(ffi2["status"] == "confirmed", "ffi2={ffi2:#}");
        let roles2 = ffi2["scan"]["roles"].as_array().unwrap();
        assert!(roles2
            .iter()
            .any(|r| r["role"] == "declared_ffi_path" && r["files"] == 2 && r["scanned"] == 2));
    }

    #[test]
    fn ffi_target_beyond_64_nodes_is_verified_on_demand() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        let mut nodes = Vec::new();
        for i in 0..70 {
            nodes.push(cj_node(
                &format!("cj-{i:02}"),
                &format!("ffi_symbol_{i:02}"),
                "foreign",
                "src/main.cj",
                5 + i as u64,
                json!({}),
            ));
        }
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t ffi_symbol_69(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/display.c"),
            "int32_t ffi_symbol_69(int32_t value) { return value; }\n",
        )
        .unwrap();
        let gv = build_gv(root, nodes, vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-69").unwrap());
        assert!(ffi["status"] == "confirmed", "ffi={ffi:#}");
        assert_eq!(ffi["bindings"][0]["externalName"], "ffi_symbol_69");
        assert!(ffi["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["kind"] != "ffiCangjieNodeBudgetExhausted"));
    }

    #[test]
    fn ffi_native_budget_truncation_has_blocking_gap() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        for i in 0..520 {
            std::fs::write(
                root.join(format!("native/native_{i:03}.h")),
                "/* empty */\n",
            )
            .unwrap();
        }
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t gui_width(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/display.c"),
            "int32_t gui_width(int32_t value) { return value; }\n",
        )
        .unwrap();
        let node = cj_node(
            "cj-width",
            "gui_width",
            "foreign",
            "src/main.cj",
            5,
            json!({}),
        );
        let gv = build_gv(root, vec![node], vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-width").unwrap());
        assert_eq!(ffi["scan"]["nativeFilesScanned"], 512);
        assert!(ffi["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "ffiPrimaryNativeScanIncomplete" && g["blocking"] == true));
    }

    #[test]
    fn c_export_native_callers_conditions_and_refusals() {
        // 正向：header 声明 + 源码 extern 声明 + 真实直接调用；extern 不抢占唯一 header。
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::write(
            root.join("native/gui.h"),
            "int32_t cj_push(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/use.c"),
            "extern int32_t cj_push(int32_t value);\nint32_t host(void) { return cj_push(7); }\n",
        )
        .unwrap();
        let push = cj_node("cj-push", "cj_push", "@C", "src/main.cj", 9, json!({}));
        let gv = build_gv(root, vec![push], vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-push").unwrap());
        assert!(ffi["status"] == "confirmed", "ffi={ffi:#}");
        let binding = &ffi["bindings"][0];
        assert_eq!(binding["status"], "confirmed");
        assert_eq!(binding["header"]["file"], "native/gui.h");
        assert_eq!(binding["nativeCallers"][0]["file"], "native/use.c");
        assert_eq!(binding["nativeCallers"][0]["line"], 2);
        assert_eq!(binding["nativeCallers"][0]["role"], "call");
        assert_eq!(binding["nativeCallers"][0]["macroWrapped"], false);
        assert_eq!(
            binding["nativeExternDeclarations"][0]["file"],
            "native/use.c"
        );
        assert_eq!(
            binding["nativeExternDeclarations"][0]["signature"],
            "i32(i32)"
        );

        // 宏包装：拒绝确认，不展开宏。
        let dir_macro = tempfile::tempdir().unwrap();
        let root_macro = dir_macro.path();
        std::fs::create_dir_all(root_macro.join("native")).unwrap();
        std::fs::write(
            root_macro.join("native/gui.h"),
            "int32_t cj_push(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root_macro.join("native/macro.c"),
            "#define CALL_PUSH(x) cj_push(x)\nint32_t host(int32_t v) { return CALL_PUSH(v); }\n",
        )
        .unwrap();
        let push_macro = cj_node("cj-push", "cj_push", "@C", "src/main.cj", 9, json!({}));
        let gv_macro = build_gv(root_macro, vec![push_macro], vec![]);
        let ffi_macro = gv_macro
            .ffi
            .evidence_for(&gv_macro, gv_macro.nodes_by_id.get("cj-push").unwrap());
        assert_eq!(ffi_macro["status"], "unverified", "ffi={ffi_macro:#}");
        assert!(ffi_macro["bindings"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("macro-wrapped"));
        assert!(ffi_macro["bindings"][0]["nativeCallers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["macroWrapped"] == true));

        // 平台条件：Cangjie Linux + native #ifdef _WIN32 不相交 -> 拒绝；Windows -> 确认并附条件。
        let dir_plat = tempfile::tempdir().unwrap();
        let root_plat = dir_plat.path();
        std::fs::create_dir_all(root_plat.join("native")).unwrap();
        std::fs::write(
            root_plat.join("native/gui.h"),
            "int32_t cj_push(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root_plat.join("native/use_win.c"),
            "#ifdef _WIN32\nint32_t host(void) { return cj_push(1); }\n#endif\n",
        )
        .unwrap();
        let linux_node = cj_node(
            "cj-push",
            "cj_push",
            "@C",
            "src/main.cj",
            9,
            json!({
                "condition": "@When[os == \"Linux\"]",
                "platformStatus": "known",
                "platforms": ["Linux"],
            }),
        );
        let gv_linux = build_gv(root_plat, vec![linux_node], vec![]);
        let ffi_linux = gv_linux
            .ffi
            .evidence_for(&gv_linux, gv_linux.nodes_by_id.get("cj-push").unwrap());
        assert_eq!(ffi_linux["status"], "unverified", "ffi={ffi_linux:#}");
        assert!(ffi_linux["bindings"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("platform"));

        let win_node = cj_node(
            "cj-push",
            "cj_push",
            "@C",
            "src/main.cj",
            9,
            json!({
                "condition": "@When[os == \"Windows\"]",
                "platformStatus": "known",
                "platforms": ["Windows"],
            }),
        );
        let gv_win = build_gv(root_plat, vec![win_node], vec![]);
        let ffi_win = gv_win
            .ffi
            .evidence_for(&gv_win, gv_win.nodes_by_id.get("cj-push").unwrap());
        assert!(ffi_win["status"] == "confirmed", "ffi={ffi_win:#}");
        assert_eq!(
            ffi_win["bindings"][0]["nativeCallers"][0]["platformStatus"],
            "known"
        );
        assert_eq!(
            ffi_win["bindings"][0]["nativeCallers"][0]["platforms"],
            json!(["Windows"])
        );
        assert_eq!(
            ffi_win["bindings"][0]["nativeCallers"][0]["condition"],
            "#ifdef _WIN32"
        );

        // caller 侧 extern 声明签名不匹配 -> 拒绝确认。
        let dir_sig = tempfile::tempdir().unwrap();
        let root_sig = dir_sig.path();
        std::fs::create_dir_all(root_sig.join("native")).unwrap();
        std::fs::write(
            root_sig.join("native/gui.h"),
            "int32_t cj_push(int32_t value);\n",
        )
        .unwrap();
        std::fs::write(
            root_sig.join("native/use_bad.c"),
            "extern int32_t cj_push(int64_t value);\n",
        )
        .unwrap();
        let push_sig = cj_node("cj-push", "cj_push", "@C", "src/main.cj", 9, json!({}));
        let gv_sig = build_gv(root_sig, vec![push_sig], vec![]);
        let ffi_sig = gv_sig
            .ffi
            .evidence_for(&gv_sig, gv_sig.nodes_by_id.get("cj-push").unwrap());
        assert_eq!(ffi_sig["status"], "unverified", "ffi={ffi_sig:#}");
        assert!(ffi_sig["bindings"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("signature"));

        // 仅源码侧 extern 声明 + 真实调用（无 header）：唯一签名匹配时同样确认并附调用证据。
        let dir_extern_only = tempfile::tempdir().unwrap();
        let root_extern_only = dir_extern_only.path();
        std::fs::create_dir_all(root_extern_only.join("native")).unwrap();
        std::fs::write(
            root_extern_only.join("native/use_only.c"),
            "extern int32_t cj_push(int32_t value);\nint32_t host(void) { return cj_push(5); }\n",
        )
        .unwrap();
        let push_extern = cj_node("cj-push", "cj_push", "@C", "src/main.cj", 9, json!({}));
        let gv_extern = build_gv(root_extern_only, vec![push_extern], vec![]);
        let ffi_extern = gv_extern
            .ffi
            .evidence_for(&gv_extern, gv_extern.nodes_by_id.get("cj-push").unwrap());
        assert!(ffi_extern["status"] == "confirmed", "ffi={ffi_extern:#}");
        assert_eq!(
            ffi_extern["bindings"][0]["header"]["file"],
            "native/use_only.c"
        );
        assert_eq!(ffi_extern["bindings"][0]["nativeCallers"][0]["line"], 2);
        assert_eq!(
            ffi_extern["bindings"][0]["nativeExternDeclarations"][0]["line"],
            1
        );

        // 定宽标量 + 单层标量指针的真实 CJGUI 形状：UInt64/Float64/CPointer<UInt64>。
        let dir_ptr = tempfile::tempdir().unwrap();
        let root_ptr = dir_ptr.path();
        std::fs::create_dir_all(root_ptr.join("native")).unwrap();
        std::fs::write(
            root_ptr.join("native/gui.h"),
            "int32_t cjgui_poll(uint64_t session, double *outValue, uint32_t *outWidth);\n",
        )
        .unwrap();
        std::fs::write(
            root_ptr.join("native/use_ptr.c"),
            "extern int32_t cjgui_poll(uint64_t session, double *outValue, uint32_t *outWidth);\nint32_t host(uint64_t session, double *outValue, uint32_t *outWidth) {\n    return cjgui_poll(session, outValue, outWidth);\n}\n",
        )
        .unwrap();
        let poll = cj_node(
            "cj-poll",
            "cjgui_poll",
            "@C",
            "src/main.cj",
            12,
            json!({
                "signature": "(session: UInt64, outValue: CPointer<Float64>, outWidth: CPointer<UInt32>): Int32",
            }),
        );
        let gv_ptr = build_gv(root_ptr, vec![poll], vec![]);
        let ffi_ptr = gv_ptr
            .ffi
            .evidence_for(&gv_ptr, gv_ptr.nodes_by_id.get("cj-poll").unwrap());
        assert!(ffi_ptr["status"] == "confirmed", "ffi={ffi_ptr:#}");
        assert_eq!(
            ffi_ptr["bindings"][0]["signature"],
            "i32(u64,ptr(f64),ptr(u32))"
        );
    }
    #[test]
    fn b2_ffi_rework_const_macro_call_precision_and_platform() {
        let probe = |marker: &str,
                     sig: Option<&str>,
                     header: Option<&str>,
                     body: Option<&str>,
                     ext: &str|
         -> Value {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("native")).unwrap();
            if let Some(header) = header {
                std::fs::write(root.join("native/api.h"), header).unwrap();
            }
            if let Some(body) = body {
                std::fs::write(root.join(format!("native/host.{ext}")), body).unwrap();
            }
            let extra = sig
                .map(|s| json!({"signature": s}))
                .unwrap_or_else(|| json!({}));
            let node = cj_node("cj-push", "cj_push", marker, "src/main.cj", 9, extra);
            let gv = build_gv(root, vec![node], vec![]);
            let ffi = gv
                .ffi
                .evidence_for(&gv, gv.nodes_by_id.get("cj-push").unwrap());
            ffi["bindings"][0].clone()
        };
        let inc = "#include <stdint.h>\n#include \"api.h\"\n";
        let call = "int32_t host(void) { return cj_push(7); }\n";
        let export_sig = |p: &str| format!("(v: {p}): Int32");
        // 普通正向基线。
        let ok = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some(&format!("{inc}{call}")),
            "c",
        );
        assert_eq!(ok["status"], "confirmed", "{ok:#}");

        // const 指针参数/返回/声明冲突一律 unverified。
        let const_param = probe(
            "@C",
            Some(&export_sig("CPointer<UInt8>")),
            Some("int32_t cj_push(const uint8_t *p);\n"),
            None,
            "c",
        );
        assert_eq!(const_param["status"], "unverified", "{const_param:#}");
        let const_post = probe(
            "@C",
            Some(&export_sig("CPointer<UInt8>")),
            Some("int32_t cj_push(uint8_t const *p);\n"),
            None,
            "c",
        );
        assert_eq!(const_post["status"], "unverified", "{const_post:#}");
        let const_ret = probe(
            "foreign",
            Some("( ): CPointer<UInt8>"),
            Some("const uint8_t *cj_push(void);\n"),
            Some("const uint8_t *cj_push(void) { return 0; }\n"),
            "c",
        );
        assert_eq!(const_ret["status"], "unverified", "{const_ret:#}");
        let decl_conflict = probe(
            "foreign",
            Some("(p: CPointer<UInt8>): Unit"),
            Some("void cj_push(const uint8_t *p);\n"),
            Some("void cj_push(uint8_t *p) {}\n"),
            "c",
        );
        assert_eq!(decl_conflict["status"], "unverified", "{decl_conflict:#}");
        assert!(decl_conflict["reason"]
            .as_str()
            .unwrap_or("")
            .contains("signature"));

        // 宏：DROP 包裹调用、PTR 隐藏双指针、宏重命名目标均 unverified；宏字符串不误伤。
        let drop_macro = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some(&format!(
                "{inc}#define DROP(x) 0\nint32_t host(void) {{ return DROP(cj_push(7)); }}\n"
            )),
            "c",
        );
        assert_eq!(drop_macro["status"], "unverified", "{drop_macro:#}");
        assert!(drop_macro["reason"]
            .as_str()
            .unwrap_or("")
            .contains("macro-wrapped"));
        let hidden_star = probe(
            "@C",
            Some(&export_sig("CPointer<UInt8>")),
            Some("#define PTR *\nint32_t cj_push(uint8_t *PTR);\n"),
            None,
            "c",
        );
        assert_eq!(hidden_star["status"], "unverified", "{hidden_star:#}");
        let renamed = probe(
            "foreign",
            Some("(v: Int32): Int32"),
            Some("int32_t cj_push(int32_t value);\n"),
            Some("#define cj_push another_symbol\nint32_t cj_push(int32_t v) { return v; }\n"),
            "c",
        );
        assert_eq!(renamed["status"], "unverified", "{renamed:#}");
        let macro_string = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some(&format!("{inc}#define NAME \"cj_push\"\n{call}")),
            "c",
        );
        assert_eq!(macro_string["status"], "confirmed", "{macro_string:#}");

        // 调用点精度：arity/遮蔽/局部错误 extern。
        let arity = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some(&format!(
                "{inc}int32_t host(void) {{ return cj_push(7, 8); }}\n"
            )),
            "c",
        );
        assert_eq!(arity["status"], "unverified", "{arity:#}");
        assert!(arity["reason"].as_str().unwrap_or("").contains("arity"));
        let shadow = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some(&format!(
                "{inc}int32_t host(int32_t (*cj_push)(int32_t)) {{ return cj_push(1); }}\n"
            )),
            "c",
        );
        assert_eq!(shadow["status"], "unverified", "{shadow:#}");
        assert!(shadow["nativeCallers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["role"] != "call"));
        let local_extern = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some("int32_t host(void) { extern int32_t cj_push(int64_t x); return cj_push(1); }\n"),
            "c",
        );
        assert_eq!(local_extern["status"], "unverified", "{local_extern:#}");

        // 条件编译：嵌套未知宏、__cplusplus && _WIN32、#else 均保守降级；匹配平台正向。
        let nested_unknown = {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("native")).unwrap();
            std::fs::write(
                root.join("native/api.h"),
                "int32_t cj_push(int32_t value);\n",
            )
            .unwrap();
            std::fs::write(
                root.join("native/host.c"),
                "#include <stdint.h>\n#include \"api.h\"\n#ifdef _WIN32\n#if defined(FEATURE)\nint32_t host(void) { return cj_push(1); }\n#endif\n#endif\n",
            )
            .unwrap();
            let node = cj_node(
                "cj-push",
                "cj_push",
                "@C",
                "src/main.cj",
                9,
                json!({
                    "signature": "(value: Int32): Int32",
                    "condition": "@When[os == \"Linux\"]",
                    "platformStatus": "known",
                    "platforms": ["Linux"],
                }),
            );
            let gv = build_gv(root, vec![node], vec![]);
            gv.ffi
                .evidence_for(&gv, gv.nodes_by_id.get("cj-push").unwrap())["bindings"][0]
                .clone()
        };
        assert_eq!(nested_unknown["status"], "unverified", "{nested_unknown:#}");
        assert!(nested_unknown["reason"]
            .as_str()
            .unwrap_or("")
            .contains("platform"));

        // C++：extern "C" 源码声明 + 调用可确认；namespace 内无 C linkage 声明不可确认。
        let cpp_ok = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some(&format!("extern \"C\" int32_t cj_push(int32_t x);\n{call}")),
            "cpp",
        );
        assert_eq!(cpp_ok["status"], "confirmed", "{cpp_ok:#}");
        let cpp_local = probe(
            "@C",
            Some(&export_sig("Int32")),
            Some("int32_t cj_push(int32_t value);\n"),
            Some("namespace demo { int32_t host(void) { return cj_push(1); } }\n"),
            "cpp",
        );
        assert_eq!(cpp_local["status"], "unverified", "{cpp_local:#}");
        let cpp_win = {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("native")).unwrap();
            std::fs::write(
                root.join("native/api.h"),
                "int32_t cj_push(int32_t value);\n",
            )
            .unwrap();
            std::fs::write(
                root.join("native/host.cpp"),
                "#include \"api.h\"\nextern \"C\" int32_t cj_push(int32_t value);\n#if defined(__cplusplus) && defined(_WIN32)\nint32_t host(void) { return cj_push(1); }\n#endif\n",
            )
            .unwrap();
            let node = cj_node(
                "cj-push",
                "cj_push",
                "@C",
                "src/main.cj",
                9,
                json!({
                    "signature": "(value: Int32): Int32",
                    "condition": "@When[os == \"Linux\"]",
                    "platformStatus": "known",
                    "platforms": ["Linux"],
                }),
            );
            let gv = build_gv(root, vec![node], vec![]);
            gv.ffi
                .evidence_for(&gv, gv.nodes_by_id.get("cj-push").unwrap())["bindings"][0]
                .clone()
        };
        assert_eq!(cpp_win["status"], "unverified", "{cpp_win:#}");
        assert!(cpp_win["reason"]
            .as_str()
            .unwrap_or("")
            .contains("platform"));

        // 显式 manifest signature 与 Cangjie/native 冲突：impact 也必须 unverified。
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::write(root.join("native/api.h"), "int32_t cj_push(uint8_t *v);\n").unwrap();
        std::fs::write(
            root.join("native/host.c"),
            "int32_t host(uint8_t *v) { return cj_push(v); }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("bindings.json"),
            r#"{"project":".","files":["native/api.h","native/host.c"],"bindings":[{"marker":"@C","name":"cj_push","signature":"i32(ptr(i64))","header":"native/api.h","definition":"src/main.cj"}]}"#,
        )
        .unwrap();
        let node = cj_node(
            "cj-push",
            "cj_push",
            "@C",
            "src/main.cj",
            9,
            json!({"signature": "(v: CPointer<UInt8>): Int32"}),
        );
        let gv = build_gv(root, vec![node], vec![]);
        let ffi = gv
            .ffi
            .evidence_for(&gv, gv.nodes_by_id.get("cj-push").unwrap());
        assert_eq!(ffi["status"], "unverified", "ffi={ffi:#}");
        assert!(ffi["bindings"][0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("manifest signature"));
    }

    #[cfg(all(
        feature = "tree-sitter-cangjie",
        feature = "tree-sitter-c",
        feature = "tree-sitter-cpp",
        feature = "tree-sitter-objc",
        feature = "tree-sitter-arkts"
    ))]
    fn ffi_typedef_case(
        files: &[(&str, &str)],
        cj_name: &str,
        external: &str,
        marker: &str,
        cj_sig: &str,
        manifest_files: Option<&[&str]>,
    ) -> (tempfile::TempDir, GraphView, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        for (rel, content) in files {
            let path = root.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, content).unwrap();
        }
        if let Some(mfiles) = manifest_files {
            let manifest = json!({
                "project": ".",
                "files": mfiles,
                "bindings": [{
                    "name": cj_name,
                    "externalName": external,
                    "marker": marker,
                    "header": "native/api.h",
                    "definition": if marker == "foreign" { json!("native/host.c") } else { json!("src/main.cj") },
                }]
            });
            std::fs::write(root.join("bindings.json"), manifest.to_string()).unwrap();
        }
        let extra = json!({ "signature": cj_sig });
        let node = cj_node("cj-target", cj_name, marker, "src/main.cj", 5, extra);
        let gv = build_gv(root, vec![node], vec![]);
        (dir, gv, "cj-target".to_string())
    }

    #[cfg(all(
        feature = "tree-sitter-cangjie",
        feature = "tree-sitter-c",
        feature = "tree-sitter-cpp",
        feature = "tree-sitter-objc",
        feature = "tree-sitter-arkts"
    ))]
    #[test]
    fn ffi_typedef_positive_expansion_and_const_preservation() {
        // 1) `typedef uint64_t Handle;` 参数与返回匹配 UInt64（显式 manifest）。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                (
                    "native/api.h",
                    "#include <stdint.h>\ntypedef uint64_t Handle;\nHandle cj_measure(Handle h);\n",
                ),
                (
                    "native/host.c",
                    "#include \"api.h\"\nHandle cj_measure(Handle h) { return h; }\n",
                ),
            ],
            "measure",
            "cj_measure",
            "foreign",
            "(h: UInt64): UInt64",
            Some(&["native/api.h", "native/host.c"]),
        );
        let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
        assert_eq!(out["status"], "confirmed", "positive 1: {out:#}");

        // 2) 指针入参 `Handle *outHandle` 匹配 CPointer<UInt64>（automatic 无清单）。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                ("native/api.h", "#include <stdint.h>\ntypedef uint64_t Handle;\nuint32_t cj_poll(Handle *outHandle);\n"),
                ("native/host.c", "#include \"api.h\"\nuint32_t cj_poll(Handle *outHandle) { *outHandle = 0; return 0; }\n"),
            ],
            "cj_poll", "cj_poll", "foreign", "(outHandle: CPointer<UInt64>): UInt32", None,
        );
        let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
        assert_eq!(out["status"], "confirmed", "positive 2 (auto): {out:#}");

        // 3) `const Handle *` 保留 const（canonical 为 cptr(u64)），与可变 CPointer<UInt64> 不误判相等。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                ("native/api.h", "typedef uint64_t Handle;\nuint32_t cj_use(const Handle *inHandle);\n"),
                ("native/host.c", "typedef uint64_t Handle;\nuint32_t cj_use(const Handle *inHandle) { (void)inHandle; return 0; }\n"),
            ],
            "useH", "cj_use", "foreign", "(inHandle: CPointer<UInt64>): UInt32", Some(&["native/api.h", "native/host.c"]),
        );
        let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
        assert_eq!(
            out["status"], "unverified",
            "const must not equal mutable CPointer: {out:#}"
        );
        let nf = &out["bindings"][0]["nativeFacts"];
        assert!(
            nf.as_array()
                .unwrap()
                .iter()
                .all(|f| f["signature"] == "u32(cptr(u64))"),
            "nativeFacts={nf:#}"
        );

        // 4) 多跳链式 typedef（A -> B -> C -> uint32_t）匹配 UInt32。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                (
                    "native/api.h",
                    "typedef uint32_t A;\ntypedef A B;\ntypedef B C;\nC cj_chain(C x);\n",
                ),
                (
                    "native/host.c",
                    "#include \"api.h\"\nC cj_chain(C x) { return x; }\n",
                ),
            ],
            "chain",
            "cj_chain",
            "foreign",
            "(x: UInt32): UInt32",
            Some(&["native/api.h", "native/host.c"]),
        );
        assert_eq!(
            gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap())["status"],
            "confirmed"
        );

        // 5) 单层指针 typedef `typedef void *Opaque;` 匹配 `CPointer<Unit>`。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                (
                    "native/api.h",
                    "typedef void *Opaque;\nOpaque cj_opaque(Opaque p);\n",
                ),
                (
                    "native/host.c",
                    "#include \"api.h\"\nOpaque cj_opaque(Opaque p) { return p; }\n",
                ),
            ],
            "opaque",
            "cj_opaque",
            "foreign",
            "(p: CPointer<Unit>): CPointer<Unit>",
            Some(&["native/api.h", "native/host.c"]),
        );
        assert_eq!(
            gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap())["status"],
            "confirmed"
        );

        // 显式分别构造两种固定底层 enum 的声明+定义，避免字符串裁剪歧义。
        let cases_fixed = [
            (
                "typedef enum : int32_t { A = 0 } FixedStatus;\nFixedStatus cj_fixed(FixedStatus s);\n",
                "typedef enum : int32_t { A = 0 } FixedStatus;\nFixedStatus cj_fixed(FixedStatus s) { return s; }\n",
                "(s: Int32): Int32",
            ),
            (
                "typedef enum FixedTag : uint32_t { A = 0 } FixedU32;\nFixedU32 cj_fixed(FixedU32 s);\n",
                "typedef enum FixedTag : uint32_t { A = 0 } FixedU32;\nFixedU32 cj_fixed(FixedU32 s) { return s; }\n",
                "(s: UInt32): UInt32",
            ),
        ];
        for (decl, def, cjsig) in cases_fixed {
            let (_d, gv, id) = ffi_typedef_case(
                &[("native/api.h", decl), ("native/host.c", def)],
                "fixed",
                "cj_fixed",
                "foreign",
                cjsig,
                Some(&["native/api.h", "native/host.c"]),
            );
            let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
            assert_eq!(
                out["status"], "confirmed",
                "fixed enum positive ({cjsig}): {out:#}"
            );
        }

        // 7) @C 导出方向：native header 用标量 typedef，Cangjie 用 UInt64，确认 native_to_cj。
        let (_d, gv, id) = ffi_typedef_case(
            &[(
                "native/api.h",
                "typedef uint64_t Handle;\nuint64_t cj_push(Handle h);\n",
            )],
            "cj_push",
            "cj_push",
            "@C",
            "(h: UInt64): UInt64",
            None,
        );
        let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
        assert_eq!(out["status"], "confirmed", "positive @C typedef: {out:#}");

        // 8) VoidAlias -> void 返回匹配 Cangjie Unit 返回。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                (
                    "native/api.h",
                    "typedef void VoidAlias;\nVoidAlias cj_reset(void);\n",
                ),
                (
                    "native/host.c",
                    "#include \"api.h\"\nVoidAlias cj_reset(void) {}\n",
                ),
            ],
            "reset",
            "cj_reset",
            "foreign",
            "(): Unit",
            Some(&["native/api.h", "native/host.c"]),
        );
        assert_eq!(
            gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap())["status"],
            "confirmed"
        );
    }

    #[cfg(all(
        feature = "tree-sitter-cangjie",
        feature = "tree-sitter-c",
        feature = "tree-sitter-cpp",
        feature = "tree-sitter-objc",
        feature = "tree-sitter-arkts"
    ))]
    #[test]
    fn ffi_typedef_local_include_expansion_and_stale_on_included_header_edit() {
        // types.h 不在 bindings.json files 中，仅被 api.h / host.c 双引号包含：
        // 初始必须 confirmed；编辑 types.h 后旧快照必须 stale，冷重建后必须 unverified（不服务旧 ABI）。
        let (dir, gv, id) = ffi_typedef_case(
            &[
                ("native/types.h", "#ifndef LOCAL_TYPES_H\n#define LOCAL_TYPES_H\ntypedef uint64_t Handle;\n#endif\n"),
                ("native/api.h", "#include \"types.h\"\nHandle cj_measure(Handle h);\n"),
                ("native/host.c", "#include \"types.h\"\nHandle cj_measure(Handle h) { return h; }\n"),
            ],
            "measure", "cj_measure", "foreign", "(h: UInt64): UInt64", Some(&["native/api.h", "native/host.c"]),
        );
        let target = gv.nodes_by_id.get(&id).unwrap();
        let before = gv.ffi.evidence_for(&gv, target);
        assert_eq!(before["status"], "confirmed", "before edit: {before:#}");
        assert_eq!(before["snapshotCurrent"], true);

        std::fs::write(
            dir.path().join("native/types.h"),
            "#ifndef LOCAL_TYPES_H\n#define LOCAL_TYPES_H\ntypedef uint32_t Handle;\n#endif\n",
        )
        .unwrap();
        let stale = gv.ffi.evidence_for(&gv, target);
        assert_eq!(
            stale["status"], "stale",
            "after editing included typedef header: {stale:#}"
        );
        assert_eq!(stale["snapshotCurrent"], false);
        assert_eq!(stale["bindings"][0]["status"], "stale");
        assert!(stale["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "ffiSnapshotStale"));

        // 冷重建独立证明：不依赖 stale 保护也不会用旧 u64 误确认新 u32。
        let gv_cold = build_gv(
            dir.path(),
            vec![cj_node(
                "cj-target",
                "measure",
                "foreign",
                "src/main.cj",
                5,
                json!({"signature": "(h: UInt64): UInt64"}),
            )],
            vec![],
        );
        let cold = gv_cold
            .ffi
            .evidence_for(&gv_cold, gv_cold.nodes_by_id.get(&id).unwrap());
        assert_eq!(
            cold["status"], "unverified",
            "cold rebuild after typedef change: {cold:#}"
        );

        // types.h 同时也在 bindings.json files（shared_macros 已含其 guard 宏）时仍透明且可确认。
        let (_d3, gv3, id3) = ffi_typedef_case(
            &[
                ("native/types.h", "#ifndef SHARED_TYPES_H\n#define SHARED_TYPES_H\ntypedef uint64_t Handle;\n#endif\n"),
                ("native/api.h", "#include \"types.h\"\nHandle cj_shared(Handle h);\n"),
                ("native/host.c", "#include \"types.h\"\nHandle cj_shared(Handle h) { return h; }\n"),
            ],
            "shared", "cj_shared", "foreign", "(h: UInt64): UInt64", Some(&["native/types.h", "native/api.h", "native/host.c"]),
        );
        let out3 = gv3
            .ffi
            .evidence_for(&gv3, gv3.nodes_by_id.get(&id3).unwrap());
        assert_eq!(
            out3["status"], "confirmed",
            "guard macro already in shared_macros: {out3:#}"
        );

        // 传递 include（depth 2：api.h -> mid.h -> deep_types.h）编辑最深头同样触发 stale。
        let (dir2, gv2, id2) = ffi_typedef_case(
            &[
                ("native/deep_types.h", "typedef uint16_t DeepT;\n"),
                ("native/mid.h", "#include \"deep_types.h\"\n"),
                (
                    "native/api.h",
                    "#include \"mid.h\"\nDeepT cj_deep(DeepT v);\n",
                ),
                (
                    "native/host.c",
                    "#include \"mid.h\"\nDeepT cj_deep(DeepT v) { return v; }\n",
                ),
            ],
            "deep",
            "cj_deep",
            "foreign",
            "(v: UInt16): UInt16",
            Some(&["native/api.h", "native/host.c"]),
        );
        let t2 = gv2.nodes_by_id.get(&id2).unwrap();
        assert_eq!(gv2.ffi.evidence_for(&gv2, t2)["status"], "confirmed");
        std::fs::write(
            dir2.path().join("native/deep_types.h"),
            "typedef uint32_t DeepT;\n",
        )
        .unwrap();
        assert_eq!(gv2.ffi.evidence_for(&gv2, t2)["status"], "stale");
    }

    #[cfg(all(
        feature = "tree-sitter-cangjie",
        feature = "tree-sitter-c",
        feature = "tree-sitter-cpp",
        feature = "tree-sitter-objc",
        feature = "tree-sitter-arkts"
    ))]
    #[test]
    fn ffi_typedef_unscoped_enum_reason_and_soundness_counterexamples() {
        // 普通未标定宽 C enum vs Int32：unverified 且 reason 含 c_enum_underlying_type_abi_unknown。
        for (header, cjsig) in [
            (
                "typedef enum { A = 0, B = 1 } Status;\nStatus cj_op(Status s);\n",
                "(s: Int32): Int32",
            ),
            (
                "typedef enum { A = 0, B = 1 } Status;\nint32_t cj_op(Status s);\n",
                "(s: Int32): Int32",
            ),
            (
                "typedef enum { A = 0, B = 1 } Status;\nStatus cj_op(int32_t s);\n",
                "(s: Int32): Int32",
            ),
        ] {
            let def = header.replace(";\n", " { return 0; }\n");
            // 对返回标量或 enum 的函数体只需存在定义事实（签名不匹配/enum 拒绝已足够 unverified）；
            // 用独立可解析定义文本避免多余分号。
            let def_clean = match header {
                h if h.contains("Status cj_op(Status s);") => {
                    "typedef enum { A = 0, B = 1 } Status;\nStatus cj_op(Status s) { return s; }\n"
                }
                h if h.contains("int32_t cj_op") => {
                    "typedef enum { A = 0, B = 1 } Status;\nint32_t cj_op(Status s) { return 0; }\n"
                }
                _ => {
                    "typedef enum { A = 0, B = 1 } Status;\nStatus cj_op(int32_t s) { return 0; }\n"
                }
            };
            let _ = def;
            let (_d, gv, id) = ffi_typedef_case(
                &[("native/api.h", header), ("native/host.c", def_clean)],
                "op",
                "cj_op",
                "foreign",
                cjsig,
                Some(&["native/api.h", "native/host.c"]),
            );
            let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
            let binding = &out["bindings"][0];
            assert_eq!(
                binding["status"], "unverified",
                "enum binding must be unverified: {binding:#}"
            );
            assert_eq!(out["status"], "unverified");
            let reason = binding["reason"].as_str().unwrap_or("");
            assert!(
                reason.contains("c_enum_underlying_type_abi_unknown"),
                "reason must surface enum ABI reason, got: {reason}"
            );
        }

        // 通用反例组：全部保持 unverified。
        let neg_cases = [
            (
                "double pointer via typedef",
                "typedef uint32_t *U32Ptr;\nvoid cj_op(U32Ptr *pp);\n",
                "void cj_op(uint32_t **pp) {}\n",
                "(pp: CPointer<UInt32>): Unit",
            ),
            (
                "preproc guarded typedef",
                "#ifdef FOO\ntypedef uint64_t H;\n#endif\nvoid cj_op(H h);\n",
                "void cj_op(uint64_t h) {}\n",
                "(h: UInt64): Unit",
            ),
            (
                "conflicting duplicate typedef",
                "typedef uint32_t H;\ntypedef uint64_t H;\nvoid cj_op(H h);\n",
                "void cj_op(uint32_t h) {}\n",
                "(h: UInt64): Unit",
            ),
            (
                "cyclic typedef",
                "typedef B H;\ntypedef H B;\nvoid cj_op(H h);\n",
                "void cj_op(uint64_t h) {}\n",
                "(h: UInt64): Unit",
            ),
            (
                "struct typedef",
                "typedef struct { uint32_t x; } S;\nvoid cj_op(S s);\n",
                "void cj_op(S s) {}\n",
                "(s: UInt32): Unit",
            ),
            (
                "union typedef",
                "typedef union { uint32_t u; } U;\nvoid cj_op(U u);\n",
                "void cj_op(U u) {}\n",
                "(u: UInt32): Unit",
            ),
            (
                "function pointer typedef",
                "typedef int32_t (*Fn)(int32_t);\nvoid cj_op(Fn cb);\n",
                "void cj_op(Fn cb) {}\n",
                "(cb: UInt32): Unit",
            ),
            (
                "const mismatch typedef pointer",
                "typedef const uint32_t *CP;\nvoid cj_op(CP p);\n",
                "void cj_op(CP p) {}\n",
                "(p: CPointer<UInt32>): Unit",
            ),
            (
                "macro expanded typedef",
                "#define U64M uint64_t\ntypedef U64M H;\nvoid cj_op(H h);\n",
                "void cj_op(uint64_t h) {}\n",
                "(h: UInt64): Unit",
            ),
        ];
        for (label, header, def, cjsig) in neg_cases {
            let (_d, gv, id) = ffi_typedef_case(
                &[("native/api.h", header), ("native/host.c", def)],
                "op",
                "cj_op",
                "foreign",
                cjsig,
                Some(&["native/api.h", "native/host.c"]),
            );
            let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
            assert_eq!(
                out["status"], "unverified",
                "case [{label}] expected unverified: {out:#}"
            );
            assert_eq!(out["bindings"][0]["status"], "unverified", "case [{label}]");
        }

        // ObjC Block typedef（.m 文件）：unverified。
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("native")).unwrap();
            std::fs::write(
                root.join("native/api.h"),
                "typedef int (^Block)(int);\nvoid cj_op(Block b);\n",
            )
            .unwrap();
            std::fs::write(
                root.join("native/host.m"),
                "typedef int (^Block)(int);\nvoid cj_op(Block b) {}\n",
            )
            .unwrap();
            let node = cj_node(
                "cj-target",
                "op",
                "foreign",
                "src/main.cj",
                5,
                json!({"signature": "(b: UInt32): Unit"}),
            );
            let gv = build_gv(root, vec![node], vec![]);
            let out = gv
                .ffi
                .evidence_for(&gv, gv.nodes_by_id.get("cj-target").unwrap());
            assert_eq!(
                out["status"], "unverified",
                "block typedef must be unverified: {out:#}"
            );
        }

        // 路径逃逸 include `#include "../../outside.h"`：outside.h 内容若被读取恰好会拼出匹配的 UInt64 签名，
        // 故 unverified 能直接证明 root 外头文件从未被读取用于 typedef 展开。
        {
            let outer = tempfile::tempdir().unwrap();
            std::fs::write(
                outer.path().join("outside.h"),
                "typedef uint64_t EscapeH;\n",
            )
            .unwrap();
            let root = outer.path().join("proj");
            std::fs::create_dir_all(root.join("native")).unwrap();
            std::fs::write(
                root.join("native/api.h"),
                "#include \"../../outside.h\"\nEscapeH cj_esc(EscapeH x);\n",
            )
            .unwrap();
            std::fs::write(
                root.join("native/host.c"),
                "#include \"api.h\"\nEscapeH cj_esc(EscapeH x) { return x; }\n",
            )
            .unwrap();
            let node = cj_node(
                "cj-target",
                "esc",
                "foreign",
                "src/main.cj",
                5,
                json!({"signature": "(x: UInt64): UInt64"}),
            );
            let gv = build_gv(&root, vec![node], vec![]);
            let out = gv
                .ffi
                .evidence_for(&gv, gv.nodes_by_id.get("cj-target").unwrap());
            assert_eq!(
                out["status"], "unverified",
                "escaping include must never be verified: {out:#}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn ffi_stamp_follows_symlink_before_parent_component() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native/actual/sub")).unwrap();
        std::os::unix::fs::symlink("actual/sub", root.join("native/link")).unwrap();
        std::fs::write(root.join("native/api.h"), "#include \"link/../types.h\"\n").unwrap();
        std::fs::write(root.join("native/types.h"), "typedef int32_t T;\n").unwrap();
        let target = root.join("native/actual/types.h");
        std::fs::write(&target, "typedef uint64_t T;\n").unwrap();
        std::fs::write(
            root.join("bindings.json"),
            r#"{"project":".","files":["native/api.h"],"bindings":[]}"#,
        )
        .unwrap();
        let stamp = native_snapshot_stamp(root);
        // 清单外的同名文件不应改变快照，真正的依赖必须改变快照。
        std::fs::write(root.join("native/types.h"), "typedef int16_t T;\n").unwrap();
        assert_eq!(stamp, native_snapshot_stamp(root));
        std::fs::write(target, "typedef uint32_t T;\n").unwrap();
        assert_ne!(stamp, native_snapshot_stamp(root));
    }

    #[test]
    fn ffi_reactivated_guard_and_raw_literal_preserve_macro_evidence() {
        for (header, body, includes) in [
            (
                "native/mid.hpp",
                "const char *s=R\"tag( \" /* )tag\";\n#define PP *x\n",
                "#include \"mid.hpp\"\n",
            ),
            (
                "native/wrap.h",
                "#ifndef FOO_H\n#define FOO_H\n#define PP *x\n#endif\n",
                "#define FOO_H\n#include \"wrap.h\"\n#undef FOO_H\n#include \"wrap.h\"\n",
            ),
        ] {
            let api = format!("{includes}void cj_op(int32_t PP);\n");
            let (_dir, gv, id) = ffi_typedef_case(
                &[
                    (header, body),
                    ("native/api.h", &api),
                    (
                        "native/host.c",
                        "#include \"api.h\"\nvoid cj_op(int32_t PP) {}\n",
                    ),
                ],
                "op",
                "cj_op",
                "foreign",
                "(x: Int32): Unit",
                Some(&["native/api.h", "native/host.c"]),
            );
            let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
            assert_eq!(out["status"], "unverified", "{header}: {out:#}");
        }
    }

    #[test]
    fn ffi_rework_m5_warm_snapshot_edit_restore_delete_create_stamps() {
        // 1) 传递 `api.h -> mid.hpp -> #include"types.h"`（零空白 include）：同一 Index 实例上反复查询，
        //    编辑/删除/恢复/重建创建均正确反映 stamp 新鲜度。
        let (dir, gv, id) = ffi_typedef_case(
            &[
                ("native/types.h", "typedef uint64_t Handle;\n"),
                (
                    "native/mid.hpp",
                    "const char *s=R\"( \" /* )\";\n#include\"types.h\"\n",
                ),
                (
                    "native/api.h",
                    "#include \"mid.hpp\"\nHandle cj_measure(Handle h);\n",
                ),
                (
                    "native/host.c",
                    "#include \"api.h\"\nHandle cj_measure(Handle h) { return h; }\n",
                ),
            ],
            "measure",
            "cj_measure",
            "foreign",
            "(h: UInt64): UInt64",
            Some(&["native/api.h", "native/host.c"]),
        );
        let root = dir.path();
        let target = gv.nodes_by_id.get(&id).unwrap();
        assert_eq!(gv.ffi.evidence_for(&gv, target)["status"], "confirmed");

        // 编辑
        std::fs::write(root.join("native/types.h"), "typedef uint32_t Handle;\n").unwrap();
        let after_edit = gv.ffi.evidence_for(&gv, target);
        assert_eq!(
            after_edit["status"], "stale",
            "warm edit must be stale: {after_edit:#}"
        );
        assert_eq!(after_edit["snapshotCurrent"], false);
        assert_eq!(after_edit["bindings"][0]["status"], "stale");

        // 恢复相同内容：内容寻址 stamp 恢复一致 -> 重新 current & confirmed
        std::fs::write(root.join("native/types.h"), "typedef uint64_t Handle;\n").unwrap();
        assert_eq!(gv.ffi.evidence_for(&gv, target)["status"], "confirmed");

        // 删除
        std::fs::remove_file(root.join("native/types.h")).unwrap();
        assert_eq!(gv.ffi.evidence_for(&gv, target)["status"], "stale");

        // 再创建（同内容恢复可确认）
        std::fs::write(root.join("native/types.h"), "typedef uint64_t Handle;\n").unwrap();
        assert_eq!(gv.ffi.evidence_for(&gv, target)["status"], "confirmed");

        // 2) 构建快照时 types.h 不存在 -> 后续创建 types.h 也使旧快照失效（创建进入 stamp）。
        let (dir2, gv2, id2) = ffi_typedef_case(
            &[
                ("native/mid.h", "#include\"types.h\"\n"),
                (
                    "native/api.h",
                    "#include \"mid.h\"\ntypedef uint64_t Handle;\nHandle cj_measure(Handle h);\n",
                ),
                (
                    "native/host.c",
                    "#include \"api.h\"\nHandle cj_measure(Handle h) { return h; }\n",
                ),
            ],
            "measure",
            "cj_measure",
            "foreign",
            "(h: UInt64): UInt64",
            Some(&["native/api.h", "native/host.c"]),
        );
        let root2 = dir2.path();
        // mid.h include 了不存在的 types.h，但 api.h 自己提供了 Handle -> 初始可确认且 stamp 记录 missing types.h。
        let t2 = gv2.nodes_by_id.get(&id2).unwrap();
        let before_create = gv2.ffi.evidence_for(&gv2, t2);
        assert_eq!(
            before_create["status"], "confirmed",
            "initial: {before_create:#}"
        );
        assert_eq!(before_create["snapshotCurrent"], true);
        let s_before = native_snapshot_stamp(root2);
        std::fs::write(root2.join("native/types.h"), "/* now exists */\n").unwrap();
        let s_after_create = native_snapshot_stamp(root2);
        assert_ne!(
            s_before, s_after_create,
            "creating previously missing header must change stamp"
        );
        let after_create = gv2.ffi.evidence_for(&gv2, t2);
        assert_eq!(
            after_create["status"], "stale",
            "creation must mark old snapshot stale: {after_create:#}"
        );
        assert_eq!(after_create["snapshotCurrent"], false);
        std::fs::remove_file(root2.join("native/types.h")).unwrap();
        assert_ne!(native_snapshot_stamp(root2), s_after_create);
        assert_eq!(gv2.ffi.evidence_for(&gv2, t2)["status"], "confirmed");
    }

    #[test]
    fn ffi_rework_m5_budget_limits_block_confirmation_not_silent_drop() {
        // 1) 256 个更早头文件耗尽新鲜度闭包预算：Index 必须 limited 且永不确认，编辑末尾 types.h 也不确认。
        let mut api_includes = String::new();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("native/types.h"), "typedef uint64_t Handle;\n").unwrap();
        for i in 0..270 {
            let rel = format!("native/f{i}.h");
            std::fs::write(root.join(&rel), format!("typedef uint8_t F{i};\n")).unwrap();
            api_includes.push_str(&format!("#include \"f{i}.h\"\n"));
        }
        api_includes.push_str("#include \"types.h\"\nHandle cj_measure(Handle h);\n");
        std::fs::write(root.join("native/api.h"), &api_includes).unwrap();
        std::fs::write(
            root.join("native/host.c"),
            "#include \"api.h\"\nHandle cj_measure(Handle h) { return h; }\n",
        )
        .unwrap();
        let manifest = json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "measure", "externalName": "cj_measure", "marker": "foreign",
                "header": "native/api.h", "definition": "native/host.c"
            }]
        });
        std::fs::write(root.join("bindings.json"), manifest.to_string()).unwrap();
        let node = cj_node(
            "cj-target",
            "measure",
            "foreign",
            "src/main.cj",
            5,
            json!({"signature": "(h: UInt64): UInt64"}),
        );
        let gv = build_gv(root, vec![node], vec![]);
        let target = gv.nodes_by_id.get("cj-target").unwrap();
        assert!(
            gv.ffi.limited,
            "exceeding 256 dependency files must set Index.limited"
        );
        let out = gv.ffi.evidence_for(&gv, target);
        assert_ne!(
            out["status"], "confirmed",
            "budget-limited stamp must not confirm: {out:#}"
        );
        assert_eq!(out["bindings"][0]["status"], "unverified");

        // 2) stamp 字节预算耗尽：scan_plan 必须置 scan_incomplete=true 并给出 blocking gap。
        let (dir2, _gv2, _id2) = ffi_typedef_case(
            &[
                (
                    "native/types.h",
                    &format!("typedef uint64_t Handle;\n{}\n", "/* pad */ ".repeat(400)),
                ),
                ("native/mid.h", "#include\"types.h\"\n"),
                (
                    "native/api.h",
                    "#include \"mid.h\"\nHandle cj_measure(Handle h);\n",
                ),
                (
                    "native/host.c",
                    "#include \"api.h\"\nHandle cj_measure(Handle h) { return h; }\n",
                ),
            ],
            "measure",
            "cj_measure",
            "foreign",
            "(h: UInt64): UInt64",
            Some(&["native/api.h", "native/host.c"]),
        );
        let r2 = dir2.path();
        let primary_bytes = ["native/api.h", "native/host.c"]
            .iter()
            .map(|f| std::fs::metadata(r2.join(f)).unwrap().len())
            .sum::<u64>();
        let small_budget = primary_bytes + 1024; // 主扫描文件够，但装不下 types.h (~4KB)
        let plan = scan_plan_with_budget(r2, Some(small_budget));
        assert!(
            plan.scan_incomplete,
            "stamp byte budget exhaustion must set scan_incomplete"
        );
        assert!(
            plan.gaps
                .iter()
                .any(|g| g["kind"] == "ffiDependencyStampLimited" && g["blocking"] == true),
            "{:?}",
            plan.gaps
        );
    }

    #[test]
    fn ffi_rework_all_m1_to_m8_via_ffi_index_evidence() {
        // #1 宏来自未列入 manifest 的 include 头：void cj_op(P PP) 绝不确认 void(ptr(i32))。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                ("native/types.h", "typedef int32_t *P;\n#define PP *x\n"),
                ("native/mid.h", "#include\"types.h\"\n"),
                ("native/api.h", "#include \"mid.h\"\nvoid cj_op(P PP);\n"),
                ("native/host.c", "#include \"api.h\"\nvoid cj_op(P PP) {}\n"),
            ],
            "op",
            "cj_op",
            "foreign",
            "(x: CPointer<Int32>): Unit",
            Some(&["native/api.h", "native/host.c"]),
        );
        let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
        assert_eq!(out["status"], "unverified", "#1 via ffi: {out:#}");

        // #2 本地 enum 遮蔽 int32_t：绝不做内置 i32 确认。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                (
                    "native/api.h",
                    "typedef enum {A} int32_t; typedef int32_t T; void cj_op(T x);\n",
                ),
                (
                    "native/host.c",
                    "typedef enum {A} int32_t; typedef int32_t T; void cj_op(T x) {}\n",
                ),
            ],
            "op",
            "cj_op",
            "foreign",
            "(x: Int32): Unit",
            Some(&["native/api.h", "native/host.c"]),
        );
        assert_eq!(
            gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap())["status"],
            "unverified"
        );

        // #3 `/* feature */ #if 0` inactive enum 不覆盖 #else 普通 enum T。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                ("native/plain.h", "typedef enum {A=0} T;\n"),
                ("native/api.h", "/* feature */ #if 0\ntypedef enum : int32_t {A=0} T;\n#else\n#include \"plain.h\"\n#endif\nvoid cj_op(T x);\n"),
                ("native/host.c", "#include \"api.h\"\nvoid cj_op(T x) {}\n"),
            ],
            "op", "cj_op", "foreign", "(x: Int32): Unit",
            Some(&["native/api.h", "native/host.c"]),
        );
        assert_eq!(
            gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap())["status"],
            "unverified"
        );

        // #4 FOO_H 已定义：wrap.h 内 #ifndef FOO_H 的 leaf.h 不读取，确认 uint64_t。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                ("native/leaf.h", "typedef int32_t T;\n"),
                ("native/u64_defs.h", "typedef uint64_t T;\n"),
                ("native/wrap.h", "#ifndef FOO_H\n#define FOO_H\n#include \"leaf.h\"\n#endif\n"),
                ("native/api.h", "#define FOO_H\n#ifdef FOO_H\n#include \"u64_defs.h\"\n#endif\n#include \"wrap.h\"\nvoid cj_op(T x);\n"),
                ("native/host.c", "#include \"api.h\"\nvoid cj_op(T x) {}\n"),
            ],
            "op", "cj_op", "foreign", "(x: UInt64): Unit",
            Some(&["native/api.h", "native/host.c"]),
        );
        assert_eq!(
            gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap())["status"],
            "confirmed",
            "#4 must select u64"
        );

        // #7 enum tag 不同不可去重合并。
        let (_d, gv, id) = ffi_typedef_case(
            &[
                ("native/api.h", "typedef enum A : int32_t {X} T; typedef enum B : int32_t {Y} T; void cj_op(T x);\n"),
                ("native/host.c", "void cj_op(uint64_t x) {}\n"),
            ],
            "op", "cj_op", "foreign", "(x: Int32): Unit",
            Some(&["native/api.h", "native/host.c"]),
        );
        assert_eq!(
            gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap())["status"],
            "unverified"
        );

        // #8 `enum Tag` 与 `T /*value*/` 两种写法都保留 c_enum_underlying_type_abi_unknown reason。
        for sig_line in ["void cj_op(enum Tag x);", "void cj_op(T /*value*/ x);"] {
            let header = format!("typedef enum Tag {{A}} T;\n{sig_line}\n");
            let def = "typedef enum Tag {A} T;\nvoid cj_op(T x) {}\n";
            let (_d, gv, id) = ffi_typedef_case(
                &[("native/api.h", header.as_str()), ("native/host.c", def)],
                "op",
                "cj_op",
                "foreign",
                "(x: Int32): Unit",
                Some(&["native/api.h", "native/host.c"]),
            );
            let out = gv.ffi.evidence_for(&gv, gv.nodes_by_id.get(&id).unwrap());
            let binding = &out["bindings"][0];
            assert_eq!(
                binding["status"], "unverified",
                "#8 ({sig_line}): {binding:#}"
            );
            assert!(
                binding["reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains("c_enum_underlying_type_abi_unknown"),
                "#8 reason ({sig_line}): {binding:#}"
            );
        }

        // #6 符号链接 via.h -> actual/entry.h 下 `"types.h"` 取逻辑父目录 types.h（u64），在 FFI Index 中确认。
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("native/actual")).unwrap();
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(root.join("native/actual/entry.h"), "#include \"types.h\"\n").unwrap();
            std::fs::write(root.join("native/actual/types.h"), "typedef int32_t T;\n").unwrap();
            std::fs::write(root.join("native/types.h"), "typedef uint64_t T;\n").unwrap();
            std::os::unix::fs::symlink("actual/entry.h", root.join("native/via.h")).unwrap();
            std::fs::write(
                root.join("native/api.h"),
                "#include \"via.h\"\nT cj_op(T x);\n",
            )
            .unwrap();
            std::fs::write(
                root.join("native/host.c"),
                "#include \"via.h\"\nT cj_op(T x) { return x; }\n",
            )
            .unwrap();
            let manifest = json!({
                "project": ".",
                "files": ["native/api.h", "native/host.c"],
                "bindings": [{
                    "name": "op", "externalName": "cj_op", "marker": "foreign",
                    "header": "native/api.h", "definition": "native/host.c"
                }]
            });
            std::fs::write(root.join("bindings.json"), manifest.to_string()).unwrap();
            let node = cj_node(
                "cj-target",
                "op",
                "foreign",
                "src/main.cj",
                5,
                json!({"signature": "(x: UInt64): UInt64"}),
            );
            let gv = build_gv(root, vec![node], vec![]);
            let out = gv
                .ffi
                .evidence_for(&gv, gv.nodes_by_id.get("cj-target").unwrap());
            assert_eq!(
                out["status"], "confirmed",
                "#6 ffi symlink logical dir: {out:#}"
            );
        }
    }
}
