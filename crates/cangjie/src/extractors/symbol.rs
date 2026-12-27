//! AST-level symbol extraction from tree-sitter-cangjie parse trees.
//!
//! Available only when the `tree-sitter-cangjie` feature is enabled.

#[cfg(feature = "tree-sitter-cangjie")]
use super::CangjieParseError;

/// Kinds of top-level symbols extractable from Cangjie source files.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CangjieSymbolKind {
    Function,
    Class,
    Struct,
    Enum,
    Interface,
    TypeAlias,
    Macro,
    /// 构造函数定义（class/struct body 中的 init）
    Init,
}

impl std::fmt::Display for CangjieSymbolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Function => write!(f, "function"),
            Self::Class => write!(f, "class"),
            Self::Struct => write!(f, "struct"),
            Self::Enum => write!(f, "enum"),
            Self::Interface => write!(f, "interface"),
            Self::TypeAlias => write!(f, "typeAlias"),
            Self::Macro => write!(f, "macro"),
            Self::Init => write!(f, "init"),
        }
    }
}

/// 仓颉声明的可见性（声明值或有效值）。
///
/// `Unknown` 只用于无法从 AST/所属类型确定的情况；不得把它折算成
/// public 或 private。
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CangjieVisibility {
    Public,
    Protected,
    Internal,
    Private,
    Unknown,
}

impl CangjieVisibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Protected => "protected",
            Self::Internal => "internal",
            Self::Private => "private",
            Self::Unknown => "unknown",
        }
    }
}

/// 可见性结论的来源，供消费者区分确定声明与派生/未知结论。
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VisibilitySource {
    Explicit,
    LanguageDefault,
    OwnerDerived,
    Unknown,
}

impl VisibilitySource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::LanguageDefault => "language-default",
            Self::OwnerDerived => "owner-derived",
            Self::Unknown => "unknown",
        }
    }
}

/// A top-level symbol extracted from a Cangjie source file.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CangjieSymbol {
    pub kind: CangjieSymbolKind,
    pub name: String,
    /// 1-based start line
    pub start_line: usize,
    /// 1-based end line (inclusive)
    pub end_line: usize,
    /// 所属类型名称（仅 Init kind 使用，如 "ClassName" 表示 ClassName.init）
    pub owner_name: Option<String>,
    /// 参数数量（Init / Function 使用；可变参函数没有固定参数个数，置为 `None`）
    pub arity: Option<usize>,
    /// 声明处可见性（显式修饰符或语言默认规则）
    pub declared_visibility: CangjieVisibility,
    /// 声明事实来源：显式修饰符 / 语言默认 / 上下文未知。
    ///
    /// 与 `visibility_source` 分开保存，保证重复求有效可见性时不会把
    /// 显式 public/private/protected 覆盖成默认值。
    pub declared_visibility_source: VisibilitySource,
    /// 有效可见性：成员还要与所属类型可见性求交
    pub effective_visibility: CangjieVisibility,
    /// 可见性结论来源
    pub visibility_source: VisibilitySource,
}

/// Tree-sitter S-expression query for top-level Cangjie definitions.
///
/// Captures:
/// - `@name` — the identifier node of the definition
///
/// The symbol kind is determined from the parent node type.
#[cfg(feature = "tree-sitter-cangjie")]
const SYMBOL_QUERY: &str = r#"
(classDefinition (className) @name)
(interfaceDefinition (interfaceName) @name)
(functionDefinition (funcName) @name)
(mainDefinition "main" @name)
(macroDefinition (macroName) @name)
(structDefinition (structName) @name)
(typeAlias (typeAliasName) @name)
(enumDefinition (enumName) @name)
(init "init" @init_name)
"#;

/// Map a tree-sitter node kind to the corresponding [`CangjieSymbolKind`].
#[cfg(feature = "tree-sitter-cangjie")]
fn classify_symbol(parent_kind: &str) -> Option<CangjieSymbolKind> {
    match parent_kind {
        "classDefinition" => Some(CangjieSymbolKind::Class),
        "interfaceDefinition" => Some(CangjieSymbolKind::Interface),
        "functionDefinition" => Some(CangjieSymbolKind::Function),
        "mainDefinition" => Some(CangjieSymbolKind::Function),
        "macroDefinition" => Some(CangjieSymbolKind::Macro),
        "structDefinition" => Some(CangjieSymbolKind::Struct),
        "typeAlias" => Some(CangjieSymbolKind::TypeAlias),
        "enumDefinition" => Some(CangjieSymbolKind::Enum),
        "init" => Some(CangjieSymbolKind::Init),
        _ => None,
    }
}

/// Extract top-level symbols from a tree-sitter-cangjie parse tree.
/// 从 definition 节点的 `modifiers` 子节点读取声明可见性。
///
/// 仓颉官方规则：顶层声明与普通类型成员无修饰符时都默认 `internal`
/// （interface 成员在 `apply_effective_visibility` 中按 interface 规则改为
/// public）。无法解析出访问关键字也不猜测，仍走默认规则并保留来源。
#[cfg(feature = "tree-sitter-cangjie")]
fn parse_declared_visibility(
    definition: tree_sitter::Node,
    source: &[u8],
    _is_member: bool,
) -> (CangjieVisibility, VisibilitySource) {
    for i in 0..definition.named_child_count() {
        let Some(child) = definition.named_child(i as u32) else {
            continue;
        };
        if child.kind() != "modifiers" {
            continue;
        }
        let text = child.utf8_text(source).unwrap_or("");
        for word in text.split_whitespace() {
            let visibility = match word {
                "public" => Some(CangjieVisibility::Public),
                "protected" => Some(CangjieVisibility::Protected),
                "internal" => Some(CangjieVisibility::Internal),
                "private" => Some(CangjieVisibility::Private),
                _ => None,
            };
            if let Some(visibility) = visibility {
                return (visibility, VisibilitySource::Explicit);
            }
        }
    }
    (
        CangjieVisibility::Internal,
        VisibilitySource::LanguageDefault,
    )
}

/// 可见性作用域强弱：private < internal < protected < public。
///
/// 成员有效可见性取声明值与所属类型有效值中更窄的一侧；未知不参与比较。
#[cfg(feature = "tree-sitter-cangjie")]
fn visibility_rank(visibility: CangjieVisibility) -> Option<u8> {
    match visibility {
        CangjieVisibility::Private => Some(0),
        CangjieVisibility::Internal => Some(1),
        CangjieVisibility::Protected => Some(2),
        CangjieVisibility::Public => Some(3),
        CangjieVisibility::Unknown => None,
    }
}

#[cfg(feature = "tree-sitter-cangjie")]
fn narrower_visibility(declared: CangjieVisibility, owner: CangjieVisibility) -> CangjieVisibility {
    match (visibility_rank(declared), visibility_rank(owner)) {
        (Some(a), Some(b)) => {
            if a <= b {
                declared
            } else {
                owner
            }
        }
        _ => CangjieVisibility::Unknown,
    }
}

/// 成员有效可见性 = 声明可见性与所属类型有效可见性的交集。
///
/// interface 成员缺省为 public；普通类型成员缺省为 internal；显式 public
/// 成员位于更窄类型中时降级。所属类型找不到时保持 unknown，绝不默认公开。
#[cfg(feature = "tree-sitter-cangjie")]
pub fn apply_effective_visibility_with_owners(
    symbols: &mut [CangjieSymbol],
    external_owners: &std::collections::HashMap<String, (CangjieSymbolKind, CangjieVisibility)>,
) {
    use std::collections::HashMap;

    let mut owner_info: HashMap<String, (CangjieSymbolKind, CangjieVisibility)> =
        external_owners.clone();
    for symbol in symbols
        .iter()
        .filter(|s| s.owner_name.is_none())
        .filter(|s| {
            matches!(
                s.kind,
                CangjieSymbolKind::Class
                    | CangjieSymbolKind::Struct
                    | CangjieSymbolKind::Enum
                    | CangjieSymbolKind::Interface
            )
        })
    {
        // 同文件定义优先于跨文件同名类型，避免被其他包同名类型干扰。
        owner_info.insert(
            symbol.name.clone(),
            (symbol.kind, symbol.effective_visibility),
        );
    }

    for symbol in symbols.iter_mut() {
        let Some(owner_name) = symbol.owner_name.clone() else {
            symbol.effective_visibility = symbol.declared_visibility;
            continue;
        };
        let owner = owner_info.get(&owner_name).copied();
        let declared_explicit = symbol.declared_visibility_source == VisibilitySource::Explicit;

        // 声明事实只在非显式时按 owner 规则补默认值；显式修饰符永远不被
        // owner 推导改写，否则跨文件 extend 的第二轮计算会丢掉 public。
        if !declared_explicit {
            symbol.declared_visibility = match owner {
                Some((CangjieSymbolKind::Interface, _)) => CangjieVisibility::Public,
                Some(_) => CangjieVisibility::Internal,
                None => CangjieVisibility::Unknown,
            };
        }

        symbol.effective_visibility = match owner {
            None => {
                // extend 的目标类型可能来自其他包/未分析文件；owner 未知时
                // 成员不能冒充 public 顶层函数。
                CangjieVisibility::Unknown
            }
            Some((_, owner_visibility)) => {
                narrower_visibility(symbol.declared_visibility, owner_visibility)
            }
        };
        symbol.visibility_source = if symbol.effective_visibility == CangjieVisibility::Unknown {
            VisibilitySource::Unknown
        } else if declared_explicit && symbol.effective_visibility != symbol.declared_visibility {
            VisibilitySource::OwnerDerived
        } else {
            symbol.declared_visibility_source
        };
    }
}

#[cfg(feature = "tree-sitter-cangjie")]
fn apply_effective_visibility(symbols: &mut [CangjieSymbol]) {
    apply_effective_visibility_with_owners(symbols, &std::collections::HashMap::new());
}

/// 全项目 owner 求交：extend / 成员的类型可能定义在另一个源文件。
///
/// 同名 owner 在多个文件中出现时视为歧义，不选任意一个；成员保持 unknown。
#[cfg(feature = "tree-sitter-cangjie")]
pub fn apply_project_effective_visibility(
    symbols_by_file: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<CangjieSymbol>>,
) {
    use std::collections::HashMap;

    let mut candidates: HashMap<
        String,
        Vec<(std::path::PathBuf, CangjieSymbolKind, CangjieVisibility)>,
    > = HashMap::new();
    for (file, symbols) in symbols_by_file.iter() {
        for symbol in symbols
            .iter()
            .filter(|s| s.owner_name.is_none())
            .filter(|s| {
                matches!(
                    s.kind,
                    CangjieSymbolKind::Class
                        | CangjieSymbolKind::Struct
                        | CangjieSymbolKind::Enum
                        | CangjieSymbolKind::Interface
                )
            })
        {
            candidates.entry(symbol.name.clone()).or_default().push((
                file.clone(),
                symbol.kind,
                symbol.effective_visibility,
            ));
        }
    }
    let owners: HashMap<String, (CangjieSymbolKind, CangjieVisibility)> = candidates
        .into_iter()
        .filter_map(|(name, mut definitions)| {
            // 同名的两个定义即使 kind/visibility 完全相同也仍是两个
            // owner；按定义文件计数，不能 dedup 后假装唯一。
            if definitions.len() == 1 {
                definitions
                    .pop()
                    .map(|(_, kind, visibility)| (name, (kind, visibility)))
            } else {
                None
            }
        })
        .collect();

    for symbols in symbols_by_file.values_mut() {
        apply_effective_visibility_with_owners(symbols, &owners);
    }
}

#[cfg(feature = "tree-sitter-cangjie")]
pub fn extract_cangjie_symbols_from_tree(
    source: &str,
    tree: &tree_sitter::Tree,
) -> Result<Vec<CangjieSymbol>, CangjieParseError> {
    use tree_sitter::StreamingIterator;

    extern "C" {
        fn tree_sitter_cangjie() -> tree_sitter::Language;
    }
    let language = unsafe { tree_sitter_cangjie() };

    // 查询编译结果与具体语法树无关，按进程缓存一次；编译失败也缓存错误文本以保持行为一致。
    static SYMBOL_QUERY_CACHE: std::sync::OnceLock<Result<tree_sitter::Query, String>> =
        std::sync::OnceLock::new();
    let query = SYMBOL_QUERY_CACHE
        .get_or_init(|| {
            tree_sitter::Query::new(&language, SYMBOL_QUERY)
                .map_err(|e| format!("query compile: {e}"))
        })
        .as_ref()
        .map_err(|e| CangjieParseError::ParseFailed(e.clone()))?;

    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());

    let capture_names = query.capture_names();
    let name_capture_idx = capture_names
        .iter()
        .position(|n| *n == "name")
        .expect("query has @name capture") as u32;
    let init_name_capture_idx = capture_names
        .iter()
        .position(|n| *n == "init_name")
        .expect("query has @init_name capture") as u32;

    /// 从 definition 节点向上查找 owner type name（classDefinition/structDefinition/...）
    fn extract_owner_name(node: tree_sitter::Node, source: &str) -> Option<String> {
        let mut current = node.parent();
        while let Some(parent) = current {
            match parent.kind() {
                "classDefinition" => {
                    for i in 0..parent.named_child_count() {
                        if let Some(child) = parent.named_child(i as u32) {
                            if child.kind() == "className" {
                                return child
                                    .utf8_text(source.as_bytes())
                                    .ok()
                                    .map(|s| s.to_string());
                            }
                        }
                    }
                    return None;
                }
                "structDefinition" => {
                    for i in 0..parent.named_child_count() {
                        if let Some(child) = parent.named_child(i as u32) {
                            if child.kind() == "structName" {
                                return child
                                    .utf8_text(source.as_bytes())
                                    .ok()
                                    .map(|s| s.to_string());
                            }
                        }
                    }
                    return None;
                }
                "enumDefinition" => {
                    for i in 0..parent.named_child_count() {
                        if let Some(child) = parent.named_child(i as u32) {
                            if child.kind() == "enumName" {
                                return child
                                    .utf8_text(source.as_bytes())
                                    .ok()
                                    .map(|s| s.to_string());
                            }
                        }
                    }
                    return None;
                }
                "interfaceDefinition" => {
                    for i in 0..parent.named_child_count() {
                        if let Some(child) = parent.named_child(i as u32) {
                            if child.kind() == "interfaceName" {
                                return child
                                    .utf8_text(source.as_bytes())
                                    .ok()
                                    .map(|s| s.to_string());
                            }
                        }
                    }
                    return None;
                }
                "extendDefinition" => {
                    // extend 成员的 owner 是被扩展类型。类型可能来自另一个
                    // 包或未分析文件，因此只记录名称，不在这里猜可见性。
                    for i in 0..parent.named_child_count() {
                        if let Some(child) = parent.named_child(i as u32) {
                            if child.kind() == "extendType" {
                                let text = child
                                    .utf8_text(source.as_bytes())
                                    .ok()
                                    .map(str::trim)
                                    .filter(|text| !text.is_empty());
                                if let Some(text) = text {
                                    return Some(text.to_string());
                                }
                            }
                        }
                    }
                    return None;
                }
                _ => {
                    current = parent.parent();
                }
            }
        }
        None
    }

    /// 统计 functionDefinition/init 节点的 parameterList 中的 parameter 数量
    fn count_params(func_node: tree_sitter::Node) -> usize {
        for i in 0..func_node.named_child_count() {
            if let Some(child) = func_node.named_child(i as u32) {
                if child.kind() == "parameterList" {
                    let mut count = 0;
                    for j in 0..child.named_child_count() {
                        if let Some(p) = child.named_child(j as u32) {
                            if p.kind() == "parameter" {
                                count += 1;
                            }
                        }
                    }
                    return count;
                }
            }
        }
        0
    }

    /// 检测 `parameterList` 是否含被 `set_included_ranges` 跳过的可变参 `...` 片段。
    ///
    /// 只扫描子节点字节区间之间的空隙（及首尾余量）：所有未跳过的 token
    /// （包括默认值里的 `"..."` 字符串字面量）都属于子节点区间，不会落入空隙而误判。
    fn has_variadic_gap(func_node: tree_sitter::Node, source: &[u8]) -> bool {
        let Some(pl) = (0..func_node.named_child_count())
            .filter_map(|i| func_node.named_child(i as u32))
            .find(|c| c.kind() == "parameterList")
        else {
            return false;
        };
        let mut cursor = pl.walk();
        let mut spans: Vec<(usize, usize)> = pl
            .children(&mut cursor)
            .map(|c| (c.start_byte(), c.end_byte()))
            .collect();
        spans.sort_unstable();
        let has_ellipsis = |bytes: &[u8]| bytes.windows(3).any(|w| w == b"...");
        let mut cur = pl.start_byte();
        for (s, e) in spans {
            if s > cur && has_ellipsis(&source[cur..s]) {
                return true;
            }
            cur = cur.max(e);
        }
        pl.end_byte() > cur && has_ellipsis(&source[cur..pl.end_byte()])
    }

    let mut symbols: Vec<CangjieSymbol> = Vec::new();

    matches.advance();
    while let Some(m) = matches.get() {
        for capture in m.captures {
            if capture.index == name_capture_idx {
                let name_node = capture.node;
                let name = name_node
                    .utf8_text(source.as_bytes())
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() {
                    continue;
                }

                // The parent of the name node is the definition node.
                if let Some(parent) = name_node.parent() {
                    let kind_str: &str = parent.kind();
                    if let Some(kind) = classify_symbol(kind_str) {
                        let start_line = name_node.start_position().row + 1;
                        let end_line = parent.end_position().row + 1;
                        match kind {
                            CangjieSymbolKind::Function => {
                                // Function/method：提取 owner_name（如果在 class/struct 中）
                                // 和参数数量（用于区分重载）
                                let owner_name = extract_owner_name(parent, source);
                                let is_member = owner_name.is_some();
                                let (declared_visibility, visibility_source) =
                                    parse_declared_visibility(parent, source.as_bytes(), is_member);
                                let name = if let Some(ref owner) = owner_name {
                                    format!("{}.{}", owner, name)
                                } else {
                                    name
                                };
                                // 可变参（如 foreign C 的 `...`）没有固定参数个数：
                                // arity 置 `None` 使图属性 arity=null，下游 fixed-arity 判定
                                // 因 arity 非数字而保持 unknown/保守候选，绝不按定长参数
                                // 排除多余实参或确认恰好等于定长参数的调用。
                                let arity = if has_variadic_gap(parent, source.as_bytes()) {
                                    None
                                } else {
                                    Some(count_params(parent))
                                };
                                symbols.push(CangjieSymbol {
                                    kind,
                                    name,
                                    start_line,
                                    end_line,
                                    owner_name,
                                    arity,
                                    declared_visibility,
                                    declared_visibility_source: visibility_source,
                                    effective_visibility: declared_visibility,
                                    visibility_source,
                                });
                            }
                            _ => {
                                let (declared_visibility, visibility_source) =
                                    parse_declared_visibility(parent, source.as_bytes(), false);
                                symbols.push(CangjieSymbol {
                                    kind,
                                    name,
                                    start_line,
                                    end_line,
                                    owner_name: None,
                                    arity: None,
                                    declared_visibility,
                                    declared_visibility_source: visibility_source,
                                    effective_visibility: declared_visibility,
                                    visibility_source,
                                });
                            }
                        }
                    }
                }
            } else if capture.index == init_name_capture_idx {
                // @init_name capture：init 构造函数
                let init_node = capture.node;
                if let Some(parent) = init_node.parent() {
                    if parent.kind() == "init" {
                        let owner_name = extract_owner_name(parent, source);
                        // init 的 name 用 "Owner.init" 格式（如果 owner 存在）
                        let name = if let Some(ref owner) = owner_name {
                            format!("{}.init", owner)
                        } else {
                            "init".to_string()
                        };
                        let start_line = init_node.start_position().row + 1;
                        let end_line = parent.end_position().row + 1;
                        let arity = count_params(parent);
                        let is_member = owner_name.is_some();
                        let (declared_visibility, visibility_source) =
                            parse_declared_visibility(parent, source.as_bytes(), is_member);
                        symbols.push(CangjieSymbol {
                            kind: CangjieSymbolKind::Init,
                            name,
                            start_line,
                            end_line,
                            owner_name,
                            arity: Some(arity),
                            declared_visibility,
                            declared_visibility_source: visibility_source,
                            effective_visibility: declared_visibility,
                            visibility_source,
                        });
                    }
                }
            }
        }
        matches.advance();
    }

    apply_effective_visibility(&mut symbols);
    Ok(symbols)
}

/// Extract top-level symbols from Cangjie source code.
///
/// Parses the source with tree-sitter-cangjie, then runs query-based
/// symbol extraction.  Returns [`CangjieParseError::HasErrorNodes`] if
/// the parse tree contains ERROR nodes (the symbols are still returned
/// in that case via `extract_cangjie_symbols_from_tree` — this function
/// chooses to be strict).
#[cfg(feature = "tree-sitter-cangjie")]
pub fn extract_cangjie_symbols(source: &str) -> Result<Vec<CangjieSymbol>, CangjieParseError> {
    let tree = super::parse_cangjie_source(source)?;
    extract_cangjie_symbols_from_tree(source, &tree)
}

#[cfg(test)]
mod tests {
    // These tests run only when the feature is enabled.
    #[cfg(feature = "tree-sitter-cangjie")]
    mod with_feature {
        use crate::extractors::symbol::{
            extract_cangjie_symbols, CangjieSymbol, CangjieSymbolKind,
        };

        fn extract(source: &str) -> Vec<CangjieSymbol> {
            extract_cangjie_symbols(source).expect("parse should succeed for test source")
        }

        #[test]
        fn empty_source_returns_no_symbols() {
            let syms = extract("");
            assert!(syms.is_empty());
        }

        #[test]
        fn function_definition() {
            let syms = extract(
                r#"
func hello(): Int64 {
    return 0
}
"#,
            );
            assert_eq!(syms.len(), 1);
            assert_eq!(syms[0].kind, CangjieSymbolKind::Function);
            assert_eq!(syms[0].name, "hello");
            assert!(syms[0].start_line >= 1);
        }

        #[test]
        fn class_definition() {
            let syms = extract(
                r#"
open class Foo {
    var x: Int64
    public init(x: Int64) {
        this.x = x
    }
}
"#,
            );
            let classes: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Class)
                .collect();
            assert_eq!(classes.len(), 1);
            assert_eq!(classes[0].name, "Foo");
        }

        #[test]
        fn struct_definition() {
            let syms = extract(
                r#"
struct Point {
    var x: Float64
    var y: Float64
}
"#,
            );
            let structs: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Struct)
                .collect();
            assert_eq!(structs.len(), 1);
            assert_eq!(structs[0].name, "Point");
        }

        #[test]
        fn enum_definition() {
            let syms = extract(
                r#"
enum Color {
    | Red, Green, Blue
}
"#,
            );
            let enums: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Enum)
                .collect();
            assert_eq!(enums.len(), 1);
            assert_eq!(enums[0].name, "Color");
        }

        #[test]
        fn interface_definition() {
            let syms = extract(
                r#"
interface Drawable {
    func draw(): Unit
}
"#,
            );
            let interfaces: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Interface)
                .collect();
            assert_eq!(interfaces.len(), 1);
            assert_eq!(interfaces[0].name, "Drawable");
        }

        #[test]
        fn type_alias() {
            let syms = extract(
                r#"
type MyInt = Int64
"#,
            );
            let aliases: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::TypeAlias)
                .collect();
            assert_eq!(aliases.len(), 1);
            assert_eq!(aliases[0].name, "MyInt");
        }

        #[test]
        fn macro_not_supported_by_grammar() {
            // The tree-sitter-cangjie grammar does not parse `macro name(...) { ... }`
            // as a macroDefinition — it produces an ERROR node.  This is a known
            // upstream limitation (the grammar only supports `macro package` declarations).
            // When the grammar is fixed upstream, re-run this test with the correct syntax.
            let source = "macro square(x: Int64): Int64 { return x * x }";
            // Expect either parse failure or no macro symbols from the query.
            let result = extract_cangjie_symbols(source);
            match result {
                Ok(syms) => {
                    let macros: Vec<_> = syms
                        .iter()
                        .filter(|s| s.kind == CangjieSymbolKind::Macro)
                        .collect();
                    // Currently 0 — update when grammar supports this syntax.
                    assert_eq!(
                        macros.len(),
                        0,
                        "grammar now supports macro definition syntax — update test"
                    );
                }
                Err(_) => {
                    // Parse may also fail if ERROR nodes are present.
                }
            }
        }

        #[test]
        fn multiple_definitions() {
            let syms = extract(
                r#"
func one(): Int64 { return 1 }
class A {}
struct B {}
func two(): Int64 { return 2 }
"#,
            );
            let funcs: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Function)
                .collect();
            let classes: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Class)
                .collect();
            let structs: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Struct)
                .collect();
            assert_eq!(funcs.len(), 2);
            assert_eq!(classes.len(), 1);
            assert_eq!(structs.len(), 1);
            assert_eq!(syms.len(), 4);
        }

        #[test]
        fn fixture_cjpm_basic_main() {
            use std::path::PathBuf;
            let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            path.pop();
            path.pop();
            path.push("fixtures");
            path.push("cangjie");
            path.push("cjpm-basic");
            path.push("src");
            path.push("main.cj");
            let source = std::fs::read_to_string(&path).expect("read fixture");
            let syms = extract_cangjie_symbols(&source).expect("parse fixture");
            assert!(!syms.is_empty(), "expected at least one symbol (main)");
            let main = syms.iter().find(|s| s.name == "main");
            assert!(main.is_some(), "expected main function");
            assert_eq!(main.unwrap().kind, CangjieSymbolKind::Function);
        }

        #[test]
        fn class_init_extraction() {
            let syms = extract(
                r#"
open class Foo {
    var x: Int64
    public init(x: Int64) {
        this.x = x
    }
}
"#,
            );
            let inits: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Init)
                .collect();
            assert_eq!(inits.len(), 1, "expected exactly one init symbol");
            assert_eq!(inits[0].name, "Foo.init");
            assert_eq!(inits[0].owner_name.as_ref().unwrap(), "Foo");
            // class + init = 2 symbols
            let classes: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Class)
                .collect();
            assert_eq!(classes.len(), 1);
            assert_eq!(syms.len(), 2);
        }

        #[test]
        fn struct_init_extraction() {
            let syms = extract(
                r#"
struct Point {
    var x: Float64
    var y: Float64
    public init(x: Float64, y: Float64) {
        this.x = x
        this.y = y
    }
}
"#,
            );
            let inits: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Init)
                .collect();
            assert_eq!(inits.len(), 1, "expected exactly one init symbol");
            assert_eq!(inits[0].name, "Point.init");
            assert_eq!(inits[0].owner_name.as_ref().unwrap(), "Point");
        }

        #[test]
        fn multiple_inits_in_same_class() {
            let syms = extract(
                r#"
open class Config {
    var name: String
    var value: Int64
    public init(name: String) {
        this.name = name
        this.value = 0
    }
    public init(name: String, value: Int64) {
        this.name = name
        this.value = value
    }
}
"#,
            );
            let inits: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Init)
                .collect();
            // Cangjie 可能不支持多个 init（重载），但 tree-sitter 会解析所有 init 节点
            // 验证所有 init 都有正确的 owner_name
            for init in &inits {
                assert_eq!(init.owner_name.as_ref().unwrap(), "Config");
                assert!(init.name.starts_with("Config.init"));
            }
        }

        #[test]
        fn member_with_missing_owner_visibility_is_unknown() {
            use crate::extractors::symbol::{
                apply_effective_visibility, CangjieSymbolKind, CangjieVisibility, VisibilitySource,
            };

            let mut symbols = vec![CangjieSymbol {
                kind: CangjieSymbolKind::Function,
                name: "Missing.member".to_string(),
                start_line: 1,
                end_line: 1,
                owner_name: Some("Missing".to_string()),
                arity: Some(0),
                declared_visibility: CangjieVisibility::Public,
                declared_visibility_source: VisibilitySource::Explicit,
                effective_visibility: CangjieVisibility::Public,
                visibility_source: VisibilitySource::Explicit,
            }];
            apply_effective_visibility(&mut symbols);
            assert_eq!(symbols[0].effective_visibility, CangjieVisibility::Unknown);
            assert_eq!(symbols[0].visibility_source, VisibilitySource::Unknown);
        }

        #[test]
        fn class_without_init() {
            let syms = extract(
                r#"
open class Empty {
    var x: Int64
}
"#,
            );
            let inits: Vec<_> = syms
                .iter()
                .filter(|s| s.kind == CangjieSymbolKind::Init)
                .collect();
            assert_eq!(inits.len(), 0, "no init in class without init");
        }
    }
}
