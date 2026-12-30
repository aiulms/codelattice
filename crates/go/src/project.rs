//! Go 项目根发现、`go.mod` 解析与源文件枚举（纯静态，不执行 `go` 工具链）。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Go 项目类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoProjectKind {
    GoMod,
    GoWork,
    Plain,
}

/// 从 `go.mod` 提取的最小模块清单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoModuleManifest {
    pub module_path: String,
    pub go_version: Option<String>,
    pub requires: Vec<String>,
    /// `(old_module_or_path, new_target)` 映射（保留本地相对路径 replace，供包索引复用）。
    pub replaces: Vec<(String, String)>,
}

/// Go 项目模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoProject {
    pub root: PathBuf,
    pub kind: GoProjectKind,
    pub manifest: Option<GoModuleManifest>,
    pub source_files: Vec<PathBuf>,
}

/// 解析 `go.mod` 内容，提取 `module`、`go`、`require` 与 `replace` 声明。
pub fn parse_go_mod(content: &str) -> Option<GoModuleManifest> {
    let mut module_path: Option<String> = None;
    let mut go_version: Option<String> = None;
    let mut requires = Vec::new();
    let mut replaces = Vec::new();
    let mut in_require_block = false;
    let mut in_replace_block = false;

    for raw_line in content.lines() {
        let line = strip_go_line_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if in_require_block {
            if line == ")" {
                in_require_block = false;
                continue;
            }
            if let Some(mod_path) = line.split_whitespace().next() {
                if !mod_path.is_empty() {
                    requires.push(mod_path.to_string());
                }
            }
            continue;
        }
        if in_replace_block {
            if line == ")" {
                in_replace_block = false;
                continue;
            }
            if let Some(pair) = parse_replace_entry(line) {
                replaces.push(pair);
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("module ") {
            let trimmed = rest.trim().trim_matches('"');
            if !trimmed.is_empty() {
                module_path = Some(trimmed.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("go ") {
            let v = rest.trim();
            if !v.is_empty() {
                go_version = Some(v.to_string());
            }
        } else if line.starts_with("require") && line.ends_with('(') {
            in_require_block = true;
        } else if let Some(rest) = line.strip_prefix("require ") {
            if let Some(mod_path) = rest.split_whitespace().next() {
                if !mod_path.is_empty() {
                    requires.push(mod_path.to_string());
                }
            }
        } else if line.starts_with("replace") && line.ends_with('(') {
            in_replace_block = true;
        } else if let Some(rest) = line.strip_prefix("replace ") {
            if let Some(pair) = parse_replace_entry(rest) {
                replaces.push(pair);
            }
        }
    }

    let module_path = module_path?;
    Some(GoModuleManifest {
        module_path,
        go_version,
        requires,
        replaces,
    })
}

fn strip_go_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quote = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn parse_replace_entry(entry: &str) -> Option<(String, String)> {
    let (lhs, rhs) = entry.split_once("=>")?;
    let old_mod = lhs.split_whitespace().next()?.trim_matches('"');
    let new_target = rhs.split_whitespace().next()?.trim_matches('"');
    if old_mod.is_empty() || new_target.is_empty() {
        return None;
    }
    Some((old_mod.to_string(), new_target.to_string()))
}

/// 向上查找包含 `go.mod` / `go.work` 的 Go 项目根；无 manifest 时回退到含 `.go` 文件的目录。
pub fn find_go_project_root(start: &Path) -> Option<GoProject> {
    let start_dir = if start.is_dir() {
        start.to_path_buf()
    } else {
        start.parent()?.to_path_buf()
    };

    let mut current = start_dir.clone();
    loop {
        let go_mod = current.join("go.mod");
        if go_mod.is_file() {
            let manifest = std::fs::read_to_string(&go_mod)
                .ok()
                .and_then(|c| parse_go_mod(&c));
            let source_files = list_go_source_files(&current).ok()?;
            return Some(GoProject {
                root: current,
                kind: GoProjectKind::GoMod,
                manifest,
                source_files,
            });
        }
        if current.join("go.work").is_file() {
            let source_files = list_go_source_files(&current).ok()?;
            return Some(GoProject {
                root: current,
                kind: GoProjectKind::GoWork,
                manifest: None,
                source_files,
            });
        }
        if !current.pop() {
            break;
        }
    }

    let source_files = list_go_source_files(&start_dir).ok()?;
    if source_files.is_empty() {
        return None;
    }
    Some(GoProject {
        root: start_dir,
        kind: GoProjectKind::Plain,
        manifest: None,
        source_files,
    })
}

/// 显式指定 `--language go` 时的找根入口（语义与 `find_go_project_root` 对齐，保留兜底目录）。
pub fn find_go_project_root_explicit(start: &Path) -> Option<GoProject> {
    find_go_project_root(start)
}

/// 递归列出目录下的 `.go` 源文件（跳过隐藏目录与 `vendor`/`testdata`/`node_modules` 等非业务目录）。
pub fn list_go_source_files(dir: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut files = Vec::new();
    list_go_files_recursive(dir, &mut files)?;
    files.sort();
    Ok(files)
}

fn list_go_files_recursive(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), std::io::Error> {
    let entries = std::fs::read_dir(dir)?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.')
                || matches!(
                    name,
                    "vendor" | "testdata" | "node_modules" | "target" | "dist" | "build"
                )
            {
                continue;
            }
            list_go_files_recursive(&path, files)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("go") {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_go_mod_extracts_module_version_requires_and_replaces() {
        let content = r#"
// sample module
module github.com/acme/demo/v2

go 1.22

require (
    github.com/gin-gonic/gin v1.9.1 // indirect comment
    golang.org/x/sync v0.6.0
)

replace (
    github.com/acme/local => ./local
)
replace github.com/acme/other => ../other
"#;
        let m = parse_go_mod(content).expect("go.mod should parse");
        assert_eq!(m.module_path, "github.com/acme/demo/v2");
        assert_eq!(m.go_version.as_deref(), Some("1.22"));
        assert_eq!(
            m.requires,
            vec!["github.com/gin-gonic/gin", "golang.org/x/sync"]
        );
        assert_eq!(
            m.replaces,
            vec![
                ("github.com/acme/local".to_string(), "./local".to_string()),
                ("github.com/acme/other".to_string(), "../other".to_string()),
            ]
        );
    }
}
