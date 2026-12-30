//! C call expression extraction from tree-sitter-c parse trees.
//!
//! Tracks enclosing `function_definition` names so callers map to real
//! function symbols. Function-pointer / struct-field calls are intentionally
//! excluded per stop-line (no dynamic dispatch guessing).

/// A direct function call extracted from a C source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CCall {
    pub callee_name: String,
    pub caller_name: Option<String>,
    /// 1-based line number of the call expression.
    pub line: usize,
}

/// 判断名称是否为常见 C / POSIX 标准库函数或关键字式调用。
/// 不依赖 `tree-sitter-c` feature，供调用图构建复用以过滤噪音。
pub fn is_c_stdlib_function(name: &str) -> bool {
    matches!(
        name,
        "abort"
            | "abs"
            | "assert"
            | "atof"
            | "atoi"
            | "atol"
            | "bsearch"
            | "calloc"
            | "clock"
            | "close"
            | "exit"
            | "fclose"
            | "feof"
            | "ferror"
            | "fflush"
            | "fgetc"
            | "fgets"
            | "fopen"
            | "fprintf"
            | "fputc"
            | "fputs"
            | "fread"
            | "free"
            | "fseek"
            | "ftell"
            | "fwrite"
            | "getc"
            | "getchar"
            | "getenv"
            | "labs"
            | "malloc"
            | "memchr"
            | "memcmp"
            | "memcpy"
            | "memmove"
            | "memset"
            | "offsetof"
            | "open"
            | "perror"
            | "printf"
            | "putc"
            | "putchar"
            | "puts"
            | "qsort"
            | "rand"
            | "read"
            | "realloc"
            | "remove"
            | "rename"
            | "rewind"
            | "scanf"
            | "sizeof"
            | "snprintf"
            | "sprintf"
            | "srand"
            | "sscanf"
            | "strcat"
            | "strchr"
            | "strcmp"
            | "strcpy"
            | "strcspn"
            | "strdup"
            | "strerror"
            | "strlen"
            | "strncat"
            | "strncmp"
            | "strncpy"
            | "strpbrk"
            | "strrchr"
            | "strspn"
            | "strstr"
            | "strtod"
            | "strtol"
            | "strtoul"
            | "system"
            | "time"
            | "tolower"
            | "toupper"
            | "vsnprintf"
            | "vsprintf"
            | "write"
    )
}

/// Returns empty vec when `tree-sitter-c` feature is disabled.
#[cfg(not(feature = "tree-sitter-c"))]
pub fn extract_c_calls(_source: &str) -> Vec<CCall> {
    vec![]
}

#[cfg(feature = "tree-sitter-c")]
pub fn extract_c_calls(source: &str) -> Vec<CCall> {
    let mut parser = match super::try_init_c_parser() {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    extract_c_calls_from_root(&root, source)
}

#[cfg(feature = "tree-sitter-c")]
pub fn extract_c_calls_from_root(root: &tree_sitter::Node, source: &str) -> Vec<CCall> {
    let mut calls = Vec::new();
    let mut current_caller: Option<String> = None;
    collect_calls(root, source.as_bytes(), &mut current_caller, &mut calls);
    calls
}

#[cfg(feature = "tree-sitter-c")]
fn collect_calls(
    node: &tree_sitter::Node,
    source: &[u8],
    current_caller: &mut Option<String>,
    calls: &mut Vec<CCall>,
) {
    if node.kind() == "function_definition" {
        let prev = current_caller.clone();
        *current_caller = node
            .child_by_field_name("declarator")
            .and_then(|d| find_declarator_identifier(&d, source));
        if let Some(body) = node.child_by_field_name("body") {
            collect_calls(&body, source, current_caller, calls);
        }
        *current_caller = prev;
        return;
    }

    if node.kind() == "call_expression" {
        if let Some(func_node) = node.child_by_field_name("function") {
            // 仅提取直接标识符调用；函数指针与结构体字段间接调用按 stop-line 不做猜测。
            if func_node.kind() == "identifier" {
                if let Ok(callee) = func_node.utf8_text(source) {
                    if !callee.is_empty() {
                        calls.push(CCall {
                            callee_name: callee.to_string(),
                            caller_name: current_caller.clone(),
                            line: node.start_position().row + 1,
                        });
                    }
                }
            }
        }
    }

    // 仍递归子节点以捕获实参中的嵌套调用（如 foo(bar(x))）。
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_calls(&child, source, current_caller, calls);
    }
}

#[cfg(feature = "tree-sitter-c")]
fn find_declarator_identifier(node: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" => node.utf8_text(source).ok().map(|s| s.to_string()),
        "function_declarator" | "pointer_declarator" | "parenthesized_declarator" => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                return find_declarator_identifier(&inner, source);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if let Some(name) = find_declarator_identifier(&child, source) {
                    return Some(name);
                }
            }
            None
        }
        _ => None,
    }
}
