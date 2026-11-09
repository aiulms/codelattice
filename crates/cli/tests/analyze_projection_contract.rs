//! analyze symbols/modules 投影契约回归。
//!
//! 核心 RED：portable-smoke 完整图有 22 个仓颉符号，但 symbols/modules
//! profile 曾经返回 0。本文件同时约束集合、字段、分页并集、可见性和
//! Rust 兼容性，避免只断言“返回非空”。

use assert_cmd::Command;
use serde_json::Value;
use std::collections::BTreeSet;

fn fixture(relative: &str) -> String {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    format!("{manifest_dir}/../../fixtures/{relative}")
}

fn run_json(args: &[&str]) -> Value {
    let assert = Command::cargo_bin("codelattice")
        .expect("codelattice binary")
        .args(args)
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).expect("utf8 stdout");
    serde_json::from_str(&stdout).expect("stdout must be valid JSON")
}

fn symbol_ids(symbols: &[Value]) -> BTreeSet<String> {
    symbols
        .iter()
        .map(|symbol| {
            symbol["id"]
                .as_str()
                .expect("symbol id must be a string")
                .to_string()
        })
        .collect()
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn cangjie_symbols_profile_matches_full_graph_exactly() {
    let root = fixture("cangjie/portable-smoke");
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "full",
    ]);
    let full_ids: BTreeSet<String> = full["graph"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| {
            node["kind"].as_str() == Some("symbol") || node["label"].as_str() == Some("symbol")
        })
        .map(|node| node["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(full["summary"]["symbolCount"].as_u64(), Some(22));
    assert_eq!(full_ids.len(), 22);

    let symbols = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let projected = symbols["symbols"].as_array().unwrap();
    assert_eq!(projected.len(), 22);
    assert_eq!(
        symbol_ids(projected),
        full_ids,
        "projection must not drop/dup symbols"
    );
    assert_eq!(symbols["counts"]["beforeFilters"].as_u64(), Some(22));
    assert_eq!(symbols["counts"]["afterFilters"].as_u64(), Some(22));
    assert_eq!(symbols["counts"]["unknownVisibility"].as_u64(), Some(0));
    assert_eq!(symbols["coverage"]["symbolsWithoutFile"].as_u64(), Some(0));
    assert_eq!(symbols["match"]["status"], "matches");
    assert_eq!(symbols["capability"]["status"], "supported");

    for symbol in projected {
        assert!(
            !symbol["name"].as_str().unwrap_or("").is_empty(),
            "empty name: {symbol}"
        );
        assert!(
            !symbol["kind"].as_str().unwrap_or("").is_empty(),
            "empty kind: {symbol}"
        );
        assert!(
            !symbol["file"].as_str().unwrap_or("").is_empty(),
            "empty file: {symbol}"
        );
        assert!(symbol["line"].as_u64().is_some(), "missing line: {symbol}");
    }
    let kinds: BTreeSet<&str> = projected
        .iter()
        .filter_map(|symbol| symbol["kind"].as_str())
        .collect();
    assert!(kinds.contains("class"));
    assert!(kinds.contains("struct"));
    assert!(kinds.contains("enum"));
    assert!(kinds.contains("interface"));
    assert!(kinds.contains("type-alias"));
    assert!(kinds.contains("init"));
    assert!(kinds.contains("method"));
    assert!(kinds.contains("function"));
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn cangjie_public_only_is_exact_effective_visibility_set() {
    let root = fixture("cangjie/portable-smoke");
    let public = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--public-only",
        "--profile-page-size",
        "0",
    ]);
    let symbols = public["symbols"].as_array().unwrap();
    assert_eq!(symbols.len(), 18, "symbols: {symbols:?}");
    assert_eq!(public["counts"]["beforeFilters"].as_u64(), Some(22));
    assert_eq!(public["counts"]["afterFilters"].as_u64(), Some(18));
    let names: BTreeSet<&str> = symbols
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    for expected in [
        "add",
        "multiply",
        "Calculator",
        "Calculator.compute",
        "Measurable.measure",
        "Point",
        "Point.init",
        "MultiInitClass.init",
    ] {
        assert!(
            names.contains(expected),
            "missing public {expected}: {names:?}"
        );
    }
    for absent in ["App", "App.init", "helper", "main"] {
        assert!(!names.contains(absent), "non-public leaked: {absent}");
    }
    assert!(
        symbols
            .iter()
            .all(|symbol| symbol["visibility"].as_str() == Some("public")),
        "public-only must only contain effective public"
    );
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn cangjie_modules_group_by_file_and_account_for_every_symbol() {
    let root = fixture("cangjie/portable-smoke");
    let modules = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "modules",
        "--profile-page-size",
        "0",
    ]);
    let rows = modules["modules"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "rows: {rows:?}");
    assert_eq!(modules["moduleGrouping"], "file");
    let mut total = 0;
    let mut public = 0;
    for row in rows {
        assert!(!row["module"].as_str().unwrap_or("").is_empty());
        total += row["symbolCount"].as_u64().unwrap();
        public += row["publicSymbolCount"].as_u64().unwrap();
        assert_eq!(row["fileCount"].as_u64(), Some(1));
    }
    assert_eq!(total, 22);
    assert_eq!(public, 18);
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn cangjie_pagination_union_equals_full_set_and_empty_page_is_distinct() {
    let root = fixture("cangjie/portable-smoke");
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let expected = symbol_ids(full["symbols"].as_array().unwrap());

    let mut page_ids = BTreeSet::new();
    let mut page = 0;
    loop {
        let page_arg = page.to_string();
        let value = run_json(&[
            "analyze",
            "--root",
            &root,
            "--language",
            "cangjie",
            "--profile",
            "symbols",
            "--profile-page",
            &page_arg,
            "--profile-page-size",
            "4",
        ]);
        let rows = value["symbols"].as_array().unwrap();
        for id in symbol_ids(rows) {
            assert!(page_ids.insert(id), "symbol duplicated across pages");
        }
        if !value["paging"]["hasMore"].as_bool().unwrap() {
            break;
        }
        page += 1;
        assert!(page < 10, "pagination did not terminate");
    }
    assert_eq!(page_ids, expected);

    let empty = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page",
        "99",
        "--profile-page-size",
        "4",
    ]);
    assert!(empty["symbols"].as_array().unwrap().is_empty());
    assert_eq!(empty["paging"]["totalItems"].as_u64(), Some(22));
    assert_eq!(empty["match"]["status"], "empty_page");
}

#[test]
fn rust_projection_remains_compatible() {
    let root = fixture("rust/portable-smoke");
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "full",
    ]);
    let full_count = full["summary"]["symbolCount"].as_u64().unwrap();
    assert_eq!(full_count, 9);

    let symbols = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let rows = symbols["symbols"].as_array().unwrap();
    assert_eq!(rows.len() as u64, full_count);
    assert_eq!(symbols["coverage"]["symbolsWithoutFile"].as_u64(), Some(0));
    for row in rows {
        assert!(!row["name"].as_str().unwrap_or("").is_empty());
        assert!(!row["kind"].as_str().unwrap_or("").is_empty());
        assert!(!row["file"].as_str().unwrap_or("").is_empty());
        assert!(row["line"].as_u64().is_some());
        assert!(matches!(
            row["visibility"].as_str(),
            Some("public" | "private" | "internal" | "protected" | "unknown")
        ));
    }

    let modules = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "modules",
        "--profile-page-size",
        "0",
    ]);
    let module_total: u64 = modules["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["symbolCount"].as_u64().unwrap())
        .sum();
    assert_eq!(module_total, full_count);
}

#[test]
fn real_empty_project_distinguishes_supported_zero_match() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"empty\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/lib.rs"), "").unwrap();
    let root = temp.path().to_string_lossy().to_string();

    let symbols = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    assert!(symbols["symbols"].as_array().unwrap().is_empty());
    assert_eq!(symbols["match"]["status"], "no_matches");
    assert_eq!(symbols["capability"]["status"], "supported");
    assert_eq!(symbols["counts"]["beforeFilters"].as_u64(), Some(0));

    let modules = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "modules",
        "--profile-page-size",
        "0",
    ]);
    assert!(modules["modules"].as_array().unwrap().is_empty());
    assert_eq!(modules["match"]["status"], "no_matches");
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn inspect_and_analyze_file_lists_are_explained_by_diff() {
    let root = fixture("cangjie/portable-smoke");
    let inspect = run_json(&["inspect", "--root", &root, "--format", "json"]);
    assert_eq!(inspect["fileScope"]["grouping"], "relative-path");
    assert_eq!(inspect["completeness"]["complete"].as_bool(), Some(true));
    let inspect_files: BTreeSet<String> = inspect["sourceFilesByLanguage"]["cangjie"]
        .as_array()
        .expect("inspect should expose cangjie source files")
        .iter()
        .map(|file| file.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        inspect_files,
        BTreeSet::from([
            "src/lib/math.cj".to_string(),
            "src/lib/types.cj".to_string(),
            "src/main.cj".to_string(),
        ])
    );

    let symbols = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let scope = &symbols["fileScope"];
    let analyzed: BTreeSet<String> = scope["analyzedFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file.as_str().unwrap().to_string())
        .collect();
    assert_eq!(analyzed, inspect_files);
    assert!(scope["onlyInScan"].as_array().unwrap().is_empty());
    assert!(scope["onlyInAnalysis"].as_array().unwrap().is_empty());
    assert_eq!(scope["scanComplete"].as_bool(), Some(true));
    assert!(scope["explanation"]
        .as_str()
        .unwrap_or("")
        .contains("not forced to match"));
}

#[test]
fn file_scope_reports_gitignored_file_as_only_in_analysis() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"ignore-demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/lib.rs"), "pub fn visible_fn() {}\n").unwrap();
    std::fs::write(temp.path().join("ignored.rs"), "pub fn ignored_fn() {}\n").unwrap();
    std::fs::write(temp.path().join(".gitignore"), "ignored.rs\n").unwrap();
    let root = temp.path().to_string_lossy().to_string();

    let symbols = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let scope = &symbols["fileScope"];
    let analyzed: BTreeSet<String> = scope["analyzedFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file.as_str().unwrap().to_string())
        .collect();
    let visible: BTreeSet<String> = scope["visibleSourceFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file.as_str().unwrap().to_string())
        .collect();
    // 该文件位于 package 根、不属于任何 target：语言分析从未读取/解析它，
    // 因此只能进 skippedFiles，不能因“可读”被反推成 analyzed。ignored 与
    // no-ownership 是两条独立事实，fileScope 必须同时如实表达。
    assert!(!analyzed.contains("ignored.rs"));
    assert!(!visible.contains("ignored.rs"));
    assert!(
        scope["onlyInAnalysis"].as_array().unwrap().is_empty(),
        "unanalyzed file must not be reported as only-in-analysis"
    );
    let skipped: Vec<&serde_json::Value> =
        scope["skippedFiles"].as_array().unwrap().iter().collect();
    assert!(
        skipped.iter().any(|entry| {
            entry["file"] == "ignored.rs"
                && entry["stage"] == "extract"
                && entry["reason"] == "no-package-ownership"
        }),
        "skipped input must be accounted explicitly: {skipped:?}"
    );
    assert!(scope["onlyInScan"].as_array().unwrap().is_empty());
    assert_eq!(scope["scanComplete"].as_bool(), Some(true));
}
