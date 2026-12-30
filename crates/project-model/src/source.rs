//! Source 文件归属扫描器
//!
//! 扫描 repo root 下所有 .rs 文件，判断每个文件属于哪个 package / target。
//! 本轮只做 path-based ownership，不解析 mod 声明，不建 module reachability graph。
//! rootResolution 留空（第三刀实现 module resolution）。
//!
//! ownership 策略：
//! - .rs 文件必须在某个 package root 下才可能有 package owner
//! - nearest package root wins（nested package 场景）
//! - 不在任何 package root 下 → source-outside-package diagnostic
//! - target 归属：src/lib.rs → lib, src/main.rs → bin, src/bin/foo.rs → named bin
//! - 共享模块：单 target package 归入唯一 target，多 target package 标 ambiguous
//! - outside package 用 info diagnostic 而不是 fatal error，因为不阻止 inspect 输出

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::diagnostic::{codes, Diagnostic};
use crate::model::*;

/// source ownership 扫描结果
pub struct SourceScanResult {
    pub source_ownership: Vec<SourceOwnership>,
    pub diagnostics: Vec<Diagnostic>,
    pub source_file_count: u32,
    pub owned_file_count: u32,
    pub unowned_file_count: u32,
}

/// 扫描 repo root 下所有 .rs 文件，判定归属
pub fn scan_source_ownership(
    root: &Path,
    packages: &[PackageModel],
    targets: &[TargetModel],
) -> SourceScanResult {
    // 收集所有 .rs 文件
    // 排除表口径（2026-08-26 毛刺修复）：点开头目录整体跳过，与 inspect
    // 体检路径语义对齐；显式列 .tools / cargo-home 之外的 vendored 场景
    // （.cargo/registry 等）由点开头通配覆盖。fixtures/target/node_modules
    // 为历史语义保留。
    let mut rs_files: Vec<PathBuf> = Vec::new();
    let skip_dirs: HashSet<&str> =
        HashSet::from(["target", ".git", "node_modules", "vendor", "fixtures"]);
    collect_rs_files(root, root, &skip_dirs, &mut rs_files);

    // 构建 package root → package name 映射（按路径长度降序，nearest first）
    let mut package_roots: Vec<(PathBuf, String)> = packages
        .iter()
        .map(|p| {
            let pkg_root = if p.package_root == "." {
                root.to_path_buf()
            } else {
                root.join(&p.package_root)
            };
            (pkg_root, p.name.clone())
        })
        .collect();
    package_roots.sort_by(|a, b| b.0.cmp(&a.0));

    let mut source_ownership = Vec::new();
    let mut diagnostics = Vec::new();
    let mut source_file_count: u32 = 0;
    let mut owned_file_count: u32 = 0;
    let mut unowned_file_count: u32 = 0;

    // 构建每个 package 的自定义 target root 与 source_root_dir 集合，兼容 [lib] path = "lib.rs" 等非 src/ 布局。
    let mut target_files_by_pkg: std::collections::HashMap<String, HashSet<PathBuf>> =
        std::collections::HashMap::new();
    let mut target_dirs_by_pkg: std::collections::HashMap<String, Vec<PathBuf>> =
        std::collections::HashMap::new();
    for t in targets {
        let root_file = resolve_model_path(root, &t.crate_root_file);
        target_files_by_pkg
            .entry(t.package_name.clone())
            .or_default()
            .insert(root_file);
        let src_dir = resolve_model_path(root, &t.source_root_dir);
        let dirs = target_dirs_by_pkg
            .entry(t.package_name.clone())
            .or_default();
        if !dirs.contains(&src_dir) {
            dirs.push(src_dir);
        }
    }

    for rs_file in &rs_files {
        source_file_count += 1;

        // 查找 nearest package root
        let pkg_match = find_nearest_package(rs_file, &package_roots);

        match pkg_match {
            Some((pkg_name, pkg_root_path, is_nearest)) => {
                let owned_by_target_root = is_owned_package_source(
                    rs_file,
                    pkg_root_path,
                    target_files_by_pkg.get(&pkg_name),
                    target_dirs_by_pkg.get(&pkg_name),
                );
                if !owned_by_target_root {
                    // 文件在 package root 下但不在 src/ 或显式 target 源码目录下，视为 outside-package
                    unowned_file_count += 1;
                    let rel = path_relative_to(rs_file, root);
                    diagnostics.push(Diagnostic {
                        code: codes::SOURCE_OUTSIDE_PACKAGE.to_string(),
                        severity: "info".to_string(),
                        message: format!("source file 不在 package src/ 目录下: {rel}"),
                        path: rel.clone(),
                        confidence: Some(0.30),
                        reason: Some("source-outside-package".to_string()),
                        related_paths: vec![],
                        suggested_action: Some("检查文件是否应移入 package src/ 目录".to_string()),
                    });
                    source_ownership.push(SourceOwnership {
                        source_path: rel,
                        package: None,
                        target: None,
                        ownership_reason: "source-outside-package".to_string(),
                        confidence: 0.30,
                    });
                    continue;
                }

                owned_file_count += 1;

                // 查找 target 归属
                let target_match = find_target_for_file(
                    rs_file,
                    root,
                    pkg_root_path,
                    &pkg_name,
                    targets,
                    packages,
                );

                let (target_name, reason, confidence) = match target_match {
                    TargetMatchResult::ExactTarget {
                        name,
                        reason,
                        confidence,
                    } => (Some(name), reason, confidence),
                    TargetMatchResult::SingleTarget {
                        name,
                        reason,
                        confidence,
                    } => (Some(name), reason, confidence),
                    TargetMatchResult::AmbiguousTarget {
                        name,
                        reason,
                        confidence,
                    } => {
                        diagnostics.push(Diagnostic {
                            code: codes::SOURCE_TARGET_AMBIGUOUS.to_string(),
                            severity: "warning".to_string(),
                            message: format!(
                                "package {pkg_name} 有多个 target，无法确定 {rs_file_rel} 的 target 归属",
                                rs_file_rel = path_relative_to(rs_file, root)
                            ),
                            path: path_relative_to(rs_file, root),
                            confidence: Some(confidence),
                            reason: Some(reason.to_string()),
                            related_paths: vec![],
                            suggested_action: Some(
                                "实现 module reachability 后可精确判定 target 归属".to_string(),
                            ),
                        });
                        (name, reason.to_string(), confidence)
                    }
                    TargetMatchResult::NoTarget { reason, confidence } => {
                        diagnostics.push(Diagnostic {
                            code: codes::SOURCE_TARGET_MISSING.to_string(),
                            severity: "warning".to_string(),
                            message: format!(
                                "package {pkg_name} 无 target，{rs_file_rel} 无法归属 target",
                                rs_file_rel = path_relative_to(rs_file, root)
                            ),
                            path: path_relative_to(rs_file, root),
                            confidence: Some(confidence),
                            reason: Some(reason.to_string()),
                            related_paths: vec![],
                            suggested_action: Some(
                                "确认 package 有有效的 target（src/lib.rs 或 src/main.rs）"
                                    .to_string(),
                            ),
                        });
                        (None, reason.to_string(), confidence)
                    }
                };

                let pkg_reason = if is_nearest {
                    "source-owned-by-nearest-package-root"
                } else {
                    "source-owned-by-package-root"
                };

                // 如果 reason 已包含 target 信息，使用 target reason；否则使用 package reason
                let final_reason = if reason.starts_with("source-owned-by-")
                    || reason == "source-target-ambiguous"
                    || reason == "source-target-missing"
                {
                    reason
                } else {
                    pkg_reason.to_string()
                };

                source_ownership.push(SourceOwnership {
                    source_path: path_relative_to(rs_file, root),
                    package: Some(pkg_name.clone()),
                    target: target_name,
                    ownership_reason: final_reason,
                    confidence,
                });
            }
            None => {
                // 文件不在任何 package root 下
                unowned_file_count += 1;
                let rel = path_relative_to(rs_file, root);
                diagnostics.push(Diagnostic {
                    code: codes::SOURCE_OUTSIDE_PACKAGE.to_string(),
                    severity: "info".to_string(),
                    message: format!("source file 不在任何 package root 下: {rel}"),
                    path: rel.clone(),
                    confidence: Some(0.30),
                    reason: Some("source-outside-package".to_string()),
                    related_paths: vec![],
                    suggested_action: Some("检查文件是否应移入 package src/ 目录".to_string()),
                });
                source_ownership.push(SourceOwnership {
                    source_path: rel,
                    package: None,
                    target: None,
                    ownership_reason: "source-outside-package".to_string(),
                    confidence: 0.30,
                });
            }
        }
    }

    // 按 source_path 排序确保输出稳定
    source_ownership.sort_by(|a, b| a.source_path.cmp(&b.source_path));

    SourceScanResult {
        source_ownership,
        diagnostics,
        source_file_count,
        owned_file_count,
        unowned_file_count,
    }
}

/// target 匹配结果
enum TargetMatchResult {
    ExactTarget {
        name: String,
        reason: String,
        confidence: f32,
    },
    SingleTarget {
        name: String,
        reason: String,
        confidence: f32,
    },
    AmbiguousTarget {
        name: Option<String>,
        reason: String,
        confidence: f32,
    },
    NoTarget {
        reason: String,
        confidence: f32,
    },
}

/// 递归收集 .rs 文件
fn collect_rs_files(dir: &Path, root: &Path, skip_dirs: &HashSet<&str>, result: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(name) = path.file_name() {
                    let name_str = name.to_string_lossy();
                    // 点开头目录（.git/.tools/.cargo 等 vendored 与元数据）
                    // 整体跳过：inspect 体检路径同语义，analyze 不把
                    // vendored registry 源码当项目源码扫入。
                    if name_str.starts_with('.') || skip_dirs.contains(name_str.as_ref()) {
                        continue;
                    }
                }
                // 不跟随 symlink
                if path.is_symlink() {
                    continue;
                }
                collect_rs_files(&path, root, skip_dirs, result);
            } else if path.extension().map_or(false, |ext| ext == "rs") {
                result.push(path);
            }
        }
    }
}

fn resolve_model_path(repo_root: &Path, rel: &str) -> PathBuf {
    let norm = rel.replace('\\', "/");
    let clean = norm.trim_start_matches("./");
    if clean.is_empty() || clean == "." {
        repo_root.to_path_buf()
    } else {
        repo_root.join(clean)
    }
}

fn is_owned_package_source(
    rs_file: &Path,
    pkg_root_path: &Path,
    target_files: Option<&HashSet<PathBuf>>,
    target_dirs: Option<&Vec<PathBuf>>,
) -> bool {
    if target_files.is_some_and(|set| set.contains(rs_file)) {
        return true;
    }
    if rs_file.starts_with(pkg_root_path.join("src")) {
        return true;
    }
    if let Some(dirs) = target_dirs {
        for dir in dirs {
            if !rs_file.starts_with(dir) {
                continue;
            }
            // 当自定义 target 直接位于 package 根目录（如 Slint 的 `[lib] path = "lib.rs"`），
            // 必须排除 build.rs 以及 tests/benches/examples 子目录，避免将测试与构建脚本混入 lib 源码。
            if dir == pkg_root_path {
                if let Ok(rel) = rs_file.strip_prefix(pkg_root_path) {
                    let first = rel
                        .components()
                        .next()
                        .and_then(|c| c.as_os_str().to_str())
                        .unwrap_or("");
                    if matches!(first, "build.rs" | "tests" | "benches" | "examples") {
                        continue;
                    }
                }
            }
            return true;
        }
    }
    false
}

/// 查找 nearest package root
fn find_nearest_package<'a>(
    file: &Path,
    package_roots: &'a [(PathBuf, String)],
) -> Option<(String, &'a PathBuf, bool)> {
    let mut found: Option<(String, &PathBuf, bool)> = None;
    let mut match_count = 0;

    for (pkg_root, pkg_name) in package_roots {
        if file.starts_with(pkg_root) {
            match_count += 1;
            // package_roots 已按路径长度降序排列，第一个匹配即为 nearest
            if found.is_none() {
                found = Some((pkg_name.clone(), pkg_root, match_count > 1));
            }
        }
    }

    // 如果有多个匹配，标记为 nearest
    if let Some((name, root, _)) = found {
        found = Some((name, root, match_count > 1));
    }

    found
}

/// 查找文件所属 target
fn find_target_for_file(
    file: &Path,
    repo_root: &Path,
    pkg_root: &PathBuf,
    pkg_name: &str,
    all_targets: &[TargetModel],
    _all_packages: &[PackageModel],
) -> TargetMatchResult {
    // 优先匹配显式声明的 crate_root_file（覆盖 [lib] path = "lib.rs" / [[bin]] path = "..."）。
    let repo_rel = path_relative_to(file, repo_root);
    let repo_rel_norm = repo_rel.trim_start_matches("./");
    for t in all_targets.iter().filter(|t| t.package_name == pkg_name) {
        let target_rel_norm = t
            .crate_root_file
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
        if repo_rel_norm == target_rel_norm {
            return TargetMatchResult::ExactTarget {
                name: t.name.clone(),
                reason: format!("source-owned-by-{}-target-root", t.kind),
                confidence: 0.90,
            };
        }
    }

    // 文件相对于 package root 的路径
    let rel_to_pkg = file.strip_prefix(pkg_root).unwrap_or(file);
    let rel_str = rel_to_pkg.to_string_lossy().replace('\\', "/");

    // 检查是否为 target root 文件
    // src/lib.rs → lib target
    if rel_str == "src/lib.rs" {
        return TargetMatchResult::ExactTarget {
            name: pkg_name.replace('-', "_"),
            reason: "source-owned-by-lib-target-root".to_string(),
            confidence: 0.90,
        };
    }

    // src/main.rs → default bin target
    if rel_str == "src/main.rs" {
        return TargetMatchResult::ExactTarget {
            name: pkg_name.replace('-', "_"),
            reason: "source-owned-by-bin-target-root".to_string(),
            confidence: 0.90,
        };
    }

    // src/bin/foo.rs → named bin target
    if let Some(rest) = rel_str.strip_prefix("src/bin/") {
        if rest.ends_with(".rs") && !rest.contains('/') {
            let bin_name = rest.trim_end_matches(".rs");
            return TargetMatchResult::ExactTarget {
                name: bin_name.to_string(),
                reason: "source-owned-by-named-bin-target-root".to_string(),
                confidence: 0.90,
            };
        }
        // src/bin/foo/main.rs → named bin target (optional, 极低成本顺手包含)
        if let Some(main_rest) = rest.strip_suffix("/main.rs") {
            if !main_rest.contains('/') {
                return TargetMatchResult::ExactTarget {
                    name: main_rest.to_string(),
                    reason: "source-owned-by-named-bin-target-root".to_string(),
                    confidence: 0.90,
                };
            }
        }
    }

    // 非 target root 文件：检查 package 有多少个 target
    let pkg_targets: Vec<&TargetModel> = all_targets
        .iter()
        .filter(|t| t.package_name == pkg_name)
        .collect();

    if pkg_targets.is_empty() {
        // package 无 target
        return TargetMatchResult::NoTarget {
            reason: "source-target-missing".to_string(),
            confidence: 0.50,
        };
    }

    if pkg_targets.len() == 1 {
        // 单 target package，归入唯一 target
        // confidence 0.90：单 target 归属是确定性推理（不是启发式猜测），
        // 与 ExactTarget（target root 文件）同档，因为不存在 target 歧义。
        let t = pkg_targets[0];
        let reason = format!("source-owned-by-{}-target-root", t.kind);
        return TargetMatchResult::SingleTarget {
            name: t.name.clone(),
            reason,
            confidence: 0.90,
        };
    }

    // 多 target package：bin+lib 并存时非 target-root 文件默认归 lib target。
    // Rust 语义：bin target 只含 src/main.rs 与 src/bin/*，其余 src/ 文件
    // 属于 lib。mod-graph reachability 未实现前，这是最接近正确的默认归属；
    // 消掉的是 "无 package 归属"（crate-wide 调用索引失联），不是猜测。
    // 纯多 bin（无 lib）仍走 Ambiguous 不猜。
    let lib_target = pkg_targets
        .iter()
        .find(|t| t.kind == TargetKind::Lib.as_str());
    if let Some(lib) = lib_target {
        return TargetMatchResult::SingleTarget {
            name: lib.name.clone(),
            reason: "source-owned-by-default-lib-target".to_string(),
            confidence: 0.80,
        };
    }

    // 纯多 bin（无 lib）：不猜 target（不做 mod graph traversal）
    TargetMatchResult::AmbiguousTarget {
        name: None,
        reason: "source-target-ambiguous".to_string(),
        confidence: 0.50,
    }
}

/// 计算 path 相对于 base 的 POSIX 相对路径
fn path_relative_to(path: &Path, base: &Path) -> String {
    match path.strip_prefix(base) {
        Ok(rel) => {
            let s = rel.to_string_lossy().to_string();
            if s.is_empty() {
                ".".to_string()
            } else {
                s.replace('\\', "/")
            }
        }
        Err(_) => path.to_string_lossy().replace('\\', "/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::scan_manifests;

    #[test]
    fn custom_lib_path_at_package_root_owns_siblings_but_excludes_build_and_tests() {
        let dir = std::env::temp_dir().join(format!(
            "codelattice-pm-libpath-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo-slint\"\nversion = \"0.1.0\"\n[lib]\npath = \"lib.rs\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("lib.rs"), "mod widget;\n").unwrap();
        std::fs::write(dir.join("widget.rs"), "pub fn draw() {}\n").unwrap();
        std::fs::write(dir.join("build.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("tests/smoke.rs"), "#[test] fn t() {}\n").unwrap();

        let scan = scan_manifests(&dir);
        let ownership = scan_source_ownership(&dir, &scan.packages, &scan.targets);
        let _ = std::fs::remove_dir_all(&dir);

        let by_path: std::collections::HashMap<_, _> = ownership
            .source_ownership
            .iter()
            .map(|o| (o.source_path.as_str(), o))
            .collect();

        assert_eq!(by_path["lib.rs"].package.as_deref(), Some("demo-slint"));
        assert_eq!(by_path["lib.rs"].target.as_deref(), Some("demo_slint"));
        assert_eq!(by_path["widget.rs"].package.as_deref(), Some("demo-slint"));
        assert_eq!(by_path["build.rs"].package, None);
        assert_eq!(by_path["tests/smoke.rs"].package, None);
    }
}
