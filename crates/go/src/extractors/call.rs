//! Go 调用提取：支持方法接收者/参数/字面量/`new(T)`/类型断言提示、链式字段、`go`/`defer` 与泛型调用解包。

#[cfg(feature = "tree-sitter-go")]
use std::collections::HashMap;

#[cfg(feature = "tree-sitter-go")]
use crate::extractors::symbol::{extract_receiver_type, unwrap_go_type_name};

/// 单条提取出的 Go 调用点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoCall {
    pub callee_name: String,
    pub receiver: Option<String>,
    pub callee_qualified: Option<String>,
    pub caller_qualified: Option<String>,
    pub caller_receiver_type: Option<String>,
    pub receiver_type_hint: Option<String>,
    pub is_go_stmt: bool,
    pub is_defer: bool,
    pub line: usize,
}

/// Go 语言内建函数（不得盲配到项目同名符号，也不计入未解析调用）。
pub fn is_go_builtin(name: &str) -> bool {
    matches!(
        name,
        "append"
            | "cap"
            | "clear"
            | "close"
            | "complex"
            | "copy"
            | "delete"
            | "imag"
            | "len"
            | "make"
            | "max"
            | "min"
            | "new"
            | "panic"
            | "print"
            | "println"
            | "real"
            | "recover"
            | "string"
            | "byte"
            | "rune"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "uintptr"
            | "float32"
            | "float64"
            | "complex64"
            | "complex128"
            | "bool"
            | "error"
            | "any"
    )
}

/// 常见 Go 标准库包前缀（无域名 `.` 时在 graph 层亦会通过 `GoImportKind::Stdlib` 过滤）。
pub fn is_go_stdlib_pkg(pkg: &str) -> bool {
    matches!(
        pkg,
        "fmt"
            | "errors"
            | "context"
            | "strings"
            | "bytes"
            | "strconv"
            | "time"
            | "sync"
            | "atomic"
            | "io"
            | "os"
            | "path"
            | "filepath"
            | "http"
            | "net"
            | "url"
            | "json"
            | "xml"
            | "yaml"
            | "log"
            | "slog"
            | "sort"
            | "slices"
            | "maps"
            | "math"
            | "rand"
            | "regexp"
            | "reflect"
            | "testing"
            | "flag"
            | "bufio"
            | "binary"
            | "hex"
            | "base64"
            | "crypto"
            | "sha256"
            | "md5"
            | "exec"
            | "runtime"
            | "signal"
            | "syscall"
            | "unicode"
            | "utf8"
            | "sql"
            | "template"
            | "cmp"
    )
}

/// 常见 Go 标准接口/通用方法，缺乏类型提示时禁止跨类型盲配。
pub fn is_common_go_method(name: &str) -> bool {
    matches!(
        name,
        "Error"
            | "String"
            | "Close"
            | "Read"
            | "Write"
            | "Seek"
            | "Flush"
            | "Reset"
            | "Bytes"
            | "Len"
            | "Cap"
            | "Grow"
            | "Lock"
            | "Unlock"
            | "RLock"
            | "RUnlock"
            | "Wait"
            | "Done"
            | "Err"
            | "Value"
            | "Add"
            | "Load"
            | "Store"
            | "Swap"
            | "MarshalJSON"
            | "UnmarshalJSON"
            | "Fatal"
            | "Fatalf"
            | "Errorf"
            | "Log"
            | "Logf"
            | "Fail"
            | "FailNow"
            | "Skip"
            | "Skipf"
            | "Helper"
            | "Parallel"
            | "Cleanup"
            | "TempDir"
            | "Context"
            | "Append"
            | "Format"
            | "Sub"
            | "Unix"
            | "IsZero"
    )
}

#[cfg(feature = "tree-sitter-go")]
#[derive(Default)]
struct GoCallScope {
    caller_qualified: Option<String>,
    caller_receiver_type: Option<String>,
    /// `var_name -> Some(type_name)`；遇到冲突重赋值置为 `None`（保守放弃推断）。
    var_types: HashMap<String, Option<String>>,
    in_go_stmt: bool,
    in_defer: bool,
}

#[cfg(feature = "tree-sitter-go")]
impl GoCallScope {
    fn set_binding(&mut self, name: String, ty: String) {
        match self.var_types.get(&name) {
            None => {
                self.var_types.insert(name, Some(ty));
            }
            Some(Some(existing)) if existing == &ty => {}
            Some(_) => {
                self.var_types.insert(name, None);
            }
        }
    }

    fn hint_for_receiver(&self, recv: &str) -> Option<String> {
        let root = recv.split('.').next().unwrap_or(recv);
        self.var_types.get(root).and_then(|v| v.clone())
    }
}

#[cfg(feature = "tree-sitter-go")]
pub(super) fn extract_go_calls_from_root(root: &tree_sitter::Node, source: &str) -> Vec<GoCall> {
    let mut calls = Vec::new();
    for i in 0..root.child_count() {
        let Some(node) = root.child(i as u32) else {
            continue;
        };
        match node.kind() {
            "function_declaration" => {
                let mut scope = GoCallScope::default();
                if let Some(name_node) = node.child_by_field_name("name") {
                    scope.caller_qualified =
                        Some(source[name_node.byte_range()].trim().to_string());
                }
                if let Some(params) = node.child_by_field_name("parameters") {
                    collect_param_types(&params, source, &mut scope);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    collect_calls_in_node(&body, source, &mut scope, &mut calls);
                }
            }
            "method_declaration" => {
                let mut scope = GoCallScope::default();
                let recv_type = node.child_by_field_name("receiver").and_then(|r| {
                    collect_param_types(&r, source, &mut scope);
                    extract_receiver_type(&r, source)
                });
                let method_name = node
                    .child_by_field_name("name")
                    .map(|n| source[n.byte_range()].trim().to_string());
                scope.caller_receiver_type = recv_type.clone();
                scope.caller_qualified = match (recv_type, method_name) {
                    (Some(rt), Some(mn)) => Some(format!("{rt}.{mn}")),
                    (_, Some(mn)) => Some(mn),
                    _ => None,
                };
                if let Some(params) = node.child_by_field_name("parameters") {
                    collect_param_types(&params, source, &mut scope);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    collect_calls_in_node(&body, source, &mut scope, &mut calls);
                }
            }
            _ => {}
        }
    }
    calls
}

#[cfg(feature = "tree-sitter-go")]
fn collect_param_types(param_list: &tree_sitter::Node, source: &str, scope: &mut GoCallScope) {
    for i in 0..param_list.named_child_count() {
        let Some(param) = param_list.named_child(i as u32) else {
            continue;
        };
        if param.kind() != "parameter_declaration" {
            continue;
        }
        let Some(ty_node) = param.child_by_field_name("type") else {
            continue;
        };
        let Some(ty_name) = unwrap_go_type_name(&ty_node, source) else {
            continue;
        };
        for j in 0..param.child_count() {
            if param.field_name_for_child(j as u32) == Some("name") {
                if let Some(name_node) = param.child(j as u32) {
                    let vname = source[name_node.byte_range()].trim().to_string();
                    if !vname.is_empty() && vname != "_" {
                        scope.set_binding(vname, ty_name.clone());
                    }
                }
            }
        }
    }
}

#[cfg(feature = "tree-sitter-go")]
fn collect_calls_in_node(
    node: &tree_sitter::Node,
    source: &str,
    scope: &mut GoCallScope,
    calls: &mut Vec<GoCall>,
) {
    match node.kind() {
        "go_statement" => {
            let prev = scope.in_go_stmt;
            scope.in_go_stmt = true;
            for i in 0..node.named_child_count() {
                if let Some(child) = node.named_child(i as u32) {
                    collect_calls_in_node(&child, source, scope, calls);
                }
            }
            scope.in_go_stmt = prev;
            return;
        }
        "defer_statement" => {
            let prev = scope.in_defer;
            scope.in_defer = true;
            for i in 0..node.named_child_count() {
                if let Some(child) = node.named_child(i as u32) {
                    collect_calls_in_node(&child, source, scope, calls);
                }
            }
            scope.in_defer = prev;
            return;
        }
        "var_declaration" => {
            for i in 0..node.named_child_count() {
                let Some(spec) = node.named_child(i as u32) else {
                    continue;
                };
                if spec.kind() != "var_spec" {
                    continue;
                }
                let ty_opt = spec
                    .child_by_field_name("type")
                    .and_then(|t| unwrap_go_type_name(&t, source))
                    .or_else(|| {
                        spec.child_by_field_name("value")
                            .and_then(|v| v.named_child(0))
                            .and_then(|e| infer_expr_type(&e, source))
                    });
                if let Some(ty) = ty_opt {
                    for j in 0..spec.child_count() {
                        if spec.field_name_for_child(j as u32) == Some("name") {
                            if let Some(n) = spec.child(j as u32) {
                                let vname = source[n.byte_range()].trim().to_string();
                                if !vname.is_empty() && vname != "_" {
                                    scope.set_binding(vname, ty.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
        "short_var_declaration" => {
            if let (Some(left), Some(right)) = (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            ) {
                if left.named_child_count() == 1 && right.named_child_count() == 1 {
                    let lhs = left.named_child(0).unwrap();
                    let rhs = right.named_child(0).unwrap();
                    if lhs.kind() == "identifier" {
                        if let Some(ty) = infer_expr_type(&rhs, source) {
                            let vname = source[lhs.byte_range()].trim().to_string();
                            if !vname.is_empty() && vname != "_" {
                                scope.set_binding(vname, ty);
                            }
                        }
                    }
                }
            }
        }
        "type_conversion_expression" => {
            // tree-sitter-go 0.25 会把部分泛型调用 `Fn[T](x)` 解析为 type_conversion_expression；
            // 仅在其 type 为 generic_type / type_instantiation_expression 时视作泛型函数调用，避免把普通强转当调用。
            if let Some(ty) = node.child_by_field_name("type") {
                if matches!(ty.kind(), "generic_type" | "type_instantiation_expression") {
                    if let Some((receiver, callee_name, callee_qualified)) =
                        extract_go_callee(&ty, source)
                    {
                        let receiver_type_hint =
                            receiver.as_deref().and_then(|r| scope.hint_for_receiver(r));
                        calls.push(GoCall {
                            callee_name,
                            receiver,
                            callee_qualified,
                            caller_qualified: scope.caller_qualified.clone(),
                            caller_receiver_type: scope.caller_receiver_type.clone(),
                            receiver_type_hint,
                            is_go_stmt: scope.in_go_stmt,
                            is_defer: scope.in_defer,
                            line: node.start_position().row + 1,
                        });
                    }
                }
            }
        }
        "call_expression" => {
            if let Some(func) = node.child_by_field_name("function") {
                if let Some((receiver, callee_name, callee_qualified)) =
                    extract_go_callee(&func, source)
                {
                    let receiver_type_hint =
                        receiver.as_deref().and_then(|r| scope.hint_for_receiver(r));
                    calls.push(GoCall {
                        callee_name,
                        receiver,
                        callee_qualified,
                        caller_qualified: scope.caller_qualified.clone(),
                        caller_receiver_type: scope.caller_receiver_type.clone(),
                        receiver_type_hint,
                        is_go_stmt: scope.in_go_stmt,
                        is_defer: scope.in_defer,
                        line: node.start_position().row + 1,
                    });
                }
            }
            // go/defer 标记只作用于外层直接调用，不向下传染给实参子表达式。
            let prev_go = scope.in_go_stmt;
            let prev_defer = scope.in_defer;
            scope.in_go_stmt = false;
            scope.in_defer = false;
            if let Some(args) = node.child_by_field_name("arguments") {
                collect_calls_in_node(&args, source, scope, calls);
            }
            scope.in_go_stmt = prev_go;
            scope.in_defer = prev_defer;
            return;
        }
        _ => {}
    }

    for i in 0..node.named_child_count() {
        if let Some(child) = node.named_child(i as u32) {
            collect_calls_in_node(&child, source, scope, calls);
        }
    }
}

#[cfg(feature = "tree-sitter-go")]
fn infer_expr_type(expr: &tree_sitter::Node, source: &str) -> Option<String> {
    match expr.kind() {
        "unary_expression" => {
            let op = expr.child_by_field_name("operator")?;
            if source[op.byte_range()].trim() == "&" {
                expr.child_by_field_name("operand")
                    .and_then(|inner| infer_expr_type(&inner, source))
            } else {
                None
            }
        }
        "composite_literal" => expr
            .child_by_field_name("type")
            .and_then(|t| unwrap_go_type_name(&t, source)),
        "type_assertion_expression" => expr
            .child_by_field_name("type")
            .and_then(|t| unwrap_go_type_name(&t, source)),
        "call_expression" => {
            let func = expr.child_by_field_name("function")?;
            if source[func.byte_range()].trim() == "new" {
                let args = expr.child_by_field_name("arguments")?;
                let first = args.named_child(0)?;
                return unwrap_go_type_name(&first, source);
            }
            None
        }
        "parenthesized_expression" => expr
            .named_child(0)
            .and_then(|inner| infer_expr_type(&inner, source)),
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-go")]
fn extract_go_callee(
    node: &tree_sitter::Node,
    source: &str,
) -> Option<(Option<String>, String, Option<String>)> {
    match node.kind() {
        "identifier" | "type_identifier" => {
            let name = source[node.byte_range()].trim().to_string();
            (!name.is_empty()).then_some((None, name, None))
        }
        "qualified_type" => {
            let pkg = node
                .child_by_field_name("package")
                .map(|n| source[n.byte_range()].trim().to_string())
                .filter(|s| !s.is_empty())?;
            let name = node
                .child_by_field_name("name")
                .map(|n| source[n.byte_range()].trim().to_string())
                .filter(|s| !s.is_empty())?;
            let qualified = format!("{pkg}.{name}");
            Some((Some(pkg), name, Some(qualified)))
        }
        // 解包泛型函数/方法实例化（兼容 tree-sitter-go 0.25 的 index/generic/type_instantiation）。
        "index_expression"
        | "index_list_expression"
        | "type_instantiation_expression"
        | "generic_type" => node
            .child_by_field_name("operand")
            .or_else(|| node.child_by_field_name("type"))
            .or_else(|| node.named_child(0))
            .and_then(|inner| extract_go_callee(&inner, source)),
        "selector_expression" => {
            let field = node.child_by_field_name("field")?;
            let callee_name = source[field.byte_range()].trim().to_string();
            if callee_name.is_empty() {
                return None;
            }
            let operand = node.child_by_field_name("operand")?;
            let receiver_text = flatten_selector_chain(&operand, source);
            let qualified = receiver_text.as_ref().map(|r| format!("{r}.{callee_name}"));
            Some((receiver_text, callee_name, qualified))
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-go")]
fn flatten_selector_chain(node: &tree_sitter::Node, source: &str) -> Option<String> {
    match node.kind() {
        "identifier" => Some(source[node.byte_range()].trim().to_string()),
        "selector_expression" => {
            let op = node.child_by_field_name("operand")?;
            let fld = node.child_by_field_name("field")?;
            let base = flatten_selector_chain(&op, source)?;
            let tail = source[fld.byte_range()].trim();
            Some(format!("{base}.{tail}"))
        }
        "parenthesized_expression" => node
            .named_child(0)
            .and_then(|inner| flatten_selector_chain(&inner, source)),
        _ => None,
    }
}
