//! Go `import` 语句提取（兼容单行、块导入、别名、`_`、`.` 及 `/v2` 版本后缀）。

/// 单条 Go import 声明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoImport {
    pub import_path: String,
    pub alias: Option<String>,
    /// 代码中实际引用的局部包名；对于 `_` 或 `.` 导入为空串。
    pub local_name: String,
    pub line: usize,
}

/// 从 import 路径推导默认局部包名；遇到 `/v2`、`/v3` 等主版本后缀时回退取前一段。
pub fn infer_local_package_name(import_path: &str) -> String {
    let segments: Vec<&str> = import_path
        .trim()
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let Some(last) = segments.last().copied() else {
        return String::new();
    };
    if is_major_version_suffix(last) && segments.len() >= 2 {
        return segments[segments.len() - 2].to_string();
    }
    last.to_string()
}

fn is_major_version_suffix(seg: &str) -> bool {
    let Some(rest) = seg.strip_prefix('v') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(feature = "tree-sitter-go")]
pub(super) fn extract_go_imports_from_root(
    root: &tree_sitter::Node,
    source: &str,
) -> Vec<GoImport> {
    let mut imports = Vec::new();
    for i in 0..root.child_count() {
        let Some(child) = root.child(i as u32) else {
            continue;
        };
        if child.kind() != "import_declaration" {
            continue;
        }
        collect_import_specs(&child, source, &mut imports);
    }
    imports
}

#[cfg(feature = "tree-sitter-go")]
fn collect_import_specs(node: &tree_sitter::Node, source: &str, out: &mut Vec<GoImport>) {
    for i in 0..node.child_count() {
        let Some(child) = node.child(i as u32) else {
            continue;
        };
        match child.kind() {
            "import_spec" => {
                let path_node = child.child_by_field_name("path");
                let Some(path_node) = path_node else {
                    continue;
                };
                let import_path = source[path_node.byte_range()]
                    .trim()
                    .trim_matches('"')
                    .trim_matches('`')
                    .to_string();
                if import_path.is_empty() {
                    continue;
                }
                let alias = child
                    .child_by_field_name("name")
                    .map(|n| source[n.byte_range()].trim().to_string())
                    .filter(|s| !s.is_empty());
                let local_name = match alias.as_deref() {
                    Some("_" | ".") => String::new(),
                    Some(a) => a.to_string(),
                    None => infer_local_package_name(&import_path),
                };
                out.push(GoImport {
                    import_path,
                    alias,
                    local_name,
                    line: child.start_position().row + 1,
                });
            }
            "import_spec_list" => collect_import_specs(&child, source, out),
            _ => {}
        }
    }
}
