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

    let scan_incomplete = budget_truncated || gaps.iter().any(|g| g["blocking"] == true);
    let mut hash = Sha256::new();
    hash.update([scan_incomplete as u8]);
    for path in candidates {
        hash.update(path.as_bytes());
        hash.update([0]);
    }
    for config in [bindings, cjpm] {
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
    hash.update(stamp_for(root, &scan_files));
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

fn stamp_for(root: &Path, files: &[String]) -> String {
    let mut hash = Sha256::new();
    let mut remaining = env_u64("CODELATTICE_FFI_MAX_TOTAL_BYTES", DEFAULT_MAX_TOTAL_BYTES);
    for f in files {
        hash.update(f.as_bytes());
        hash.update([0]);
        match read_native(root, f, &mut remaining) {
            Ok(source) => hash.update(source.as_bytes()),
            Err(reason) => {
                hash.update(b"error:");
                hash.update(reason.as_bytes());
            }
        }
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

fn read_native(root: &Path, file: &str, remaining: &mut u64) -> Result<String, String> {
    let path = root.join(file);
    let real = path.canonicalize().map_err(|e| e.to_string())?;
    if !real.starts_with(root) {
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
}
