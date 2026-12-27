//! 调用证据人工基准：安全方法确认、平台白名单、候选/排除与假空反例。
#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::graph::{inspect_cangjie_project, EdgeKind, NodeKind};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/cangjie/call-evidence-oracle")
        .canonicalize()
        .unwrap()
}

/// Stage A1 起：仓颉 `struct` 与非 open/abstract/sealed/redef 的 `class` 不能被继承，
/// 即使显式列出接口基类型（`Shape <: Drawable`、`NotifierImpl <: Notifier`）也是封闭类型。
/// oracle.json 是冻结输入（不在本阶段写集内），测试侧显式对账这两行从 candidate 转为 confirmed。
const CLOSED_INTERFACE_BASE_CONFIRMED: &[(&str, &str)] = &[
    ("useImpl", "NotifierImpl.notify"),
    ("paintShape", "Shape.draw"),
];

fn oracle() -> Value {
    let path = fixture_dir().join("oracle.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn node_label(node: &gitnexus_cangjie::graph::GraphNode) -> String {
    node.label.clone()
}

fn incoming_sites_mentioning(
    graph: &gitnexus_cangjie::graph::CangjieGraphOutput,
    target_id: &str,
) -> Vec<String> {
    let mut sources = Vec::new();
    for node in &graph.nodes {
        let sites = node
            .properties
            .get("unresolvedCalls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for site in sites {
            let ids = site["candidateIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            if ids.clone().any(|id| id == target_id) {
                sources.push(format!("{}:{}", node.label, site["expression"]));
                continue;
            }
            // 排除/未知接收者即使不在 candidateIds 也显示同成员表达式，用于定位。
            let member = site["receiver"]["member"].as_str().unwrap_or("");
            if !member.is_empty()
                && site["expression"]
                    .as_str()
                    .is_some_and(|expr| expr.contains(member))
                && site["candidateCount"].as_u64() == Some(0)
            {
                sources.push(format!("{}:{}", node.label, site["expression"]));
            }
        }
    }
    sources
}

#[test]
fn oracle_method_confirmations_match_labeled_ground_truth() {
    let graph = inspect_cangjie_project(&fixture_dir()).expect("inspect oracle fixture");
    assert!(graph.analysis.complete, "fixture must analyze completely");
    let ids: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
    for edge in &graph.edges {
        assert!(
            ids.contains(edge.source_id.as_str()) && ids.contains(edge.target_id.as_str()),
            "dangling edge: {} -> {}",
            edge.source_id,
            edge.target_id
        );
    }
    let by_id: BTreeMap<&str, &gitnexus_cangjie::graph::GraphNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut method_edges: Vec<(String, String, Option<Vec<String>>, f64)> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.properties["reason"] == "cangjie-method-call")
        .map(|e| {
            let platforms = e.properties["platforms"].as_array().map(|items| {
                let mut out: Vec<String> = items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                out.sort();
                out
            });
            (
                node_label(by_id[e.source_id.as_str()]),
                node_label(by_id[e.target_id.as_str()]),
                platforms,
                e.properties["confidence"].as_f64().unwrap(),
            )
        })
        .collect();
    method_edges.sort_by(|a, b| {
        (&a.0, &a.1, &a.2)
            .cmp(&(&b.0, &b.1, &b.2))
            .then(a.3.total_cmp(&b.3))
    });

    let mut expected: Vec<(String, String, Option<Vec<String>>, f64)> = oracle()["confirmedEdges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let platforms = row["platforms"].as_array().map(|items| {
                let mut out: Vec<String> = items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                out.sort();
                out
            });
            (
                row["source"].as_str().unwrap().to_string(),
                row["target"].as_str().unwrap().to_string(),
                platforms,
                row["confidence"].as_f64().unwrap(),
            )
        })
        .collect();
    for (source, target) in CLOSED_INTERFACE_BASE_CONFIRMED {
        expected.push((source.to_string(), target.to_string(), None, 0.85));
    }
    expected.sort_by(|a, b| {
        (&a.0, &a.1, &a.2)
            .cmp(&(&b.0, &b.1, &b.2))
            .then(a.3.total_cmp(&b.3))
    });
    assert_eq!(method_edges, expected, "method CALLS evidence mismatch");
}

#[test]
fn oracle_candidates_preserve_uncertain_method_calls_without_fake_edges() {
    let graph = inspect_cangjie_project(&fixture_dir()).unwrap();
    let oracle = oracle();
    let by_label: BTreeMap<String, Vec<&gitnexus_cangjie::graph::GraphNode>> = {
        let mut map: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for node in &graph.nodes {
            if node.kind == NodeKind::Symbol {
                map.entry(node.label.clone()).or_default().push(node);
            }
        }
        map
    };
    let method_edges: HashSet<(String, String)> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.properties["reason"] == "cangjie-method-call")
        .map(|e| (e.source_id.clone(), e.target_id.clone()))
        .collect();

    for row in oracle["candidateSites"].as_array().unwrap() {
        let source = row["source"].as_str().unwrap();
        let member = row["member"].as_str().unwrap();
        let target = row["target"].as_str().unwrap();
        let caller = by_label
            .get(source)
            .and_then(|nodes| nodes.first())
            .unwrap_or_else(|| panic!("missing caller {source}"));
        let target_node = by_label
            .get(target)
            .and_then(|nodes| {
                nodes
                    .iter()
                    .find(|n| n.label.ends_with(member))
                    .or_else(|| nodes.first())
            })
            .unwrap_or_else(|| panic!("missing target {target}"));
        // Stage A1 后这两行属于封闭类型，已合法转为 confirmed；核对边存在后不再要求候选站点。
        if CLOSED_INTERFACE_BASE_CONFIRMED
            .iter()
            .any(|(s, t)| *s == source && *t == target)
        {
            assert!(
                method_edges.contains(&(caller.id.clone(), target_node.id.clone())),
                "{source}.{member} should now be confirmed for closed interface base type"
            );
            continue;
        }
        let sites = caller.properties["unresolvedCalls"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let site = sites
            .iter()
            .find(|s| s["expression"].as_str().is_some_and(|e| e.contains(member)))
            .unwrap_or_else(|| panic!("missing candidate site for {source} {member}"));
        assert!(
            !method_edges.contains(&(caller.id.clone(), target_node.id.clone())),
            "candidate {source}.{member} must not become CALLS: {row}"
        );
        // 分类必须非空：要么在 candidateIds，要么明确被排除/平台残留/未知条件。
        let in_candidates = site["candidateIds"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|id| id.as_str() == Some(target_node.id.as_str()));
        let has_reason_or_partition = site["confirmationBlocked"].is_string()
            || site["platformPartitions"].is_array()
            || site["platformStatus"] == "unknown"
            || site["candidateCount"].as_u64() == Some(0);
        assert!(
            in_candidates || has_reason_or_partition,
            "candidate site lost evidence: {source}.{member} -> {site}"
        );
    }
}

#[test]
fn oracle_has_no_false_empty_targets() {
    let graph = inspect_cangjie_project(&fixture_dir()).unwrap();
    let oracle = oracle();
    for row in oracle["falseEmptyTargets"].as_array().unwrap() {
        let member = row["member"].as_str().unwrap();
        let expect = row["expect"].as_str().unwrap();
        let target = graph
            .nodes
            .iter()
            .find(|n| n.label == expect && n.properties["symbolKind"] == "method")
            .unwrap_or_else(|| panic!("missing target {expect}"));
        let confirmed = graph
            .edges
            .iter()
            .filter(|e| {
                e.kind == EdgeKind::Calls
                    && e.target_id == target.id
                    && e.properties["reason"] == "cangjie-method-call"
            })
            .count();
        let sites = incoming_sites_mentioning(&graph, &target.id);
        let candidates_or_sites = graph
            .nodes
            .iter()
            .flat_map(|n| {
                n.properties["unresolvedCalls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(move |s| s["expression"].as_str().map(|e| (n, e.to_string())))
            })
            .filter(|(_, expr)| expr.contains(member))
            .count();
        assert!(
            confirmed > 0 || !sites.is_empty() || candidates_or_sites > 0,
            "false empty: {expect} has confirmed=0 candidate/unbound=0"
        );
    }
}

#[test]
fn oracle_named_default_parameters_constructors_and_struct_semantics() {
    let graph = inspect_cangjie_project(&fixture_dir()).unwrap();
    assert!(graph.analysis.complete);
    let by_label: BTreeMap<String, Vec<&gitnexus_cangjie::graph::GraphNode>> = {
        let mut map: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for node in &graph.nodes {
            if node.kind == NodeKind::Symbol {
                map.entry(node.label.clone()).or_default().push(node);
            }
        }
        map
    };
    let method_edges: HashSet<(String, String)> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.properties["reason"] == "cangjie-method-call")
        .map(|e| (e.source_id.clone(), e.target_id.clone()))
        .collect();
    // 命名/默认参数必须保持保守候选，不产生 confirmed CALLS。
    // （带接口 struct `Shape <: Drawable` 自 Stage A1 起为封闭类型，见下方确认断言。）
    for (source, member, target) in [
        ("useNamed", "label", "Formatter.label"),
        ("useDefault", "padded", "Formatter.padded"),
        ("useDefaultOnly", "optional", "Formatter.optional"),
    ] {
        let caller = by_label
            .get(source)
            .and_then(|nodes| nodes.first())
            .unwrap_or_else(|| panic!("missing caller {source}"));
        let target_node = by_label
            .get(target)
            .and_then(|nodes| nodes.first())
            .unwrap_or_else(|| panic!("missing target {target}"));
        assert!(
            !method_edges.contains(&(caller.id.clone(), target_node.id.clone())),
            "{source}.{member} must stay candidate, not confirmed"
        );
        let site = caller.properties["unresolvedCalls"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["expression"].as_str().is_some_and(|e| e.contains(member)))
            .unwrap_or_else(|| panic!("missing candidate site {source}.{member}"));
        assert!(
            site["candidateCount"].as_u64().unwrap_or(0) >= 1,
            "candidate evidence must not be lost: {source}.{member} -> {site}"
        );
        assert!(site["confirmationBlocked"].is_string(), "{site}");
    }
    // 无基类 struct 且方法非 open/override/abstract/static：固定静态确认。
    for (source, target) in [("movePoint", "Point.shift"), ("bumpPoint", "Point.bump")] {
        let caller = by_label
            .get(source)
            .and_then(|nodes| nodes.first())
            .unwrap();
        let target_node = by_label
            .get(target)
            .and_then(|nodes| nodes.first())
            .unwrap();
        assert!(method_edges.contains(&(caller.id.clone(), target_node.id.clone())));
        let edge = graph
            .edges
            .iter()
            .find(|e| {
                e.kind == EdgeKind::Calls
                    && e.source_id == caller.id
                    && e.target_id == target_node.id
            })
            .unwrap();
        assert_eq!(edge.properties["dispatch"], "static_unique");
        assert!(edge.properties["bindingBasis"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "closed_type_no_dynamic_dispatch"));
    }
    // Stage A1：struct 实现接口仍是不可继承的封闭类型，Shape.draw 现可确认。
    {
        let caller = by_label
            .get("paintShape")
            .and_then(|nodes| nodes.first())
            .unwrap();
        let target_node = by_label
            .get("Shape.draw")
            .and_then(|nodes| nodes.first())
            .unwrap();
        let edge = graph
            .edges
            .iter()
            .find(|e| {
                e.kind == EdgeKind::Calls
                    && e.source_id == caller.id
                    && e.target_id == target_node.id
            })
            .expect("closed struct with interface base should confirm Shape.draw");
        assert_eq!(edge.properties["dispatch"], "static_unique");
        assert_eq!(edge.properties["confidence"].as_f64(), Some(0.85));
        assert!(edge.properties["bindingBasis"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "closed_type_no_dynamic_dispatch"));
    }
    // 构造调用由既有引用解析器产生 CALLS，不混入方法确认，端点完整。
    let oracle = oracle();
    for row in oracle["constructorCalls"].as_array().unwrap() {
        let source = row["source"].as_str().unwrap();
        let target = row["target"].as_str().unwrap();
        let caller = by_label
            .get(source)
            .and_then(|nodes| nodes.first())
            .unwrap_or_else(|| panic!("missing constructor caller {source}"));
        let target_node = by_label
            .get(target)
            .and_then(|nodes| nodes.first())
            .unwrap_or_else(|| panic!("missing class target {target}"));
        let edge = graph
            .edges
            .iter()
            .find(|e| {
                e.kind == EdgeKind::Calls
                    && e.source_id == caller.id
                    && e.target_id == target_node.id
            })
            .unwrap_or_else(|| {
                panic!("missing constructor CALLS {source} -> {target}");
            });
        assert_eq!(edge.properties["reason"], "cangjie-function-call");
        assert_eq!(
            edge.properties["confidence"].as_f64(),
            row["confidence"].as_f64()
        );
    }
}

#[test]
fn failed_file_same_package_blocks_method_confirmation() {
    let root = std::env::temp_dir().join(format!("cl-method-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='failed'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let types = "package demo\npublic class Sender {\n public func push(v: Int64): Unit {}\n}\n";
    let main = "package demo\npublic func use(s: Sender): Unit { s.push(1) }\n";
    std::fs::write(root.join("src/types.cj"), types).unwrap();
    std::fs::write(root.join("src/main.cj"), main).unwrap();
    let clean = inspect_cangjie_project(&root).unwrap();
    assert!(clean.analysis.complete);
    let count = |g: &gitnexus_cangjie::graph::CangjieGraphOutput| {
        g.edges
            .iter()
            .filter(|e| {
                e.kind == EdgeKind::Calls && e.properties["reason"] == "cangjie-method-call"
            })
            .count()
    };
    assert_eq!(count(&clean), 1, "clean project should confirm method call");
    std::fs::write(
        root.join("src/broken.cj"),
        "package demo\nfunc broken( { class Sender { func push(v: Int64): Unit {} }\n",
    )
    .unwrap();
    let broken = inspect_cangjie_project(&root).unwrap();
    assert!(!broken.analysis.complete);
    assert_eq!(
        count(&broken),
        0,
        "failed file that may declare same package type/member must block confirmation"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn platform_split_confirms_per_platform_and_keeps_other_unresolved() {
    let graph = inspect_cangjie_project(&fixture_dir()).unwrap();
    let drive = graph
        .nodes
        .iter()
        .find(|n| n.label == "drivePlatform")
        .unwrap();
    let go_nodes: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.label == "PlatformBox.go")
        .collect();
    assert_eq!(go_nodes.len(), 2, "two platform branches expected");
    let edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.source_id == drive.id)
        .collect();
    assert_eq!(edges.len(), 2);
    let platforms: BTreeSet<String> = edges
        .iter()
        .flat_map(|e| {
            e.properties["platforms"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap().to_string())
        })
        .collect();
    assert_eq!(
        platforms,
        BTreeSet::from(["Linux".to_string(), "Windows".to_string()])
    );
    let sites = drive.properties["unresolvedCalls"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(sites.len(), 1, "unlisted platforms keep a residual site");
    let partitions = sites[0]["platformPartitions"].as_array().unwrap();
    assert!(partitions.iter().any(|p| {
        p["platforms"]
            .as_array()
            .is_some_and(|ps| ps.iter().any(|k| k == "<other>"))
            && p["status"] == "unresolved"
    }));
}

#[test]
fn platform_unknown_and_disjoint_conditions_do_not_confirm() {
    let graph = inspect_cangjie_project(&fixture_dir()).unwrap();
    let method_edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.properties["reason"] == "cangjie-method-call")
        .collect();
    let by_id: BTreeMap<&str, &gitnexus_cangjie::graph::GraphNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    for label in ["complexCaller", "linuxCallsWindowsOnly"] {
        let caller = graph
            .nodes
            .iter()
            .find(|n| n.label == label)
            .unwrap_or_else(|| panic!("missing {label}"));
        assert!(
            !method_edges.iter().any(|e| e.source_id == caller.id),
            "unknown/disjoint platform condition must not produce CALLS: {label}"
        );
        let site = &caller.properties["unresolvedCalls"][0];
        if label == "complexCaller" {
            assert_eq!(site["platformStatus"], "unknown");
            assert_eq!(site["confirmationBlocked"], "platform_condition_unknown");
        }
        let _ = by_id;
    }
}

#[test]
fn bulk_bind_range_text_session_has_no_false_empty_and_is_deterministic() {
    let root = std::env::temp_dir().join(format!("cl-bulk-session-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='bulk'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/session.cj"),
        "package demo\npublic class Session {\n public func bindRangeTextSession(start: Int64): Unit {}\n}\n",
    )
    .unwrap();
    for chunk in 0..12 {
        let mut body = String::from("package demo\n");
        for i in 0..10 {
            let n = chunk * 10 + i;
            body.push_str(&format!(
                "public func use{n}(s: Session): Unit {{ s.bindRangeTextSession({n}) }}\n"
            ));
        }
        std::fs::write(root.join(format!("src/use{chunk}.cj")), body).unwrap();
    }
    // 未知接收者：不得确认，但必须保留候选/未归属位置而不是假空。
    let mut unknown = String::from("package demo\npublic func unknownCallers(): Unit {\n");
    for i in 0..10 {
        unknown.push_str(&format!(
            " let s{i} = factory()\n s{i}.bindRangeTextSession(1)\n"
        ));
    }
    unknown.push_str("}\n");
    std::fs::write(root.join("src/unknown.cj"), unknown).unwrap();

    let first = inspect_cangjie_project(&root).unwrap();
    let second = inspect_cangjie_project(&root).unwrap();
    assert_eq!(
        serde_json::to_string(&first).unwrap(),
        serde_json::to_string(&second).unwrap(),
        "graph output must be deterministic"
    );
    let ids: HashSet<&str> = first.nodes.iter().map(|n| n.id.as_str()).collect();
    for edge in &first.edges {
        assert!(ids.contains(edge.source_id.as_str()));
        assert!(ids.contains(edge.target_id.as_str()));
    }
    let target = first
        .nodes
        .iter()
        .find(|n| n.label == "Session.bindRangeTextSession")
        .unwrap();
    let confirmed = first
        .edges
        .iter()
        .filter(|e| {
            e.kind == EdgeKind::Calls
                && e.target_id == target.id
                && e.properties["reason"] == "cangjie-method-call"
        })
        .count();
    assert_eq!(confirmed, 120, "100% supported direct static recall");
    let candidate_sites: usize = first
        .nodes
        .iter()
        .filter_map(|n| n.properties["unresolvedCalls"].as_array())
        .flatten()
        .filter(|s| {
            s["expression"]
                .as_str()
                .is_some_and(|e| e.contains("bindRangeTextSession"))
        })
        .count();
    assert_eq!(
        candidate_sites, 10,
        "unknown receiver calls remain candidate/unattributed (not confirmed, not false-empty)"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn oversized_file_is_skipped_before_read_and_marks_coverage_incomplete() {
    use gitnexus_cangjie::graph::{inspect_cangjie_project_with_limits, AnalysisLimits};
    let root = std::env::temp_dir().join(format!("cl-oversize-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='oversize'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.cj"),
        "package demo\npublic func keep(): Unit {}\n",
    )
    .unwrap();
    let huge = format!(
        "package demo\npublic func huge(): Unit {{}}\n// SECRET_SOURCE_MARKER {}\n",
        "x".repeat(4096)
    );
    std::fs::write(root.join("src/huge.cj"), &huge).unwrap();
    let graph = inspect_cangjie_project_with_limits(
        &root,
        &AnalysisLimits {
            max_file_bytes: 256,
            max_total_bytes: 1024 * 1024,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!graph.analysis.complete);
    let failed = graph
        .analysis
        .failed_files
        .iter()
        .find(|f| f.file == "src/huge.cj")
        .expect("oversized file must be diagnosed");
    assert_eq!(failed.stage, "size-limit");
    assert!(failed.reason.contains("exceeds configured max_file_bytes"));
    assert!(!failed.reason.contains("SECRET_SOURCE_MARKER"));
    assert!(!graph
        .analysis
        .reasons
        .join(" ")
        .contains("SECRET_SOURCE_MARKER"));
    assert!(!graph.nodes.iter().any(|n| n.label == "huge"));
    assert!(graph.nodes.iter().any(|n| n.label == "keep"));

    // total read budget: second file rejected with total-size-limit before read
    let root2 = std::env::temp_dir().join(format!("cl-total-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root2);
    std::fs::create_dir_all(root2.join("src")).unwrap();
    std::fs::write(
        root2.join("cjpm.toml"),
        "[package]\nname='budget'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let one = "package demo\npublic func first(): Unit {}\n";
    std::fs::write(root2.join("src/a.cj"), one).unwrap();
    std::fs::write(root2.join("src/b.cj"), one.replace("first", "second")).unwrap();
    let graph2 = inspect_cangjie_project_with_limits(
        &root2,
        &AnalysisLimits {
            max_file_bytes: 1024,
            max_total_bytes: (one.len() as u64) + 4,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!graph2.analysis.complete);
    assert!(graph2
        .analysis
        .failed_files
        .iter()
        .any(|f| f.stage == "total-size-limit"));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&root2);
}

#[test]
fn memory_budget_and_parallel_parse_budget_are_configurable_and_bounded() {
    use gitnexus_cangjie::graph::{inspect_cached_limits, AnalysisLimits, ReuseStats};
    let root = std::env::temp_dir().join(format!("cl-mem-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='membudget'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let mut total = 0usize;
    for i in 0..6 {
        let body = format!("package demo\npublic func fn{i}(): Int64 {{ return {i} }}\n");
        total += body.len();
        std::fs::write(root.join(format!("src/f{i}.cj")), body).unwrap();
    }
    let sequential = {
        let mut stats = ReuseStats::default();
        inspect_cached_limits(
            &root,
            |_, _| {},
            None,
            &mut stats,
            &AnalysisLimits {
                max_file_bytes: 4096,
                max_total_bytes: 1024 * 1024,
                max_parallel_parses: 1,
                max_memory_bytes: 1024 * 1024,
            },
        )
        .unwrap()
    };
    let mut parallel_stats = ReuseStats::default();
    let parallel = inspect_cached_limits(
        &root,
        |_, _| {},
        None,
        &mut parallel_stats,
        &AnalysisLimits {
            max_file_bytes: 4096,
            max_total_bytes: 1024 * 1024,
            max_parallel_parses: 3,
            max_memory_bytes: 1024 * 1024,
        },
    )
    .unwrap();
    assert_eq!(parallel_stats.max_parallel_parses, 3);
    assert!(
        parallel_stats.parallel_parses_used >= 2 && parallel_stats.parallel_parses_used <= 3,
        "effective parallelism must stay within configured cap: {parallel_stats:?}"
    );
    assert!(parallel.analysis.complete);
    assert_eq!(
        serde_json::to_string(&sequential).unwrap(),
        serde_json::to_string(&parallel).unwrap(),
        "parallel parse must be output-deterministic and equal to sequential"
    );

    // memory budget: 第二文件在读取前被 memory-limit 跳过，覆盖不完整但峰值不越界。
    let root2 = std::env::temp_dir().join(format!("cl-mem-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root2);
    std::fs::create_dir_all(root2.join("src")).unwrap();
    std::fs::write(
        root2.join("cjpm.toml"),
        "[package]\nname='memlimit'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let first = "package demo\npublic func first(): Unit {}\n";
    let second = "package demo\npublic func second(): Unit {}\n";
    std::fs::write(root2.join("src/a.cj"), first).unwrap();
    std::fs::write(root2.join("src/b.cj"), second).unwrap();
    let mem_limit = first.len() as u64 + 4;
    let mut mem_stats = ReuseStats::default();
    let limited = inspect_cached_limits(
        &root2,
        |_, _| {},
        None,
        &mut mem_stats,
        &AnalysisLimits {
            max_file_bytes: 1024,
            max_total_bytes: 1024 * 1024,
            max_parallel_parses: 1,
            max_memory_bytes: mem_limit,
        },
    )
    .unwrap();
    assert!(!limited.analysis.complete);
    assert!(limited
        .analysis
        .failed_files
        .iter()
        .any(|f| f.stage == "memory-limit"));
    assert!(mem_stats.peak_in_memory_source_bytes <= mem_limit);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&root2);
}

#[test]
fn free_function_call_properties_still_include_existing_confidence_and_reason() {
    // 旧自由函数行为不退化：本 fixture 中无自由函数同名冲突时仍产原 reason/confidence。
    let root = std::env::temp_dir().join(format!("cl-free-fn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='freefn'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.cj"),
        "package demo\nfunc target(): Unit {}\nfunc caller(): Unit { target() }\n",
    )
    .unwrap();
    let graph = inspect_cangjie_project(&root).unwrap();
    let edge = graph
        .edges
        .iter()
        .find(|e| {
            e.kind == EdgeKind::Calls
                && e.target_id.contains("target")
                && e.source_id.contains("caller")
        })
        .expect("free function CALLS must remain");
    assert_eq!(edge.properties["reason"], "cangjie-function-call");
    assert_eq!(edge.properties["confidence"].as_f64(), Some(0.80));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn parse_failed_file_exposes_bounded_syntax_only_call_sites_and_keeps_gap() {
    let root = std::env::temp_dir().join(format!("cl-parse-fallback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.cj"),
        "package demo\nfunc api(x: Int64): Int64 { return x }\n",
    )
    .unwrap();
    // 最小化真实形状：调用含双逗号 `,,` 属真正残缺语法，解析恢复不会放行，但文本调用点仍可高把握定位。
    // （注意：`,)` 尾逗号已由 continuation 恢复支持，不再用于构造 parse-failed 样本。）
    std::fs::write(
        root.join("src/broken_test.cj"),
        "package demo\nfunc run(window: W): Unit {\n    // window.api(1,)\n    let s = \"window.api(2,)\"\n    let v = window.api(3,,)\n}\n",
    )
    .unwrap();
    let graph = inspect_cangjie_project(&root).expect("inspect temp project");
    assert!(!graph.analysis.complete);
    assert_eq!(graph.analysis.failed_files.len(), 1);
    assert_eq!(graph.analysis.failed_files[0].file, "src/broken_test.cj");
    assert_eq!(graph.analysis.failed_files[0].stage, "parse");
    let sites: Vec<_> = graph
        .syntax_only_call_sites
        .iter()
        .filter(|s| s["member"] == "api")
        .collect();
    assert_eq!(sites.len(), 1, "{:?}", graph.syntax_only_call_sites);
    assert_eq!(sites[0]["file"], "src/broken_test.cj");
    assert_eq!(sites[0]["line"], 5);
    assert_eq!(sites[0]["basis"], "parse_failed_syntax_only");
    assert_eq!(sites[0]["confirmed"], false);
    assert_eq!(sites[0]["receiverInferred"], false);
    // 失败文件不能产生任何 CALLS 边或符号节点。
    assert!(graph.edges.iter().all(|e| e.kind != EdgeKind::Calls));
    assert!(graph
        .nodes
        .iter()
        .all(|n| n.properties["sourcePath"] != "src/broken_test.cj"));
    let _ = std::fs::remove_dir_all(&root);
}
