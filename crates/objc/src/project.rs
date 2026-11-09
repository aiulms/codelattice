//! Objective-C project root detection and file discovery.
//!
//! 设计约束（见 `docs/plans/2026-10-23-objective-c-integration-preflight.md`）：
//! - `.m` 是分析入口；`.mm`（Objective-C++）不分析，只记录为 skipped/unsupported。
//! - `.h` 只有在被某个 `.m` 以引号形式 `#import "X.h"` / `#include "X.h"` 引用、
//!   且解析命中项目内文件时才纳入图；未被引用的头文件不进入 discovered。
//! - 同一头文件被多个 `.m` 引用只出现一次，并记录 `ownerSources` 与
//!   `ownershipEvidence`（import 位置 + 解析结果）。
//!
//! 本模块不做任何语法推断：import 语句由 tree-sitter 的 `preproc_include`
//! 节点提取（见 `extractors::include`），这里只负责路径解析与归属。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Objective-C 源文件扩展名。
pub const OBJC_SOURCE_EXTENSIONS: &[&str] = &["m"];
/// Objective-C++ 扩展名（明确不支持）。
pub const OBJC_CPP_EXTENSIONS: &[&str] = &["mm"];
/// 头文件扩展名。
pub const OBJC_HEADER_EXTENSIONS: &[&str] = &["h"];

/// `.mm` / Objective-C++ 的稳定 unsupported 原因码。
pub const OBJC_CPP_UNSUPPORTED_REASON: &str = "objective-cpp-unsupported";

/// 扫描时排除的目录（与 C/C++ 适配保持一致的构建/依赖目录）。
const EXCLUDE_DIRS: &[&str] = &[
    "target",
    "build",
    "DerivedData",
    "Pods",
    ".build",
    ".git",
    ".gitnexus",
    "node_modules",
    "dist",
    // 快照/证据产物目录（cjgui 实测：根指向含 artifacts/ 的目录时，
    // 旧快照副本会占 90%+ 的"符号"，全部是陈旧事实）。点前缀目录
    // （.cjgui 等）由隐藏目录规则另行排除。
    "artifacts",
    "evidence",
];

/// 测试故障注入环境变量（与 Cangjie 适配共用同一契约名）。
/// 特权环境下真实 read_dir 不会失败，靠注入复现"目录不可读"。
pub const TEST_FAIL_READ_DIR_ENV: &str = "CODELATTICE_TEST_FAIL_READ_DIR";

/// 发现阶段错误：read_dir 失败或目录项失败。
///
/// `errors` 非空表示扫描不完整；调用方不得据此给出完整范围的结论
/// （与 Cangjie `CjDiscoveryError` 契约一致：reason 前缀 `read-dir-error:` /
/// `dir-entry-error:`，进入分析报告 `failedFiles[stage=discovery]`）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcDiscoveryError {
    /// 相对项目根的目录路径（`/` 分隔）。
    pub path: String,
    pub reason: String,
}

/// 被边界策略排除的 symlink（Review6 S3）。
///
/// 策略：canonical requested/effective root 是源码边界。指向根外的
/// symlink 目标（目录或文件）默认不纳入项目——没有显式授权扩大源码范围的
/// 参数或声明；根内别名按 canonical 去重后正常参与；链接环由
/// canonical visited 集合防护；根本身是符号链接时 canonicalize 后正常工作。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcSymlinkExclusion {
    /// symlink 自身（相对根，`/` 分隔）。
    pub link: String,
    /// 解析后的目标（canonical 绝对路径，位于根外）。
    pub target: String,
    /// `symlink-target-outside-root`。
    pub reason: String,
}

/// 读取测试注入模式；环境变量未设置时返回空，hook 完全不生效。
fn test_fail_read_dir_patterns() -> Vec<String> {
    match std::env::var(TEST_FAIL_READ_DIR_ENV) {
        Ok(raw) => raw
            .split(':')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_string)
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 命中测试注入模式时返回合成的权限错误。
fn injected_read_dir_error(dir: &Path, patterns: &[String]) -> Option<std::io::Error> {
    let dir = dir.to_string_lossy();
    patterns
        .iter()
        .find(|pattern| dir.contains(pattern.as_str()))
        .map(|pattern| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("EACCES: injected test failure (matched {pattern:?})"),
            )
        })
}

// ---------------------------------------------------------------------------
// Project model
// ---------------------------------------------------------------------------

/// 最小 Objective-C 项目模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjcProject {
    /// 项目根（绝对路径）。
    pub root: PathBuf,
    /// `.m` 源文件（绝对路径，已排序）。
    pub source_files: Vec<PathBuf>,
    /// `.mm` 文件（绝对路径，已排序）——不分析，仅报告 unsupported。
    pub objective_cpp_files: Vec<PathBuf>,
    /// 目录树中全部 `.h`（绝对路径，已排序）。仅作为解析候选池，
    /// 未被打 `.m` 引用的头文件不会进入 discovered/图。
    pub header_pool: Vec<PathBuf>,
    /// 发现阶段错误（不可读目录 / 目录项失败）；非空时分析不得声称完整。
    #[serde(default)]
    pub discovery_errors: Vec<ObjcDiscoveryError>,
    /// 按边界策略排除的根外 symlink（Review6 S3）；诊断性记录，不算失败。
    #[serde(default)]
    pub excluded_symlinks: Vec<ObjcSymlinkExclusion>,
}

impl ObjcProject {
    /// 被跳过（不分析）的文件及其原因。
    pub fn skipped_files(&self) -> Vec<ObjcSkippedFile> {
        let mut out: Vec<ObjcSkippedFile> = self
            .objective_cpp_files
            .iter()
            .map(|p| ObjcSkippedFile {
                file: relative_path(&self.root, p),
                reason: OBJC_CPP_UNSUPPORTED_REASON.to_string(),
            })
            .collect();
        out.sort_by(|a, b| a.file.cmp(&b.file));
        out
    }

    /// 项目只包含 Objective-C++（无任何 `.m`）时返回 unsupported 原因。
    pub fn objective_cpp_only_reason(&self) -> Option<&'static str> {
        if self.source_files.is_empty() && !self.objective_cpp_files.is_empty() {
            Some(OBJC_CPP_UNSUPPORTED_REASON)
        } else {
            None
        }
    }
}

/// 被跳过的文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcSkippedFile {
    pub file: String,
    pub reason: String,
}

// ---------------------------------------------------------------------------
// Imports
// ---------------------------------------------------------------------------

/// `#import` / `#include` 的定界符类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObjcImportKind {
    /// `#import "X.h"` / `#include "X.h"` —— 引号形式，才可能是项目内头文件。
    Quote,
    /// `#import <X.h>` —— 系统/框架头文件，不纳入图。
    Angle,
}

/// 一条 import/include 记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjcImport {
    /// 原文路径（不含引号/尖括号）。
    pub path: String,
    /// 引号 / 尖括号。
    pub kind: ObjcImportKind,
    /// `#import` 或 `#include`。
    pub directive: String,
    /// 1-based 行号。
    pub line: usize,
    /// 1-based 列号。
    pub column: usize,
}

// ---------------------------------------------------------------------------
// Header ownership
// ---------------------------------------------------------------------------

/// 头文件归属证据：某个 `.m` 的哪一行 import 解析到了这个头文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcHeaderEvidence {
    /// 引用方 `.m`（相对项目根）。
    pub source_file: String,
    pub line: usize,
    pub column: usize,
    /// import 原文路径。
    pub imported_path: String,
    /// `#import` / `#include`。
    pub directive: String,
    /// 命中头文件（相对项目根）。
    pub resolved_path: String,
    /// 解析方式：`relative-to-source` / `relative-to-ancestor` /
    /// `relative-to-project-root`（basename 相同不构成解析依据，见 R5）。
    pub resolution: String,
}

/// 项目相关头文件及其归属。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcHeaderOwnership {
    /// 绝对路径（不序列化）。
    #[serde(skip)]
    pub path: PathBuf,
    /// 相对项目根路径（`/` 分隔）。
    pub relative_path: String,
    /// 引用该头文件的 `.m`（相对路径，去重排序）。
    pub owner_sources: Vec<String>,
    /// 归属证据（按 source_file/line/column 排序）。
    pub ownership_evidence: Vec<ObjcHeaderEvidence>,
}

/// 无法解析的项目内 import（只记诊断，不产边）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcUnresolvedImport {
    pub source_file: String,
    pub line: usize,
    pub column: usize,
    pub imported_path: String,
    /// `include-unresolved` / `include-ambiguous`。
    pub reason: String,
}

/// 头文件归属解析结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjcHeaderResolution {
    pub headers: Vec<ObjcHeaderOwnership>,
    pub unresolved: Vec<ObjcUnresolvedImport>,
}

// ---------------------------------------------------------------------------
// Root detection + discovery
// ---------------------------------------------------------------------------

/// 从 `start` 向上寻找 Objective-C 项目根并发现文件。
///
/// **只用于"找根建议"**（语言自动检测、给用户的根推荐），不得用于
/// 显式指定根的分析路径——显式根是边界（Review5 R1）。
///
/// 判定：从 `start` 起逐级向上，第一个（最深的）目录树中含 `.m` 或 `.mm`
/// 的目录即项目根。找不到返回 `None`。
pub fn find_objc_project_root(start: &Path) -> Option<ObjcProject> {
    let mut current = if start.is_dir() {
        start.to_path_buf()
    } else {
        start.parent()?.to_path_buf()
    };

    loop {
        let project = discover_objc_project(&current);
        if !project.source_files.is_empty() || !project.objective_cpp_files.is_empty() {
            return Some(project);
        }
        current = current.parent()?.to_path_buf();
    }
}

/// 在给定根目录发现 Objective-C 项目（**不做向上回溯**）。
///
/// 这是显式分析根的唯一发现入口（Review5 R1）：实际扫描范围与请求根一致。
/// 发现阶段错误记录在 `discovery_errors`，不吞掉。
pub fn discover_objc_project(root: &Path) -> ObjcProject {
    let root_canonical = canonicalize(root);
    let patterns = test_fail_read_dir_patterns();
    let (m_files, m_errors, m_excluded) = walk_dir_tracked(
        &root_canonical,
        |p| has_extension(p, OBJC_SOURCE_EXTENSIONS),
        &patterns,
    );
    let (mm_files, mm_errors, mm_excluded) = walk_dir_tracked(
        &root_canonical,
        |p| has_extension(p, OBJC_CPP_EXTENSIONS),
        &patterns,
    );
    let (header_pool, h_errors, h_excluded) = walk_dir_tracked(
        &root_canonical,
        |p| has_extension(p, OBJC_HEADER_EXTENSIONS),
        &patterns,
    );

    let mut discovery_errors: Vec<ObjcDiscoveryError> = m_errors;
    discovery_errors.extend(mm_errors);
    discovery_errors.extend(h_errors);
    discovery_errors.sort();
    discovery_errors.dedup();

    let mut excluded_symlinks: Vec<ObjcSymlinkExclusion> = m_excluded;
    excluded_symlinks.extend(mm_excluded);
    excluded_symlinks.extend(h_excluded);
    excluded_symlinks.sort();
    excluded_symlinks.dedup();

    let canonicalize_all = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = paths.iter().map(|path| canonicalize(path)).collect();
        paths.sort();
        paths.dedup();
        paths
    };
    ObjcProject {
        root: root_canonical,
        source_files: canonicalize_all(m_files),
        objective_cpp_files: canonicalize_all(mm_files),
        header_pool: canonicalize_all(header_pool),
        discovery_errors,
        excluded_symlinks,
    }
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| extensions.contains(&e))
        .unwrap_or(false)
}

/// 递归遍历目录，排除构建/依赖目录，返回排序后的文件路径与发现阶段错误。
///
/// read_dir 失败与目录项失败必须留证据（Review5 R2）：静默跳过会把
/// "部分可读"伪装成"扫描完整"。错误路径记录为相对 root 的形式。
fn walk_dir_tracked(
    root: &Path,
    predicate: impl Fn(&Path) -> bool,
    injected: &[String],
) -> (
    Vec<PathBuf>,
    Vec<ObjcDiscoveryError>,
    Vec<ObjcSymlinkExclusion>,
) {
    let mut result = Vec::new();
    let mut errors = Vec::new();
    let mut excluded = Vec::new();
    // Review6 S3：canonical visited 集合防护链接环（a->b、b->a 的根内环会在
    // 无防护时无限入栈）。root 已由调用方 canonicalize。
    let canonical_root = canonicalize(root);
    let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    let error_path = |dir: &Path| {
        let relative = relative_path(root, dir);
        if relative.is_empty() {
            ".".to_string()
        } else {
            relative
        }
    };

    while let Some(dir) = stack.pop() {
        if !visited.insert(canonicalize(&dir)) {
            continue;
        }
        // 测试 hook 先于真实 read_dir：特权环境下真实读取不会失败，靠注入复现。
        if let Some(error) = injected_read_dir_error(&dir, injected) {
            errors.push(ObjcDiscoveryError {
                path: error_path(&dir),
                reason: format!("read-dir-error: {error}"),
            });
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                // 不可读目录必须留证据：静默跳过会把缺文件误报为完整分析。
                errors.push(ObjcDiscoveryError {
                    path: error_path(&dir),
                    reason: format!("read-dir-error: {error}"),
                });
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    // flatten() 会丢弃条目级错误；保留证据后继续兄弟目录。
                    errors.push(ObjcDiscoveryError {
                        path: error_path(&dir),
                        reason: format!("dir-entry-error: {error}"),
                    });
                    continue;
                }
            };
            let path = entry.path();
            // Review6 S3：symlink 边界策略。is_dir()/is_file() 会跟随链接，
            // 这里用 symlink_metadata 区分链接与普通条目；链接目标 canonical
            // 化后必须在 canonical root 之内才纳入（根外目标记排除诊断）。
            // 根内别名以 canonical 形态入栈/入结果，由最终 canonicalize+dedup
            // 去重。这不是输出路径改写：越界读取本身不会发生。
            let is_symlink = std::fs::symlink_metadata(&path)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            let effective_path = if is_symlink {
                let target = match std::fs::canonicalize(&path) {
                    Ok(target) => target,
                    Err(error) => {
                        // 断链/环等无法解析的链接：记错误证据，不纳入。
                        errors.push(ObjcDiscoveryError {
                            path: error_path(&path),
                            reason: format!("symlink-unresolvable: {error}"),
                        });
                        continue;
                    }
                };
                if !target.starts_with(&canonical_root) {
                    excluded.push(ObjcSymlinkExclusion {
                        link: error_path(&path),
                        target: target.display().to_string(),
                        reason: "symlink-target-outside-root".to_string(),
                    });
                    continue;
                }
                target
            } else {
                path.clone()
            };
            if effective_path.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !EXCLUDE_DIRS.contains(&name.as_ref()) && !name.starts_with('.') {
                    stack.push(effective_path);
                }
            } else if predicate(&effective_path) {
                result.push(effective_path);
            }
        }
    }

    result.sort();
    errors.sort();
    excluded.sort();
    (result, errors, excluded)
}

/// 相对路径（`/` 分隔），用于图节点与报告；不在根下时返回原路径。
pub fn relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative.to_string_lossy().replace('\\', "/")
}

// ---------------------------------------------------------------------------
// Header ownership resolution
// ---------------------------------------------------------------------------

/// 解析项目相关头文件：只保留被引号 import 且命中项目文件的 `.h`。
///
/// 解析顺序（每个引用方 `.m`）：
/// 1. 源文件同目录；
/// 2. 从源文件目录逐级向上到项目根（include 根）；
/// 3. 项目根；
/// 4. basename 不再当命中（Review5 R5）：项目内同名头文件只是候选——
///    单个候选记 `include-basename-only-candidate` 诊断，多个记 ambiguous，
///    均不产 INCLUDES。
pub fn resolve_project_headers(
    project: &ObjcProject,
    imports_by_source: &BTreeMap<PathBuf, Vec<ObjcImport>>,
) -> ObjcHeaderResolution {
    let header_pool: BTreeSet<PathBuf> = project
        .header_pool
        .iter()
        .map(|p| canonicalize(p))
        .collect();
    let basename_index = build_basename_index(&header_pool);

    // 头文件绝对路径 -> 归属累积
    let mut by_header: BTreeMap<PathBuf, ObjcHeaderOwnership> = BTreeMap::new();
    let mut unresolved = Vec::new();

    for (source, imports) in imports_by_source {
        let source_dir = source.parent().unwrap_or(&project.root);
        for import in imports {
            if import.kind != ObjcImportKind::Quote {
                continue;
            }
            let resolution = resolve_import(
                project,
                source_dir,
                &import.path,
                &header_pool,
                &basename_index,
            );
            match resolution {
                ImportResolution::Hit { path, resolution } => {
                    let entry = by_header.entry(canonicalize(&path)).or_insert_with(|| {
                        ObjcHeaderOwnership {
                            path: canonicalize(&path),
                            relative_path: relative_path(&project.root, &path),
                            owner_sources: Vec::new(),
                            ownership_evidence: Vec::new(),
                        }
                    });
                    let source_rel = relative_path(&project.root, source);
                    if !entry.owner_sources.contains(&source_rel) {
                        entry.owner_sources.push(source_rel.clone());
                    }
                    entry.ownership_evidence.push(ObjcHeaderEvidence {
                        source_file: source_rel,
                        line: import.line,
                        column: import.column,
                        imported_path: import.path.clone(),
                        directive: import.directive.clone(),
                        resolved_path: entry.relative_path.clone(),
                        resolution,
                    });
                }
                ImportResolution::Ambiguous => unresolved.push(ObjcUnresolvedImport {
                    source_file: relative_path(&project.root, source),
                    line: import.line,
                    column: import.column,
                    imported_path: import.path.clone(),
                    reason: "include-ambiguous".to_string(),
                }),
                ImportResolution::Miss {
                    basename_candidates,
                } => unresolved.push(ObjcUnresolvedImport {
                    source_file: relative_path(&project.root, source),
                    line: import.line,
                    column: import.column,
                    imported_path: import.path.clone(),
                    // 同名头文件只是候选线索：没有路径解析依据时不得伪装成命中。
                    reason: if basename_candidates > 0 {
                        "include-basename-only-candidate".to_string()
                    } else {
                        "include-unresolved".to_string()
                    },
                }),
            }
        }
    }

    let mut headers: Vec<ObjcHeaderOwnership> = by_header.into_values().collect();
    for header in &mut headers {
        header.owner_sources.sort();
        header.owner_sources.dedup();
        header.ownership_evidence.sort_by(|a, b| {
            (&a.source_file, a.line, a.column).cmp(&(&b.source_file, b.line, b.column))
        });
    }
    headers.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    unresolved.sort_by(|a, b| {
        (&a.source_file, a.line, a.column).cmp(&(&b.source_file, b.line, b.column))
    });

    ObjcHeaderResolution {
        headers,
        unresolved,
    }
}

enum ImportResolution {
    Hit {
        path: PathBuf,
        resolution: String,
    },
    Ambiguous,
    /// 未命中。`basename_candidates` 记录项目内同名头文件数量：
    /// 仅作候选诊断，**不得**当作路径命中证据（Review5 R5）。
    Miss {
        basename_candidates: usize,
    },
}

fn resolve_import(
    project: &ObjcProject,
    source_dir: &Path,
    imported: &str,
    header_pool: &BTreeSet<PathBuf>,
    basename_index: &BTreeMap<String, Vec<PathBuf>>,
) -> ImportResolution {
    // 1/2. 源文件目录 -> 逐级向上到项目根
    let mut tried: BTreeSet<PathBuf> = BTreeSet::new();
    let mut dir = Some(source_dir);
    while let Some(current) = dir {
        let candidate = canonicalize(&current.join(imported));
        if tried.insert(candidate.clone()) && header_pool.contains(&candidate) {
            let resolution = if current == source_dir {
                "relative-to-source"
            } else if current == project.root {
                "relative-to-project-root"
            } else {
                "relative-to-ancestor"
            };
            return ImportResolution::Hit {
                path: candidate,
                resolution: resolution.to_string(),
            };
        }
        if current == project.root {
            break;
        }
        dir = current.parent();
    }

    // 3. 项目根
    let candidate = canonicalize(&project.root.join(imported));
    if tried.insert(candidate.clone()) && header_pool.contains(&candidate) {
        return ImportResolution::Hit {
            path: candidate,
            resolution: "relative-to-project-root".to_string(),
        };
    }

    // 4. basename 只作候选诊断（Review5 R5）：项目内存在同名头文件时
    //    不产 INCLUDES、不当命中——无解析依据的"唯一 basename"是猜测。
    //    多个同名候选记 ambiguous（候选歧义），零候选记 unresolved。
    let basename = Path::new(imported)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let basename_candidates = basename_index
        .get(&basename)
        .map(|candidates| candidates.len())
        .unwrap_or(0);
    if basename_candidates > 1 {
        return ImportResolution::Ambiguous;
    }

    ImportResolution::Miss {
        basename_candidates,
    }
}

fn build_basename_index(header_pool: &BTreeSet<PathBuf>) -> BTreeMap<String, Vec<PathBuf>> {
    let mut index: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for path in header_pool {
        if let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) {
            index.entry(name).or_default().push(path.clone());
        }
    }
    for paths in index.values_mut() {
        paths.sort();
    }
    index
}

fn canonicalize(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

// ---------------------------------------------------------------------------
// Shared header admission (full & incremental)
// ---------------------------------------------------------------------------

/// 全量分析与增量提取**共用**的头文件准入结果（Review5 R5）。
///
/// 全量图与增量图必须落在同一准入集合上：未被任何 `.m` 引号 import 解析命中的
/// 头文件不进入图；`.m` 的 import 增删改之后，准入集合随之同步。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjcHeaderAdmission {
    /// 已准入头文件归属（`resolve_project_headers` 的原始结果，按 relative_path 排序）。
    pub headers: Vec<ObjcHeaderOwnership>,
}

impl ObjcHeaderAdmission {
    /// 相对路径是否已准入（被至少一个 `.m` 解析命中）。
    pub fn is_admitted(&self, relative_path: &str) -> bool {
        self.headers
            .iter()
            .any(|header| header.relative_path == relative_path)
    }
}

/// 按全量分析的同一规则计算头文件准入（不向上回溯，Review5 R1/R5）。
///
/// 增量路径必须用本函数（而不是扩展名判断）决定 `.h` 是否入图，保证
/// 全量/增量范围一致。读取失败的 `.m` 按现状跳过（其 import 不参与准入），
/// 由 `discover_objc_project` 的 `discovery_errors` 单独记账。
pub fn project_header_admission(root: &Path) -> ObjcHeaderAdmission {
    let project = discover_objc_project(root);
    let mut imports_by_source: BTreeMap<PathBuf, Vec<ObjcImport>> = BTreeMap::new();
    for path in &project.source_files {
        if let Ok(source) = std::fs::read_to_string(path) {
            let extraction =
                crate::extractors::extract_objc_file(&source, &relative_path(&project.root, path));
            imports_by_source.insert(path.clone(), extraction.includes);
        }
    }
    let resolution = resolve_project_headers(&project, &imports_by_source);
    ObjcHeaderAdmission {
        headers: resolution.headers,
    }
}
