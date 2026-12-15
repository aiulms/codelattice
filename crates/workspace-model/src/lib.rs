pub mod impact;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

// ── Types ────────────────────────────────────────────────────────────────

/// 扫描到的项目基本信息
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub path: String,
    pub relative_path: String,
    pub name: String,
    pub language: String,
    pub supported: bool,
    pub manifest_file: String,
    /// 是否有 manifest 文件（Cargo.toml/package.json 等）。
    /// false 表示仅通过源文件扩展名推断，属于 source-only area。
    #[serde(default)]
    pub is_manifest_backed: bool,
}

impl ProjectInfo {
    /// 文件归属与图节点共用身份。纯源码目录不能冒充有清单的项目。
    pub fn workspace_node_id(&self) -> String {
        let kind = if self.is_manifest_backed {
            "project"
        } else {
            "source_area"
        };
        format!("{}:{}", kind, self.relative_path.replace('/', ":"))
    }
}

/// 工作区图节点
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceNode {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub path: String,
    pub relative_path: String,
    pub language: String,
    pub supported: bool,
    pub project_id: String,
    pub metadata: serde_json::Value,
}

/// 工作区图边
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEdge {
    pub id: String,
    pub kind: String,
    pub source: String,
    pub target: String,
    pub confidence: f64,
    pub reason: String,
    pub evidence: Option<serde_json::Value>,
}

/// 工作区图摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGraphSummary {
    pub node_count: usize,
    pub edge_count: usize,
    pub project_count: usize,
    pub cross_project_edge_count: usize,
    pub unsupported_boundary_count: usize,
    pub top_connected_projects: Vec<serde_json::Value>,
    pub bridge_scripts: Vec<serde_json::Value>,
    pub bridge_configs: Vec<serde_json::Value>,
}

/// 工作区图
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGraph {
    pub schema_version: String,
    pub root: String,
    pub nodes: Vec<WorkspaceNode>,
    pub edges: Vec<WorkspaceEdge>,
    pub summary: WorkspaceGraphSummary,
    pub cautions: Vec<String>,
    pub generated_from: serde_json::Value,
    /// 扫描完整性；partial/truncated 时 projectCount 等计数不是完整结论。
    pub scan: ScanCompleteness,
}

// ── Constants ────────────────────────────────────────────────────────────

const MAX_WALK_DEPTH: usize = 5;
const MAX_ENTRIES: usize = 5000;

/// 遍历预算与显式过滤。include/exclude 是相对 root 的路径前缀；
/// exclude 优先于 include；`.gitignore` / `.ignore` 规则在遍历期生效。
#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub max_depth: usize,
    pub max_entries: usize,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            include: Vec::new(),
            exclude: Vec::new(),
            max_depth: MAX_WALK_DEPTH,
            max_entries: MAX_ENTRIES,
        }
    }
}

/// 扫描完整性：partial/truncated 时不得把计数包装成完整结论。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanCompleteness {
    pub complete: bool,
    pub partial: bool,
    pub truncated: bool,
    pub reasons: Vec<String>,
    pub visited_entries: usize,
    pub max_depth: usize,
    pub max_entries: usize,
    pub read_errors: usize,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl Default for ScanCompleteness {
    fn default() -> Self {
        Self {
            complete: true,
            partial: false,
            truncated: false,
            reasons: Vec::new(),
            visited_entries: 0,
            max_depth: MAX_WALK_DEPTH,
            max_entries: MAX_ENTRIES,
            read_errors: 0,
            include: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

impl ScanCompleteness {
    fn finish(mut self) -> Self {
        self.partial = !self.complete;
        self.truncated = self
            .reasons
            .iter()
            .any(|reason| reason.starts_with("max-depth") || reason.starts_with("max-entries"));
        self
    }

    pub fn scope_json(&self, root: &Path) -> serde_json::Value {
        serde_json::json!({
            "root": root.to_string_lossy(),
            "maxDepth": self.max_depth,
            "maxEntries": self.max_entries,
            "visitedEntries": self.visited_entries,
            "include": self.include,
            "exclude": self.exclude,
            "respectsGitignore": true,
        })
    }
}

struct WalkedTree {
    /// 目录 → 该目录下通过过滤的可见文件（只含直接子文件）。
    files_by_dir: BTreeMap<PathBuf, Vec<PathBuf>>,
    completeness: ScanCompleteness,
}

fn normalize_filter_prefix(value: &str) -> Option<String> {
    let normalized = value
        .trim()
        .trim_start_matches("./")
        .trim_end_matches('/')
        .replace('\\', "/");
    if normalized.is_empty() || normalized == "." {
        None
    } else {
        Some(normalized)
    }
}

fn relative_for_filter(path: &Path, root: &Path) -> String {
    pathdiff_or_fallback(path, root).replace('\\', "/")
}

fn excluded_by(relative: &str, excludes: &[String]) -> bool {
    excludes
        .iter()
        .any(|prefix| relative == prefix || relative.starts_with(&format!("{prefix}/")))
}

fn included_by(relative: &str, includes: &[String], is_dir: bool) -> bool {
    includes.is_empty()
        || includes.iter().any(|prefix| {
            relative == prefix
                || relative.starts_with(&format!("{prefix}/"))
                || (is_dir && prefix.starts_with(&format!("{relative}/")))
        })
}

/// 单一遍历器：inventory / inspect / workspace graph / router 共用。
fn walk_visible_tree(root: &Path, options: &ScanOptions) -> WalkedTree {
    let mut files_by_dir: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    files_by_dir.insert(root.to_path_buf(), Vec::new());
    let mut completeness = ScanCompleteness {
        max_depth: options.max_depth,
        max_entries: options.max_entries,
        include: options.include.clone(),
        exclude: options.exclude.clone(),
        ..ScanCompleteness::default()
    };

    let root_for_filter = root.to_path_buf();
    let includes: Vec<String> = options
        .include
        .iter()
        .filter_map(|value| normalize_filter_prefix(value))
        .collect();
    let excludes: Vec<String> = options
        .exclude
        .iter()
        .filter_map(|value| normalize_filter_prefix(value))
        .collect();

    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(true)
        .parents(false)
        .ignore(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .follow_links(false)
        .max_depth(Some(options.max_depth))
        .filter_entry(move |entry| {
            let relative = relative_for_filter(entry.path(), &root_for_filter);
            if relative == "." {
                return true;
            }
            if excluded_by(&relative, &excludes) {
                return false;
            }
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            if let Some(name) = entry.file_name().to_str() {
                if is_dir && (SKIP_DIRS.contains(&name) || name.starts_with('.')) {
                    return false;
                }
            }
            included_by(&relative, &includes, is_dir)
        });

    for result in builder.build() {
        let entry = match result {
            Ok(entry) => entry,
            Err(error) => {
                completeness.read_errors += 1;
                completeness.complete = false;
                if completeness.reasons.len() < 8 {
                    completeness.reasons.push(format!("read-error: {error}"));
                }
                continue;
            }
        };
        if entry.depth() == 0 {
            continue;
        }
        if completeness.visited_entries >= options.max_entries {
            completeness.complete = false;
            completeness
                .reasons
                .push(format!("max-entries: {} entries", options.max_entries));
            break;
        }
        completeness.visited_entries += 1;

        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            files_by_dir.entry(entry.path().to_path_buf()).or_default();
            if entry.depth() >= options.max_depth {
                let has_children = fs::read_dir(entry.path())
                    .ok()
                    .is_some_and(|mut children| children.next().is_some());
                if has_children {
                    completeness.complete = false;
                    if completeness.reasons.len() < 8 {
                        completeness.reasons.push(format!(
                            "max-depth: depth {} at {}",
                            options.max_depth,
                            entry.path().display()
                        ));
                    }
                }
            }
        } else if file_type.is_file() {
            if let Some(parent) = entry.path().parent() {
                files_by_dir
                    .entry(parent.to_path_buf())
                    .or_default()
                    .push(entry.path().to_path_buf());
            }
        }
    }

    WalkedTree {
        files_by_dir,
        completeness: completeness.finish(),
    }
}

/// 支持的语言 → manifest 文件名
const SUPPORTED_MANIFESTS: &[(&str, &str)] = &[
    ("Cargo.toml", "rust"),
    ("pnpm-workspace.yaml", "typescript"),
    ("pnpm-workspace.yml", "typescript"),
    ("package.json", "typescript"),
    ("pyproject.toml", "python"),
    ("setup.py", "python"),
    ("cjpm.toml", "cangjie"),
    ("CMakeLists.txt", "c"),
];

/// 不支持的语言 → manifest 文件名
const UNSUPPORTED_MANIFESTS: &[(&str, &str)] = &[
    (".csproj", "csharp"),
    (".sln", "csharp"),
    ("go.mod", "go"),
    ("build.gradle", "java"),
    ("pom.xml", "java"),
];

/// 目录扫描跳过列表
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".cache",
    ".next",
    ".venv",
    "venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".codelattice-webui",
    "dogfood-output",
    "playwright-runtime",
    "bazel-out",
    "bazel-bin",
];

/// 源文件扩展名 → 语言（用于无 manifest 目录的语言检测）。
///
/// 已导出供跨 crate 复用：webui_snapshot 用它做节点语言身份标注。
/// 表内含当前不可分析语言（csharp/go/java/…）是有意的——身份标注 ≠ 可分析性；
/// 消费方不得在本表之外另建映射副本，两份表必漂。
pub const SOURCE_EXTENSIONS: &[(&str, &str)] = &[
    (".rs", "rust"),
    (".ts", "typescript"),
    (".tsx", "typescript"),
    (".js", "typescript"),
    (".py", "python"),
    (".cj", "cangjie"),
    (".c", "c"),
    (".cpp", "cpp"),
    (".h", "c"),
    (".hpp", "cpp"),
    (".m", "objc"),
    (".mm", "objc"),
    (".sh", "shell"),
    (".cs", "csharp"),
    (".go", "go"),
    (".java", "java"),
    (".kt", "kotlin"),
    (".swift", "swift"),
];

// ── Root scope classification ────────────────────────────────────────────

/// 项目根语义：区分“单项目根（可能含嵌套 manifest）”与“真正的 workspace”。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootScopeClassification {
    pub requested_root: String,
    pub effective_root: String,
    /// single-project | workspace | needs-project-selection | unknown
    pub scope: String,
    pub reason: String,
    pub workspace_manifest: Option<String>,
    pub nested_project_count: usize,
    pub nested_projects: Vec<String>,
    pub candidates: Vec<String>,
}

/// manifest 是否显式声明 workspace 成员。
fn manifest_declares_workspace(dir: &Path, manifest_file: &str) -> bool {
    match manifest_file {
        "Cargo.toml" | "cjpm.toml" | "pyproject.toml" => {
            let Ok(text) = fs::read_to_string(dir.join(manifest_file)) else {
                return false;
            };
            let Ok(value) = text.parse::<toml::Value>() else {
                return false;
            };
            match manifest_file {
                "Cargo.toml" | "cjpm.toml" => value.get("workspace").is_some(),
                "pyproject.toml" => value
                    .get("tool")
                    .and_then(|tool| tool.get("uv"))
                    .and_then(|uv| uv.get("workspace"))
                    .is_some(),
                _ => false,
            }
        }
        "package.json" => {
            let Ok(text) = fs::read_to_string(dir.join(manifest_file)) else {
                return false;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                return false;
            };
            value.get("workspaces").is_some()
        }
        "pnpm-workspace.yaml" | "pnpm-workspace.yml" => true,
        _ => false,
    }
}

/// workspace manifest 的成员选择结果（不执行 cargo metadata）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceSelection {
    /// manifest 是否显式声明了 workspace。
    pub declared: bool,
    /// 根自身是否为 package（Cargo `[package]` / cjpm `[package]`）。
    pub root_package: bool,
    /// members / workspaces.packages 原始模式。
    pub members: Vec<String>,
    /// exclude 原始模式。
    pub exclude: Vec<String>,
    /// inventory 中命中 members 且未被 exclude 的相对路径。
    pub matched_members: Vec<String>,
    /// inventory 中命中 exclude 的相对路径（仅证据）。
    pub excluded_members: Vec<String>,
}

fn normalize_relative_path(path: &str) -> String {
    path.trim()
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string()
}

/// 简单 glob：`*` 可跨路径段，`?` 匹配单字符。够用于 Cargo members。
fn manifest_pattern_matches(pattern: &str, relative: &str) -> bool {
    let pattern: Vec<char> = normalize_relative_path(pattern).chars().collect();
    let relative: Vec<char> = normalize_relative_path(relative).chars().collect();
    fn go(pattern: &[char], relative: &[char]) -> bool {
        match pattern.split_first() {
            None => relative.is_empty(),
            Some(('*', rest)) => {
                if go(rest, relative) {
                    return true;
                }
                if let Some((_, tail)) = relative.split_first() {
                    return go(pattern, tail);
                }
                false
            }
            Some(('?', rest)) => relative
                .split_first()
                .is_some_and(|(_, tail)| go(rest, tail)),
            Some((expected, rest)) => relative
                .split_first()
                .is_some_and(|(actual, tail)| actual == expected && go(rest, tail)),
        }
    }
    go(&pattern, &relative)
}

/// 解析 manifest 的 members/exclude 与根 package 身份。
pub fn workspace_selection(
    root: &Path,
    manifest_file: &str,
    inventory: &[ProjectInfo],
) -> Option<WorkspaceSelection> {
    let (declared, root_package, members, exclude) = match manifest_file {
        "Cargo.toml" | "cjpm.toml" => {
            let text = fs::read_to_string(root.join(manifest_file)).ok()?;
            let value = text.parse::<toml::Value>().ok()?;
            let workspace = value.get("workspace")?;
            let members = workspace
                .get("members")
                .and_then(|members| members.as_array())
                .map(|members| {
                    members
                        .iter()
                        .filter_map(|member| member.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let exclude = workspace
                .get("exclude")
                .and_then(|exclude| exclude.as_array())
                .map(|exclude| {
                    exclude
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (true, value.get("package").is_some(), members, exclude)
        }
        "pyproject.toml" => {
            let text = fs::read_to_string(root.join(manifest_file)).ok()?;
            let value = text.parse::<toml::Value>().ok()?;
            let workspace = value
                .get("tool")
                .and_then(|tool| tool.get("uv"))
                .and_then(|uv| uv.get("workspace"))?;
            let members = workspace
                .get("members")
                .and_then(|members| members.as_array())
                .map(|members| {
                    members
                        .iter()
                        .filter_map(|member| member.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (true, value.get("project").is_some(), members, Vec::new())
        }
        "package.json" => {
            let text = fs::read_to_string(root.join(manifest_file)).ok()?;
            let value = serde_json::from_str::<serde_json::Value>(&text).ok()?;
            let workspaces = value.get("workspaces")?;
            let members = workspaces
                .as_array()
                .map(|members| {
                    members
                        .iter()
                        .filter_map(|member| member.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .or_else(|| {
                    workspaces
                        .get("packages")
                        .and_then(|members| members.as_array())
                        .map(|members| {
                            members
                                .iter()
                                .filter_map(|member| member.as_str().map(str::to_string))
                                .collect::<Vec<_>>()
                        })
                })
                .unwrap_or_default();
            (true, value.get("name").is_some(), members, Vec::new())
        }
        _ => return None,
    };

    let children: Vec<&ProjectInfo> = inventory
        .iter()
        .filter(|project| project.supported && !project.manifest_file.is_empty())
        .filter(|project| project.relative_path != ".")
        .collect();
    let excluded_members = children
        .iter()
        .filter(|project| {
            exclude
                .iter()
                .any(|pattern| manifest_pattern_matches(pattern, &project.relative_path))
        })
        .map(|project| project.relative_path.clone())
        .collect::<Vec<_>>();
    let matched_members = children
        .iter()
        .filter(|project| {
            !excluded_members.contains(&project.relative_path)
                && members
                    .iter()
                    .any(|pattern| manifest_pattern_matches(pattern, &project.relative_path))
        })
        .map(|project| project.relative_path.clone())
        .collect::<Vec<_>>();

    Some(WorkspaceSelection {
        declared,
        root_package,
        members,
        exclude,
        matched_members,
        excluded_members,
    })
}

/// 基于一次 inventory 扫描结果判定 requested → effective root。
///
/// 关键规则：根有 manifest 且该 manifest 未声明 workspace 时，根就是单项目；
/// 子目录里的 manifest 只作为 nestedProjects 证据，绝不自动切换 effective root。
/// 按 `/` 路径段判断严格祖先："." 是所有其它条目的祖先，"a" 是 "a/b" 的祖先；
/// 同名或兄弟返回 false。用于 source-only 候选的嵌套折叠。
fn is_strict_path_ancestor(ancestor: &str, descendant: &str) -> bool {
    if ancestor == descendant {
        return false;
    }
    if ancestor == "." {
        return true;
    }
    let ancestor_segments: Vec<&str> = ancestor.split('/').collect();
    let descendant_segments: Vec<&str> = descendant.split('/').collect();
    descendant_segments.len() > ancestor_segments.len()
        && descendant_segments[..ancestor_segments.len()] == ancestor_segments[..]
}

pub fn classify_root_scope(root: &Path, inventory: &[ProjectInfo]) -> RootScopeClassification {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let requested_root = canonical.to_string_lossy().to_string();
    let manifest_projects: Vec<&ProjectInfo> = inventory
        .iter()
        .filter(|p| p.supported && !p.manifest_file.is_empty())
        .collect();
    let root_project = manifest_projects
        .iter()
        .find(|p| p.relative_path == ".")
        .copied();
    let children: Vec<&ProjectInfo> = manifest_projects
        .iter()
        .filter(|p| p.relative_path != ".")
        .copied()
        .collect();
    let child_paths: Vec<String> = children.iter().map(|p| p.relative_path.clone()).collect();
    let effective_for = |relative: &str| -> String {
        if relative == "." {
            requested_root.clone()
        } else {
            canonical.join(relative).to_string_lossy().to_string()
        }
    };

    let base = |scope: &str,
                reason: String,
                workspace_manifest: Option<String>,
                effective_root: String,
                candidates: Vec<String>| RootScopeClassification {
        requested_root: requested_root.clone(),
        effective_root,
        scope: scope.to_string(),
        reason,
        workspace_manifest,
        nested_project_count: children.len(),
        nested_projects: child_paths.clone(),
        candidates,
    };

    if let Some(root_project) = root_project {
        if manifest_declares_workspace(&canonical, &root_project.manifest_file) {
            // 候选来自 manifest 的 members/exclude 与根 package 身份，而不是
            // “扫描到 manifest 就入选”。无法解析 members 时才退回子项目证据。
            let selection = workspace_selection(&canonical, &root_project.manifest_file, inventory);
            let (reason, candidates) = if let Some(selection) = &selection {
                let mut candidates = Vec::new();
                if selection.root_package {
                    candidates.push(requested_root.clone());
                }
                candidates.extend(
                    selection
                        .matched_members
                        .iter()
                        .map(|relative| effective_for(relative)),
                );
                (
                    format!(
                        "Root manifest {} declares a workspace; candidates follow members/exclude (root package: {}; {} member(s) matched; {} excluded).",
                        root_project.manifest_file,
                        selection.root_package,
                        selection.matched_members.len(),
                        selection.excluded_members.len()
                    ),
                    candidates,
                )
            } else {
                (
                    format!(
                        "Root manifest {} declares a workspace with {} nested project(s); members could not be parsed, using nested manifests as evidence only.",
                        root_project.manifest_file,
                        children.len()
                    ),
                    children
                        .iter()
                        .map(|p| effective_for(&p.relative_path))
                        .collect(),
                )
            };
            return base(
                "workspace",
                reason,
                Some(root_project.manifest_file.clone()),
                requested_root.clone(),
                candidates,
            );
        }
        return base(
            "single-project",
            format!(
                "Root manifest {} is not a workspace manifest; {} nested manifest(s) are treated as nested projects, not as a root switch.",
                root_project.manifest_file,
                children.len()
            ),
            None,
            requested_root.clone(),
            vec![requested_root.clone()],
        );
    }

    if children.len() == 1 {
        let child = children[0];
        return base(
            "single-project",
            "Root has no manifest; the single nested manifest-backed project is the effective root."
                .to_string(),
            None,
            effective_for(&child.relative_path),
            vec![effective_for(&child.relative_path)],
        );
    }
    if children.len() >= 2 {
        return base(
            "workspace",
            format!(
                "Root has no manifest and contains {} manifest-backed projects; explicit project selection is required.",
                children.len()
            ),
            None,
            requested_root.clone(),
            children
                .iter()
                .map(|p| effective_for(&p.relative_path))
                .collect(),
        );
    }

    let source_only: Vec<&ProjectInfo> = inventory
        .iter()
        .filter(|p| p.supported && p.manifest_file.is_empty())
        .collect();
    // 嵌套折叠（2026-10-23，cjgui native/ 形状）：source-only 条目按“目录直接
    // 子文件”建出，父条目作为分析根时递归覆盖子树——父子并列为候选等于
    // 同一棵树算两次。路径是另一候选严格子孙的条目不算独立候选；
    // 兄弟目录（无嵌套关系）不受影响，真实多项目歧义保护保持。
    let collapsed: Vec<&ProjectInfo> = source_only
        .iter()
        .copied()
        .filter(|candidate| {
            !source_only.iter().any(|other| {
                is_strict_path_ancestor(&other.relative_path, &candidate.relative_path)
            })
        })
        .collect();
    if collapsed.len() == 1 {
        return base(
            "single-project",
            "Root has no manifest; a single source-only area is the effective root.".to_string(),
            None,
            requested_root.clone(),
            vec![requested_root.clone()],
        );
    }
    base(
        "needs-project-selection",
        if collapsed.is_empty() {
            "No supported project or source area was detected under the requested root.".to_string()
        } else {
            format!(
                "{} source-only areas and no manifest-backed project; selection is ambiguous.",
                collapsed.len()
            )
        },
        None,
        requested_root.clone(),
        collapsed
            .iter()
            .map(|p| effective_for(&p.relative_path))
            .collect(),
    )
}

// ── Project identity / source boundary ───────────────────────────────────

/// 根项目身份：从根 manifest 派生的稳定身份（不执行任何构建工具）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectIdentity {
    /// manifest 声明的项目名（无法解析时为 None）。
    pub name: Option<String>,
    /// 相对 requested root 的路径；根项目为 "."。
    pub relative_path: String,
    pub manifest_file: String,
    pub language: String,
}

/// 查询/分析所用的源码边界。
///
/// 单项目根即使含嵌套 manifest，也不会切换 effective root；但嵌套的
/// **独立 package** 不属于根项目源码。查询投影必须显式排除这些前缀，
/// 而不是依赖“是否发生 workspace 路由”。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSourceBoundary {
    /// single-project | workspace-root-package | workspace | repository | ...
    pub scope: String,
    pub project: Option<ProjectIdentity>,
    /// 相对路径前缀：边界外（嵌套独立项目）。
    pub excluded_prefixes: Vec<String>,
    /// 边界依据（稳定字符串，供结果契约展示）。
    pub basis: String,
}

impl ProjectSourceBoundary {
    /// 是否真的需要过滤（无边界的纯仓库范围返回 false）。
    pub fn has_exclusions(&self) -> bool {
        !self.excluded_prefixes.is_empty()
    }

    /// 路径是否在边界外。
    pub fn excludes_path(&self, path: &str) -> bool {
        let path = path.trim_start_matches("./");
        !path.is_empty()
            && self
                .excluded_prefixes
                .iter()
                .any(|prefix| path == prefix || path.starts_with(&format!("{prefix}/")))
    }
}

/// 读取 manifest 声明的项目名（不执行任何构建工具）。inventory 的
/// `ProjectInfo.name` 通常是目录名，不能当作项目身份。
fn manifest_project_name(root: &Path, manifest_file: &str) -> Option<String> {
    let path = root.join(manifest_file);
    match manifest_file {
        "Cargo.toml" | "cjpm.toml" => {
            let text = fs::read_to_string(path).ok()?;
            let value = text.parse::<toml::Value>().ok()?;
            value
                .get("package")
                .and_then(|package| package.get("name"))
                .and_then(toml::Value::as_str)
                .or_else(|| {
                    value
                        .get("project")
                        .and_then(|project| project.get("name"))
                        .and_then(toml::Value::as_str)
                })
                .filter(|name| !name.trim().is_empty())
                .map(str::to_string)
        }
        "package.json" => {
            let text = fs::read_to_string(path).ok()?;
            let value = serde_json::from_str::<serde_json::Value>(&text).ok()?;
            value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .map(str::to_string)
        }
        "pyproject.toml" => {
            let text = fs::read_to_string(path).ok()?;
            let value = text.parse::<toml::Value>().ok()?;
            value
                .get("project")
                .and_then(|project| project.get("name"))
                .and_then(toml::Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .map(str::to_string)
        }
        _ => None,
    }
}

fn project_info_identity(root: &Path, project: &ProjectInfo) -> ProjectIdentity {
    let project_root = if project.relative_path.is_empty() || project.relative_path == "." {
        root.to_path_buf()
    } else {
        root.join(&project.relative_path)
    };
    // 优先 manifest 声明的名字；目录名仅作为回退，不能冒充项目身份。
    let name = manifest_project_name(&project_root, &project.manifest_file).or_else(|| {
        if project.name.trim().is_empty() {
            None
        } else {
            Some(project.name.clone())
        }
    });
    ProjectIdentity {
        name,
        relative_path: if project.relative_path.is_empty() {
            ".".to_string()
        } else {
            project.relative_path.clone()
        },
        manifest_file: project.manifest_file.clone(),
        language: project.language.clone(),
    }
}

fn normalize_boundary_prefix(path: &str) -> Option<String> {
    let normalized = path
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string();
    if normalized.is_empty() || normalized == "." {
        None
    } else {
        Some(normalized)
    }
}

fn nested_prefixes(classification: &RootScopeClassification) -> Vec<String> {
    classification
        .nested_projects
        .iter()
        .filter_map(|path| normalize_boundary_prefix(path))
        .collect()
}

/// 从根分类 + inventory 派生项目身份与源码边界。
///
/// 规则：
/// - `single-project` 且根有 manifest：身份 = 根 manifest；排除前缀 =
///   `classification.nested_projects`（嵌套独立项目）。
/// - `single-project` 且 effective root 是唯一子项目：身份 = 该子项目，无排除。
/// - `workspace`：根 package 存在时身份 = 根 package，排除嵌套项目；
///   无根 package 时身份为 None、scope=workspace（必须显式选根，不能冒充项目查询）。
/// - 其他：身份 None、scope=repository/unknown，如实声明范围。
pub fn derive_project_source_boundary(
    root: &Path,
    inventory: &[ProjectInfo],
    classification: &RootScopeClassification,
) -> ProjectSourceBoundary {
    let root_project = inventory
        .iter()
        .find(|project| project.relative_path == "." && !project.manifest_file.is_empty());
    let child_project = if classification.effective_root != classification.requested_root {
        let effective = Path::new(&classification.effective_root);
        inventory.iter().find(|project| {
            !project.relative_path.is_empty() && root.join(&project.relative_path) == effective
        })
    } else {
        None
    };

    if classification.scope == "single-project" {
        if let Some(project) = root_project {
            let excluded = nested_prefixes(classification);
            return ProjectSourceBoundary {
                scope: "single-project".to_string(),
                project: Some(project_info_identity(root, project)),
                basis: if excluded.is_empty() {
                    "single-project:project-identity".to_string()
                } else {
                    "single-project:nested-independent-projects-excluded".to_string()
                },
                excluded_prefixes: excluded,
            };
        }
        if let Some(project) = child_project {
            return ProjectSourceBoundary {
                scope: "single-project".to_string(),
                project: Some(project_info_identity(root, project)),
                excluded_prefixes: Vec::new(),
                basis: "single-project:effective-root-is-only-child".to_string(),
            };
        }
    }

    if classification.scope == "workspace" {
        // 只有 manifest 真的声明了根 package（Cargo/cjpm `[package]`、
        // uv `[project]`、package.json `name`）才算项目身份；仅有
        // `[workspace]` 的清单不能冒充根 package。
        let root_package_declared = root_project
            .and_then(|project| {
                workspace_selection(root, &project.manifest_file, inventory)
                    .map(|selection| selection.root_package)
            })
            .unwrap_or(false);
        if let Some(project) = root_project.filter(|_| root_package_declared) {
            // 根 package 与 workspace 共用目录：查询边界排除所有嵌套项目，
            // 与 MCP 路由证据保持一致。
            return ProjectSourceBoundary {
                scope: "workspace-root-package".to_string(),
                project: Some(project_info_identity(root, project)),
                excluded_prefixes: nested_prefixes(classification),
                basis: "workspace-root-package:nested-projects-excluded".to_string(),
            };
        }
        return ProjectSourceBoundary {
            scope: "workspace".to_string(),
            project: None,
            excluded_prefixes: Vec::new(),
            basis: "workspace:explicit-project-selection-required".to_string(),
        };
    }

    ProjectSourceBoundary {
        scope: if classification.scope.is_empty() {
            "unknown".to_string()
        } else {
            classification.scope.clone()
        },
        project: None,
        excluded_prefixes: Vec::new(),
        basis: "root-scope:no-single-project-identity".to_string(),
    }
}

// ── Language support classification ──────────────────────────────────────

fn is_language_supported(lang: &str) -> bool {
    matches!(
        lang,
        "rust" | "typescript" | "cangjie" | "arkts" | "c" | "cpp" | "python" | "shell" | "objc"
    )
}

// ── scan_workspace_inventory ─────────────────────────────────────────────

/// 扫描工作区目录，检测所有项目和配置文件（默认过滤与预算）。
pub fn scan_workspace_inventory(
    root: &Path,
    redact_root: bool,
) -> Result<Vec<ProjectInfo>, String> {
    scan_workspace_inventory_detailed(root, redact_root, &ScanOptions::default())
        .map(|(projects, _)| projects)
}

/// 带完整性信息的 inventory 扫描。include/exclude 与 `.gitignore` 在遍历期
/// 生效；触顶/读失败时 `complete=false`，调用方不得把计数当完整结论。
pub fn scan_workspace_inventory_detailed(
    root: &Path,
    redact_root: bool,
    options: &ScanOptions,
) -> Result<(Vec<ProjectInfo>, ScanCompleteness), String> {
    if !root.is_dir() {
        return Err(format!("root is not a directory: {}", root.display()));
    }
    let root = root
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize root: {}", e))?;

    let tree = walk_visible_tree(&root, options);
    let mut projects = Vec::new();
    let mut seen = HashSet::new();
    for (dir, visible_files) in &tree.files_by_dir {
        if let Some(info) = detect_project_at_visible(dir, &root, redact_root, visible_files) {
            if seen.insert(info.relative_path.clone()) {
                projects.push(info);
            }
        }
    }
    projects.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok((projects, tree.completeness))
}

/// 只在“遍历期可见”的文件集合上检测项目，避免被 .gitignore 排除的
/// manifest 仍然把目录标成项目。
fn detect_project_at_visible(
    dir: &Path,
    root: &Path,
    redact_root: bool,
    visible_files: &[PathBuf],
) -> Option<ProjectInfo> {
    let visible_names: HashSet<&str> = visible_files
        .iter()
        .filter_map(|path| path.file_name().and_then(|n| n.to_str()))
        .collect();

    for (manifest_name, language) in SUPPORTED_MANIFESTS {
        if visible_names.contains(manifest_name) {
            let name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            let relative = pathdiff_or_fallback(dir, root);
            return Some(ProjectInfo {
                path: redact_path(dir, root, redact_root),
                relative_path: relative,
                name,
                language: language.to_string(),
                supported: is_language_supported(language),
                manifest_file: manifest_name.to_string(),
                is_manifest_backed: true,
            });
        }
    }

    for (manifest_name, language) in UNSUPPORTED_MANIFESTS {
        let matched = if manifest_name.starts_with('.') {
            let wanted = manifest_name.trim_start_matches('.');
            visible_names.iter().any(|name| {
                Path::new(name)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| wanted.eq_ignore_ascii_case(ext))
            })
        } else {
            visible_names.contains(manifest_name)
        };
        if matched {
            let name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            let relative = pathdiff_or_fallback(dir, root);
            return Some(ProjectInfo {
                path: redact_path(dir, root, redact_root),
                relative_path: relative,
                name,
                language: language.to_string(),
                supported: false,
                manifest_file: manifest_name.to_string(),
                is_manifest_backed: true,
            });
        }
    }

    detect_by_extensions_visible(dir, root, redact_root, visible_files)
}

/// 通过可见源文件扩展名推断目录语言（仅无 manifest 时）。
fn detect_by_extensions_visible(
    dir: &Path,
    root: &Path,
    redact_root: bool,
    visible_files: &[PathBuf],
) -> Option<ProjectInfo> {
    let mut lang_counts = BTreeMap::<String, usize>::new();
    let mut source_count = 0;

    for path in visible_files {
        let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        let ext_with_dot = format!(".{ext}");
        for (suffix, lang) in SOURCE_EXTENSIONS {
            if ext_with_dot == *suffix {
                *lang_counts.entry(lang.to_string()).or_insert(0) += 1;
                source_count += 1;
                break;
            }
        }
    }

    if source_count < 2 {
        return None;
    }
    let best_lang = lang_counts
        .iter()
        .max_by_key(|(_, count)| *count)
        .map(|(lang, _)| lang.as_str())
        .unwrap_or("unknown");
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    let relative = pathdiff_or_fallback(dir, root);
    Some(ProjectInfo {
        path: redact_path(dir, root, redact_root),
        relative_path: relative,
        name,
        language: best_lang.to_string(),
        supported: is_language_supported(best_lang),
        manifest_file: String::new(),
        is_manifest_backed: false,
    })
}

// ── inspect_workspace_inventory（多语言卡 2）──────────────────────────────
// 独立体检入口：与 scan_workspace_inventory 并行，不复用其"单目录单语言"摘要语义。
// 隔离约束：autoEntry / MCP 共享 scan_workspace_inventory 与 detect_by_extensions，
// 二者行为语义零改动；本节只新增类型与新函数，遍历防护复用既有常量。

/// 体检行：一行 = (relativePath, language)。unrecognized 行 language 为 None（缺席）。
/// 结构只在进程内传给 CLI 组装 JSON，不落盘不走网络，不 derive serde。
#[derive(Debug, Clone)]
pub struct InspectionArea {
    pub relative_path: String,
    pub name: Option<String>,
    pub language: Option<String>,
    pub confidence: &'static str,
    pub evidence: InspectionEvidence,
    pub source_file_count: u64,
    /// None = 可分析行；known-unsupported（认得出、不会做）/ unrecognized（自定义扩展名）
    pub recognition: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub enum InspectionEvidence {
    Manifest { file: String },
    ExtensionHistogram { extension: String, count: u64 },
}

/// 体检结果三桶；桶归属按静态语言支持表，analyzable（这台二进制能不能跑）
/// 由 CLI 层按 feature 判定，本层只产语言与证据。
#[derive(Debug, Clone, Default)]
pub struct WorkspaceInspection {
    pub projects: Vec<InspectionArea>,
    pub source_only_areas: Vec<InspectionArea>,
    pub unsupported_areas: Vec<InspectionArea>,
    /// 表内语言 → 本次遍历可见的源文件相对路径（用于与 analyze 文件集做差集）。
    pub source_files_by_language: BTreeMap<String, Vec<String>>,
    /// 遍历预算/忽略/读失败的完整性证据。
    pub scan: ScanCompleteness,
}

/// 单目录体检中间结果：直方图只按当前目录文件计，不递归子目录。
struct InspectionDirHist {
    /// 表内语言 → 当前目录文件数
    langs: std::collections::BTreeMap<String, u64>,
    /// 表外扩展名 → 当前目录文件数（unrecognized）
    unknown_exts: std::collections::BTreeMap<String, u64>,
    /// L1 manifest 命中（文件名、语言、静态可分析性）
    manifest: Option<(String, &'static str, bool)>,
}

/// 文件夹体检：逐目录产出多语言行，回答"这里有什么项目/语言/多少文件"。
pub fn inspect_workspace_inventory(root: &Path) -> Result<WorkspaceInspection, String> {
    inspect_workspace_inventory_detailed(root, &ScanOptions::default())
        .map(|(inspection, _)| inspection)
}

/// 带完整性信息的体检入口；与 inventory/graph 共用同一 walker 和忽略语义。
pub fn inspect_workspace_inventory_detailed(
    root: &Path,
    options: &ScanOptions,
) -> Result<(WorkspaceInspection, ScanCompleteness), String> {
    if !root.is_dir() {
        return Err(format!("root is not a directory: {}", root.display()));
    }
    let root = root
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize root: {e}"))?;

    let tree = walk_visible_tree(&root, options);
    let mut dir_rows: BTreeMap<String, InspectionDirHist> = BTreeMap::new();
    for (dir, visible_files) in &tree.files_by_dir {
        let rel = pathdiff_or_fallback(dir, &root);
        dir_rows.insert(rel, inspect_dir_histogram(dir, visible_files));
    }

    let mut insp = WorkspaceInspection::default();
    // (manifest 目录, 语言)：嵌套压制与 sourceFileCount 树内求和的锚点
    let mut manifest_rows: Vec<(String, String)> = Vec::new();

    for (rel, hist) in &dir_rows {
        if let Some((file, lang, supported)) = &hist.manifest {
            // manifest 行 name 与 detect_project_at_visible 同口径
            let name = Path::new(rel)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            let area = InspectionArea {
                relative_path: rel.clone(),
                name: Some(name),
                language: Some(lang.to_string()),
                confidence: "certain",
                evidence: InspectionEvidence::Manifest { file: file.clone() },
                // 先占 0，行生成后按树内直方图求和回填
                source_file_count: 0,
                recognition: if *supported {
                    None
                } else {
                    Some("known-unsupported")
                },
            };
            if *supported {
                insp.projects.push(area);
            } else {
                insp.unsupported_areas.push(area);
            }
            manifest_rows.push((rel.clone(), lang.to_string()));
        }

        for (lang, count) in &hist.langs {
            if is_language_supported(lang) {
                // L3 可分析区 ≥2 才报（对齐现有扫描器阈值；1 个 .py 不报）
                if *count >= 2 {
                    insp.source_only_areas.push(InspectionArea {
                        relative_path: rel.clone(),
                        name: None,
                        language: Some(lang.clone()),
                        confidence: "medium",
                        evidence: InspectionEvidence::ExtensionHistogram {
                            extension: extension_of_language(lang),
                            count: *count,
                        },
                        source_file_count: *count,
                        recognition: None,
                    });
                }
            } else {
                // unsupported 表内语言 ≥1 就报（1 个 .java 也要看见）
                insp.unsupported_areas.push(InspectionArea {
                    relative_path: rel.clone(),
                    name: None,
                    language: Some(lang.clone()),
                    confidence: "medium",
                    evidence: InspectionEvidence::ExtensionHistogram {
                        extension: extension_of_language(lang),
                        count: *count,
                    },
                    source_file_count: *count,
                    recognition: Some("known-unsupported"),
                });
            }
        }

        for (ext, count) in &hist.unknown_exts {
            // unrecognized：自定义扩展名，可能是生成物；language 省略，≥1 就报
            insp.unsupported_areas.push(InspectionArea {
                relative_path: rel.clone(),
                name: None,
                language: None,
                confidence: "low",
                evidence: InspectionEvidence::ExtensionHistogram {
                    extension: ext.clone(),
                    count: *count,
                },
                source_file_count: *count,
                recognition: Some("unrecognized"),
            });
        }
    }

    // manifest 行 sourceFileCount = 项目树内该语言直方图求和（不读内容，只汇总已扫计数）
    let manifest_count = insp
        .projects
        .iter_mut()
        .chain(insp.unsupported_areas.iter_mut())
        .filter(|a| matches!(a.evidence, InspectionEvidence::Manifest { .. }))
        .map(|a| {
            (
                a.relative_path.clone(),
                a.language.clone().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    for (mpath, mlang) in &manifest_count {
        let total: u64 = dir_rows
            .iter()
            .filter(|(d, _)| path_within(d, mpath))
            .filter_map(|(_, h)| h.langs.get(mlang))
            .sum();
        let target = insp
            .projects
            .iter_mut()
            .chain(insp.unsupported_areas.iter_mut())
            .find(|a| {
                a.relative_path == *mpath
                    && matches!(a.evidence, InspectionEvidence::Manifest { .. })
                    && a.language.as_deref() == Some(mlang.as_str())
            });
        if let Some(area) = target {
            area.source_file_count = total;
        }
    }

    // 嵌套压制：manifest 项目只压同语言的直方图重复上报
    let suppress = |area: &InspectionArea| -> bool {
        let Some(lang) = area.language.as_deref() else {
            return false;
        };
        if !matches!(area.evidence, InspectionEvidence::ExtensionHistogram { .. }) {
            return false;
        }
        manifest_rows
            .iter()
            .any(|(mpath, mlang)| mlang == lang && path_within(&area.relative_path, mpath))
    };
    insp.source_only_areas.retain(|a| !suppress(a));
    insp.unsupported_areas.retain(|a| !suppress(a));

    // 文件清单：与 analyze 的 analyzedFiles 做差集，解释"inspect 看到但
    // analyze 未分析 / analyze 分析但 inspect 未见"的差异，不强行对齐计数。
    let mut files_by_language: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in tree.files_by_dir.values().flatten() {
        let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
            continue;
        };
        let dotted = format!(".{}", ext.to_lowercase());
        let Some((_, language)) = SOURCE_EXTENSIONS
            .iter()
            .find(|(suffix, _)| *suffix == dotted)
        else {
            continue;
        };
        let relative = pathdiff_or_fallback(path, &root).replace('\\', "/");
        files_by_language
            .entry(language.to_string())
            .or_default()
            .push(relative);
    }
    for files in files_by_language.values_mut() {
        files.sort();
        files.dedup();
    }
    insp.source_files_by_language = files_by_language;
    insp.scan = tree.completeness.clone();

    Ok((insp, tree.completeness))
}

/// 当前目录 manifest 检测 + 扩展名直方图（只统计遍历期可见文件）。
fn inspect_dir_histogram(dir: &Path, visible_files: &[PathBuf]) -> InspectionDirHist {
    let mut hist = InspectionDirHist {
        langs: BTreeMap::new(),
        unknown_exts: BTreeMap::new(),
        manifest: None,
    };

    let visible_names: HashSet<&str> = visible_files
        .iter()
        .filter_map(|path| path.file_name().and_then(|n| n.to_str()))
        .collect();

    'outer: for (table, supported_table) in
        [(SUPPORTED_MANIFESTS, true), (UNSUPPORTED_MANIFESTS, false)]
    {
        for (manifest_name, language) in table {
            let hit = if manifest_name.starts_with('.') {
                let wanted = manifest_name.trim_start_matches('.');
                visible_names.iter().any(|name| {
                    Path::new(name)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| wanted.eq_ignore_ascii_case(ext))
                })
            } else {
                visible_names.contains(manifest_name)
            };
            if hit {
                hist.manifest = Some((
                    manifest_name.to_string(),
                    *language,
                    supported_table && is_language_supported(language),
                ));
                break 'outer;
            }
        }
    }
    let _ = dir;

    let manifest_names: HashSet<&str> = SUPPORTED_MANIFESTS
        .iter()
        .chain(UNSUPPORTED_MANIFESTS)
        .map(|(n, _)| *n)
        .collect();

    for path in visible_files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // manifest 文件已被 L1 消费，不进直方图
        if manifest_names.contains(name) {
            continue;
        }
        // 无扩展名文件没有扩展名证据，跳过（不发明）
        let Some(ext) = path.extension().and_then(|x| x.to_str()) else {
            continue;
        };
        let dotted = format!(".{}", ext.to_lowercase());
        match SOURCE_EXTENSIONS
            .iter()
            .find(|(suffix, _)| *suffix == dotted)
        {
            Some((_, lang)) => *hist.langs.entry(lang.to_string()).or_insert(0) += 1,
            None => *hist.unknown_exts.entry(dotted).or_insert(0) += 1,
        }
    }
    hist
}

/// 语言 → 代表扩展名（直方图 evidence 用；扩展名表内该语言任一扩展名均可，
/// 取首个命中，保证与共享表一致而不是另写一份）。
fn extension_of_language(lang: &str) -> String {
    SOURCE_EXTENSIONS
        .iter()
        .find(|(_, l)| *l == lang)
        .map(|(ext, _)| ext.to_string())
        .unwrap_or_default()
}

/// child 是否位于 parent 的目录树内（路径段边界匹配；"." 罩全部）。
fn path_within(child: &str, parent: &str) -> bool {
    if parent == "." || parent == child {
        return true;
    }
    child.starts_with(&format!("{parent}/"))
}

// ── build_workspace_graph ────────────────────────────────────────────────

/// 构建工作区图：节点 + 边 + 摘要
pub fn build_workspace_graph(root: &Path, redact_root: bool) -> Result<WorkspaceGraph, String> {
    let root = root
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize root: {}", e))?;

    let (projects, scan) =
        scan_workspace_inventory_detailed(&root, redact_root, &ScanOptions::default())?;

    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut edge_id_counter: usize = 0;

    // 工作区根节点
    let root_id = "workspace:root".to_string();
    let root_path = redact_path(&root, &root, redact_root);
    nodes.push(WorkspaceNode {
        id: root_id.clone(),
        kind: "workspace".to_string(),
        label: root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
            .to_string(),
        path: root_path.clone(),
        relative_path: ".".to_string(),
        language: String::new(),
        supported: true,
        project_id: root_id.clone(),
        metadata: serde_json::json!({}),
    });

    // 为每个 inventory entry 创建节点。只有 manifest-backed entries 是 project；
    // source-only areas 只是目录线索，不能参与 projectCount 或项目间依赖。
    let mut project_node_ids = BTreeMap::new(); // relative_path → node_id
    for proj in &projects {
        let node_kind = if proj.is_manifest_backed {
            "project"
        } else {
            "source_area"
        };
        let node_id = proj.workspace_node_id();
        if proj.is_manifest_backed {
            project_node_ids.insert(proj.relative_path.clone(), node_id.clone());
        }

        nodes.push(WorkspaceNode {
            id: node_id.clone(),
            kind: node_kind.to_string(),
            label: proj.name.clone(),
            path: proj.path.clone(),
            relative_path: proj.relative_path.clone(),
            language: proj.language.clone(),
            supported: proj.supported,
            project_id: node_id.clone(),
            metadata: serde_json::json!({
                "manifest_file": proj.manifest_file,
                "manifestBacked": proj.is_manifest_backed,
                "sourceOnly": !proj.is_manifest_backed,
            }),
        });

        // workspace → project/source_area contains 边
        edge_id_counter += 1;
        edges.push(WorkspaceEdge {
            id: format!("edge:{}", edge_id_counter),
            kind: "contains".to_string(),
            source: root_id.clone(),
            target: node_id.clone(),
            confidence: 1.0,
            reason: "workspace-contains-project".to_string(),
            evidence: None,
        });
    }

    // 构建所有节点 ID 集合，用于 dangling edge 检查
    let all_node_ids: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    // 路径 → 节点 ID 映射（用于解析引用）
    let _path_to_node_id: HashMap<String, String> = nodes
        .iter()
        .map(|n| (n.relative_path.clone(), n.id.clone()))
        .collect();
    // 绝对路径 → 节点 ID
    let abs_path_to_node_id: HashMap<String, String> = {
        let root_str = root.to_str().unwrap_or("");
        nodes
            .iter()
            .filter(|n| n.path.starts_with('.') || n.path.starts_with(root_str))
            .map(|n| {
                // 还原绝对路径
                let abs = if n.path.starts_with('.') {
                    format!("{}/{}", root_str, n.path.trim_start_matches("./"))
                } else {
                    n.path.clone()
                };
                (abs, n.id.clone())
            })
            .collect()
    };

    // 解析项目间依赖。source-only area 不代表独立项目，跳过。
    for proj in &projects {
        if !proj.is_manifest_backed {
            continue;
        }
        let proj_dir = root.join(&proj.relative_path);
        let proj_node_id = project_node_ids
            .get(&proj.relative_path)
            .cloned()
            .unwrap_or_default();

        match proj.language.as_str() {
            "rust" => {
                resolve_rust_deps(
                    &proj_dir,
                    &root,
                    &proj_node_id,
                    &project_node_ids,
                    &all_node_ids,
                    &mut edges,
                    &mut edge_id_counter,
                    redact_root,
                );
            }
            "typescript" => {
                resolve_ts_deps(
                    &proj_dir,
                    &root,
                    &proj_node_id,
                    &project_node_ids,
                    &all_node_ids,
                    &abs_path_to_node_id,
                    &mut edges,
                    &mut edge_id_counter,
                    redact_root,
                );
            }
            _ => {}
        }
    }

    // 检测配置文件节点（Dockerfile、CI YAML、Makefile）
    detect_config_nodes(
        &root,
        &root,
        &root_id,
        &all_node_ids,
        &mut nodes,
        &mut edges,
        &mut edge_id_counter,
        redact_root,
    );

    // 检测脚本节点（.sh 文件）
    detect_script_nodes(
        &root,
        &root,
        &root_id,
        &all_node_ids,
        &mut nodes,
        &mut edges,
        &mut edge_id_counter,
        redact_root,
    );

    // 更新 all_node_ids / abs path index（新增 config/script 节点后）。
    // config_refs 需要解析 workflow -> script 这类文件节点引用，不能继续使用
    // 只包含 project 节点的早期索引。
    let all_node_ids: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let abs_path_to_node_id: HashMap<String, String> = {
        let root_str = root.to_string_lossy().to_string();
        nodes
            .iter()
            .map(|n| {
                let abs = if n.path.starts_with('.') {
                    format!("{}/{}", root_str, n.path.trim_start_matches("./"))
                } else {
                    n.path.clone()
                };
                (abs, n.id.clone())
            })
            .collect()
    };

    // 为配置/脚本节点解析引用边（config_refs, script_refs）
    resolve_config_refs(
        &root,
        &root,
        &root_id,
        &nodes,
        &all_node_ids,
        &abs_path_to_node_id,
        &mut edges,
        &mut edge_id_counter,
        redact_root,
    );

    // 过滤 dangling edges：确保 source/target 都指向已有节点
    edges.retain(|e| all_node_ids.contains(&e.source) && all_node_ids.contains(&e.target));

    // 按清单相对路径固定单条弱边的存储方向，不表达依赖或反向传播。
    let project_ids: Vec<&str> = project_node_ids.values().map(|s| s.as_str()).collect();
    for i in 0..project_ids.len() {
        for j in (i + 1)..project_ids.len() {
            edge_id_counter += 1;
            edges.push(WorkspaceEdge {
                id: format!("edge:{}", edge_id_counter),
                kind: "adjacent_to".to_string(),
                source: project_ids[i].to_string(),
                target: project_ids[j].to_string(),
                confidence: 0.35,
                reason: "sibling-projects".to_string(),
                evidence: None,
            });
        }
    }

    // supported ↔ unsupported 边界 unsupported_boundary
    let supported_projects: Vec<&WorkspaceNode> = nodes
        .iter()
        .filter(|n| n.kind == "project" && n.supported)
        .collect();
    let unsupported_projects: Vec<&WorkspaceNode> = nodes
        .iter()
        .filter(|n| n.kind == "project" && !n.supported)
        .collect();

    for sup in &supported_projects {
        for unsup in &unsupported_projects {
            edge_id_counter += 1;
            edges.push(WorkspaceEdge {
                id: format!("edge:{}", edge_id_counter),
                kind: "unsupported_boundary".to_string(),
                source: sup.id.clone(),
                target: unsup.id.clone(),
                confidence: 0.45,
                reason: "supported-unsupported-boundary".to_string(),
                evidence: None,
            });
        }
    }

    // 最终 dangling edge 过滤
    let all_node_ids: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    edges.retain(|e| all_node_ids.contains(&e.source) && all_node_ids.contains(&e.target));

    // 计算摘要
    let summary = compute_summary(&nodes, &edges, &project_node_ids);

    let cautions = vec![
        "static analysis only".to_string(),
        "no runtime proof".to_string(),
        "scripts executed: false".to_string(),
        "heuristic dependency detection".to_string(),
    ];

    Ok(WorkspaceGraph {
        schema_version: "workspace.graph.v1".to_string(),
        root: root_path,
        nodes,
        edges,
        summary,
        cautions,
        generated_from: serde_json::json!({
            "generator": "gitnexus-workspace-model",
            "version": env!("CARGO_PKG_VERSION"),
            "staticAnalysis": true,
            "runtimeVerified": false,
            "scriptsExecuted": false,
            "coverageVerified": false,
            "heuristic": true,
        }),
        scan,
    })
}

// ── Rust dependency resolution ───────────────────────────────────────────

fn resolve_rust_deps(
    proj_dir: &Path,
    root: &Path,
    proj_node_id: &str,
    project_node_ids: &BTreeMap<String, String>,
    all_node_ids: &HashSet<String>,
    edges: &mut Vec<WorkspaceEdge>,
    edge_counter: &mut usize,
    _redact_root: bool,
) {
    let cargo_path = proj_dir.join("Cargo.toml");
    let content = match fs::read_to_string(&cargo_path) {
        Ok(c) => c,
        Err(_) => return,
    };

    let doc: toml::Value = match content.parse() {
        Ok(v) => v,
        Err(_) => return,
    };

    // workspace members
    if let Some(members) = doc
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(|m| m.as_array())
    {
        for member in members {
            if let Some(member_path) = member.as_str() {
                add_dep_edge(
                    proj_node_id,
                    member_path,
                    root,
                    project_node_ids,
                    all_node_ids,
                    edges,
                    edge_counter,
                    "depends_on",
                    0.85,
                    "cargo-workspace-member",
                );
            }
        }
    }

    // path dependencies in [dependencies]
    if let Some(deps) = doc.get("dependencies").and_then(|d| d.as_table()) {
        for (_name, val) in deps {
            if let Some(path) = val.get("path").and_then(|p| p.as_str()) {
                add_dep_edge(
                    proj_node_id,
                    path,
                    root,
                    project_node_ids,
                    all_node_ids,
                    edges,
                    edge_counter,
                    "depends_on",
                    0.85,
                    "cargo-path-dependency",
                );
            }
        }
    }

    // [dev-dependencies] path deps
    if let Some(deps) = doc.get("dev-dependencies").and_then(|d| d.as_table()) {
        for (_name, val) in deps {
            if let Some(path) = val.get("path").and_then(|p| p.as_str()) {
                add_dep_edge(
                    proj_node_id,
                    path,
                    root,
                    project_node_ids,
                    all_node_ids,
                    edges,
                    edge_counter,
                    "depends_on",
                    0.80,
                    "cargo-dev-path-dependency",
                );
            }
        }
    }
}

// ── TypeScript dependency resolution ─────────────────────────────────────

fn resolve_ts_deps(
    proj_dir: &Path,
    root: &Path,
    proj_node_id: &str,
    project_node_ids: &BTreeMap<String, String>,
    all_node_ids: &HashSet<String>,
    _abs_path_to_node_id: &HashMap<String, String>,
    edges: &mut Vec<WorkspaceEdge>,
    edge_counter: &mut usize,
    _redact_root: bool,
) {
    let pkg_path = proj_dir.join("package.json");
    let content = match fs::read_to_string(&pkg_path) {
        Ok(c) => c,
        Err(_) => return,
    };

    let pkg: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return,
    };

    // workspaces 字段
    if let Some(ws) = pkg.get("workspaces") {
        let patterns = extract_workspace_patterns(ws);
        for pattern in patterns {
            add_dep_edge(
                proj_node_id,
                &pattern,
                root,
                project_node_ids,
                all_node_ids,
                edges,
                edge_counter,
                "depends_on",
                0.85,
                "npm-workspace-pattern",
            );
        }
    }

    // file: dependencies
    for field in &["dependencies", "devDependencies"] {
        if let Some(deps) = pkg.get(field).and_then(|d| d.as_object()) {
            for (_name, val) in deps {
                if let Some(version) = val.as_str() {
                    if version.starts_with("file:") {
                        let rel = version.trim_start_matches("file:").trim_start_matches('/');
                        add_dep_edge(
                            proj_node_id,
                            rel,
                            root,
                            project_node_ids,
                            all_node_ids,
                            edges,
                            edge_counter,
                            "depends_on",
                            0.85,
                            "npm-file-dependency",
                        );
                    }
                }
            }
        }
    }

    // tsconfig.json paths → imports 边
    let tsconfig_path = proj_dir.join("tsconfig.json");
    if let Ok(tscontent) = fs::read_to_string(&tsconfig_path) {
        // 简单解析：不用完整 JSON parser 处理 comment（TS config 可能有注释）
        // 仅尝试 serde_json 解析
        if let Ok(tsconfig) = serde_json::from_str::<serde_json::Value>(&tscontent) {
            if let Some(paths) = tsconfig
                .get("compilerOptions")
                .and_then(|co| co.get("paths"))
                .and_then(|p| p.as_object())
            {
                for (_alias, targets) in paths {
                    if let Some(arr) = targets.as_array() {
                        for target in arr {
                            if let Some(t) = target.as_str() {
                                // 提取顶级路径段
                                let clean = t.trim_start_matches(".*/");
                                if let Some(first) = clean.split('/').next() {
                                    if !first.is_empty() && first != "*" {
                                        // 查找是否有对应项目节点
                                        let candidate_rel = first.to_string();
                                        if let Some(target_id) =
                                            project_node_ids.get(&candidate_rel)
                                        {
                                            *edge_counter += 1;
                                            let edge = WorkspaceEdge {
                                                id: format!("edge:{}", edge_counter),
                                                kind: "imports".to_string(),
                                                source: proj_node_id.to_string(),
                                                target: target_id.clone(),
                                                confidence: 0.65,
                                                reason: "tsconfig-path-reference".to_string(),
                                                evidence: Some(serde_json::json!({
                                                    "alias": _alias,
                                                    "target": t,
                                                })),
                                            };
                                            // 仅添加如果 source 和 target 都存在
                                            if all_node_ids.contains(proj_node_id)
                                                && all_node_ids.contains(target_id)
                                            {
                                                edges.push(edge);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn extract_workspace_patterns(ws: &serde_json::Value) -> Vec<String> {
    let mut patterns = Vec::new();
    match ws {
        serde_json::Value::Array(arr) => {
            for v in arr {
                if let Some(s) = v.as_str() {
                    // "packages/*" → "packages"
                    if let Some(dir) = s.split('/').next() {
                        if !dir.contains('*') {
                            patterns.push(dir.to_string());
                        }
                    }
                    // "*" → 跳过（匹配所有子目录，太宽泛）
                }
            }
        }
        serde_json::Value::Object(obj) => {
            // npm workspaces config: { "packages": [...] }
            if let Some(packages) = obj.get("packages").and_then(|p| p.as_array()) {
                for v in packages {
                    if let Some(s) = v.as_str() {
                        if let Some(dir) = s.split('/').next() {
                            if !dir.contains('*') {
                                patterns.push(dir.to_string());
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    patterns
}

// ── Add dependency edge helper ───────────────────────────────────────────

fn add_dep_edge(
    source_id: &str,
    rel_path: &str,
    _root: &Path,
    project_node_ids: &BTreeMap<String, String>,
    all_node_ids: &HashSet<String>,
    edges: &mut Vec<WorkspaceEdge>,
    edge_counter: &mut usize,
    kind: &str,
    confidence: f64,
    reason: &str,
) {
    // 规范化路径：去掉前导 ./
    let clean = rel_path.trim_start_matches("./").trim_start_matches("../");
    if clean.is_empty() {
        return;
    }

    // 精确匹配 relative_path
    if let Some(target_id) = project_node_ids.get(clean) {
        if all_node_ids.contains(source_id) && all_node_ids.contains(target_id) {
            *edge_counter += 1;
            edges.push(WorkspaceEdge {
                id: format!("edge:{}", edge_counter),
                kind: kind.to_string(),
                source: source_id.to_string(),
                target: target_id.clone(),
                confidence,
                reason: reason.to_string(),
                evidence: None,
            });
        }
        return;
    }

    // 尝试前缀匹配（对于 glob pattern 的部分匹配）
    for (rp, nid) in project_node_ids {
        if rp.starts_with(clean) || clean.starts_with(rp.as_str()) {
            if all_node_ids.contains(source_id) && all_node_ids.contains(nid) {
                *edge_counter += 1;
                edges.push(WorkspaceEdge {
                    id: format!("edge:{}", edge_counter),
                    kind: kind.to_string(),
                    source: source_id.to_string(),
                    target: nid.clone(),
                    confidence: confidence * 0.9, // 前缀匹配略降置信度
                    reason: format!("{}-prefix-match", reason),
                    evidence: Some(serde_json::json!({
                        "raw_path": rel_path,
                    })),
                });
                return; // 只匹配一个
            }
        }
    }
}

// ── Config node detection ────────────────────────────────────────────────

fn detect_config_nodes(
    dir: &Path,
    root: &Path,
    root_id: &str,
    all_node_ids: &HashSet<String>,
    nodes: &mut Vec<WorkspaceNode>,
    edges: &mut Vec<WorkspaceEdge>,
    edge_counter: &mut usize,
    redact_root: bool,
) {
    // Dockerfile
    let dockerfile = dir.join("Dockerfile");
    if dockerfile.exists() {
        add_file_node(
            "config",
            "Dockerfile",
            &dockerfile,
            root,
            root_id,
            all_node_ids,
            nodes,
            edges,
            edge_counter,
            redact_root,
        );
    }

    // Makefile
    let makefile = dir.join("Makefile");
    if makefile.exists() {
        add_file_node(
            "config",
            "Makefile",
            &makefile,
            root,
            root_id,
            all_node_ids,
            nodes,
            edges,
            edge_counter,
            redact_root,
        );
    }

    // CI YAML (.github/workflows/*.yml)
    let workflows = dir.join(".github").join("workflows");
    if workflows.is_dir() {
        if let Ok(entries) = fs::read_dir(&workflows) {
            for entry in sorted_asset_entries(entries) {
                let path = entry.path();
                if let Some(ext) = path.extension() {
                    if ext == "yml" || ext == "yaml" {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("unknown");
                        add_file_node(
                            "workflow",
                            name,
                            &path,
                            root,
                            root_id,
                            all_node_ids,
                            nodes,
                            edges,
                            edge_counter,
                            redact_root,
                        );
                    }
                }
            }
        }
    }
}

fn detect_script_nodes(
    dir: &Path,
    root: &Path,
    root_id: &str,
    all_node_ids: &HashSet<String>,
    nodes: &mut Vec<WorkspaceNode>,
    edges: &mut Vec<WorkspaceEdge>,
    edge_counter: &mut usize,
    redact_root: bool,
) {
    // 根目录 scripts/ 目录
    let scripts_dir = dir.join("scripts");
    if scripts_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&scripts_dir) {
            for entry in sorted_asset_entries(entries) {
                let path = entry.path();
                if let Some(ext) = path.extension() {
                    if ext == "sh" {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("unknown");
                        add_file_node(
                            "script",
                            name,
                            &path,
                            root,
                            root_id,
                            all_node_ids,
                            nodes,
                            edges,
                            edge_counter,
                            redact_root,
                        );
                    }
                }
            }
        }
    }

    // 根目录 .sh 文件
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in sorted_asset_entries(entries) {
            let path = entry.path();
            if path.is_file() {
                if let Some(ext) = path.extension() {
                    if ext == "sh" {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("unknown");
                        add_file_node(
                            "script",
                            name,
                            &path,
                            root,
                            root_id,
                            all_node_ids,
                            nodes,
                            edges,
                            edge_counter,
                            redact_root,
                        );
                    }
                }
            }
        }
    }
}

// 文件系统枚举次序不保证一致，固定脚本和配置的节点及边编号。
fn sorted_asset_entries(entries: fs::ReadDir) -> Vec<fs::DirEntry> {
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

fn add_file_node(
    kind: &str,
    name: &str,
    abs_path: &Path,
    root: &Path,
    root_id: &str,
    _all_node_ids: &HashSet<String>,
    nodes: &mut Vec<WorkspaceNode>,
    edges: &mut Vec<WorkspaceEdge>,
    edge_counter: &mut usize,
    redact_root: bool,
) {
    let relative = pathdiff_or_fallback(abs_path, root);
    let node_id = format!("{}:{}", kind, relative.replace('/', ":"));

    nodes.push(WorkspaceNode {
        id: node_id.clone(),
        kind: kind.to_string(),
        label: name.to_string(),
        path: redact_path(abs_path, root, redact_root),
        relative_path: relative.clone(),
        language: String::new(),
        supported: true,
        project_id: node_id.clone(),
        metadata: serde_json::json!({}),
    });

    *edge_counter += 1;
    edges.push(WorkspaceEdge {
        id: format!("edge:{}", edge_counter),
        kind: "contains".to_string(),
        source: root_id.to_string(),
        target: node_id.clone(),
        confidence: 1.0,
        reason: format!("workspace-contains-{}", kind),
        evidence: None,
    });
}

// ── Config/script reference resolution ───────────────────────────────────

/// 从配置/脚本文件内容中提取本地路径引用，创建引用边
fn resolve_config_refs(
    _dir: &Path,
    root: &Path,
    _root_id: &str,
    nodes: &[WorkspaceNode],
    all_node_ids: &HashSet<String>,
    abs_path_to_node_id: &HashMap<String, String>,
    edges: &mut Vec<WorkspaceEdge>,
    edge_counter: &mut usize,
    _redact_root: bool,
) {
    // 从文件内容提取引用，查找对应节点创建边
    let root_str = match root.to_str() {
        Some(s) => s,
        None => return,
    };

    for node in nodes {
        if node.kind != "config" && node.kind != "workflow" && node.kind != "script" {
            continue;
        }

        // 从 relative_path 还原绝对路径
        let abs = if node.relative_path.starts_with('/') {
            node.relative_path.clone()
        } else {
            format!("{}/{}", root_str, node.relative_path)
        };
        let content = match fs::read_to_string(&abs) {
            Ok(c) => c,
            Err(_) => continue,
        };

        let refs = extract_local_refs(&content);

        for r in refs {
            // 规范化引用路径
            let clean = r.trim_start_matches("./").trim_start_matches('/');
            let abs_ref = format!("{}/{}", root_str, clean);

            // 查找对应节点
            let target_id = abs_path_to_node_id
                .get(&abs_ref)
                .or_else(|| abs_path_to_node_id.get(&format!("{}/", abs_ref)));

            if let Some(tid) = target_id {
                if all_node_ids.contains(&node.id) && all_node_ids.contains(tid) {
                    *edge_counter += 1;
                    let edge_kind = if node.kind == "script" {
                        "script_refs"
                    } else {
                        "config_refs"
                    };
                    edges.push(WorkspaceEdge {
                        id: format!("edge:{}", edge_counter),
                        kind: edge_kind.to_string(),
                        source: node.id.clone(),
                        target: tid.clone(),
                        confidence: 0.75,
                        reason: format!("{}-local-ref", node.kind),
                        evidence: Some(serde_json::json!({
                            "raw_ref": r,
                        })),
                    });
                }
            }
        }
    }
}

/// 从文件内容中提取本地路径引用（最小化解析）
fn extract_local_refs(content: &str) -> Vec<String> {
    let mut refs = Vec::new();
    let mut seen = HashSet::new();

    for line in content.lines() {
        let line = line.trim();

        // Dockerfile: COPY <src> <dest>
        if line.starts_with("COPY ") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 {
                let src = parts[1];
                if !src.starts_with('/') && !src.contains(':') && src.contains('/') {
                    if seen.insert(src.to_string()) {
                        refs.push(src.to_string());
                    }
                }
            }
        }

        // Makefile / scripts / CI: 引用 ./scripts/xxx、scripts/xxx 或 path/to。
        for word in line.split_whitespace() {
            let clean = word
                .trim_end_matches(';')
                .trim_end_matches('&')
                .trim_end_matches('|')
                .trim_end_matches('"')
                .trim_end_matches('\'')
                .trim_end_matches(',');
            let is_local_path = clean.contains('/')
                && !clean.starts_with('/')
                && !clean.starts_with('-')
                && !clean.contains(':')
                && !clean.contains("${")
                && clean.len() > 3;
            if is_local_path && seen.insert(clean.to_string()) {
                refs.push(clean.to_string());
            }
        }

        // Shell snippets: cd rust-core / cd ../pkg / cd "ts-ui".
        let parts: Vec<&str> = line.split_whitespace().collect();
        for pair in parts.windows(2) {
            if pair[0] == "cd" {
                let clean = pair[1]
                    .trim_matches('"')
                    .trim_matches('\'')
                    .trim_end_matches(';')
                    .trim_end_matches('&')
                    .trim_end_matches('|');
                if !clean.is_empty()
                    && clean != "."
                    && clean != ".."
                    && !clean.starts_with('/')
                    && !clean.starts_with('-')
                    && !clean.contains('$')
                    && seen.insert(clean.to_string())
                {
                    refs.push(clean.to_string());
                }
            }
        }
    }

    refs
}

// ── Summary computation ──────────────────────────────────────────────────

fn compute_summary(
    nodes: &[WorkspaceNode],
    edges: &[WorkspaceEdge],
    project_node_ids: &BTreeMap<String, String>,
) -> WorkspaceGraphSummary {
    let node_count = nodes.len();
    let edge_count = edges.len();
    let project_count = project_node_ids.len();

    // 跨项目边计数
    let cross_project_edge_count = edges
        .iter()
        .filter(|e| {
            matches!(
                e.kind.as_str(),
                "depends_on" | "imports" | "script_refs" | "config_refs"
            ) && !e.kind.is_empty()
        })
        .count();

    let unsupported_boundary_count = edges
        .iter()
        .filter(|e| e.kind == "unsupported_boundary")
        .count();

    // top connected projects
    let mut connection_counts: HashMap<&str, usize> = HashMap::new();
    for e in edges {
        if matches!(e.kind.as_str(), "depends_on" | "imports") {
            *connection_counts.entry(&e.source).or_insert(0) += 1;
            *connection_counts.entry(&e.target).or_insert(0) += 1;
        }
    }
    let mut top_connected: Vec<(String, usize)> = connection_counts
        .iter()
        .map(|(k, v)| (k.to_string(), *v))
        .collect();
    top_connected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_connected.truncate(5);
    let top_connected_projects: Vec<serde_json::Value> = top_connected
        .iter()
        .map(|(id, count)| {
            serde_json::json!({
                "node_id": id,
                "connection_count": count,
            })
        })
        .collect();

    // bridge scripts / configs
    let bridge_scripts: Vec<serde_json::Value> = edges
        .iter()
        .filter(|e| e.kind == "script_refs")
        .map(|e| {
            serde_json::json!({
                "source": e.source,
                "target": e.target,
            })
        })
        .collect();

    let bridge_configs: Vec<serde_json::Value> = edges
        .iter()
        .filter(|e| e.kind == "config_refs")
        .map(|e| {
            serde_json::json!({
                "source": e.source,
                "target": e.target,
            })
        })
        .collect();

    WorkspaceGraphSummary {
        node_count,
        edge_count,
        project_count,
        cross_project_edge_count,
        unsupported_boundary_count,
        top_connected_projects,
        bridge_scripts,
        bridge_configs,
    }
}

// ── Path utilities ───────────────────────────────────────────────────────

fn redact_path(path: &Path, root: &Path, redact: bool) -> String {
    if !redact {
        return path.to_str().unwrap_or("?").to_string();
    }
    let root_str = root.to_str().unwrap_or("");
    let path_str = path.to_str().unwrap_or("?");
    if path_str.starts_with(root_str) {
        format!(".{}", &path_str[root_str.len()..])
    } else {
        path_str.to_string()
    }
}

/// 简易 pathdiff：计算 dir 相对于 root 的相对路径
fn pathdiff_or_fallback(dir: &Path, root: &Path) -> String {
    let dir_str = dir.to_str().unwrap_or("");
    let root_str = root.to_str().unwrap_or("");
    if dir_str.starts_with(root_str) {
        let rel = &dir_str[root_str.len()..];
        let rel = rel.trim_start_matches('/');
        if rel.is_empty() {
            ".".to_string()
        } else {
            rel.to_string()
        }
    } else {
        dir_str.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn test_is_language_supported() {
        assert!(is_language_supported("rust"));
        assert!(is_language_supported("typescript"));
        assert!(is_language_supported("python"));
        assert!(is_language_supported("shell"));
        assert!(!is_language_supported("go"));
        assert!(!is_language_supported("java"));
    }

    #[test]
    fn test_pathdiff_or_fallback() {
        let root = Path::new("/Users/foo/workspace");
        let dir = Path::new("/Users/foo/workspace/project-a");
        assert_eq!(pathdiff_or_fallback(dir, root), "project-a");

        let root2 = Path::new("/Users/foo/workspace");
        let dir2 = Path::new("/Users/foo/workspace");
        assert_eq!(pathdiff_or_fallback(dir2, root2), ".");
    }

    #[test]
    fn test_redact_path() {
        let root = Path::new("/Users/foo/workspace");
        let dir = Path::new("/Users/foo/workspace/project-a");
        assert_eq!(redact_path(dir, root, true), "./project-a");
        assert_eq!(
            redact_path(dir, root, false),
            "/Users/foo/workspace/project-a"
        );
    }

    #[test]
    fn test_extract_local_refs() {
        let content = "COPY ./src /app\nRUN bash ./scripts/build.sh\nrun: bash scripts/build-core.sh\ncd rust-core && cargo build\n";
        let refs = extract_local_refs(content);
        assert!(refs.contains(&"./src".to_string()));
        assert!(refs.contains(&"./scripts/build.sh".to_string()));
        assert!(refs.contains(&"scripts/build-core.sh".to_string()));
        assert!(refs.contains(&"rust-core".to_string()));
    }

    // ── inspect_workspace_inventory 单元测试（多语言卡 2）──────────────────
    // 手工 tempdir（本 crate 无 tempfile dev-dep，Cargo.toml 不在 write set）

    static INSPECT_COUNTER: AtomicU32 = AtomicU32::new(0);

    fn inspect_tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cls-inspect-{}-{}-{}",
            std::process::id(),
            tag,
            INSPECT_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_file(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn touch(root: &Path, rel: &str) {
        write_file(root, rel, "");
    }

    /// 卡 2 TDD 基准树：与 fixtures/mixed/inspect-smoke 同构。
    fn build_inspect_tree(root: &Path) {
        write_file(
            root,
            "backend/Cargo.toml",
            "[package]\nname = \"backend\"\n",
        );
        touch(root, "backend/src/main.rs");
        touch(root, "backend/src/lib.rs");
        touch(root, "backend/legacy/Foo.java");
        touch(root, "scripts/tools/a.py");
        touch(root, "scripts/tools/b.py");
        touch(root, "scripts/tools/c.py");
        touch(root, "scripts/tools/run.sh");
        touch(root, "scripts/tools/util.sh");
        touch(root, "legacy/Gadget.java");
        touch(root, "legacy/Helper.java");
        touch(root, "gen/out.xyzfoo");
        touch(root, "gen/data.xyzfoo");
        touch(root, "solo/only.py");
    }

    #[test]
    fn inspect_one_row_per_language_in_same_directory() {
        let root = inspect_tmp_root("rows");
        build_inspect_tree(&root);
        let insp = inspect_workspace_inventory(&root).unwrap();

        // 同目录多语言 → 两行，count 各自正确（一行 = (relativePath, language)）
        let py = insp
            .source_only_areas
            .iter()
            .find(|a| a.relative_path == "scripts/tools" && a.language.as_deref() == Some("python"))
            .expect("python 行必须在场");
        assert_eq!(py.source_file_count, 3);
        assert_eq!(py.confidence, "medium");
        match &py.evidence {
            InspectionEvidence::ExtensionHistogram { extension, count } => {
                assert_eq!(extension, ".py");
                assert_eq!(*count, 3);
            }
            other => panic!("evidence 应为直方图: {other:?}"),
        }
        let sh = insp
            .source_only_areas
            .iter()
            .find(|a| a.relative_path == "scripts/tools" && a.language.as_deref() == Some("shell"))
            .expect("shell 行必须在场");
        assert_eq!(sh.source_file_count, 2);

        // 1 个 .py 不报（L3 ≥2，别和 java ≥1 混淆）
        assert!(!insp
            .source_only_areas
            .iter()
            .any(|a| a.relative_path == "solo"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspect_manifest_project_row_and_nested_suppression() {
        let root = inspect_tmp_root("nest");
        build_inspect_tree(&root);
        let insp = inspect_workspace_inventory(&root).unwrap();

        // L1 manifest 行：certain + manifest evidence + name
        let backend = insp
            .projects
            .iter()
            .find(|a| a.relative_path == "backend")
            .expect("backend manifest 行必须在场");
        assert_eq!(backend.language.as_deref(), Some("rust"));
        assert_eq!(backend.confidence, "certain");
        assert_eq!(backend.name.as_deref(), Some("backend"));
        match &backend.evidence {
            InspectionEvidence::Manifest { file } => assert_eq!(file, "Cargo.toml"),
            other => panic!("evidence 应为 manifest: {other:?}"),
        }
        // sourceFileCount = 项目树内该语言直方图求和（src 两个 .rs）
        assert_eq!(backend.source_file_count, 2);

        // 嵌套压制：只压同语言 L3 —— backend/src 的 rust sourceOnly 行不报
        assert!(!insp
            .source_only_areas
            .iter()
            .any(|a| a.relative_path == "backend/src"));
        // 不同语言不被吞：manifest 树内嵌 1 个 .java 也必须单独成行
        let nested_java = insp
            .unsupported_areas
            .iter()
            .find(|a| a.relative_path == "backend/legacy")
            .expect("manifest 树内 java 行必须在场");
        assert_eq!(nested_java.language.as_deref(), Some("java"));
        assert_eq!(nested_java.source_file_count, 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspect_unsupported_thresholds_and_recognition_tiers() {
        let root = inspect_tmp_root("unsup");
        build_inspect_tree(&root);
        let insp = inspect_workspace_inventory(&root).unwrap();

        // known-unsupported：≥1 就报（legacy 两个 .java）
        let java = insp
            .unsupported_areas
            .iter()
            .find(|a| a.relative_path == "legacy")
            .expect("java 区行必须在场");
        assert_eq!(java.language.as_deref(), Some("java"));
        assert_eq!(java.confidence, "medium");
        assert_eq!(java.recognition, Some("known-unsupported"));
        assert_eq!(java.source_file_count, 2);

        // unrecognized：language 省略（None）、confidence low、recognition 必有
        let gen = insp
            .unsupported_areas
            .iter()
            .find(|a| a.relative_path == "gen")
            .expect("unrecognized 区行必须在场");
        assert_eq!(gen.language, None, "unrecognized 行必须省略 language");
        assert_eq!(gen.confidence, "low");
        assert_eq!(gen.recognition, Some("unrecognized"));
        match &gen.evidence {
            InspectionEvidence::ExtensionHistogram { extension, count } => {
                assert_eq!(extension, ".xyzfoo");
                assert_eq!(*count, 2);
            }
            other => panic!("evidence 应为直方图: {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspect_reuses_skip_dirs_protection() {
        let root = inspect_tmp_root("skip");
        // 若不复用 SKIP_DIRS，node_modules 会被扫成 typescript 区（扫描爆炸）
        touch(&root, "web/node_modules/pkg/index.ts");
        touch(&root, "web/node_modules/pkg/util.ts");
        let insp = inspect_workspace_inventory(&root).unwrap();
        assert!(
            !insp
                .source_only_areas
                .iter()
                .any(|a| a.relative_path.contains("node_modules")),
            "node_modules 必须被跳过: {:?}",
            insp.source_only_areas
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspect_unsupported_manifest_lands_in_unsupported_bucket() {
        let root = inspect_tmp_root("gomanifest");
        // go.mod 是 manifest 背书但语言不可分析 → certain 行进 unsupported 桶；
        // 树内 .go 直方图行同语言被压，不重复上报
        write_file(&root, "svc/go.mod", "module svc\n");
        touch(&root, "svc/main.go");
        touch(&root, "svc/util.go");
        let insp = inspect_workspace_inventory(&root).unwrap();

        let go = insp
            .unsupported_areas
            .iter()
            .find(|a| a.relative_path == "svc")
            .expect("go manifest 行必须在场");
        assert_eq!(go.language.as_deref(), Some("go"));
        assert_eq!(go.confidence, "certain", "manifest 背书恒 certain");
        assert_eq!(go.recognition, Some("known-unsupported"));
        assert_eq!(go.source_file_count, 2);
        match &go.evidence {
            InspectionEvidence::Manifest { file } => assert_eq!(file, "go.mod"),
            other => panic!("evidence 应为 manifest: {other:?}"),
        }
        // 不可能出现 svc 的 go sourceOnly 行（可分析桶永远不会有 go）
        assert!(!insp
            .source_only_areas
            .iter()
            .any(|a| a.relative_path == "svc"));

        let _ = fs::remove_dir_all(&root);
    }
}
