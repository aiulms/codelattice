#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::graph::inspect_cangjie_project;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

fn graph() -> Value {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/cangjie/editor-analysis-regression");
    serde_json::to_value(inspect_cangjie_project(&root).expect("fixture analysis")).unwrap()
}

#[test]
fn calls_are_distinct_from_type_uses_and_method_dispatch() {
    let graph = graph();
    assert_eq!(graph["analysis"]["complete"], true);
    let calls: BTreeSet<_> = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["kind"] == "calls")
        .map(|edge| {
            (
                edge["sourceId"].as_str().unwrap(),
                edge["targetId"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        calls,
        BTreeSet::from([
            (
                "sym:src/main.cj:Function:caller#0",
                "sym:src/main.cj:Function:target#0",
            ),
            (
                "sym:src/main.cj:Function:make#0",
                "sym:src/main.cj:Class:Value",
            ),
        ]),
        "only resolved direct calls and constructors belong in CALLS"
    );
    assert!(graph["edges"].as_array().unwrap().iter().any(|edge| {
        edge["kind"] == "uses"
            && edge["sourceId"] == "sym:src/main.cj:Function:typed#1"
            && edge["targetId"] == "sym:src/main.cj:Class:Value"
    }));
}

#[test]
fn call_edges_keep_resolution_evidence_and_existing_endpoints() {
    let graph = graph();
    let ids: BTreeSet<_> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    let calls: Vec<_> = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["kind"] == "calls")
        .collect();
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert!(ids.contains(call["sourceId"].as_str().unwrap()));
        assert!(ids.contains(call["targetId"].as_str().unwrap()));
        assert_eq!(call["properties"]["reason"], "cangjie-function-call");
        assert_eq!(call["properties"]["confidence"].as_f64(), Some(0.80));
    }
}
