//! Stage A1 集成测试：封闭 concrete class/struct（含接口基类型）与有界局部初始化接收者绑定。
#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::graph::{inspect_cangjie_project, CangjieGraphOutput, EdgeKind, GraphEdge};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("cl-stage-a1-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname=\"stagea1\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\n",
    )
    .unwrap();
    for (rel, content) in files {
        let path = root.join("src").join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }
    root
}

fn inspect(name: &str, files: &[(&str, &str)]) -> (PathBuf, CangjieGraphOutput) {
    let root = project(name, files);
    let graph = inspect_cangjie_project(&root).expect("inspect temp project");
    assert!(graph.analysis.complete, "{:?}", graph.analysis);
    assert_no_dangling_calls(&graph);
    (root, graph)
}

fn assert_no_dangling_calls(graph: &CangjieGraphOutput) {
    let ids: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
    for edge in &graph.edges {
        if edge.kind == EdgeKind::Calls {
            assert!(
                ids.contains(edge.source_id.as_str()) && ids.contains(edge.target_id.as_str()),
                "dangling CALLS edge: {} -> {}",
                edge.source_id,
                edge.target_id
            );
        }
    }
}

fn method_edge<'a>(
    graph: &'a CangjieGraphOutput,
    source: &str,
    target: &str,
) -> Option<&'a GraphEdge> {
    let by_id: HashMap<&str, &gitnexus_cangjie::graph::GraphNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    graph.edges.iter().find(|edge| {
        edge.kind == EdgeKind::Calls
            && edge.properties["reason"] == "cangjie-method-call"
            && by_id
                .get(edge.source_id.as_str())
                .is_some_and(|n| n.label == source)
            && by_id
                .get(edge.target_id.as_str())
                .is_some_and(|n| n.label == target)
    })
}

fn site<'a>(graph: &'a CangjieGraphOutput, source: &str, member: &str) -> &'a Value {
    let caller = graph
        .nodes
        .iter()
        .find(|n| n.label == source)
        .unwrap_or_else(|| panic!("missing caller {source}"));
    caller.properties["unresolvedCalls"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|site| {
            site["expression"]
                .as_str()
                .is_some_and(|expr| expr.contains(member))
        })
        .unwrap_or_else(|| panic!("missing candidate site {source}.{member}"))
}

fn basis_contains(edge: &GraphEdge, needle: &str) -> bool {
    edge.properties["bindingBasis"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item == needle))
}

#[test]
fn closed_class_and_struct_with_interface_bases_confirm() {
    let (root, graph) = inspect(
        "closed-interface",
        &[(
            "main.cj",
            r#"package demo
public interface I { func act(): Unit }
public class W <: I { public func act(): Unit {} }
public struct S <: I { public func act(): Unit {} }
public func useClass(w: W): Unit { w.act() }
public func useStruct(s: S): Unit { s.act() }
"#,
        )],
    );
    for (source, target) in [("useClass", "W.act"), ("useStruct", "S.act")] {
        let edge = method_edge(&graph, source, target)
            .unwrap_or_else(|| panic!("expected confirmed edge {source} -> {target}"));
        assert_eq!(edge.properties["dispatch"], "static_unique");
        assert_eq!(edge.properties["confidence"].as_f64(), Some(0.85));
        assert_eq!(
            edge.properties["confidenceBasis"],
            "rule_grade_not_probability"
        );
        assert!(basis_contains(&edge, "closed_type_no_dynamic_dispatch"));
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn open_class_and_interface_receivers_stay_candidate() {
    let (root, graph) = inspect(
        "open-interface",
        &[(
            "main.cj",
            r#"package demo
public interface I { func act(): Unit }
public open class W <: I { public func act(): Unit {} }
public func useOpen(w: W): Unit { w.act() }
public func useInterface(i: I): Unit { i.act() }
"#,
        )],
    );
    assert!(method_edge(&graph, "useOpen", "W.act").is_none());
    assert!(method_edge(&graph, "useInterface", "I.act").is_none());
    for (source, member) in [("useOpen", "act"), ("useInterface", "act")] {
        let site = site(&graph, source, member);
        assert!(
            site["confirmationBlocked"].is_string() || site["candidateCount"].as_u64() == Some(0),
            "candidate evidence must be preserved: {site}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn local_constructor_and_explicit_return_type_bindings_confirm() {
    let (root, graph) = inspect(
        "local-initializer",
        &[(
            "main.cj",
            r#"package demo
public class W {
    public init() {}
    public func hello(): Unit {}
}
public func makeW(): W { return W() }
public func ctorCaller(): Unit {
    let w = W()
    w.hello()
}
public func helperCaller(): Unit {
    let w = makeW()
    w.hello()
}
public func safeVarCaller(): Unit {
    var w = W()
    w.hello()
}
"#,
        )],
    );

    let ctor = method_edge(&graph, "ctorCaller", "W.hello")
        .expect("direct constructor initializer must confirm");
    assert_eq!(ctor.properties["confidence"].as_f64(), Some(0.85));
    assert_eq!(
        ctor.properties["confidenceBasis"],
        "rule_grade_not_probability"
    );
    assert_eq!(
        ctor.properties["receiverKind"],
        "local_constructor_initializer"
    );
    assert_eq!(ctor.properties["receiverType"], "W");
    assert_eq!(ctor.properties["receiverTypeOwner"], "W");
    assert_eq!(ctor.properties["receiverTypeFile"], "src/main.cj");
    assert_eq!(ctor.properties["receiverBindingFile"], "src/main.cj");
    assert!(basis_contains(&ctor, "local_constructor_initializer"));

    let helper = method_edge(&graph, "helperCaller", "W.hello")
        .expect("explicit return type helper must confirm");
    assert_eq!(helper.properties["confidence"].as_f64(), Some(0.80));
    assert_eq!(
        helper.properties["confidenceBasis"],
        "rule_grade_not_probability"
    );
    assert_eq!(helper.properties["receiverKind"], "explicit_return_type");
    assert_eq!(helper.properties["receiverType"], "W");
    assert_eq!(helper.properties["receiverTypeOwner"], "W");
    assert!(basis_contains(&helper, "explicit_return_type_annotation"));

    let safe_var = method_edge(&graph, "safeVarCaller", "W.hello")
        .expect("never-reassigned var initializer may confirm");
    assert_eq!(
        safe_var.properties["receiverKind"],
        "local_constructor_initializer"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn reassigned_var_and_shadowed_bindings_do_not_confirm() {
    let (root, graph) = inspect(
        "reassigned-shadowed",
        &[(
            "main.cj",
            r#"package demo
public class W {
    public init() {}
    public func hello(): Unit {}
}
public func other(): W { return W() }
public func makeW(): W { return W() }
public func reassignedVar(): Unit {
    var w = W()
    w = other()
    w.hello()
}
public func shadowedReceiver(): Unit {
    let w = W()
    let g = { w => w.hello() }
}
public func shadowedCallee(makeW: W): Unit {
    let w = makeW()
    w.hello()
}
public func capturedClosure(): Unit {
    let w = W()
    let g = { => w.hello() }
}
"#,
        )],
    );
    assert!(method_edge(&graph, "reassignedVar", "W.hello").is_none());
    assert!(method_edge(&graph, "shadowedReceiver", "W.hello").is_none());
    assert!(method_edge(&graph, "shadowedCallee", "W.hello").is_none());
    assert!(method_edge(&graph, "capturedClosure", "W.hello").is_none());

    let reassigned = site(&graph, "reassignedVar", "hello");
    assert_eq!(
        reassigned["confirmationBlocked"],
        "receiver_binding_mutable_or_reassigned"
    );
    let shadowed_receiver = site(&graph, "shadowedReceiver", "hello");
    assert_eq!(shadowed_receiver["receiver"]["kind"], "shadowed");
    let shadowed_callee = site(&graph, "shadowedCallee", "hello");
    assert!(shadowed_callee["receiver"]["initializer"].is_null());
    assert_eq!(
        site(&graph, "capturedClosure", "hello")["confirmationBlocked"],
        "receiver_binding_in_closure"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ambiguous_helpers_and_constructors_do_not_confirm() {
    let (root, graph) = inspect(
        "ambiguous-helper",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public func makeW(): W { return W() }
public func makeW(x: Int64): W { return W() }
public func caller(): Unit {
    let w = makeW()
    w.hello()
}
"#,
        )],
    );
    assert!(method_edge(&graph, "caller", "W.hello").is_none());
    assert_eq!(
        site(&graph, "caller", "hello")["confirmationBlocked"],
        "ambiguous_initializer_symbol"
    );
    let _ = std::fs::remove_dir_all(root);

    let (root, graph) = inspect(
        "ambiguous-constructor",
        &[
            (
                "a.cj",
                "package demo\npublic class Widget { public func ping(): Unit {} }\n",
            ),
            (
                "b.cj",
                "package demo\npublic class Widget { public func ping(): Unit {} }\n",
            ),
            (
                "c.cj",
                "package demo\npublic func caller(): Unit {\n    let w = Widget()\n    w.ping()\n}\n",
            ),
        ],
    );
    assert!(method_edge(&graph, "caller", "Widget.ping").is_none());
    assert_eq!(
        site(&graph, "caller", "ping")["confirmationBlocked"],
        "ambiguous_initializer_symbol"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn generic_and_missing_return_annotations_do_not_confirm() {
    let (root, graph) = inspect(
        "generic-return",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public func makeW(): Option<W> { return None }
public func genericCaller(): Unit {
    let w = makeW()
    w.hello()
}
"#,
        )],
    );
    assert!(method_edge(&graph, "genericCaller", "W.hello").is_none());
    assert_eq!(
        site(&graph, "genericCaller", "hello")["confirmationBlocked"],
        "explicit_return_type_not_simple"
    );
    let _ = std::fs::remove_dir_all(root);

    let (root, graph) = inspect(
        "missing-return",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public func makeW() { return W() }
public func missingCaller(): Unit {
    let w = makeW()
    w.hello()
}
"#,
        )],
    );
    assert!(method_edge(&graph, "missingCaller", "W.hello").is_none());
    let blocked = site(&graph, "missingCaller", "hello")["confirmationBlocked"]
        .as_str()
        .unwrap_or("");
    assert!(
        blocked.starts_with("explicit_return_type_") || blocked.starts_with("helper_function_"),
        "unexpected blocked reason: {blocked}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn inherited_overload_and_interface_default_methods_stay_candidate() {
    let (root, graph) = inspect(
        "inherited-overload",
        &[(
            "main.cj",
            r#"package demo
public open class Base {
    public func act(x: Int64): Unit {}
}
public class Derived <: Base {
    public func act(x: String): Unit {}
    public func test(): Unit { this.act(1) }
}
public func probe(w: Derived): Unit { w.act(1) }
public interface DefaultIface {
    func act(x: Int64): Unit {}
}
public class IfaceW <: DefaultIface {
    public func act(x: String): Unit {}
}
public func ifaceProbe(w: IfaceW): Unit { w.act(1) }
public class UnknownBase <: ExternalBase {
    public func act(): Unit {}
}
public func unknownProbe(u: UnknownBase): Unit { u.act() }
"#,
        )],
    );
    for (source, target) in [
        ("probe", "Derived.act"),
        ("Derived.test", "Derived.act"),
        ("ifaceProbe", "IfaceW.act"),
        ("unknownProbe", "UnknownBase.act"),
    ] {
        assert!(
            method_edge(&graph, source, target).is_none(),
            "inherited overload/default/unresolved base must stay candidate: {source} -> {target}"
        );
    }
    let site = site(&graph, "probe", "act");
    assert!(
        site["confirmationBlocked"]
            .as_str()
            .is_some_and(|reason| { reason.starts_with("inherited_") }),
        "expected inherited conflict reason: {site}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn explicit_complex_type_does_not_propagate_initializer() {
    let (root, graph) = inspect(
        "explicit-complex",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
extend Option<W> {
    public func hello(): Unit {}
}
public func foo(): Unit {
    let w: Option<W> = W()
    w.hello()
}
"#,
        )],
    );
    assert!(method_edge(&graph, "foo", "W.hello").is_none());
    let site = site(&graph, "foo", "hello");
    assert_eq!(site["receiver"]["hasExplicitType"], true);
    assert!(site["receiver"]["initializer"].is_null());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pattern_match_catch_and_destructuring_shadowing_stay_candidate() {
    let (root, graph) = inspect(
        "pattern-shadowing",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public class X { public func hello(): Unit {} }
public func makeX(): X { return X() }
public func whileLet(opt: Option<X>): Unit {
    let w = W()
    while (let Some(w) <- opt) { w.hello(); break }
}
public func caseType(o: Any): Unit {
    let w = W()
    match (o) { case w: X => w.hello() }
}
public func matchLocal(opt: Option<X>): Unit {
    let w = W()
    match (opt) {
        case Some(x) =>
            let w = x
            w.hello()
        case None => ()
    }
}
public func catchPattern(): Unit {
    let w = W()
    try { throw Exception() } catch (w: Exception) { w.hello() }
}
public func destructure(): Unit {
    let w = W()
    if (true) {
        let (w, _) = (X(), 0)
        w.hello()
    }
}
"#,
        )],
    );
    for caller in [
        "whileLet",
        "caseType",
        "matchLocal",
        "catchPattern",
        "destructure",
    ] {
        assert!(
            method_edge(&graph, caller, "W.hello").is_none(),
            "pattern binding must shadow outer receiver: {caller}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn member_primary_property_and_extend_shadowing_block_helper_propagation() {
    let (root, graph) = inspect(
        "member-shadowing",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public class X { public func hello(): Unit {} }
public func makeW(): W { return W() }
public func makeX(): X { return X() }
public open class Base {
    public func makeW(): X { return X() }
}
public class Child <: Base {
    public func caller(): Unit {
        let w = makeW()
        w.hello()
    }
}
public class Primary {
    public Primary(let makeW: () -> X) {}
    public func m(): Unit {
        let w = makeW()
        w.hello()
    }
}
public class PropHolder {
    public prop makeW: () -> X { get() { return makeX } }
    public func m(): Unit {
        let w = makeW()
        w.hello()
    }
}
public class Owner {
    public func makeW(): X { return X() }
    public func m(): Unit { let w = makeW(); w.hello() }
}
extend Owner {
    public func n(): Unit { let w = makeW(); w.hello() }
}
"#,
        )],
    );
    for caller in [
        "Child.caller",
        "Primary.m",
        "PropHolder.m",
        "Owner.m",
        "Owner.n",
    ] {
        assert!(
            method_edge(&graph, caller, "W.hello").is_none(),
            "member/primary/property/extend shadow must block propagation: {caller}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn cross_package_import_ambiguity_and_reexport_block_propagation() {
    let (root, graph) = inspect(
        "import-ambiguity",
        &[
            (
                "alt/x.cj",
                "package demo.alt\npublic class X { public func hello(): Unit {} }\npublic func makeW(x: Int64): X { return X() }\n",
            ),
            (
                "bridge/re.cj",
                "package demo.bridge\npublic import demo.alt.makeW\n",
            ),
            (
                "lib/w.cj",
                "package demo.lib\npublic class W { public func hello(): Unit {} }\npublic func makeW(x: String): W { return W() }\n",
            ),
            (
                "main.cj",
                "package demo\nimport demo.lib.makeW\nimport demo.alt.*\nfunc f(): Unit {\n    let w = makeW(1)\n    w.hello()\n}\n",
            ),
            (
                "wild/main.cj",
                "package demo\nimport demo.lib.*\nimport demo.alt.makeW\nfunc wildcardOther(): Unit {\n    let w = makeW(1)\n    w.hello()\n}\n",
            ),
            (
                "reexport.cj",
                "package demo\nimport demo.lib.makeW\nimport demo.bridge.*\nfunc reexportCaller(): Unit {\n    let w = makeW(1)\n    w.hello()\n}\n",
            ),
        ],
    );
    for caller in ["f", "wildcardOther", "reexportCaller"] {
        assert!(
            method_edge(&graph, caller, "W.hello").is_none(),
            "ambiguous/reexport import must block helper propagation: {caller}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn incomplete_analysis_missing_helper_overload_blocks_propagation() {
    let root = project(
        "missing-helper-conflict",
        &[
            (
                "main.cj",
                r#"package demo
public class W { public func hello(): Unit {} }
public func makeW(x: String): W { return W() }
public func caller(): Unit {
    let w = makeW("a")
    w.hello()
}
"#,
            ),
            (
                "broken.cj",
                "package demo\npublic class X {}\npublic func makeW(x: Int64): X { return X() }\nfunc broken( {\n",
            ),
        ],
    );
    let graph = inspect_cangjie_project(&root).expect("inspect temp project");
    assert!(!graph.analysis.complete);
    assert!(method_edge(&graph, "caller", "W.hello").is_none());
    assert_eq!(
        site(&graph, "caller", "hello")["confirmationBlocked"],
        "incomplete_analysis_or_missing_conflict"
    );
    assert_no_dangling_calls(&graph);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn generic_type_parameters_shadowing_concrete_types_block_confirmation() {
    let (root, graph) = inspect(
        "generic-shadow",
        &[(
            "main.cj",
            r#"package demo
public interface I { func hello(): Unit }
public class W <: I { public func hello(): Unit {} }
public class X <: I { public func hello(): Unit {} }
public func generic<W>(w: W): Unit where W <: I { w.hello() }
public class Box<W> {
    public func use(w: W): Unit { w.hello() }
}
"#,
        )],
    );
    assert!(method_edge(&graph, "generic", "W.hello").is_none());
    assert_eq!(
        site(&graph, "generic", "hello")["confirmationBlocked"],
        "generic_type_parameter_shadowing"
    );
    assert!(method_edge(&graph, "Box.use", "W.hello").is_none());
    assert_eq!(
        site(&graph, "Box.use", "hello")["confirmationBlocked"],
        "generic_type_parameter_shadowing"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn comments_inside_modifiers_do_not_bypass_open_check() {
    let (root, graph) = inspect(
        "modifier-comments",
        &[(
            "main.cj",
            r#"package demo
public interface I { func hello(): Unit }
open/*comment*/ public class W <: I {
    open/*xx*/ public func hello(): Unit {}
}
public class X <: W { public override func hello(): Unit {} }
public class Closed {
    open/*m*/ public func act(): Unit {}
}
public func f(w: W): Unit { w.hello() }
public func g(c: Closed): Unit { c.act() }
"#,
        )],
    );
    assert!(method_edge(&graph, "f", "W.hello").is_none());
    assert!(method_edge(&graph, "g", "Closed.act").is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn inout_with_comment_or_field_root_blocks_initializer_propagation() {
    let (root, graph) = inspect(
        "inout-mutation",
        &[(
            "main.cj",
            r#"package demo
@C
struct Point {
    var x: Int32 = 0
    public func hello(): Unit {}
}
@C
func touch(ptr: CPointer<Point>): Unit { unsafe { ptr.write(Point()) } }
@C
func setX(ptr: CPointer<Int32>): Unit { unsafe { ptr.write(7) } }
func plain(): Unit {
    var w = Point()
    unsafe { touch(inout w) }
    w.hello()
}
func commented(): Unit {
    var w = Point()
    unsafe { touch(inout /*note*/ w) }
    w.hello()
}
func field(): Unit {
    var w = Point()
    unsafe { setX(inout w.x) }
    w.hello()
}
"#,
        )],
    );
    for caller in ["plain", "commented", "field"] {
        assert!(
            method_edge(&graph, caller, "Point.hello").is_none(),
            "inout mutation must block propagation: {caller}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn callee_shadowing_by_patterns_destructuring_and_match_locals_blocks_propagation() {
    let (root, graph) = inspect(
        "callee-shadowing",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public class X { public func hello(): Unit {} }
public func makeW(): W { return W() }
public func makeX(): X { return X() }
public func doVar(): Unit {
    let makeW = makeX
    let w = makeW()
    w.hello()
}
public func doParam(makeW: () -> X): Unit {
    let w = makeW()
    w.hello()
}
public func doIf(opt: Option<() -> X>): Unit {
    if (let Some(makeW) <- opt) {
        let w = makeW()
        w.hello()
    }
}
public func doTuple(): Unit {
    let (makeW, _) = (makeX, 0)
    let w = makeW()
    w.hello()
}
public func doFor(xs: Array<() -> X>): Unit {
    for (makeW in xs) {
        let w = makeW()
        w.hello()
    }
}
public func doLambda(): Unit {
    let g = { makeW: () -> X =>
        let w = makeW()
        w.hello()
    }
    g(makeX)
}
public func ctorTuple(): Unit {
    let (W, _) = (makeX, 0)
    let w = W()
    w.hello()
}
public func ctorParam(W: () -> X): Unit {
    let w = W()
    w.hello()
}
public func ctorLocal(): Unit {
    let W = makeX
    let w = W()
    w.hello()
}
public func matchLocal(opt: Option<X>): Unit {
    let w = W()
    match (opt) {
        case Some(x) =>
            let w = x
            w.hello()
        case None => ()
    }
}
public func catchShadow(): Unit {
    let w = W()
    try { throw Exception() } catch (w: Exception) { w.hello() }
}
"#,
        )],
    );
    for caller in [
        "doVar",
        "doParam",
        "doIf",
        "doTuple",
        "doFor",
        "doLambda",
        "ctorTuple",
        "ctorParam",
        "ctorLocal",
        "matchLocal",
        "catchShadow",
    ] {
        assert!(
            method_edge(&graph, caller, "W.hello").is_none(),
            "shadowed callee/pattern must block W.hello confirmation: {caller}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

fn has_method_edge_to(graph: &CangjieGraphOutput, target: &str) -> bool {
    let by_id: HashMap<&str, &gitnexus_cangjie::graph::GraphNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    graph.edges.iter().any(|edge| {
        edge.kind == EdgeKind::Calls
            && edge.properties["reason"] == "cangjie-method-call"
            && by_id
                .get(edge.target_id.as_str())
                .is_some_and(|n| n.label == target)
    })
}

#[test]
fn qualified_base_resolves_via_imports_not_local_same_name() {
    let (root, graph) = inspect(
        "qualified-base",
        &[
            (
                "lib/base.cj",
                "package demo.lib\npublic open class Base { public func act(x: Int64): Unit {} }\n",
            ),
            (
                "main.cj",
                r#"package demo
import demo.lib
public open class Base {}
public class D <: lib.Base {
    public func act(x: String): Unit {}
    public func test(): Unit { this.act(1) }
}
public func probe(w: D): Unit { w.act(1) }
public func infer(): Unit {
    let w = D()
    w.act(1)
}
"#,
            ),
        ],
    );
    for (source, target) in [("D.test", "D.act"), ("probe", "D.act"), ("infer", "D.act")] {
        assert!(
            method_edge(&graph, source, target).is_none(),
            "qualified base overload must stay candidate: {source} -> {target}"
        );
    }
    assert_eq!(
        site(&graph, "probe", "act")["confirmationBlocked"],
        "inherited_method_overload"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn lambda_body_locals_shadow_receiver_and_initializer_callee() {
    let (root, graph) = inspect(
        "lambda-local-shadow",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public class X { public func hello(): Unit {} }
public func makeW(): W { return W() }
public func makeX(): X { return X() }
func simple(w: W): Unit {
    let g = { =>
        let w = X()
        w.hello()
    }
    g()
}
func destruct(w: W): Unit {
    let g = { =>
        let (w, _) = (X(), 0)
        w.hello()
    }
    g()
}
func nestedhelper(): Unit {
    let g = { =>
        let (makeW, _) = (makeX, 0)
        if (true) {
            let w = makeW()
            w.hello()
        }
    }
    g()
}
"#,
        )],
    );
    for caller in ["simple", "destruct", "nestedhelper"] {
        assert!(
            method_edge(&graph, caller, "W.hello").is_none(),
            "lambda-local binding must block outer receiver/callee: {caller}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn helper_return_propagation_requires_clean_call_resolution() {
    // 具名/默认参数调用点未确认（binding_not_proven），不得传播返回类型。
    let (root, graph) = inspect(
        "helper-default-param",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public func makeW(x!: Int64 = 0): W { return W() }
func f(): Unit {
    let w = makeW()
    w.hello()
}
"#,
        )],
    );
    assert!(method_edge(&graph, "f", "W.hello").is_none());
    assert_eq!(
        site(&graph, "f", "hello")["confirmationBlocked"],
        "initializer_call_not_proven"
    );
    let _ = std::fs::remove_dir_all(root);

    // 限定名父类中的同名 helper 遮蔽顶层 helper：成员竞争阻断传播。
    let (root, graph) = inspect(
        "qualified-helper-shadow",
        &[
            (
                "lib/base.cj",
                "package demo.lib\npublic class X { public func hello(): Unit {} }\npublic open class Base { public func makeW(): X { return X() } }\n",
            ),
            (
                "main.cj",
                r#"package demo
import demo.lib
public class W { public func hello(): Unit {} }
public class X { public func hello(): Unit {} }
public func makeW(): W { return W() }
public func makeX(): X { return X() }
public open class Base {}
public class D <: lib.Base {
    public func f(): Unit { let w = makeW(); w.hello() }
}
"#,
            ),
        ],
    );
    assert!(method_edge(&graph, "D.f", "W.hello").is_none());
    assert_eq!(
        site(&graph, "D.f", "hello")["confirmationBlocked"],
        "receiver_binding_member_competition"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn explicit_import_merges_public_reexports_for_calls_and_return_types() {
    let (root, graph) = inspect(
        "explicit-reexport",
        &[
            (
                "alt/x.cj",
                "package demo.alt\npublic class X { public func hello(): Unit {} }\npublic func makeW(x: Int64): X { return X() }\n",
            ),
            (
                "bridge/re.cj",
                "package demo.bridge\npublic import demo.alt.{ /*hidden*/ makeW }\npublic class W { public func hello(): Unit {} }\npublic func makeW(x: String): W { return W() }\n",
            ),
            (
                "main.cj",
                "package demo\nimport demo.bridge.makeW\nfunc f(): Unit {\n    let w = makeW(1)\n    w.hello()\n}\n",
            ),
        ],
    );
    // 目标包同时声明并重导出同名重载：调用与返回类型均不得唯一确认。
    assert!(has_method_edge_to(&graph, "W.hello") == false);
    assert!(has_method_edge_to(&graph, "X.hello") == false);
    assert_eq!(
        site(&graph, "f", "hello")["confirmationBlocked"],
        "ambiguous_initializer_symbol"
    );
    let _ = std::fs::remove_dir_all(root);

    // 仅通过 public import 重导出的包仍应正常解析（正向对照）。
    let (root, graph) = inspect(
        "explicit-reexport-only",
        &[
            (
                "alt/x.cj",
                "package demo.alt\npublic class X { public func hello(): Unit {} }\npublic func makeW(x: Int64): X { return X() }\n",
            ),
            (
                "bridge/re.cj",
                "package demo.bridge\npublic import demo.alt.makeW\n",
            ),
            (
                "main.cj",
                "package demo\nimport demo.bridge.makeW\nfunc f(): Unit {\n    let w = makeW(1)\n    w.hello()\n}\n",
            ),
        ],
    );
    assert!(
        method_edge(&graph, "f", "X.hello").is_some(),
        "re-exported helper and type should resolve and confirm"
    );
    let _ = std::fs::remove_dir_all(root);

    // 构造器路径同样合并直接声明与重导出：unique 重导出可确认，双声明必须阻断。
    let (root, graph) = inspect(
        "ctor-reexport-only",
        &[
            (
                "alt/x.cj",
                "package demo.alt\npublic class X { public func hi(): Unit {} }\n",
            ),
            (
                "bridge/re.cj",
                "package demo.bridge\npublic import demo.alt.X\n",
            ),
            (
                "main.cj",
                "package demo\nimport demo.bridge.X\nfunc f(): Unit {\n    let x = X()\n    x.hi()\n}\n",
            ),
        ],
    );
    assert!(method_edge(&graph, "f", "X.hi").is_some());

    let (root2, graph) = inspect(
        "ctor-reexport-ambiguous",
        &[
            (
                "alt/x.cj",
                "package demo.alt\npublic class X { public func hi(): Unit {} }\n",
            ),
            (
                "bridge/re.cj",
                "package demo.bridge\npublic import demo.alt.X\npublic class X { public func hi(): Unit {} }\n",
            ),
            (
                "main.cj",
                "package demo\nimport demo.bridge.X\nfunc f(): Unit {\n    let x = X()\n    x.hi()\n}\n",
            ),
        ],
    );
    assert!(!has_method_edge_to(&graph, "X.hi"));
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(root2);
}

#[test]
fn extend_type_parameters_shadow_concrete_types() {
    let (root, graph) = inspect(
        "extend-type-params",
        &[(
            "main.cj",
            r#"package demo
public interface I { func hello(): Unit }
public class W <: I { public func hello(): Unit {} }
public class X <: I { public func hello(): Unit {} }
public class B<T> {}
extend<W> B<W> where W <: I {
    public func f(w: W): Unit { w.hello() }
}
"#,
        )],
    );
    assert!(!has_method_edge_to(&graph, "W.hello"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn incomplete_analysis_wildcard_and_unreadable_inputs_block_confirmation() {
    // 通配导入包中的解析失败文件可能声明同名 helper：必须阻断确认。
    let root = project(
        "hidden-wildcard-parse",
        &[
            (
                "lib/w.cj",
                "package demo.lib\npublic class W { public func hello(): Unit {} }\npublic func makeW(x: String): W { return W() }\n",
            ),
            (
                "alt/ok.cj",
                "package demo.alt\npublic class Marker {}\n",
            ),
            (
                "alt/x.cj",
                "package demo.alt\npublic class X { public func hello(): Unit {} }\npublic func makeW(x: Int64): X { return X() }\nfunc other(o: Any): Unit { if (let x: X <- o) { println(\"ok\") } }\n",
            ),
            (
                "main.cj",
                "package demo\nimport demo.lib.makeW\nimport demo.alt.*\nfunc f(): Unit {\n    let w = makeW(1)\n    w.hello()\n}\n",
            ),
        ],
    );
    let graph = inspect_cangjie_project(&root).expect("inspect incomplete wildcard project");
    assert!(!graph.analysis.complete);
    assert!(!has_method_edge_to(&graph, "W.hello"));
    assert_eq!(
        site(&graph, "f", "hello")["confirmationBlocked"],
        "incomplete_analysis_or_missing_conflict"
    );
    let _ = std::fs::remove_dir_all(&root);

    // 不可读（非法 UTF-8）文件无法参与词表冲突检查，必须全局阻断方法确认。
    let root = project(
        "unreadable-utf8",
        &[
            (
                "main.cj",
                "package demo\npublic class W { public func hello(): Unit {} }\npublic func makeW(): W { return W() }\nfunc f(): Unit {\n    let w = makeW()\n    w.hello()\n}\n",
            ),
        ],
    );
    std::fs::write(root.join("src/unreadable.cj"), [0xffu8, 0xfe]).unwrap();
    let graph = inspect_cangjie_project(&root).expect("inspect unreadable project");
    assert!(!graph.analysis.complete);
    assert!(!has_method_edge_to(&graph, "W.hello"));
    assert_eq!(
        site(&graph, "f", "hello")["confirmationBlocked"],
        "incomplete_analysis_or_missing_conflict"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn lexical_call_shadowing_blocks_both_helper_and_return_method() {
    let (root, graph) = inspect(
        "lexical-calls",
        &[(
            "main.cj",
            r#"package demo
public class W { public func hello(): Unit {} }
public class X { public func hello(): Unit {} }
public func makeW(): W { return W() }
public func makeX(): X { return X() }
func apply(g: () -> Unit): Unit { g() }
func ordinary(): Unit {
    let g = { =>
        let (makeW, _) = (makeX, 0)
        let w = makeW()
        w.hello()
    }
    g()
}
func trailing(): Unit {
    apply { =>
        let (makeW, _) = (makeX, 0)
        let w = makeW()
        w.hello()
    }
    let w = makeW()
    w.hello()
}
public class C {
    public let makeW: () -> X = makeX
    public func field(): Unit { let w = makeW(); w.hello() }
    public let w: W = W()
    public func outer(w: X): Unit {
        func inner(): Unit { w.hello() }
        inner()
    }
}
"#,
        )],
    );
    let calls = |caller: &str, target: &str| {
        let id = |label: &str| {
            &graph
                .nodes
                .iter()
                .find(|node| node.label == label)
                .unwrap()
                .id
        };
        let (from, to) = (id(caller), id(target));
        graph
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls && e.source_id == *from && e.target_id == *to)
            .count()
    };
    for target in ["makeW", "W.hello"] {
        // trailing 闭包退出后才可恢复顶层绑定。
        assert_eq!(calls("ordinary", target), 0);
        assert_eq!(calls("trailing", target), 1);
        assert_eq!(calls("C.field", target), 0);
    }
    assert_eq!(calls("C.inner", "W.hello"), 0);
    assert_eq!(calls("C.inner", "X.hello"), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn lexical_function_and_implicit_method_keep_distinct_candidates() {
    let (root, graph) = inspect(
        "lexical-candidates",
        &[(
            "main.cj",
            r#"package demo
class C {
    func hello(): Unit {}
    func f(): Unit {
        func step(): Unit {}
        step()
        hello /* note */ ()
    }
}
func step(): Unit {}
"#,
        )],
    );
    for (name, target) in [("hello", "C.hello"), ("step", "C.step")] {
        let id = &graph.nodes.iter().find(|n| n.label == target).unwrap().id;
        assert_eq!(
            site(&graph, "C.f", name)["candidateIds"],
            serde_json::json!([id])
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn comments_do_not_bypass_inherited_field_competition() {
    let (root, graph) = inspect(
        "comment-field",
        &[
            (
                "base.cj",
                "package demo\npublic open class Base { public let makeW: () -> X = makeX }\n",
            ),
            (
                "main.cj",
                r#"package demo
public class W { public func hello(): Unit {} }
public class X { public func hello(): Unit {} }
public func makeW(): W { return W() }
public func makeX(): X { return X() }
public class C <: Base {
    public func f(): Unit { let w = makeW /* hidden */ (); w.hello() }
}
"#,
            ),
        ],
    );
    let caller = graph.nodes.iter().find(|n| n.label == "C.f").unwrap();
    // 不能确认顶层函数，也不能把它的返回类型传播给后续调用。
    assert!(!graph
        .edges
        .iter()
        .any(|e| e.kind == EdgeKind::Calls && e.source_id == caller.id));
    assert_eq!(site(&graph, "C.f", "makeW")["argumentCount"], 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn excluded_subpackage_never_borrows_a_parent_declaration() {
    for (tag, import) in [
        ("direct", "demo.evidence.foo"),
        ("wild", "demo.evidence.*"),
        ("export", "demo.bridge.foo"),
    ] {
        let (root, graph) = inspect(
            tag,
            &[
                (
                    "main.cj",
                    &format!("package demo\nimport {import}\nmain() {{ foo() }}\n"),
                ),
                (
                    "evidence_client.cj",
                    "package demo\npublic func foo(): Unit {}\n",
                ),
                (
                    "evidence/sub.cj",
                    "package demo.evidence\npublic func foo(): Unit {}\n",
                ),
                (
                    "bridge/re.cj",
                    "package demo.bridge\npublic import demo.evidence.{ /* note */ foo }\n",
                ),
            ],
        );
        assert!(
            !graph.edges.iter().any(|e| e.kind == EdgeKind::Calls),
            "{tag}"
        );
        assert_eq!(site(&graph, "main", "foo")["reason"], "binding_not_proven");
        let _ = std::fs::remove_dir_all(root);
    }
}
