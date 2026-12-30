//! ArkTS component extraction.
//!
//! ArkTS uses decorators (`@Component`, `@ComponentV2`, `@Entry`, `@CustomDialog`,
//! `@Reusable`) on `struct` declarations to define UI components. Since
//! `tree-sitter-typescript` parses `struct` as ERROR nodes, we use a
//! comment/string-aware structural scanner to reliably extract components
//! (including `export struct` / `export default struct`), state properties,
//! `build()`, lifecycle hooks, `@Builder` / `@Styles`, and regular methods.

use std::collections::BTreeMap;

use crate::extractors::builder::{
    brace_delta_in_line, find_matching_brace_line, split_leading_decorator, strip_inline_comments,
    strip_line_comment,
};
use crate::extractors::state::{is_state_decorator, normalize_decorator_name, ArkTsStateProperty};
use crate::extractors::ui::extract_arkui_calls_from_slice;

/// A non-`build` method inside an ArkTS component struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArkTsComponentMethod {
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
    pub decorators: Vec<String>,
    pub is_builder: bool,
    pub is_styles: bool,
    pub is_lifecycle: bool,
    pub ui_calls: Vec<String>,
}

/// An ArkTS component extracted from a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArkTsComponent {
    /// Component name (the struct identifier).
    pub name: String,
    /// 1-based start line.
    pub start_line: usize,
    /// 1-based end line.
    pub end_line: usize,
    /// Decorators applied to the component (e.g., ["@Entry", "@Component"]).
    pub decorators: Vec<String>,
    /// Whether this is an entry component (has @Entry decorator).
    pub is_entry: bool,
    /// Whether this component struct is exported (`export struct` / `export default struct`).
    pub is_exported: bool,
    /// State-decorated properties declared on the struct.
    pub state_properties: Vec<ArkTsStateProperty>,
    /// Explicit or `new`-initialized field type hints on the struct (e.g., `registry -> ProxyRegistry`).
    pub field_types: BTreeMap<String, String>,
    /// The build method, if present.
    pub build_method: Option<BuildMethodInfo>,
    /// Component methods other than `build()` (lifecycle, `@Builder`, `@Styles`, helpers).
    pub methods: Vec<ArkTsComponentMethod>,
}

/// Information about the `build()` method in an ArkTS component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildMethodInfo {
    pub start_line: usize,
    pub end_line: usize,
    /// UI calls inside build() (e.g., ["Column", "Row", "Text"]).
    pub ui_calls: Vec<String>,
}

const LIFECYCLE_HOOKS: &[&str] = &[
    "aboutToAppear",
    "aboutToDisappear",
    "onPageShow",
    "onPageHide",
    "onBackPress",
    "onDidBuild",
    "aboutToReuse",
    "aboutToRecycle",
];

/// Extract ArkTS components from source code.
#[cfg(feature = "tree-sitter-arkts")]
pub fn extract_arkts_components(source: &str) -> Vec<ArkTsComponent> {
    extract_components_from_source(source)
}

/// Extract ArkTS components from an existing TypeScript parse tree (reuses the
/// structural scanner so root-based and source-based extraction always agree).
#[cfg(feature = "tree-sitter-arkts")]
pub fn extract_arkts_components_from_root(
    _root: &tree_sitter::Node,
    source: &str,
) -> Vec<ArkTsComponent> {
    extract_components_from_source(source)
}

/// 无 `tree-sitter-arkts` 依赖也可直接运行的结构扫描入口，便于跨平台测试与复用。
pub fn extract_components_from_source(source: &str) -> Vec<ArkTsComponent> {
    let lines: Vec<&str> = source.lines().collect();
    let mut components = Vec::new();
    let mut depth: i32 = 0;
    let mut in_block_comment = false;
    let mut pending_decorators: Vec<(String, usize)> = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = strip_line_comment(raw_line).trim();

        if depth == 0 && !in_block_comment {
            if trimmed.is_empty() {
                i += 1;
                continue;
            }
            if trimmed.starts_with('@') {
                if let Some((dec, rest)) = split_leading_decorator(trimmed) {
                    pending_decorators.push((dec.to_string(), i + 1));
                    let rest_trim = rest.trim();
                    if rest_trim.is_empty() {
                        i += 1;
                        continue;
                    }
                    if let Some((name, is_exported)) = parse_struct_decl(rest_trim) {
                        let end_idx = find_matching_brace_line(&lines, i);
                        components.push(build_component(
                            &lines,
                            i,
                            end_idx,
                            name,
                            is_exported,
                            &pending_decorators,
                        ));
                        pending_decorators.clear();
                        i = end_idx + 1;
                        continue;
                    }
                }
            } else if let Some((name, is_exported)) = parse_struct_decl(trimmed) {
                let end_idx = find_matching_brace_line(&lines, i);
                components.push(build_component(
                    &lines,
                    i,
                    end_idx,
                    name,
                    is_exported,
                    &pending_decorators,
                ));
                pending_decorators.clear();
                i = end_idx + 1;
                continue;
            } else {
                pending_decorators.clear();
            }
        }

        let (opens, closes) = brace_delta_in_line(raw_line, &mut in_block_comment);
        depth = (depth + opens as i32 - closes as i32).max(0);
        i += 1;
    }

    components
}

fn parse_struct_decl(trimmed: &str) -> Option<(String, bool)> {
    let mut rest = trimmed;
    let mut is_exported = false;
    if let Some(after) = rest.strip_prefix("export ") {
        is_exported = true;
        rest = after.trim_start();
        if let Some(after_default) = rest.strip_prefix("default ") {
            rest = after_default.trim_start();
        }
    }
    let after_struct = rest.strip_prefix("struct ")?.trim_start();
    let name_len = after_struct
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name_len == 0 {
        return None;
    }
    Some((after_struct[..name_len].to_string(), is_exported))
}

fn build_component(
    lines: &[&str],
    struct_line_idx: usize,
    end_idx: usize,
    name: String,
    is_exported: bool,
    raw_decorators: &[(String, usize)],
) -> ArkTsComponent {
    let decorators: Vec<String> = raw_decorators.iter().map(|(d, _)| d.clone()).collect();
    let is_entry = decorators
        .iter()
        .any(|d| normalize_decorator_name(d) == "@Entry");
    let start_line = raw_decorators
        .first()
        .map(|(_, l)| *l)
        .unwrap_or(struct_line_idx + 1);
    let end_line = end_idx + 1;

    let mut state_properties = Vec::new();
    let mut field_types: BTreeMap<String, String> = BTreeMap::new();
    let mut build_method = None;
    let mut methods = Vec::new();

    // 在 struct 体内（相对 depth == 1）扫描状态属性、build()、生命周期与 @Builder/@Styles 方法。
    let mut body_depth: i32 = 1;
    let mut in_block_comment = false;
    let mut member_decorators: Vec<String> = Vec::new();
    let mut idx = struct_line_idx + 1;

    while idx < end_idx {
        let raw_line = lines[idx];
        let stripped = strip_inline_comments(raw_line);
        let trimmed = stripped.trim();

        if body_depth == 1 && !in_block_comment {
            if trimmed.is_empty() {
                idx += 1;
                continue;
            }
            if trimmed.starts_with('@') {
                if let Some((dec, rest)) = split_leading_decorator(trimmed) {
                    member_decorators.push(dec.to_string());
                    let rest_trim = rest.trim();
                    if rest_trim.is_empty() {
                        idx += 1;
                        continue;
                    }
                    if let Some(prop) =
                        try_parse_state_property(rest_trim, idx + 1, &member_decorators)
                    {
                        if let Some((fname, ftype)) = try_parse_struct_field_type(rest_trim) {
                            field_types.insert(fname, ftype);
                        }
                        state_properties.push(prop);
                        member_decorators.clear();
                        idx += 1;
                        continue;
                    }
                    if let Some(method_name) = parse_method_name(rest_trim) {
                        let m_end = find_matching_brace_line(lines, idx);
                        record_component_method(
                            lines,
                            idx,
                            m_end,
                            method_name,
                            &member_decorators,
                            &mut build_method,
                            &mut methods,
                        );
                        member_decorators.clear();
                        idx = m_end + 1;
                        continue;
                    }
                }
            } else if let Some(prop) =
                try_parse_state_property(trimmed, idx + 1, &member_decorators)
            {
                if let Some((fname, ftype)) = try_parse_struct_field_type(trimmed) {
                    field_types.insert(fname, ftype);
                }
                state_properties.push(prop);
                member_decorators.clear();
            } else if let Some(method_name) = parse_method_name(trimmed) {
                let m_end = find_matching_brace_line(lines, idx);
                record_component_method(
                    lines,
                    idx,
                    m_end,
                    method_name,
                    &member_decorators,
                    &mut build_method,
                    &mut methods,
                );
                member_decorators.clear();
                idx = m_end + 1;
                continue;
            } else {
                // 普通未加状态装饰器的 struct 成员字段（如 `private registry: ProxyRegistry = new ProxyRegistry();`），
                // 由于 tree-sitter-typescript 会将 struct 视为 ERROR，需在此处单独提取接收者类型提示。
                if let Some((fname, ftype)) = try_parse_struct_field_type(trimmed) {
                    field_types.insert(fname, ftype);
                }
                member_decorators.clear();
            }
        }

        let (opens, closes) = brace_delta_in_line(raw_line, &mut in_block_comment);
        body_depth = (body_depth + opens as i32 - closes as i32).max(0);
        idx += 1;
    }

    ArkTsComponent {
        name,
        start_line,
        end_line,
        decorators,
        is_entry,
        is_exported,
        state_properties,
        field_types,
        build_method,
        methods,
    }
}

fn record_component_method(
    lines: &[&str],
    start_idx: usize,
    end_idx: usize,
    method_name: String,
    member_decorators: &[String],
    build_method: &mut Option<BuildMethodInfo>,
    methods: &mut Vec<ArkTsComponentMethod>,
) {
    let is_builder = member_decorators
        .iter()
        .any(|d| normalize_decorator_name(d) == "@Builder");
    let is_styles = member_decorators
        .iter()
        .any(|d| normalize_decorator_name(d) == "@Styles");
    let is_lifecycle = LIFECYCLE_HOOKS.contains(&method_name.as_str());
    let body_slice = lines[start_idx..=end_idx].join("\n");

    if method_name == "build" {
        let ui_calls = extract_arkui_calls_from_slice(&body_slice);
        *build_method = Some(BuildMethodInfo {
            start_line: start_idx + 1,
            end_line: end_idx + 1,
            ui_calls,
        });
    } else {
        let ui_calls = if is_builder {
            extract_arkui_calls_from_slice(&body_slice)
        } else {
            vec![]
        };
        methods.push(ArkTsComponentMethod {
            name: method_name,
            start_line: start_idx + 1,
            end_line: end_idx + 1,
            decorators: member_decorators.to_vec(),
            is_builder,
            is_styles,
            is_lifecycle,
            ui_calls,
        });
    }
}

fn try_parse_state_property(
    trimmed: &str,
    line: usize,
    decorators: &[String],
) -> Option<ArkTsStateProperty> {
    let state_dec = decorators.iter().find(|d| is_state_decorator(d))?;
    let mut rest = trimmed;
    for kw in ["private ", "public ", "protected ", "readonly "] {
        if let Some(after) = rest.strip_prefix(kw) {
            rest = after.trim_start();
        }
    }
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name_len == 0 {
        return None;
    }
    let prop_name = rest[..name_len].to_string();
    let after_name = rest[name_len..].trim_start();
    // 排除方法签名（如 `@Builder foo() {`）。
    if after_name.starts_with('(') {
        return None;
    }
    let after_opt = after_name
        .strip_prefix('?')
        .or_else(|| after_name.strip_prefix('!'))
        .unwrap_or(after_name)
        .trim_start();
    let type_name = after_opt.strip_prefix(':').map(|t| {
        t.split('=')
            .next()
            .unwrap_or(t)
            .split(';')
            .next()
            .unwrap_or(t)
            .trim()
            .to_string()
    });
    Some(ArkTsStateProperty {
        name: prop_name,
        decorator: state_dec.clone(),
        line,
        type_name: type_name.filter(|s| !s.is_empty()),
    })
}

fn is_ignored_arkts_field_type(ty: &str) -> bool {
    matches!(
        ty,
        "string"
            | "number"
            | "boolean"
            | "any"
            | "unknown"
            | "void"
            | "never"
            | "object"
            | "null"
            | "undefined"
            | "symbol"
            | "bigint"
            | "Array"
            | "Map"
            | "Set"
            | "Record"
            | "Promise"
            | "ResourceStr"
    )
}

fn normalize_simple_arkts_type(raw: &str) -> Option<String> {
    // 剔除 `| null`、`undefined |` 等可空联合分支；若剩余多个非空分支则保守放弃推断。
    let mut candidate: Option<&str> = None;
    for part in raw.split('|') {
        let p = part.trim();
        if p.is_empty() || p == "null" || p == "undefined" {
            continue;
        }
        if candidate.is_some() {
            return None;
        }
        candidate = Some(p);
    }
    let ty = candidate?.split('<').next()?.trim();
    if ty.ends_with("[]") {
        return None;
    }
    let ident_len = ty
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if ident_len == 0 || ident_len != ty.len() {
        return None;
    }
    let first = ty.as_bytes()[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    if is_ignored_arkts_field_type(ty) {
        return None;
    }
    Some(ty.to_string())
}

fn try_parse_struct_field_type(trimmed: &str) -> Option<(String, String)> {
    let mut rest = trimmed;
    loop {
        let mut stripped = false;
        for kw in ["private ", "public ", "protected ", "readonly ", "static "] {
            if let Some(after) = rest.strip_prefix(kw) {
                rest = after.trim_start();
                stripped = true;
            }
        }
        if !stripped {
            break;
        }
    }
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name_len == 0 {
        return None;
    }
    let prop_name = &rest[..name_len];
    if matches!(
        prop_name,
        "if" | "for"
            | "while"
            | "switch"
            | "catch"
            | "return"
            | "struct"
            | "class"
            | "const"
            | "let"
            | "var"
            | "function"
            | "import"
            | "export"
    ) {
        return None;
    }
    let after_name = rest[name_len..].trim_start();
    // 排除方法签名。
    if after_name.starts_with('(') {
        return None;
    }
    let after_opt = after_name
        .strip_prefix('?')
        .or_else(|| after_name.strip_prefix('!'))
        .unwrap_or(after_name)
        .trim_start();

    // 1) 优先取显式类型注解 `: TypeName`
    if let Some(after_colon) = after_opt.strip_prefix(':') {
        let before_eq = after_colon
            .split('=')
            .next()
            .unwrap_or(after_colon)
            .split(';')
            .next()
            .unwrap_or(after_colon)
            .trim();
        let ty = normalize_simple_arkts_type(before_eq)?;
        return Some((prop_name.to_string(), ty));
    }

    // 2) 无类型注解时，尝试 `= new TypeName(...)`
    if let Some(after_eq) = after_opt.strip_prefix('=') {
        let rhs = after_eq.trim_start();
        if let Some(after_new) = rhs.strip_prefix("new ") {
            let after_new = after_new.trim_start();
            let raw_ty = after_new
                .split(['(', '<', ';'])
                .next()
                .unwrap_or(after_new)
                .trim();
            let ty = normalize_simple_arkts_type(raw_ty)?;
            return Some((prop_name.to_string(), ty));
        }
    }

    None
}

fn parse_method_name(trimmed: &str) -> Option<String> {
    let mut rest = trimmed;
    for kw in ["private ", "public ", "protected ", "async "] {
        if let Some(after) = rest.strip_prefix(kw) {
            rest = after.trim_start();
        }
    }
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name_len == 0 {
        return None;
    }
    let name = &rest[..name_len];
    if matches!(
        name,
        "if" | "for" | "while" | "switch" | "catch" | "return" | "struct" | "class"
    ) {
        return None;
    }
    let after_name = rest[name_len..].trim_start();
    if !after_name.starts_with('(') {
        return None;
    }
    // 必须含有方法体 `{`，防止将属性回调声明误判为方法。
    if !rest.contains('{') {
        return None;
    }
    Some(name.to_string())
}

#[cfg(all(test, feature = "tree-sitter-arkts"))]
mod tests {
    use super::*;

    const FIXTURE_ENTRY: &str = r#"@Entry
@ComponentV2
struct EntryPage {
  @Local vm: string = "";
  build() {
    Column() {
      Text("hello")
    }
  }
}
"#;

    const FIXTURE_COMPONENT: &str = r#"@Component
struct MyList {
  @State items: string[] = [];
  build() {
    List() {
      ForEach(this.items, (item: string) => {
        ListItem() {
          Text(item)
        }
      })
    }
  }
}
"#;

    const FIXTURE_PLAIN_TS: &str = r#"import { foo } from "bar";
export function hello(): void {
  foo();
}
"#;

    #[test]
    fn test_extract_entry_component() {
        let components = extract_arkts_components(FIXTURE_ENTRY);
        assert_eq!(components.len(), 1, "should find exactly 1 component");

        let c = &components[0];
        assert_eq!(c.name, "EntryPage");
        assert!(c.is_entry, "should detect @Entry");
        assert!(
            c.decorators.contains(&"@Entry".to_string()),
            "decorators should include @Entry: {:?}",
            c.decorators
        );
        assert!(
            c.decorators.contains(&"@ComponentV2".to_string()),
            "decorators should include @ComponentV2: {:?}",
            c.decorators
        );
        assert!(c.start_line > 0);
        assert!(c.end_line >= c.start_line);
        assert_eq!(c.state_properties.len(), 1);
        assert_eq!(c.state_properties[0].name, "vm");
        assert_eq!(
            c.build_method.as_ref().unwrap().ui_calls,
            vec!["Column", "Text"]
        );
    }

    #[test]
    fn test_extract_non_entry_component() {
        let components = extract_arkts_components(FIXTURE_COMPONENT);
        assert_eq!(components.len(), 1);

        let c = &components[0];
        assert_eq!(c.name, "MyList");
        assert!(!c.is_entry, "should not be entry");
        assert!(
            c.decorators.contains(&"@Component".to_string()),
            "decorators should include @Component: {:?}",
            c.decorators
        );
    }

    #[test]
    fn test_no_component_in_plain_ts() {
        let components = extract_arkts_components(FIXTURE_PLAIN_TS);
        assert!(
            components.is_empty(),
            "plain TS should have 0 components, got {:?}",
            components.len()
        );
    }

    #[test]
    fn test_empty_source() {
        let components = extract_arkts_components("");
        assert!(components.is_empty());
    }

    #[test]
    fn root_based_component_extraction_matches_source_extraction() {
        let mut parser = gitnexus_typescript::extractors::try_init_ts_parser(
            gitnexus_typescript::extractors::TsLanguage::TypeScript,
        )
        .expect("parser should initialize");
        let tree = parser
            .parse(FIXTURE_ENTRY, None)
            .expect("fixture should parse");
        let root = tree.root_node();

        assert_eq!(
            extract_arkts_components_from_root(&root, FIXTURE_ENTRY),
            extract_arkts_components(FIXTURE_ENTRY)
        );
    }

    #[test]
    fn test_multiple_components() {
        let source = format!("{FIXTURE_ENTRY}\n{FIXTURE_COMPONENT}");
        let components = extract_arkts_components(&source);
        assert_eq!(
            components.len(),
            2,
            "multi-component source should yield 2 components, got {}",
            components.len()
        );
    }
}
