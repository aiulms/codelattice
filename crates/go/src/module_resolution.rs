//! Go 包索引与 import 路径分类（内部包 / 标准库 / 外部第三方模块）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Import 分类结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoImportKind {
    InternalPackage { pkg_rel_dir: String },
    Stdlib,
    External,
}

/// 项目级 Go 包索引（按相对包目录组织，避免执行 `go list`）。
#[derive(Debug, Clone, Default)]
pub struct GoPackageIndex {
    pub module_path: Option<String>,
    pub replaces: Vec<(String, String)>,
    pub import_to_pkg_dir: BTreeMap<String, String>,
    pub pkg_dir_to_files: BTreeMap<String, Vec<PathBuf>>,
}

impl GoPackageIndex {
    pub fn build(
        root: &Path,
        module_path: Option<&str>,
        replaces: &[(String, String)],
        source_files: &[PathBuf],
    ) -> Self {
        let mut idx = Self {
            module_path: module_path.map(str::to_string),
            replaces: replaces.to_vec(),
            import_to_pkg_dir: BTreeMap::new(),
            pkg_dir_to_files: BTreeMap::new(),
        };

        for file in source_files {
            let pkg_dir = pkg_rel_dir_for_file(root, file);
            idx.pkg_dir_to_files
                .entry(pkg_dir.clone())
                .or_default()
                .push(file.clone());
            if let Some(mod_path) = module_path {
                let full_import = if pkg_dir == "." {
                    mod_path.to_string()
                } else {
                    format!("{}/{pkg_dir}", mod_path.trim_end_matches('/'))
                };
                idx.import_to_pkg_dir.insert(full_import, pkg_dir);
            }
        }
        idx
    }

    /// 判定 import 路径是项目内部包、Go 标准库还是外部模块。
    pub fn resolve_import(&self, import_path: &str) -> GoImportKind {
        let trimmed = import_path.trim();
        if let Some(pkg_dir) = self.import_to_pkg_dir.get(trimmed) {
            return GoImportKind::InternalPackage {
                pkg_rel_dir: pkg_dir.clone(),
            };
        }

        // 检查本地 `replace old => ./subpath` 重定向是否指向本仓内的包目录。
        for (old_mod, new_target) in &self.replaces {
            if !new_target.starts_with("./") {
                continue;
            }
            if trimmed == old_mod || trimmed.starts_with(&format!("{old_mod}/")) {
                let suffix = trimmed
                    .strip_prefix(old_mod)
                    .unwrap_or("")
                    .trim_start_matches('/');
                let base = new_target.trim_start_matches("./").trim_end_matches('/');
                let candidate = if suffix.is_empty() {
                    if base.is_empty() {
                        ".".to_string()
                    } else {
                        base.to_string()
                    }
                } else if base.is_empty() {
                    suffix.to_string()
                } else {
                    format!("{base}/{suffix}")
                };
                if self.pkg_dir_to_files.contains_key(&candidate) {
                    return GoImportKind::InternalPackage {
                        pkg_rel_dir: candidate,
                    };
                }
            }
        }

        // Go 规范约定：首段不含域名点号 `.` 的 import 路径属于标准库。
        let first_seg = trimmed.split('/').next().unwrap_or(trimmed);
        if !first_seg.contains('.') {
            GoImportKind::Stdlib
        } else {
            GoImportKind::External
        }
    }
}

/// 计算源文件所属的 POSIX 相对包目录（根目录文件归 `"."`）。
pub fn pkg_rel_dir_for_file(root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file);
    match rel.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            parent.to_string_lossy().replace('\\', "/")
        }
        _ => ".".to_string(),
    }
}
