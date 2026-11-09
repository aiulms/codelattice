//! 提取契约：class / category / protocol / method / property / C 函数，
//! selector 重建、声明-定义配对、同名不同 owner、稳定 ID、可见性。
#![cfg(feature = "tree-sitter-objc")]

mod common;

use common::*;
use gitnexus_objc::ObjcNodeKind;
use gitnexus_objc::{ObjcDeclarationKind, ObjcSymbolKind, ObjcVisibility, ObjcVisibilitySource};

#[test]
fn extracts_class_protocol_category_and_properties() {
    let analysis = analyze("selectors");

    // 类：@interface（声明）+ @implementation（定义），跨文件
    let classes = find(
        &analysis,
        Some("Selectors"),
        ObjcSymbolKind::Class,
        "Selectors",
    );
    assert_eq!(classes.len(), 2, "类应在 .h/.m 各一个节点");
    let declarations = with_declaration_kind(&classes, ObjcDeclarationKind::Declaration);
    let definitions = with_declaration_kind(&classes, ObjcDeclarationKind::Definition);
    assert_eq!(declarations.len(), 1);
    assert_eq!(definitions.len(), 1);
    assert_eq!(declarations[0].file, "Selectors.h");
    assert_eq!(definitions[0].file, "Selectors.m");
    assert_eq!(declarations[0].superclass.as_deref(), Some("NSObject"));

    // 只有 @implementation 的类
    let other = find(&analysis, Some("Other"), ObjcSymbolKind::Class, "Other");
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].declaration_kind, ObjcDeclarationKind::Definition);

    // protocol（含顶层 C 风格协议方法）
    let protocols = find(
        &analysis,
        Some("Runnable"),
        ObjcSymbolKind::Protocol,
        "Runnable",
    );
    assert_eq!(protocols.len(), 1);
    assert_eq!(protocols[0].file, "Selectors.h");

    // category：@interface Foo (Cat) + @implementation Foo (Cat)
    let categories = find(
        &analysis,
        Some("Selectors"),
        ObjcSymbolKind::Category,
        "Extras",
    );
    assert_eq!(categories.len(), 2);
    assert!(categories
        .iter()
        .all(|category| category.category.as_deref() == Some("Extras")));
    assert!(categories
        .iter()
        .any(|category| category.node_label() == "Selectors(Extras)"));

    // property：默认 getter/setter
    let name_property = find(
        &analysis,
        Some("Selectors"),
        ObjcSymbolKind::Property,
        "name",
    );
    assert_eq!(name_property.len(), 1);
    assert_eq!(name_property[0].property_getter.as_deref(), Some("name"));
    assert_eq!(
        name_property[0].property_setter.as_deref(),
        Some("setName:")
    );
    assert_eq!(name_property[0].type_text.as_deref(), Some("NSString"));

    // property：custom getter=/setter= 优先
    let enabled = find(
        &analysis,
        Some("Selectors"),
        ObjcSymbolKind::Property,
        "enabled",
    );
    assert_eq!(enabled.len(), 1);
    assert_eq!(enabled[0].property_getter.as_deref(), Some("isEnabled"));
    assert_eq!(enabled[0].property_setter.as_deref(), Some("setEnabled:"));
    assert_eq!(enabled[0].type_text.as_deref(), Some("BOOL"));
}

#[test]
fn reconstructs_selector_variants() {
    let analysis = analyze("selectors");

    // 多段 selector：冒号必须保留，selectorParts 逐段保存
    for file in ["Selectors.h", "Selectors.m"] {
        let matches = find_method(&analysis, "Selectors", "setValue:forKey:", false)
            .into_iter()
            .filter(|symbol| symbol.file == file)
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1, "{file} 应有 setValue:forKey:");
        let method = matches[0];
        assert_eq!(method.selector_parts, vec!["setValue", "forKey"]);
        assert_eq!(method.parameter_count, 2);
        assert!(!method.is_class_method);
    }

    // 无参 selector = 方法名（不带冒号）
    let do_it = find_method(&analysis, "Selectors", "doIt", false);
    assert!(!do_it.is_empty());
    assert!(do_it
        .iter()
        .all(|method| method.selector_parts == vec!["doIt"] && method.parameter_count == 0));

    // `+` 类方法
    let class_methods = find_method(&analysis, "Selectors", "make", true);
    assert_eq!(class_methods.len(), 2, "声明 + 定义");
    assert!(class_methods.iter().all(|method| method.is_class_method));

    // `-` 实例方法（protocol 中）
    let protocol_run = find_method(&analysis, "Runnable", "run", false);
    assert_eq!(protocol_run.len(), 1);
    assert!(!protocol_run[0].is_class_method);
    // 同名的 protocol 类方法 `+ (instancetype)make` 与类方法分开记录
    let protocol_make = find_method(&analysis, "Runnable", "make", true);
    assert_eq!(protocol_make.len(), 1);
}

#[test]
fn pairs_declaration_with_definition() {
    let analysis = analyze("selectors");

    let pairs = find_method(&analysis, "Selectors", "setValue:forKey:", false);
    assert_eq!(pairs.len(), 2);
    let declaration = pairs
        .iter()
        .find(|symbol| symbol.declaration_kind == ObjcDeclarationKind::Declaration)
        .expect("声明确实存在");
    let definition = pairs
        .iter()
        .find(|symbol| symbol.declaration_kind == ObjcDeclarationKind::Definition)
        .expect("定义确实存在");

    assert_eq!(
        declaration.paired_symbol_id.as_deref(),
        Some(definition.id.as_str()),
        "声明应指向定义"
    );
    assert_eq!(
        definition.paired_symbol_id.as_deref(),
        Some(declaration.id.as_str()),
        "定义应指向声明"
    );
    assert!(!declaration.ambiguous && !definition.ambiguous);

    // 位置：Selectors.m 中 doIt 定义在第 4..6 行
    let do_it_definition = find_method(&analysis, "Selectors", "doIt", false)
        .into_iter()
        .find(|symbol| symbol.file == "Selectors.m")
        .expect("doIt 定义");
    assert_eq!(do_it_definition.line_start, 4);
    assert_eq!(do_it_definition.line_end, 6);
    assert_eq!(do_it_definition.column, 1);
}

#[test]
fn duplicate_selector_declarations_are_ambiguous_not_merged() {
    let analysis = analyze("selectors");

    let runs = find_method(&analysis, "Selectors", "run", false);
    // 头部重复声明两次 + 一次实现：不合并，三个独立符号
    assert_eq!(runs.len(), 3, "重复声明不得合并");
    assert!(
        runs.iter().all(|symbol| symbol.ambiguous),
        "重复声明与同 selector 定义都应标记 ambiguous"
    );
    assert!(runs.iter().all(|symbol| symbol.paired_symbol_id.is_none()));

    let ids: std::collections::BTreeSet<&str> =
        runs.iter().map(|symbol| symbol.id.as_str()).collect();
    assert_eq!(ids.len(), 3, "每个符号都有独立稳定 ID");
}

#[test]
fn same_selector_different_owners_stay_distinct() {
    let analysis = analyze("selectors");

    let do_it = find_method(&analysis, "Selectors", "doIt", false);
    let other_do_it = find_method(&analysis, "Other", "doIt", false);
    assert_eq!(do_it.len(), 2, "Selectors 的声明 + 定义");
    assert_eq!(other_do_it.len(), 1, "Other 的同名方法独立存在");

    let all_ids: std::collections::BTreeSet<&str> = do_it
        .iter()
        .chain(other_do_it.iter())
        .map(|symbol| symbol.id.as_str())
        .collect();
    assert_eq!(all_ids.len(), 3, "同名不同 owner 绝不按名字合并");

    // 跨 owner 不配对
    assert!(other_do_it[0].paired_symbol_id.is_none());
    for symbol in &do_it {
        let paired = symbol.paired_symbol_id.as_deref().expect("同类内部配对");
        assert!(find_method(&analysis, "Selectors", "doIt", false)
            .iter()
            .any(|candidate| candidate.id == paired));
    }
}

#[test]
fn symbol_positions_and_ids_are_stable_across_runs() {
    let first = analyze("selectors");
    let second = analyze("selectors");

    let ids = |analysis: &gitnexus_objc::ObjcAnalysis| -> std::collections::BTreeSet<String> {
        let mut ids: Vec<String> = analysis.symbols().map(|symbol| symbol.id.clone()).collect();
        ids.sort();
        ids.into_iter().collect()
    };
    assert_eq!(ids(&first), ids(&second), "同一输入两次分析 ID 必须一致");

    // 每个符号 ID 唯一
    let all: Vec<&str> = first.symbols().map(|symbol| symbol.id.as_str()).collect();
    let unique: std::collections::BTreeSet<&str> = all.iter().copied().collect();
    assert_eq!(all.len(), unique.len(), "符号 ID 必须唯一");
}

#[test]
fn visibility_is_unknown_and_header_evidence_is_separate() {
    let analysis = analyze("selectors");

    for symbol in analysis.symbols() {
        assert_eq!(symbol.visibility, ObjcVisibility::Unknown);
        assert_eq!(symbol.visibility_source, ObjcVisibilitySource::Unknown);
    }

    // 头文件声明的符号带 apiSurfaceEvidence，但不改变 visibility
    let header_class = find(
        &analysis,
        Some("Selectors"),
        ObjcSymbolKind::Class,
        "Selectors",
    )
    .into_iter()
    .find(|symbol| symbol.file == "Selectors.h")
    .expect("头文件类声明");
    assert_eq!(
        header_class
            .api_surface_evidence
            .map(|evidence| evidence.as_str()),
        Some("declared-in-project-header")
    );
    assert_eq!(header_class.visibility, ObjcVisibility::Unknown);

    // 只在 .m 里定义、头文件没有声明的符号没有该证据
    let other = find(&analysis, Some("Other"), ObjcSymbolKind::Class, "Other");
    assert!(other[0].api_surface_evidence.is_none());

    // headerDeclaredSymbols 是独立证据列表
    assert!(!analysis.header_declared_symbols().is_empty());
    assert!(analysis
        .header_declared_symbols()
        .contains(&header_class.id));
}

#[test]
fn extracts_c_function_definition_and_declaration() {
    let analysis = analyze("headers");

    let declarations = find(&analysis, None, ObjcSymbolKind::Function, "app_helper");
    assert_eq!(declarations.len(), 2, "头文件声明 + 源文件定义");
    let header = declarations
        .iter()
        .find(|symbol| symbol.file == "App.h")
        .expect("头文件中的函数声明");
    let source = declarations
        .iter()
        .find(|symbol| symbol.file == "App.m")
        .expect("源文件中的函数定义");
    assert_eq!(header.declaration_kind, ObjcDeclarationKind::Declaration);
    assert_eq!(source.declaration_kind, ObjcDeclarationKind::Definition);
    assert_eq!(source.parameter_count, 1);
    assert_eq!(source.return_type.as_deref(), Some("int"));
    // 头文件声明的 C 函数同样带 apiSurfaceEvidence（可见性仍为 unknown）
    assert!(header.api_surface_evidence.is_some());
    assert_eq!(header.visibility, ObjcVisibility::Unknown);
}

// ---------------------------------------------------------------------------
// Review5 R3 — 符号身份唯一性
// ---------------------------------------------------------------------------

#[test]
fn same_line_plus_and_minus_methods_have_distinct_identities() {
    let analysis = analyze("same-line-methods");

    // 2 条声明 + 2 条定义，全部保留（不得因 ID 碰撞被覆盖）。
    let class_methods = find_method(&analysis, "Twin", "ping", true);
    let instance_methods = find_method(&analysis, "Twin", "ping", false);
    assert_eq!(class_methods.len(), 2, "+ping 声明+定义");
    assert_eq!(instance_methods.len(), 2, "-ping 声明+定义");

    // 全部 4 条方法符号 ID 两两不同（身份区分 +/-）。
    let mut ids: Vec<&str> = class_methods
        .iter()
        .chain(instance_methods.iter())
        .map(|symbol| symbol.id.as_str())
        .collect();
    let total = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), total, "同 owner 同名同行的方法 ID 必须唯一");

    // 声明/定义配对按 +/- 各自配对，不交叉。
    for (symbols, is_class) in [(class_methods, true), (instance_methods, false)] {
        let declaration = symbols
            .iter()
            .find(|symbol| symbol.declaration_kind == ObjcDeclarationKind::Declaration)
            .expect("声明存在");
        let definition = symbols
            .iter()
            .find(|symbol| symbol.declaration_kind == ObjcDeclarationKind::Definition)
            .expect("定义存在");
        assert_eq!(
            declaration.paired_symbol_id.as_deref(),
            Some(definition.id.as_str()),
            "{} 配对必须指向同类方法",
            if is_class { "+ping" } else { "-ping" }
        );
        assert_eq!(
            definition.paired_symbol_id.as_deref(),
            Some(declaration.id.as_str())
        );
    }

    // graph 符号节点同样唯一：方法节点数 = 4，全图无重复 ID。
    let symbol_nodes: Vec<&gitnexus_objc::ObjcGraphNode> = analysis
        .graph
        .nodes
        .iter()
        .filter(|node| node.kind == ObjcNodeKind::Symbol)
        .collect();
    // Twin 的 @interface(declaration) + @implementation(definition) + 4 个方法 = 6。
    assert_eq!(symbol_nodes.len(), 6, "2 个 class 节点 + 4 个方法节点");
    let mut node_id_list: Vec<&str> = analysis
        .graph
        .nodes
        .iter()
        .map(|node| node.id.as_str())
        .collect();
    let node_total = node_id_list.len();
    node_id_list.sort();
    node_id_list.dedup();
    assert_eq!(node_id_list.len(), node_total, "全图节点 ID 不得重复");
}
