//! Objective-C / C 符号提取与声明-定义配对。
//!
//! 提取范围（本包）：
//! - C 函数定义 / 声明（`function_definition` / 带 `function_declarator` 的 `declaration`）
//! - `@interface` 类、`@implementation` 类
//! - category：`@interface Foo (Cat)` / `@implementation Foo (Cat)`
//! - protocol：`@protocol P ... @end`（含 `@protocol P;` 前向声明）
//! - 方法：`-` / `+`，selector 重建、`selectorParts`、声明/定义配对
//! - `@property`：名称、类型、custom getter=/setter=
//!
//! 明确不做：ivar 节点、struct/enum/typedef 节点、宏展开、类型系统解释。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------------------
// Symbol types
// ---------------------------------------------------------------------------

/// Objective-C 符号种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjcSymbolKind {
    Class,
    Category,
    Protocol,
    Method,
    Property,
    Function,
}

impl ObjcSymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Category => "category",
            Self::Protocol => "protocol",
            Self::Method => "method",
            Self::Property => "property",
            Self::Function => "function",
        }
    }
}

impl std::fmt::Display for ObjcSymbolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 声明种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjcDeclarationKind {
    /// `@interface` / `@protocol` 内的声明、C 函数声明。
    Declaration,
    /// `@implementation` 内的定义、C 函数定义。
    Definition,
    /// `@class Foo;` / `@protocol Foo;` 前向声明。
    Forward,
}

impl ObjcDeclarationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declaration => "declaration",
            Self::Definition => "definition",
            Self::Forward => "forward",
        }
    }
}

/// Objective-C 没有可靠的 public/private 语义（头文件声明 ≠ 稳定 API）。
/// 本适配只有 `unknown`，绝不默认 public。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjcVisibility {
    Unknown,
}

impl ObjcVisibility {
    pub fn as_str(self) -> &'static str {
        "unknown"
    }
}

/// 可见性来源。Objective-C 无可靠来源，恒为 `unknown`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjcVisibilitySource {
    Unknown,
}

impl ObjcVisibilitySource {
    pub fn as_str(self) -> &'static str {
        "unknown"
    }
}

/// API 表面证据（独立于 visibility）：符号在项目头文件中被声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjcApiSurfaceEvidence {
    /// 该符号在项目头文件（被 `.m` 引用的 `.h`）中被声明。
    DeclaredInProjectHeader,
}

impl ObjcApiSurfaceEvidence {
    pub fn as_str(self) -> &'static str {
        "declared-in-project-header"
    }
}

/// 容器种类（class / protocol），用于 self/super 消息解析。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObjcOwnerKind {
    Class,
    Protocol,
}

/// 从源文件提取出的符号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjcSymbol {
    /// 稳定 ID（文件内唯一，由 kind/owner/category/name/declarationKind/
    /// `+`-`-`/line/column 派生；见 [`ObjcSymbol::compute_id`]）。
    pub id: String,
    pub kind: ObjcSymbolKind,
    /// 符号名。方法为重建后的 selector；category 为 category 名（匿名扩展为 `()`）；
    /// 其余为名称本身。
    pub name: String,
    /// 相对路径（`/` 分隔）。
    pub file: String,
    /// 所属类 / protocol（顶层 C 函数为 `None`；类/协议/category 节点为其自身名字）。
    pub owner: Option<String>,
    /// category 名（仅 category 节点）。
    pub category: Option<String>,
    pub declaration_kind: ObjcDeclarationKind,
    /// 声明/定义配对成功时的对方符号 ID。
    pub paired_symbol_id: Option<String>,
    /// 同一 owner 下同一 selector 存在多个同类声明（重复声明），不合并。
    pub ambiguous: bool,
    /// 方法 selector（方法节点）。
    pub selector: Option<String>,
    /// selector 分段（`setValue:forKey:` -> `["setValue", "forKey"]`）。
    pub selector_parts: Vec<String>,
    /// 是否类方法（`+`）。
    pub is_class_method: bool,
    /// property 的 getter 名（custom 优先，默认等于属性名）。
    pub property_getter: Option<String>,
    /// property 的 setter 名（custom 优先，默认 `set<Name>:`）。
    pub property_setter: Option<String>,
    /// 父类文本（`@interface Foo : NSObject` 的 `NSObject`，不解释类型）。
    pub superclass: Option<String>,
    /// property / 参数 / ivar 的显式类型文本（不解释类型系统）。
    pub type_text: Option<String>,
    /// 参数个数（方法或 C 函数）。
    pub parameter_count: usize,
    /// C 函数是否 `static`。
    pub is_static: bool,
    /// C 函数返回类型文本。
    pub return_type: Option<String>,
    /// 1-based 起始行。
    pub line_start: usize,
    /// 1-based 结束行（含）。
    pub line_end: usize,
    /// 1-based 起始列。
    pub column: usize,
    pub visibility: ObjcVisibility,
    pub visibility_source: ObjcVisibilitySource,
    /// 头文件声明证据（独立于 visibility）。
    pub api_surface_evidence: Option<ObjcApiSurfaceEvidence>,
    /// 节点起始字节（内部用于 CALLS 端点定位，不序列化）。
    pub start_byte: usize,
}

impl ObjcSymbol {
    /// 稳定 ID。身份必须区分（Review5 R3）：
    /// - 类方法 `+` / 实例方法 `-`（同一行声明 `+ping` 与 `-ping` 是两个符号）；
    /// - category（不同 category 的同名方法互不相同）；
    /// - 不同声明位置（同行的不同列）。
    /// 否则全图 ID 冲突会导致投影按 ID 去重时丢符号。
    pub fn compute_id(&self) -> String {
        format!(
            "sym:objc:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            self.kind.as_str(),
            self.file,
            self.owner.as_deref().unwrap_or("-"),
            self.category.as_deref().unwrap_or("-"),
            self.name,
            self.declaration_kind.as_str(),
            if self.is_class_method { "+" } else { "-" },
            self.line_start,
            self.column,
        )
    }

    /// 图节点标签：category 显示为 `Foo(Cat)`，匿名扩展为 `Foo()`。
    pub fn node_label(&self) -> String {
        match self.kind {
            ObjcSymbolKind::Category => {
                let owner = self.owner.as_deref().unwrap_or("?");
                match &self.category {
                    Some(category) => format!("{owner}({category})"),
                    None => format!("{owner}()"),
                }
            }
            _ => self.name.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Type hints（显式类型声明，仅用于 receiver 解析的证据）
// ---------------------------------------------------------------------------

/// 同一文件内从显式类型声明收集的提示。
///
/// 只记录源码里写出来的类型文本，**不做类型推断**；名称到多个不同类型时
/// 解析器视为不唯一并放弃解析。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeHints {
    /// 变量/参数/property/ivar 名 -> 类型文本候选（去重排序）。
    pub bindings: BTreeMap<String, Vec<String>>,
    /// 函数指针变量名（调用不解析，记 reason=function-pointer）。
    pub function_pointers: BTreeSet<String>,
    /// 类名 -> `@interface` 父类文本候选。
    pub superclasses: BTreeMap<String, Vec<String>>,
    /// 名字 -> 容器种类候选（class / protocol）。
    pub owner_kinds: BTreeMap<String, Vec<ObjcOwnerKind>>,
    /// 带词法作用域区间的绑定（Review5 R4）：参数/局部声明只在所属
    /// 函数/方法体内构成遮蔽证据；文件级同名提示不能冒充当前作用域证据。
    pub scoped_bindings: BTreeMap<String, Vec<ScopedBinding>>,
}

/// 一个带作用域区间的显式类型绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedBinding {
    pub type_text: String,
    /// 作用域起始字节（含）。
    pub start_byte: usize,
    /// 作用域结束字节（不含）。
    pub end_byte: usize,
    /// 声明点字节（Review6 S1）：选择"最近有效声明"需要声明先于使用位置。
    pub decl_start_byte: usize,
}

impl TypeHints {
    fn add_binding(&mut self, name: &str, type_text: &str) {
        if name.is_empty() || type_text.is_empty() {
            return;
        }
        let entry = self.bindings.entry(name.to_string()).or_default();
        if !entry.iter().any(|t| t == type_text) {
            entry.push(type_text.to_string());
            entry.sort();
        }
    }

    /// 记录带作用域区间的绑定（同时并入文件级 bindings 作为回退证据）。
    fn add_scoped_binding(
        &mut self,
        name: &str,
        type_text: &str,
        scope: (usize, usize),
        decl_start_byte: usize,
    ) {
        if name.is_empty() || type_text.is_empty() {
            return;
        }
        self.add_binding(name, type_text);
        let entry = self.scoped_bindings.entry(name.to_string()).or_default();
        let binding = ScopedBinding {
            type_text: type_text.to_string(),
            start_byte: scope.0,
            end_byte: scope.1,
            decl_start_byte,
        };
        if !entry.contains(&binding) {
            entry.push(binding);
        }
    }

    /// 该名字在本文件是否存在任何函数/方法作用域绑定。
    ///
    /// Review6 S1：其它作用域的局部绑定不得作为文件级"确定类型"回退依据——
    /// 名字在别的作用域有绑定而当前位置没有有效绑定时，文件级提示只是跨作用域
    /// 证据，不能当成本作用域事实。
    pub fn has_scoped_binding(&self, name: &str) -> bool {
        self.scoped_bindings
            .get(name)
            .is_some_and(|bindings| !bindings.is_empty())
    }

    fn add_superclass(&mut self, class: &str, superclass: &str) {
        let entry = self.superclasses.entry(class.to_string()).or_default();
        if !entry.iter().any(|t| t == superclass) {
            entry.push(superclass.to_string());
            entry.sort();
        }
    }

    fn add_owner_kind(&mut self, name: &str, kind: ObjcOwnerKind) {
        let entry = self.owner_kinds.entry(name.to_string()).or_default();
        if !entry.contains(&kind) {
            entry.push(kind);
            entry.sort();
        }
    }

    /// 合并另一个文件的提示（项目级汇总用）。
    pub fn merge(&mut self, other: &TypeHints) {
        for (name, types) in &other.bindings {
            for type_text in types {
                self.add_binding(name, type_text);
            }
        }
        for (name, bindings) in &other.scoped_bindings {
            for binding in bindings {
                let entry = self.scoped_bindings.entry(name.clone()).or_default();
                if !entry.contains(binding) {
                    entry.push(binding.clone());
                }
            }
        }
        self.function_pointers
            .extend(other.function_pointers.iter().cloned());
        for (class, supers) in &other.superclasses {
            for superclass in supers {
                self.add_superclass(class, superclass);
            }
        }
        for (name, kinds) in &other.owner_kinds {
            for kind in kinds {
                self.add_owner_kind(name, *kind);
            }
        }
    }

    /// 唯一类型（不存在或多个不同候选时返回 None）。
    pub fn unique_type(&self, name: &str) -> Option<&str> {
        match self.bindings.get(name).map(|v| v.as_slice()) {
            Some([only]) => Some(only.as_str()),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

/// 遍历树提取符号与类型提示。不进入函数/方法体（`compound_statement`）。
#[cfg(feature = "tree-sitter-objc")]
pub fn collect_objc_symbols(
    root: &tree_sitter::Node<'_>,
    source: &str,
    file: &str,
) -> (Vec<ObjcSymbol>, TypeHints) {
    let mut symbols = Vec::new();
    let mut hints = TypeHints::default();
    let ctx = WalkContext {
        owner: None,
        category: None,
    };
    walk(root, source, file, &ctx, &mut symbols, &mut hints);
    // 局部变量 / 函数指针 / 参数类型提示需要进入函数体，单独全树扫描后合并
    // （符号遍历跳过 compound_statement，避免把局部声明当 C 函数声明）。
    hints.merge(&collect_type_hints(root, source));
    symbols.sort_by(|a, b| {
        (a.start_byte, a.kind, a.name.as_str()).cmp(&(b.start_byte, b.kind, b.name.as_str()))
    });
    symbols.dedup_by(|a, b| a.start_byte == b.start_byte && a.kind == b.kind && a.name == b.name);
    (symbols, hints)
}

#[cfg(feature = "tree-sitter-objc")]
#[derive(Clone)]
struct WalkContext {
    owner: Option<String>,
    category: Option<String>,
}

#[cfg(feature = "tree-sitter-objc")]
fn walk(
    node: &tree_sitter::Node<'_>,
    source: &str,
    file: &str,
    ctx: &WalkContext,
    symbols: &mut Vec<ObjcSymbol>,
    hints: &mut TypeHints,
) {
    match node.kind() {
        // 不进入函数/方法体：局部 declaration 不能当成 C 函数声明，
        // 局部变量类型提示由独立的 collect_type_hints 走全树处理。
        "compound_statement" => {}

        "class_interface" | "class_implementation" => {
            let is_impl = node.kind() == "class_implementation";
            let Some(owner) = container_name(node, source) else {
                return;
            };
            let has_paren = has_direct_child_kind(node, "(");
            let category = child_field_text(node, "category", source);
            let superclass = child_field_text(node, "superclass", source);
            let kind = if has_paren {
                ObjcSymbolKind::Category
            } else {
                ObjcSymbolKind::Class
            };
            let name = if has_paren {
                category.clone().unwrap_or_else(|| "()".to_string())
            } else {
                owner.clone()
            };
            hints.add_owner_kind(&owner, ObjcOwnerKind::Class);
            if let Some(superclass) = &superclass {
                if !is_impl {
                    hints.add_superclass(&owner, superclass);
                }
            }
            symbols.push(build_symbol(
                node,
                file,
                kind,
                name,
                Some(owner.clone()),
                category.clone(),
                if is_impl {
                    ObjcDeclarationKind::Definition
                } else {
                    ObjcDeclarationKind::Declaration
                },
                superclass,
                /* is_class_method */ false,
            ));
            let child_ctx = WalkContext {
                owner: Some(owner),
                category,
            };
            recurse(node, source, file, &child_ctx, symbols, hints);
        }

        "protocol_declaration" => {
            let Some(name) = container_name(node, source) else {
                return;
            };
            hints.add_owner_kind(&name, ObjcOwnerKind::Protocol);
            symbols.push(build_symbol(
                node,
                file,
                ObjcSymbolKind::Protocol,
                name.clone(),
                Some(name.clone()),
                None,
                ObjcDeclarationKind::Declaration,
                None,
                false,
            ));
            let child_ctx = WalkContext {
                owner: Some(name),
                category: None,
            };
            recurse(node, source, file, &child_ctx, symbols, hints);
        }

        "protocol_forward_declaration" | "class_declaration" => {
            // `@protocol A, B;` / `@class Foo, Bar;`：只记录前向声明，不递归。
            let forward_kind = if node.kind() == "class_declaration" {
                ObjcSymbolKind::Class
            } else {
                ObjcSymbolKind::Protocol
            };
            for name in direct_identifiers(node, source) {
                hints.add_owner_kind(
                    &name,
                    if forward_kind == ObjcSymbolKind::Class {
                        ObjcOwnerKind::Class
                    } else {
                        ObjcOwnerKind::Protocol
                    },
                );
                symbols.push(build_symbol(
                    node,
                    file,
                    forward_kind,
                    name.clone(),
                    Some(name),
                    None,
                    ObjcDeclarationKind::Forward,
                    None,
                    false,
                ));
            }
        }

        "method_declaration" | "method_definition" => {
            let Some(owner) = ctx.owner.clone() else {
                // 容器外的孤立方法（语法恢复产物）：不产符号。
                return;
            };
            let is_class_method = has_direct_child_kind(node, "+");
            let (selector, parts, param_count) = method_selector(node, source);
            if selector.is_empty() {
                return;
            }
            let mut symbol = build_symbol(
                node,
                file,
                ObjcSymbolKind::Method,
                selector.clone(),
                Some(owner),
                ctx.category.clone(),
                if node.kind() == "method_definition" {
                    ObjcDeclarationKind::Definition
                } else {
                    ObjcDeclarationKind::Declaration
                },
                None,
                is_class_method,
            );
            symbol.selector = Some(selector);
            symbol.selector_parts = parts;
            symbol.parameter_count = param_count;
            symbols.push(symbol);
            collect_method_parameter_hints(node, source, hints);
            recurse(node, source, file, ctx, symbols, hints);
        }

        "property_declaration" => {
            if let Some(owner) = ctx.owner.clone() {
                if let Some((name, type_text, getter, setter)) = parse_property(node, source) {
                    let mut symbol = build_symbol(
                        node,
                        file,
                        ObjcSymbolKind::Property,
                        name.clone(),
                        Some(owner),
                        ctx.category.clone(),
                        ObjcDeclarationKind::Declaration,
                        None,
                        false,
                    );
                    symbol.property_getter = Some(getter);
                    symbol.property_setter = Some(setter);
                    symbol.type_text = type_text.clone();
                    symbols.push(symbol);
                    if let Some(type_text) = type_text {
                        hints.add_binding(&name, &type_text);
                    }
                }
            }
        }

        "instance_variables" => {
            // ivar 不产节点，只收集显式类型（用于 receiver 解析证据）。
            collect_ivar_hints(node, source, hints);
        }

        "function_definition" => {
            if let Some((_declared, class)) = classify_declarator(node, source) {
                match class {
                    DeclaratorClass::Function(name) => {
                        let mut symbol = build_symbol(
                            node,
                            file,
                            ObjcSymbolKind::Function,
                            name,
                            None,
                            None,
                            ObjcDeclarationKind::Definition,
                            None,
                            false,
                        );
                        symbol.return_type = child_field_text(node, "type", source);
                        symbol.is_static = has_static_specifier(node, source);
                        symbol.parameter_count =
                            parameter_count(child_field_node(node, "declarator"));
                        symbols.push(symbol);
                        collect_function_parameter_hints(node, source, hints);
                    }
                    DeclaratorClass::FunctionPointer(name) => {
                        hints.function_pointers.insert(name);
                    }
                    DeclaratorClass::Other => {}
                }
            }
            // 不递归进函数体（符号层面）。
        }

        "declaration" => {
            if let Some((_name, class)) = classify_declarator(node, source) {
                match class {
                    DeclaratorClass::Function(name) => {
                        let mut symbol = build_symbol(
                            node,
                            file,
                            ObjcSymbolKind::Function,
                            name,
                            None,
                            None,
                            ObjcDeclarationKind::Declaration,
                            None,
                            false,
                        );
                        symbol.return_type = child_field_text(node, "type", source);
                        symbol.is_static = has_static_specifier(node, source);
                        symbol.parameter_count =
                            parameter_count(child_field_node(node, "declarator"));
                        symbols.push(symbol);
                        collect_function_parameter_hints(node, source, hints);
                    }
                    DeclaratorClass::FunctionPointer(name) => {
                        hints.function_pointers.insert(name);
                    }
                    DeclaratorClass::Other => {}
                }
            }
        }

        _ => {
            recurse(node, source, file, ctx, symbols, hints);
        }
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn recurse(
    node: &tree_sitter::Node<'_>,
    source: &str,
    file: &str,
    ctx: &WalkContext,
    symbols: &mut Vec<ObjcSymbol>,
    hints: &mut TypeHints,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(&child, source, file, ctx, symbols, hints);
    }
}

#[cfg(feature = "tree-sitter-objc")]
#[allow(clippy::too_many_arguments)]
fn build_symbol(
    node: &tree_sitter::Node<'_>,
    file: &str,
    kind: ObjcSymbolKind,
    name: String,
    owner: Option<String>,
    category: Option<String>,
    declaration_kind: ObjcDeclarationKind,
    superclass: Option<String>,
    is_class_method: bool,
) -> ObjcSymbol {
    ObjcSymbol {
        id: String::new(),
        kind,
        name,
        file: file.to_string(),
        owner,
        category,
        declaration_kind,
        paired_symbol_id: None,
        ambiguous: false,
        selector: None,
        selector_parts: Vec::new(),
        is_class_method,
        property_getter: None,
        property_setter: None,
        superclass,
        type_text: None,
        parameter_count: 0,
        is_static: false,
        return_type: None,
        line_start: node.start_position().row + 1,
        line_end: node.end_position().row + 1,
        column: node.start_position().column + 1,
        visibility: ObjcVisibility::Unknown,
        visibility_source: ObjcVisibilitySource::Unknown,
        api_surface_evidence: None,
        start_byte: node.start_byte(),
    }
}

// ---------------------------------------------------------------------------
// Node helpers
// ---------------------------------------------------------------------------

#[cfg(feature = "tree-sitter-objc")]
fn text(node: &tree_sitter::Node<'_>, source: &str) -> String {
    source[node.byte_range()].trim().to_string()
}

/// 第一个"无 field"的 `identifier` 子节点 = 容器名（class / protocol）。
#[cfg(feature = "tree-sitter-objc")]
fn container_name(node: &tree_sitter::Node<'_>, source: &str) -> Option<String> {
    let mut cursor = node.walk();
    for (index, child) in node.children(&mut cursor).enumerate() {
        if child.kind() == "identifier" && node.field_name_for_child(index as u32).is_none() {
            let name = text(&child, source);
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

#[cfg(feature = "tree-sitter-objc")]
fn direct_identifiers(node: &tree_sitter::Node<'_>, source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "identifier" {
            let name = text(&child, source);
            if !name.is_empty() {
                names.push(name);
            }
        }
    }
    names
}

#[cfg(feature = "tree-sitter-objc")]
fn child_field_node<'tree>(
    node: &tree_sitter::Node<'tree>,
    field: &str,
) -> Option<tree_sitter::Node<'tree>> {
    node.child_by_field_name(field)
}

#[cfg(feature = "tree-sitter-objc")]
fn child_field_text(node: &tree_sitter::Node<'_>, field: &str, source: &str) -> Option<String> {
    node.child_by_field_name(field).and_then(|child| {
        let value = text(&child, source);
        (!value.is_empty()).then_some(value)
    })
}

#[cfg(feature = "tree-sitter-objc")]
fn has_direct_child_kind(node: &tree_sitter::Node<'_>, kind: &str) -> bool {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).any(|child| child.kind() == kind);
    found
}

#[cfg(feature = "tree-sitter-objc")]
fn has_static_specifier(node: &tree_sitter::Node<'_>, source: &str) -> bool {
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .filter(|child| child.kind() == "storage_class_specifier")
        .any(|child| text(&child, source) == "static");
    found
}

/// 方法 selector 重建。
///
/// 现代语法中 selector 分段就是 `method_declaration` / `method_definition`
/// 的直接 `identifier` 子节点，参数个数为 `method_parameter` 子节点个数；
/// selector 用每个分段补 `:` 拼接（无参数时直接用方法名）。
#[cfg(feature = "tree-sitter-objc")]
fn method_selector(node: &tree_sitter::Node<'_>, source: &str) -> (String, Vec<String>, usize) {
    let mut parts = Vec::new();
    let mut parameter_count = 0usize;
    let mut cursor = node.walk();
    for (index, child) in node.children(&mut cursor).enumerate() {
        match child.kind() {
            "identifier" if node.field_name_for_child(index as u32).is_none() => {
                let part = text(&child, source);
                if !part.is_empty() {
                    parts.push(part);
                }
            }
            "method_parameter" => parameter_count += 1,
            _ => {}
        }
    }

    let selector = if parameter_count == 0 {
        parts.first().cloned().unwrap_or_default()
    } else if parts.len() == parameter_count {
        parts.iter().map(|part| format!("{part}:")).collect()
    } else if let Some(first) = parts.first() {
        // 旧式 keyword declarator 等非现代形态：保守地按第一个分段 + 冒号重建，
        // 不猜测缺失分段（message 记录里 reason 会带上 selector-parts-mismatch）。
        let mut selector = format!("{first}:");
        selector.push_str(&":".repeat(parameter_count.saturating_sub(1)));
        selector
    } else {
        String::new()
    };

    (selector, parts, parameter_count)
}

/// `@property` 解析：名称、显式类型、custom getter/setter。
#[cfg(feature = "tree-sitter-objc")]
fn parse_property(
    node: &tree_sitter::Node<'_>,
    source: &str,
) -> Option<(String, Option<String>, String, String)> {
    let mut name = None;
    let mut type_text = None;

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "struct_declaration" {
            // 类型：struct_declaration 的第一个非 declarator 子节点文本。
            let mut inner = child.walk();
            for inner_child in child.children(&mut inner) {
                if inner_child.kind() == "struct_declarator" {
                    continue;
                }
                let candidate = text(&inner_child, source);
                if !candidate.is_empty() && candidate != ";" {
                    type_text = Some(candidate);
                    break;
                }
            }
            // 名称：struct_declarator 的 declarator 链里的标识符。
            let mut inner = child.walk();
            for inner_child in child.children(&mut inner) {
                if inner_child.kind() == "struct_declarator" {
                    name = declarator_name(&inner_child, source);
                    break;
                }
            }
        }
    }

    let name = name?;
    let (mut getter, mut setter) = (name.clone(), format!("set{}:", capitalize(&name)));

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "property_attributes_declaration" {
            continue;
        }
        let mut attr_cursor = child.walk();
        for attribute in child.children(&mut attr_cursor) {
            if attribute.kind() != "property_attribute" {
                continue;
            }
            // 用属性原文解析，`setter=putOn:` 的冒号是 token 而非 identifier。
            let raw = text(&attribute, source);
            if let Some((key, value)) = raw.split_once('=') {
                match key.trim() {
                    "getter" => getter = value.trim().to_string(),
                    "setter" => setter = value.trim().to_string(),
                    _ => {}
                }
            }
        }
    }

    Some((name, type_text, getter, setter))
}

#[cfg(feature = "tree-sitter-objc")]
fn capitalize(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// declarator 链里的名字：递归取 `identifier` / `field_identifier`。
#[cfg(feature = "tree-sitter-objc")]
fn declarator_name(node: &tree_sitter::Node<'_>, source: &str) -> Option<String> {
    if matches!(node.kind(), "identifier" | "field_identifier") {
        let name = text(node, source);
        return (!name.is_empty()).then_some(name);
    }
    let declarator = node.child_by_field_name("declarator");
    let candidates: Vec<tree_sitter::Node<'_>> = match declarator {
        Some(child) => vec![child],
        None => {
            let mut cursor = node.walk();
            node.children(&mut cursor).collect()
        }
    };
    for child in candidates {
        if let Some(name) = declarator_name(&child, source) {
            return Some(name);
        }
    }
    None
}

/// C declarator 分类结果。
#[cfg(feature = "tree-sitter-objc")]
enum DeclaratorClass {
    Function(String),
    FunctionPointer(String),
    Other,
}

/// 区分"函数声明/定义"与"函数指针变量"。
///
/// 关键规则：只把 **函数指针变量** 排除在 C 函数符号之外，避免把
/// `int (*fp)(int)` 或局部函数指针当成项目函数声明（也就不会产生 CALLS 目标）。
#[cfg(feature = "tree-sitter-objc")]
fn classify_declarator(
    node: &tree_sitter::Node<'_>,
    source: &str,
) -> Option<(String, DeclaratorClass)> {
    let declarator = node.child_by_field_name("declarator")?;
    let class = classify(declarator, source);
    if class.is_other() {
        None
    } else {
        let name = match &class {
            DeclaratorClass::Function(name) | DeclaratorClass::FunctionPointer(name) => {
                name.clone()
            }
            DeclaratorClass::Other => return None,
        };
        Some((name, class))
    }
}

#[cfg(feature = "tree-sitter-objc")]
impl DeclaratorClass {
    fn is_other(&self) -> bool {
        matches!(self, DeclaratorClass::Other)
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn classify(node: tree_sitter::Node<'_>, source: &str) -> DeclaratorClass {
    match node.kind() {
        "function_declarator" => {
            let inner = node.child_by_field_name("declarator");
            match inner {
                Some(inner) if inner.kind() == "identifier" => {
                    DeclaratorClass::Function(text(&inner, source))
                }
                _ => match declarator_name(&node, source) {
                    Some(name) => DeclaratorClass::FunctionPointer(name),
                    None => DeclaratorClass::Other,
                },
            }
        }
        "pointer_declarator" | "attributed_declarator" => {
            match node.child_by_field_name("declarator") {
                // `int *foo(void)`：函数返回指针 —— 仍是函数。
                Some(inner) => classify(inner, source),
                None => DeclaratorClass::Other,
            }
        }
        "parenthesized_declarator" => {
            // `int (*fp)(int)`：括号包住指针 -> 函数指针变量。
            match declarator_name(&node, source) {
                Some(name) => DeclaratorClass::FunctionPointer(name),
                None => DeclaratorClass::Other,
            }
        }
        "init_declarator" => match node.child_by_field_name("declarator") {
            Some(inner) => classify(inner, source),
            None => DeclaratorClass::Other,
        },
        _ => DeclaratorClass::Other,
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn parameter_count(declarator: Option<tree_sitter::Node<'_>>) -> usize {
    let Some(declarator) = declarator else {
        return 0;
    };
    if let Some(parameters) = declarator.child_by_field_name("parameters") {
        let mut count = 0;
        let mut cursor = parameters.walk();
        for child in parameters.children(&mut cursor) {
            if matches!(child.kind(), "parameter_declaration" | "variadic_parameter") {
                count += 1;
            }
        }
        return count;
    }
    // 递归到内层 declarator（pointer_declarator 等）
    if let Some(inner) = declarator.child_by_field_name("declarator") {
        return parameter_count(Some(inner));
    }
    0
}

#[cfg(feature = "tree-sitter-objc")]
fn collect_method_parameter_hints(
    node: &tree_sitter::Node<'_>,
    source: &str,
    hints: &mut TypeHints,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "method_parameter" {
            continue;
        }
        let type_text = child_field_text(&child, "type", source);
        let name = child
            .child_by_field_name("declarator")
            .and_then(|declarator| declarator_name(&declarator, source))
            .or_else(|| direct_identifiers(&child, source).into_iter().next());
        if let (Some(name), Some(type_text)) = (name, type_text) {
            hints.add_binding(&name, &type_text);
        }
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn collect_function_parameter_hints(
    node: &tree_sitter::Node<'_>,
    source: &str,
    hints: &mut TypeHints,
) {
    let Some(declarator) = node.child_by_field_name("declarator") else {
        return;
    };
    let Some(parameters) = find_parameter_list(declarator) else {
        return;
    };
    let mut cursor = parameters.walk();
    for child in parameters.children(&mut cursor) {
        if child.kind() != "parameter_declaration" {
            continue;
        }
        let type_text = child_field_text(&child, "type", source);
        let name = child
            .child_by_field_name("declarator")
            .and_then(|declarator| declarator_name(&declarator, source));
        if let (Some(name), Some(type_text)) = (name, type_text) {
            hints.add_binding(&name, &type_text);
        }
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn find_parameter_list<'tree>(node: tree_sitter::Node<'tree>) -> Option<tree_sitter::Node<'tree>> {
    if let Some(parameters) = node.child_by_field_name("parameters") {
        return Some(parameters);
    }
    let inner = node.child_by_field_name("declarator")?;
    find_parameter_list(inner)
}

#[cfg(feature = "tree-sitter-objc")]
fn collect_ivar_hints(node: &tree_sitter::Node<'_>, source: &str, hints: &mut TypeHints) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "instance_variable" {
            continue;
        }
        let mut inner = child.walk();
        for declaration in child.children(&mut inner) {
            if declaration.kind() != "struct_declaration" {
                continue;
            }
            let type_text = {
                let mut type_cursor = declaration.walk();
                let mut found = None;
                for part in declaration.children(&mut type_cursor) {
                    if part.kind() == "struct_declarator" {
                        continue;
                    }
                    let candidate = text(&part, source);
                    if !candidate.is_empty() && candidate != ";" {
                        found = Some(candidate);
                        break;
                    }
                }
                found
            };
            let mut declarators = declaration.walk();
            for declarator in declaration.children(&mut declarators) {
                if declarator.kind() != "struct_declarator" {
                    continue;
                }
                if let (Some(name), Some(type_text)) =
                    (declarator_name(&declarator, source), type_text.as_ref())
                {
                    hints.add_binding(&name, type_text);
                }
            }
        }
    }
}

/// 全树收集类型提示（进入函数体：局部声明、函数指针、参数类型）。
///
/// 与符号遍历分开：符号遍历跳过 `compound_statement` 以免把局部声明当 C 函数，
/// 但 receiver 解析需要局部变量的显式类型，因此这里走全树。
///
/// 本包支持的显式绑定语法面（Review7 B，全部是源码词法事实，不做类型推断）：
/// - C 函数参数 `parameter_declaration`（作用域 = 函数体）；
/// - ObjC 方法参数 `method_parameter`（作用域 = 方法体）；
/// - 局部声明 `declaration`，**含多 declarator** `id a = 0, b = 0;`
///   （作用域 = 所在块；函数体内声明为函数体区间）；
/// - ObjC for-in 循环变量 `for (id x in xs)` / `for (Foo *f in xs)`
///   （无 condition 字段的 for_statement，作用域 = 循环体）；
/// - property / ivar / 文件级声明：无作用域区间，作为文件级回退证据。
/// 其余形态（如尚不能建模作用域的绑定）不进入 scoped 集合；receiver 分类
/// 依据三态查找与 `has_scoped_binding` 保守判定，不得把漏提取当"没有绑定"。
#[cfg(feature = "tree-sitter-objc")]
pub fn collect_type_hints(root: &tree_sitter::Node<'_>, source: &str) -> TypeHints {
    let mut hints = TypeHints::default();
    walk_type_hints(root, source, &mut hints, None);
    hints
}

#[cfg(feature = "tree-sitter-objc")]
fn walk_type_hints(
    node: &tree_sitter::Node<'_>,
    source: &str,
    hints: &mut TypeHints,
    scope: Option<(usize, usize)>,
) {
    // 词法作用域（Review5 R4）：参数与局部声明只在所属函数/方法体内构成
    // 遮蔽证据；文件级同名提示不能冒充当前作用域证据。
    // 函数体 compound_statement 是参数的作用域（参数语法上在体之前，但语义上
    // 属于体内作用域）；嵌套块细化为自身的区间。
    let child_scope = match node.kind() {
        "function_definition" | "method_definition" => {
            direct_child_of_kind(node, "compound_statement")
                .map(|body| (body.start_byte(), body.end_byte()))
                .or(scope)
        }
        "compound_statement" => Some((node.start_byte(), node.end_byte())),
        _ => scope,
    };

    match node.kind() {
        "declaration" => {
            // 声明列表按 grammar 的多值 declarator 字段遍历：裸 identifier、
            // pointer_declarator 与 init_declarator 都是合法值。按节点 kind
            // 枚举会漏掉未初始化声明，把显式遮蔽误判成“没有绑定”。
            let type_text = child_field_text(node, "type", source);
            let declarators: Vec<tree_sitter::Node> = {
                let mut cursor = node.walk();
                node.children_by_field_name("declarator", &mut cursor)
                    .collect()
            };
            for declarator in declarators {
                let class = classify(declarator, source);
                match class {
                    DeclaratorClass::FunctionPointer(name) => {
                        hints.function_pointers.insert(name);
                    }
                    DeclaratorClass::Function(_) => {}
                    DeclaratorClass::Other => {
                        if let (Some(name), Some(type_text)) =
                            (declarator_name(&declarator, source), type_text.clone())
                        {
                            match child_scope {
                                Some(scope) => hints.add_scoped_binding(
                                    &name,
                                    &type_text,
                                    scope,
                                    declarator.start_byte(),
                                ),
                                None => hints.add_binding(&name, &type_text),
                            }
                        }
                    }
                }
            }
        }
        // Review7 B：ObjC for-in（`for (id Foo in xs)` / `for (Foo *f in xs)`）
        // 语法上是无 condition 字段的 for_statement；循环变量在循环体内有效。
        // grammar 3.0.2 仅给普通 for 的 body 命名；for-in 的循环体是右括号
        // 后的 _non_case_statement。两者均允许单语句，不能退为文件级绑定。
        "for_statement" if node.child_by_field_name("condition").is_none() => {
            if let Some(type_text) = child_field_text(node, "type", source) {
                let body = node.child_by_field_name("body").or_else(|| {
                    let mut cursor = node.walk();
                    let mut children = node.children(&mut cursor);
                    children.find(|child| child.kind() == ")")?;
                    children.find(|child| child.is_named() && !child.is_missing())
                });
                let body_scope = body.map(|body| (body.start_byte(), body.end_byte()));
                let mut cursor = node.walk();
                let mut seen_type = false;
                for child in node.children(&mut cursor) {
                    if Some(child.id()) == body.map(|body| body.id()) {
                        break;
                    }
                    if !seen_type {
                        // 跳到 type 之后（type 可能不是独立 field 子节点形态）。
                        if Some(child.id()) == node.child_by_field_name("type").map(|t| t.id()) {
                            seen_type = true;
                        }
                        continue;
                    }
                    if let Some(name) = match child.kind() {
                        "identifier" => Some(text(&child, source).to_string()),
                        "pointer_declarator" | "declarator" | "init_declarator" => {
                            declarator_name(&child, source)
                        }
                        _ => None,
                    } {
                        match body_scope {
                            Some(scope) => hints.add_scoped_binding(
                                &name,
                                &type_text,
                                scope,
                                child.start_byte(),
                            ),
                            // 缺失 body 是不完整语法，不能冒充文件级绑定。
                            None => {}
                        }
                        // for-in 只有第一个 type 之后的变量声明；集合 identifier 不绑定。
                        break;
                    }
                }
            }
        }
        "method_parameter" => {
            let type_text = child_field_text(&node, "type", source);
            let name = direct_identifiers(node, source).into_iter().next();
            if let (Some(name), Some(type_text)) = (name, type_text) {
                match child_scope {
                    Some(scope) => {
                        hints.add_scoped_binding(&name, &type_text, scope, node.start_byte())
                    }
                    None => hints.add_binding(&name, &type_text),
                }
            }
        }
        // C 函数参数（`void invoke(id Foo)`）：在函数定义内时带作用域记录，
        // 使形参能遮蔽同名类（Review5 R4 词法遮蔽优先）。
        "parameter_declaration" => {
            let type_text = child_field_text(&node, "type", source);
            let name = node
                .child_by_field_name("declarator")
                .and_then(|declarator| declarator_name(&declarator, source));
            if let (Some(name), Some(type_text)) = (name, type_text) {
                match child_scope {
                    Some(scope) => {
                        hints.add_scoped_binding(&name, &type_text, scope, node.start_byte())
                    }
                    None => hints.add_binding(&name, &type_text),
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_type_hints(&child, source, hints, child_scope);
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn direct_child_of_kind<'tree>(
    node: &tree_sitter::Node<'tree>,
    kind: &str,
) -> Option<tree_sitter::Node<'tree>> {
    let mut cursor = node.walk();
    let mut found: Option<tree_sitter::Node<'tree>> = None;
    for child in node.children(&mut cursor) {
        if child.kind() == kind {
            found = Some(child);
            break;
        }
    }
    found
}

// ---------------------------------------------------------------------------
// Declaration / definition pairing
// ---------------------------------------------------------------------------

/// 按 `(owner, selector, isClassMethod)` 配对声明（`@interface` / `@protocol`）
/// 与定义（`@implementation`）方法，并标记重复声明为 `ambiguous`。
///
/// 规则（stop-line）：
/// - 只有唯一声明 + 唯一定义才互相写入 `paired_symbol_id`；
/// - 任一侧出现多个同键方法 → 该组全部 `ambiguous=true`，不合并、不配对；
/// - 同名不同 owner 完全独立，绝不按名称合并。
pub fn pair_objc_symbols(symbols: &mut [ObjcSymbol]) {
    type PairKey = (String, String, bool);
    type PairIndexes = (Vec<usize>, Vec<usize>);

    let mut groups: BTreeMap<PairKey, PairIndexes> = BTreeMap::new();
    for (index, symbol) in symbols.iter().enumerate() {
        if symbol.kind != ObjcSymbolKind::Method {
            continue;
        }
        let Some(owner) = symbol.owner.clone() else {
            continue;
        };
        let selector = symbol
            .selector
            .clone()
            .unwrap_or_else(|| symbol.name.clone());
        let key = (owner, selector, symbol.is_class_method);
        let entry = groups.entry(key).or_default();
        match symbol.declaration_kind {
            ObjcDeclarationKind::Declaration => entry.0.push(index),
            ObjcDeclarationKind::Definition => entry.1.push(index),
            ObjcDeclarationKind::Forward => {}
        }
    }

    for (_, (declarations, definitions)) in groups {
        let ambiguous = declarations.len() > 1 || definitions.len() > 1;
        if ambiguous {
            for &index in declarations.iter().chain(definitions.iter()) {
                symbols[index].ambiguous = true;
            }
            continue;
        }
        if let (Some(&declaration), Some(&definition)) = (declarations.first(), definitions.first())
        {
            let declaration_id = symbols[declaration].id.clone();
            let definition_id = symbols[definition].id.clone();
            symbols[declaration].paired_symbol_id = Some(definition_id);
            symbols[definition].paired_symbol_id = Some(declaration_id);
        }
    }
}

/// 填充头文件声明证据（独立于 visibility）。
///
/// `apiSurfaceEvidence=declared-in-project-header` 出现在两类符号上：
/// 1. 本身位于项目头文件的符号；
/// 2. 配对对方位于项目头文件的符号（即头文件声明的实现）。
pub fn attach_api_surface_evidence(symbols: &mut [ObjcSymbol]) {
    let files_by_id: BTreeMap<String, bool> = symbols
        .iter()
        .map(|symbol| (symbol.id.clone(), is_header_path(&symbol.file)))
        .collect();

    for symbol in symbols.iter_mut() {
        let in_header = is_header_path(&symbol.file);
        let paired_in_header = symbol
            .paired_symbol_id
            .as_ref()
            .and_then(|id| files_by_id.get(id))
            .copied()
            .unwrap_or(false);
        if in_header || paired_in_header {
            symbol.api_surface_evidence = Some(ObjcApiSurfaceEvidence::DeclaredInProjectHeader);
        }
    }
}

fn is_header_path(file: &str) -> bool {
    file.rsplit_once('.')
        .map(|(_, extension)| extension == "h")
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Declared symbols in headers
// ---------------------------------------------------------------------------

/// 收集"头文件声明"符号 ID（供后续包 / public-only 能力声明使用）。
pub fn header_declared_symbol_ids(symbols: &[ObjcSymbol]) -> Vec<String> {
    let mut ids: Vec<String> = symbols
        .iter()
        .filter(|symbol| symbol.api_surface_evidence.is_some())
        .map(|symbol| symbol.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}
