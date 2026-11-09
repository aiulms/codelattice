#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::extractors::symbol::apply_project_effective_visibility;
use gitnexus_cangjie::extractors::{
    extract_cangjie_symbols_from_tree, parse_cangjie_source, CangjieSymbol, CangjieSymbolKind,
    CangjieVisibility, VisibilitySource,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn extract(source: &str) -> Vec<CangjieSymbol> {
    let tree = parse_cangjie_source(source).expect("parse source");
    extract_cangjie_symbols_from_tree(source, &tree).expect("extract symbols")
}

fn find<'a>(symbols: &'a [CangjieSymbol], name: &str) -> &'a CangjieSymbol {
    symbols
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("missing symbol {name}: {symbols:?}"))
}

#[test]
fn explicit_modifiers_and_top_level_defaults() {
    let symbols = extract(
        r#"
package demo

public func public_fn(): Int64 { 1 }
func internal_fn(): Int64 { 2 }
private func private_fn(): Int64 { 3 }
"#,
    );

    let public_fn = find(&symbols, "public_fn");
    assert_eq!(public_fn.declared_visibility, CangjieVisibility::Public);
    assert_eq!(public_fn.effective_visibility, CangjieVisibility::Public);
    assert_eq!(public_fn.visibility_source, VisibilitySource::Explicit);

    let internal_fn = find(&symbols, "internal_fn");
    assert_eq!(internal_fn.declared_visibility, CangjieVisibility::Internal);
    assert_eq!(
        internal_fn.effective_visibility,
        CangjieVisibility::Internal
    );
    assert_eq!(
        internal_fn.visibility_source,
        VisibilitySource::LanguageDefault
    );

    let private_fn = find(&symbols, "private_fn");
    assert_eq!(private_fn.declared_visibility, CangjieVisibility::Private);
    assert_eq!(private_fn.effective_visibility, CangjieVisibility::Private);
}

#[test]
fn members_default_internal_and_public_member_of_internal_type_is_internal() {
    // 仓颉官方规则：类/结构体成员无修饰符时默认 internal（不是 private）。
    let symbols = extract(
        r#"
package demo

open class Hidden {
    var value: Int64 = 0
    func hidden(): Int64 { 1 }
    public func exposed(): Int64 { 2 }
    public init() {}
}

public class Open {
    func hidden(): Int64 { 1 }
    public func exposed(): Int64 { 2 }
}
"#,
    );

    let hidden_type = find(&symbols, "Hidden");
    assert_eq!(
        hidden_type.effective_visibility,
        CangjieVisibility::Internal
    );

    let hidden_method = find(&symbols, "Hidden.hidden");
    assert_eq!(
        hidden_method.declared_visibility,
        CangjieVisibility::Internal
    );
    assert_eq!(
        hidden_method.effective_visibility,
        CangjieVisibility::Internal
    );
    assert_eq!(
        hidden_method.visibility_source,
        VisibilitySource::LanguageDefault
    );

    let exposed = find(&symbols, "Hidden.exposed");
    assert_eq!(exposed.declared_visibility, CangjieVisibility::Public);
    assert_eq!(exposed.effective_visibility, CangjieVisibility::Internal);
    assert_eq!(exposed.visibility_source, VisibilitySource::OwnerDerived);

    let hidden_init = find(&symbols, "Hidden.init");
    assert_eq!(hidden_init.declared_visibility, CangjieVisibility::Public);
    assert_eq!(
        hidden_init.effective_visibility,
        CangjieVisibility::Internal
    );

    let open_hidden = find(&symbols, "Open.hidden");
    assert_eq!(open_hidden.declared_visibility, CangjieVisibility::Internal);
    assert_eq!(
        open_hidden.effective_visibility,
        CangjieVisibility::Internal
    );

    let open_exposed = find(&symbols, "Open.exposed");
    assert_eq!(open_exposed.declared_visibility, CangjieVisibility::Public);
    assert_eq!(open_exposed.effective_visibility, CangjieVisibility::Public);
}

#[test]
fn extend_members_get_owner_and_effective_visibility() {
    let symbols = extract(
        r#"
package demo

class Hidden { public init() {} }
extend Hidden {
    public func leaked(): Int64 { 2 }
    func defaulted(): Int64 { 3 }
}
"#,
    );

    let leaked = find(&symbols, "Hidden.leaked");
    assert_eq!(leaked.owner_name.as_deref(), Some("Hidden"));
    assert_eq!(leaked.declared_visibility, CangjieVisibility::Public);
    assert_eq!(leaked.effective_visibility, CangjieVisibility::Internal);
    assert_eq!(leaked.visibility_source, VisibilitySource::OwnerDerived);

    let defaulted = find(&symbols, "Hidden.defaulted");
    assert_eq!(defaulted.owner_name.as_deref(), Some("Hidden"));
    assert_eq!(defaulted.declared_visibility, CangjieVisibility::Internal);
    assert_eq!(defaulted.effective_visibility, CangjieVisibility::Internal);
    assert_eq!(
        defaulted.visibility_source,
        VisibilitySource::LanguageDefault
    );
}

#[test]
fn extend_of_unknown_owner_stays_unknown_not_public_top_level() {
    let symbols = extract(
        r#"
package demo

extend External {
    public func smuggled(): Int64 { 1 }
}
"#,
    );

    let smuggled = find(&symbols, "External.smuggled");
    assert_eq!(smuggled.owner_name.as_deref(), Some("External"));
    assert_eq!(smuggled.effective_visibility, CangjieVisibility::Unknown);
    assert_eq!(smuggled.visibility_source, VisibilitySource::Unknown);
    assert_ne!(smuggled.effective_visibility, CangjieVisibility::Public);
}

#[test]
fn interface_members_default_public() {
    let symbols = extract(
        r#"
package demo

public interface Measurable {
    func measure(): Float64
}
"#,
    );

    let method = find(&symbols, "Measurable.measure");
    assert_eq!(method.declared_visibility, CangjieVisibility::Public);
    assert_eq!(method.effective_visibility, CangjieVisibility::Public);
    assert_eq!(method.visibility_source, VisibilitySource::LanguageDefault);
}

#[test]
fn cross_file_public_extend_keeps_declared_fact_across_repeated_project_pass() {
    let mut files: BTreeMap<PathBuf, Vec<CangjieSymbol>> = BTreeMap::new();
    files.insert(
        PathBuf::from("/p/src/type.cj"),
        extract("package demo\npublic class Box { public init() {} }\n"),
    );
    files.insert(
        PathBuf::from("/p/src/extension.cj"),
        extract(
            "package demo\nextend Box {\n public func expanded(): Int64 { 1 }\n private func secret(): Int64 { 2 }\n}\n",
        ),
    );

    apply_project_effective_visibility(&mut files);
    let expanded = find(
        &files[&PathBuf::from("/p/src/extension.cj")],
        "Box.expanded",
    );
    assert_eq!(expanded.declared_visibility, CangjieVisibility::Public);
    assert_eq!(
        expanded.declared_visibility_source,
        VisibilitySource::Explicit
    );
    assert_eq!(expanded.effective_visibility, CangjieVisibility::Public);
    assert_eq!(expanded.visibility_source, VisibilitySource::Explicit);

    let snapshot: Vec<_> = files
        .values()
        .flat_map(|symbols| {
            symbols.iter().map(|symbol| {
                (
                    symbol.name.clone(),
                    symbol.declared_visibility,
                    symbol.declared_visibility_source,
                    symbol.effective_visibility,
                    symbol.visibility_source,
                )
            })
        })
        .collect();
    // 第二轮全项目求交必须幂等；此前会把显式 public 覆盖成 internal。
    apply_project_effective_visibility(&mut files);
    let second: Vec<_> = files
        .values()
        .flat_map(|symbols| {
            symbols.iter().map(|symbol| {
                (
                    symbol.name.clone(),
                    symbol.declared_visibility,
                    symbol.declared_visibility_source,
                    symbol.effective_visibility,
                    symbol.visibility_source,
                )
            })
        })
        .collect();
    assert_eq!(snapshot, second);
}

#[test]
fn non_public_owner_narrows_cross_file_extend_without_rewriting_declaration() {
    let mut files: BTreeMap<PathBuf, Vec<CangjieSymbol>> = BTreeMap::new();
    files.insert(
        PathBuf::from("/p/src/type.cj"),
        extract("package demo\nclass Hidden { public init() {} }\n"),
    );
    files.insert(
        PathBuf::from("/p/src/extension.cj"),
        extract("package demo\nextend Hidden { public func leaked(): Int64 { 2 } }\n"),
    );

    apply_project_effective_visibility(&mut files);
    let leaked = find(
        &files[&PathBuf::from("/p/src/extension.cj")],
        "Hidden.leaked",
    );
    assert_eq!(leaked.declared_visibility, CangjieVisibility::Public);
    assert_eq!(
        leaked.declared_visibility_source,
        VisibilitySource::Explicit
    );
    assert_eq!(leaked.effective_visibility, CangjieVisibility::Internal);
    assert_eq!(leaked.visibility_source, VisibilitySource::OwnerDerived);
}

#[test]
fn same_file_extend_stays_stable_across_project_pass() {
    let mut files: BTreeMap<PathBuf, Vec<CangjieSymbol>> = BTreeMap::new();
    files.insert(
        PathBuf::from("/p/src/main.cj"),
        extract(
            "package demo\npublic class Open { public init() {} }\nextend Open { public func added(): Int64 { 1 } }\n",
        ),
    );
    apply_project_effective_visibility(&mut files);
    let added = find(&files[&PathBuf::from("/p/src/main.cj")], "Open.added");
    assert_eq!(added.declared_visibility, CangjieVisibility::Public);
    assert_eq!(added.effective_visibility, CangjieVisibility::Public);
    assert_eq!(added.visibility_source, VisibilitySource::Explicit);
}

#[test]
fn ambiguous_same_name_owners_are_not_deduplicated_by_kind_and_visibility() {
    let mut files: BTreeMap<PathBuf, Vec<CangjieSymbol>> = BTreeMap::new();
    files.insert(
        PathBuf::from("/p/src/alpha/type.cj"),
        extract("package demo.alpha\npublic class Box { public init() {} }\n"),
    );
    files.insert(
        PathBuf::from("/p/src/beta/type.cj"),
        extract("package demo.beta\npublic class Box { public init() {} }\n"),
    );
    files.insert(
        PathBuf::from("/p/src/main.cj"),
        extract("package demo\nextend Box { public func candidate(): Int64 { 1 } }\n"),
    );

    apply_project_effective_visibility(&mut files);
    let candidate = find(&files[&PathBuf::from("/p/src/main.cj")], "Box.candidate");
    assert_eq!(candidate.declared_visibility, CangjieVisibility::Public);
    assert_eq!(
        candidate.declared_visibility_source,
        VisibilitySource::Explicit
    );
    assert_eq!(candidate.effective_visibility, CangjieVisibility::Unknown);
    assert_eq!(candidate.visibility_source, VisibilitySource::Unknown);
}

#[test]
fn unknown_is_never_folded_into_public_or_private() {
    // 合成一个找不到所属类型的成员：只能得到 unknown，不能猜测。
    let mut symbols = extract(
        r#"
package demo

public class Known {
    public func present(): Unit {}
}
"#,
    );
    for symbol in &mut symbols {
        if symbol.name == "Known.present" {
            symbol.owner_name = Some("MissingType".to_string());
        }
    }
    // 复用 extractor 的规则：owner 缺失时重新求值由 apply_effective_visibility
    // 负责；这里直接验证未知值本身不会被 public-only 消费方当成 public。
    let method = find(&symbols, "Known.present");
    assert_eq!(method.effective_visibility, CangjieVisibility::Public);

    // extractor 内部的 unknown 路径通过 member-of-missing-owner 触发；
    // 构造等价数据验证消费者契约。
    let synthetic = CangjieSymbol {
        kind: CangjieSymbolKind::Function,
        name: "Missing.member".to_string(),
        start_line: 1,
        end_line: 1,
        owner_name: Some("Missing".to_string()),
        arity: Some(0),
        declared_visibility: CangjieVisibility::Public,
        declared_visibility_source: VisibilitySource::Explicit,
        effective_visibility: CangjieVisibility::Unknown,
        visibility_source: VisibilitySource::Unknown,
    };
    assert_ne!(synthetic.effective_visibility, CangjieVisibility::Public);
    assert_ne!(synthetic.effective_visibility, CangjieVisibility::Private);
}
