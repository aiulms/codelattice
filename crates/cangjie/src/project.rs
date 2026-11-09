use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

use crate::manifest::{CangjieManifest, CangjieManifestError, WorkspaceManifest};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Minimal Cangjie project model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CangjieProject {
    /// Absolute path to the project root (directory containing cjpm.toml).
    pub root: PathBuf,
    /// Parsed root cjpm.toml manifest.
    pub manifest: CangjieManifest,
    /// All packages in the project (workspace members, or single root package).
    pub packages: Vec<CangjiePackageInfo>,
    /// All Cangjie source files (.cj) discovered under src-dirs.
    pub source_files: Vec<PathBuf>,
}

/// Metadata for a single package within a Cangjie project.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CangjiePackageInfo {
    /// Package name from [package].name.
    pub name: String,
    /// Module directory relative to project root (empty string for root package).
    pub module_dir: String,
    /// Source directory relative to module_dir.
    pub src_dir: String,
    /// Package version.
    pub version: Option<String>,
    /// cjc-version constraint.
    pub cjc_version: Option<String>,
    /// output-type.
    pub output_type: Option<String>,
}

// ---------------------------------------------------------------------------
// Project root detection
// ---------------------------------------------------------------------------

/// Walk up from `start` until a `cjpm.toml` is found.
///
/// Returns the directory containing cjpm.toml, or `None` if not found
/// before reaching the filesystem root.
pub fn find_project_root(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_dir() {
        start.to_path_buf()
    } else {
        start.parent()?.to_path_buf()
    };

    loop {
        if current.join("cjpm.toml").is_file() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

// ---------------------------------------------------------------------------
// Source file discovery
// ---------------------------------------------------------------------------

/// Cangjie source file extension.
const CJ_EXTENSION: &str = "cj";

/// 测试专用故障注入环境变量：值为 `:` 分隔的路径子串。
///
/// 生产环境不会设置。root/特权环境对 chmod 000 目录仍可 read_dir，该 hook
/// 让"不可读目录必须报错"的测试不依赖进程权限。
pub const TEST_FAIL_READ_DIR_ENV: &str = "CODELATTICE_TEST_FAIL_READ_DIR";

/// 单条发现错误：出错路径 + 带类别前缀的原因。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CjDiscoveryError {
    pub path: String,
    pub reason: String,
}

/// 带错误回报的源文件发现结果。
///
/// `errors` 非空表示扫描不完整；调用方不得据此给出完整范围的结论。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CjDiscovery {
    pub files: Vec<PathBuf>,
    pub errors: Vec<CjDiscoveryError>,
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
fn injected_read_dir_error(dir: &Path, patterns: &[String]) -> Option<io::Error> {
    let dir = dir.to_string_lossy();
    patterns
        .iter()
        .find(|pattern| dir.contains(pattern.as_str()))
        .map(|pattern| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("EACCES: injected test failure (matched {pattern:?})"),
            )
        })
}

/// 递归发现 `.cj` 文件，并回报所有文件系统错误。
///
/// 与 [`list_source_files`] 的差别：`read_dir` 失败与 DirEntry 级失败都会
/// 记入 `errors` 后继续扫描兄弟目录，不再把"部分可读"伪装成"扫描完整"。
/// hidden / target / .cache / .generated 的跳过规则与旧实现保持一致。
pub fn discover_source_files(dir: &Path) -> CjDiscovery {
    let patterns = test_fail_read_dir_patterns(); // 测试 hook：仅环境变量存在时非空
    let mut discovery = CjDiscovery::default();
    collect_cj_files(dir, &mut discovery, &patterns);
    discovery
}

/// 对项目模型中的每个包 src-dir 执行发现并汇总。
///
/// 目录口径与 [`build_project_model`] 一致（`module_dir` + `src_dir`），
/// 供分析报告把发现阶段错误并入 failedFiles。
pub fn discover_project_source_files(project: &CangjieProject) -> CjDiscovery {
    let mut discovery = CjDiscovery::default();
    for package in &project.packages {
        let dir = project
            .root
            .join(&package.module_dir)
            .join(&package.src_dir);
        let package_discovery = discover_source_files(&dir);
        discovery.files.extend(package_discovery.files);
        discovery.errors.extend(package_discovery.errors);
    }
    discovery
}

/// 递归列出所有 `.cj` 文件（兼容旧 API）。
///
/// 等价于 [`discover_source_files`] 的 `files`，错误被忽略；新代码应使用
/// `discover_source_files` 以拿到不完整的证据。
pub fn list_source_files(dir: &Path) -> Result<Vec<PathBuf>, io::Error> {
    Ok(discover_source_files(dir).files)
}

fn collect_cj_files(dir: &Path, discovery: &mut CjDiscovery, injected: &[String]) {
    // 测试 hook 先于真实 read_dir：特权环境下真实读取不会失败，靠注入复现。
    if let Some(error) = injected_read_dir_error(dir, injected) {
        discovery.errors.push(CjDiscoveryError {
            path: dir.display().to_string(),
            reason: format!("read-dir-error: {error}"),
        });
        return;
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            // 不可读目录必须留证据：静默跳过会把缺文件误报为完整分析。
            discovery.errors.push(CjDiscoveryError {
                path: dir.display().to_string(),
                reason: format!("read-dir-error: {error}"),
            });
            return;
        }
    };

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                // 旧实现用 flatten() 丢弃条目级错误；这里保留为证据后继续。
                discovery.errors.push(CjDiscoveryError {
                    path: dir.display().to_string(),
                    reason: format!("dir-entry-error: {error}"),
                });
                continue;
            }
        };
        let path = entry.path();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();

        // Skip hidden dirs and common non-source dirs
        if file_name.starts_with('.') {
            continue;
        }

        if path.is_dir() {
            // Skip common build/cache dirs
            if file_name == "target" || file_name == ".cache" || file_name == ".generated" {
                continue;
            }
            collect_cj_files(&path, discovery, injected);
        } else if path.extension().map(|e| e == CJ_EXTENSION).unwrap_or(false) {
            discovery.files.push(path);
        }
    }
}

// ---------------------------------------------------------------------------
// Project model builder
// ---------------------------------------------------------------------------

/// Build a minimal `CangjieProject` from a workspace manifest.
///
/// `root` is the directory containing the workspace-level cjpm.toml.
/// Discovers all source files under each package's src-dir.
pub fn build_project_model(root: &Path) -> Result<CangjieProject, CangjieManifestError> {
    let ws: WorkspaceManifest = crate::manifest::resolve_workspace_manifest(root)?;

    let mut packages = Vec::new();
    let mut source_files = Vec::new();

    // If root has a [package], add it
    if let Some(ref pkg) = ws.root.package {
        if let Some(ref name) = pkg.name {
            if !name.is_empty() {
                let src_dir_path = root.join(&pkg.src_dir);
                if let Ok(sf) = list_source_files(&src_dir_path) {
                    source_files.extend(sf);
                }
                packages.push(CangjiePackageInfo {
                    name: name.clone(),
                    module_dir: String::new(),
                    src_dir: pkg.src_dir.clone(),
                    version: pkg.version.clone(),
                    cjc_version: pkg.cjc_version.clone(),
                    output_type: pkg.output_type.clone(),
                });
            }
        }
    }

    // Add workspace members
    for (member_dir, member_manifest) in &ws.members {
        if let Some(ref pkg) = member_manifest.package {
            if let Some(ref name) = pkg.name {
                if !name.is_empty() {
                    let src_dir_path = root.join(member_dir).join(&pkg.src_dir);
                    if let Ok(sf) = list_source_files(&src_dir_path) {
                        source_files.extend(sf);
                    }
                    packages.push(CangjiePackageInfo {
                        name: name.clone(),
                        module_dir: member_dir.clone(),
                        src_dir: pkg.src_dir.clone(),
                        version: pkg.version.clone(),
                        cjc_version: pkg.cjc_version.clone(),
                        output_type: pkg.output_type.clone(),
                    });
                }
            }
        }
    }

    Ok(CangjieProject {
        root: root.to_path_buf(),
        manifest: ws.root,
        packages,
        source_files,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_project_root_finds_workspace_fixture() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-workspace");
        let root = find_project_root(&fixture).unwrap();
        assert!(root.join("cjpm.toml").exists());
    }

    #[test]
    fn find_project_root_from_subdirectory_finds_nearest() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-workspace")
            .join("pkg1");
        // pkg1 has its own cjpm.toml, so find_project_root returns pkg1
        let root = find_project_root(&fixture).unwrap();
        assert!(root.join("cjpm.toml").exists());
        assert!(root.ends_with("pkg1"));
    }

    #[test]
    fn find_project_root_returns_none_at_filesystem_root() {
        let root = find_project_root(Path::new("/"));
        assert!(root.is_none());
    }

    #[test]
    fn list_source_files_finds_cj_files() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-basic")
            .join("src");
        let files = list_source_files(&fixture).unwrap();
        assert!(!files.is_empty());
        for f in &files {
            assert!(f.extension().unwrap() == "cj");
        }
    }

    #[test]
    fn list_source_files_empty_for_nonexistent_dir() {
        let files = list_source_files(Path::new("/nonexistent/path")).unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn discover_source_files_reports_read_dir_error() {
        let discovery = discover_source_files(Path::new("/nonexistent/path"));
        assert!(discovery.files.is_empty());
        // 旧 API 兼容路径忽略错误，但新 API 必须留下不可读证据。
        assert_eq!(discovery.errors.len(), 1);
        assert_eq!(discovery.errors[0].path, "/nonexistent/path");
        assert!(
            discovery.errors[0].reason.starts_with("read-dir-error:"),
            "{:?}",
            discovery.errors[0]
        );
    }

    #[test]
    fn discover_source_files_readable_fixture_has_no_errors() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-basic")
            .join("src");
        let discovery = discover_source_files(&fixture);
        assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
        assert!(discovery.files.iter().any(|f| f.ends_with("main.cj")));
    }

    #[test]
    fn build_project_model_single_package() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-basic");
        let project = build_project_model(&root).unwrap();
        assert_eq!(project.packages.len(), 1);
        assert_eq!(project.packages[0].name, "basic");
        assert_eq!(project.packages[0].src_dir, "src");
        assert!(!project.source_files.is_empty());
        // main.cj should be found
        let has_main = project
            .source_files
            .iter()
            .any(|f| f.to_string_lossy().contains("main.cj"));
        assert!(has_main);
    }

    #[test]
    fn build_project_model_workspace() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-workspace");
        let project = build_project_model(&root).unwrap();
        assert_eq!(project.packages.len(), 2);
        let names: Vec<&str> = project.packages.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"pkg1"));
        assert!(names.contains(&"pkg2"));
    }
}
