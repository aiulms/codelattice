use super::tests::shared_graph_fixture;
use super::*;

fn insert_fixture(cache: &mut McpCache, i: usize) {
    let root = format!("/fixture/{i}");
    let value = shared_graph_fixture();
    cache.insert_memory_entry(
        CacheKey {
            root: root.clone(),
            language: "rust".into(),
            strict: false,
        },
        Arc::new(value.clone()),
        Arc::new(GraphView::build(&value)),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        Path::new(&root),
        1,
        Value::Null,
        vec![],
    );
}

#[test]
fn memory_limits_restore_and_replace() {
    let mut cache = McpCache::new();
    for i in (0..20).chain([19]) {
        insert_fixture(&mut cache, i);
    }
    assert_eq!(cache.entries.len(), 16);
    assert_eq!(cache.total_evictions, 4);
}
#[test]
fn memory_limits_warm_baseline() {
    use gitnexus_analysis_engine::dag::{AnalysisArtifact, AnalysisStage, ArtifactSemantics};
    let dir = tempfile::tempdir().unwrap();
    let mut result = SerializableResult {
        total_tasks: 1,
        completed: 1,
        failed: 0,
        total_duration_ms: 0,
        stage_times: HashMap::new(),
        executor_mode: "project-once".into(),
        artifacts: vec![AnalysisArtifact {
            schema_version: "1.0".into(),
            task_id: "fixture".into(),
            stage: AnalysisStage::Merge,
            language: "rust".into(),
            unit_id: "__project__".into(),
            cache_key: None,
            data: json!({"analyzeValue":shared_graph_fixture()}),
            error: None,
            duration_ms: 0,
            generated_from: ArtifactSemantics::default(),
        }],
    };
    let (mut entry, _) =
        build_warm_cache_entry_from_result(dir.path(), "rust", &mut result).unwrap();
    assert!(Arc::ptr_eq(
        &entry.analyze_result,
        &entry.baseline_analyze_result
    ));
    entry.reweigh();
    let initial = entry.estimated_bytes;
    graph_view_arc_mut(&mut entry.graph_view)
        .nodes_by_id
        .remove("symbol:fixture::foo");
    finalize_delta_snapshot(&mut entry, "fixture");
    entry.reweigh();
    assert!(entry.estimated_bytes > initial);
    assert_eq!(*entry.baseline_analyze_result, shared_graph_fixture());
    assert_eq!(
        entry.analyze_result["graph"]["nodes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn memory_limits_byte_budget_and_singleton() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    let first = cache.entries.keys().next().unwrap().clone();
    // 模拟刚好达到预算，下一次插入即应触发字节淘汰，无需分配大图。
    cache.entries.get_mut(&first).unwrap().estimated_bytes = memory::BUDGET;
    insert_fixture(&mut cache, 2);
    assert!(!cache.entries.contains_key(&first));
    let current = cache.entries.keys().next().unwrap().clone();
    cache.entries.get_mut(&current).unwrap().estimated_bytes = memory::BUDGET + 1;
    cache.trim(&current);
    assert!(cache.entries.contains_key(&current));
    assert_eq!(cache.total_evictions, 1);
    cache.clear(None, None, "memory");
    assert_eq!(cache.memory_bytes(), 0);
}

#[test]
fn memory_limits_busy_and_locked_cache_survive_idle_tick() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    let cache = Mutex::new(cache);
    let mut timer = memory::IdleTimer::new();
    timer.expire_for_test();
    timer.tick(&cache, true);
    timer.tick(&cache, false);
    assert_eq!(cache.lock().unwrap().entries.len(), 1);
    timer.expire_for_test();
    let lock = cache.lock().unwrap();
    timer.tick(&cache, false);
    assert_eq!(lock.entries.len(), 1);
    drop(lock);
    timer.tick(&cache, false);
    let cache = cache.lock().unwrap();
    assert_eq!(cache.memory_bytes(), 0);
    assert_eq!(cache.total_evictions, 1);
}

/// 空闲清理必须连同 `scoped_views` 一起释放：带排除前缀的真实有界工具查询
/// 生成的派生 `GraphView` 与过滤 JSON 在 idle tick 后 `Weak::upgrade()` 必须为 `None`。
#[test]
fn idle_clear_drops_scoped_views_and_releases_bounded_query_refs() {
    let fixture = tempfile::tempdir().expect("temp fixture");
    let root = fixture.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("artifacts")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"scoped-idle-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn target_fn() {}\npub fn helper_fn() {}\n",
    )
    .unwrap();
    std::fs::write(root.join("artifacts/gen.rs"), "pub fn target_fn_gen() {}\n").unwrap();

    let canonical = root.canonicalize().unwrap();
    let raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 3, "nodeCount": 3, "edgeCount": 1},
        "graph": {
            "nodes": [
                {"id": "a", "kind": "function", "label": "target_fn", "properties": {"sourcePath": "src/lib.rs", "name": "target_fn", "symbolKind": "function", "lineStart": 1, "lineEnd": 1}},
                {"id": "b", "kind": "function", "label": "helper_fn", "properties": {"sourcePath": "src/lib.rs", "name": "helper_fn", "symbolKind": "function", "lineStart": 2, "lineEnd": 2}},
                {"id": "c", "kind": "function", "label": "target_fn_gen", "properties": {"sourcePath": "artifacts/gen.rs", "name": "target_fn_gen", "symbolKind": "function", "lineStart": 1, "lineEnd": 1}}
            ],
            "edges": [{"type": "CALLS", "source": "a", "target": "b"}],
            "diagnostics": []
        }
    });

    let mut cache = McpCache::ephemeral();
    let file_mtimes = scan_file_mtimes(&canonical, "rust");
    let manifest_hashes = compute_manifest_hashes(&canonical);
    let docs_mtimes: HashMap<String, u64> = file_mtimes
        .iter()
        .filter(|(p, _)| p.ends_with(".md"))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let scheduler = build_scheduler_metadata(&canonical, "rust", false, None, None);
    let base_result = Arc::new(raw);
    let base_gv = Arc::new(GraphView::build(&base_result));
    let base_result_weak = Arc::downgrade(&base_result);
    cache.insert_memory_entry(
        CacheKey {
            root: canonical.to_string_lossy().to_string(),
            language: "rust".to_string(),
            strict: false,
        },
        Arc::clone(&base_result),
        Arc::clone(&base_gv),
        file_mtimes,
        manifest_hashes,
        docs_mtimes,
        &canonical,
        1,
        scheduler.value,
        scheduler.file_snapshot,
    );
    drop(base_result);
    drop(base_gv);

    // 真实有界查询路径（非绕过 scoped 缓存的 symbol_search）：排除 artifacts 目录。
    let params = json!({
        "root": canonical.to_string_lossy(),
        "language": "rust",
        "name": "target_fn",
        "sourceBoundaryExcludedPrefixes": ["artifacts"],
    });
    let res = handle_symbol_context(&mut cache, &params).expect("bounded symbol_context");
    // handle_symbol_context 返回 MCP content 信封，内层 text 为 JSON 结果。
    let inner: Value =
        serde_json::from_str(res["content"][0]["text"].as_str().expect("content text"))
            .expect("inner json");
    assert_eq!(inner["matchCount"].as_u64(), Some(1), "{inner}");
    assert_eq!(
        inner["selected"]["file"].as_str(),
        Some("src/lib.rs"),
        "{inner}"
    );
    assert_eq!(
        inner["scopeSelection"]["excludedSourcePrefixes"],
        json!(["artifacts"]),
        "{inner}"
    );
    assert_eq!(
        cache.scoped_views.len(),
        1,
        "bounded query must populate scoped_views"
    );
    assert!(cache.scoped_views.bytes() > 0);

    // 从缓存命中同一份派生 Arc，验证强引用确实由缓存持有，随后释放本地句柄。
    let (scoped_gv, scoped_result, _, _) =
        get_scoped_analysis(&mut cache, &canonical, "rust", &params).expect("cached scoped");
    assert!(!scoped_gv.nodes_by_id.contains_key("c"));
    assert!(scoped_gv.nodes_by_id.contains_key("a"));
    let scoped_gv_weak = Arc::downgrade(&scoped_gv);
    let scoped_res_weak = Arc::downgrade(&scoped_result);
    drop(scoped_gv);
    drop(scoped_result);
    assert!(scoped_gv_weak.upgrade().is_some());
    assert!(scoped_res_weak.upgrade().is_some());
    assert!(base_result_weak.upgrade().is_some());

    let shared = Mutex::new(cache);
    let mut timer = memory::IdleTimer::new();
    timer.expire_for_test();
    timer.tick(&shared, false);

    assert!(
        scoped_gv_weak.upgrade().is_none(),
        "idle clear must release scoped GraphView strong Arc"
    );
    assert!(
        scoped_res_weak.upgrade().is_none(),
        "idle clear must release scoped JSON strong Arc"
    );
    assert!(
        base_result_weak.upgrade().is_none(),
        "idle clear must release baseline JSON strong Arc"
    );
    let guard = shared.lock().unwrap();
    assert!(guard.entries.is_empty());
    assert_eq!(guard.scoped_views.len(), 0);
    assert_eq!(guard.scoped_views.bytes(), 0);
    assert_eq!(guard.memory_bytes(), 0);
}

/// `trim` 淘汰主缓存条目时必须同步释放关联派生视图，并将派生视图计入总字节预算。
#[test]
fn trim_eviction_drops_associated_scoped_views_and_enforces_total_budget() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    insert_fixture(&mut cache, 2);
    let key1 = CacheKey {
        root: "/fixture/1".into(),
        language: "rust".into(),
        strict: false,
    };
    let key2 = CacheKey {
        root: "/fixture/2".into(),
        language: "rust".into(),
        strict: false,
    };

    let b = ProjectSourceBoundary {
        excluded_prefixes: vec!["nonexistent_dir".to_string()],
        project_scope: None,
        explicit_prefixes: true,
    };
    let (base_gv, base_res, scoped_gv, scoped_res) = {
        let e1 = cache.entries.get(&key1).unwrap();
        let sg = Arc::new(e1.graph_view.scoped_to(&b));
        let sr = Arc::new(b.scope_analysis_result(&e1.analyze_result));
        (e1.graph_view.clone(), e1.analyze_result.clone(), sg, sr)
    };
    let scoped_gv_weak = Arc::downgrade(&scoped_gv);
    let scoped_res_weak = Arc::downgrade(&scoped_res);
    cache.scoped_views.put(
        scoped_cache::ScopedViewKey {
            root: key1.root.clone(),
            language: key1.language.clone(),
            source_fingerprint: "fp1".into(),
            boundary: scoped_cache::boundary_key(&b),
        },
        &base_gv,
        &base_res,
        scoped_gv,
        scoped_res,
        memory::BUDGET,
    );
    drop(base_gv);
    drop(base_res);
    assert!(cache.scoped_views.bytes() > 0);
    assert_eq!(
        cache.memory_bytes(),
        cache.entries_bytes() + cache.scoped_views.bytes()
    );

    // 制造字节预算压力触发 trim 淘汰 key1。
    cache.entries.get_mut(&key1).unwrap().estimated_bytes = memory::BUDGET;
    cache.trim(&key2);
    assert!(!cache.entries.contains_key(&key1));
    assert!(cache.entries.contains_key(&key2));
    assert_eq!(
        cache.scoped_views.len(),
        0,
        "trim must drop scoped views of evicted base entry"
    );
    assert!(scoped_gv_weak.upgrade().is_none());
    assert!(scoped_res_weak.upgrade().is_none());

    // 主条目未超条目数但派生视图挤占剩余预算时，trim 末尾的 enforce_budget 兜底淘汰派生视图。
    let (gv2, res2) = {
        let e2 = cache.entries.get(&key2).unwrap();
        (e2.graph_view.clone(), e2.analyze_result.clone())
    };
    let rem = memory::BUDGET.saturating_sub(cache.entries_bytes());
    cache.scoped_views.put(
        scoped_cache::ScopedViewKey {
            root: key2.root.clone(),
            language: key2.language.clone(),
            source_fingerprint: "fp2".into(),
            boundary: scoped_cache::boundary_key(&b),
        },
        &gv2,
        &res2,
        Arc::new(gv2.scoped_to(&b)),
        Arc::new(b.scope_analysis_result(&res2)),
        rem,
    );
    drop(gv2);
    drop(res2);
    cache.entries.get_mut(&key2).unwrap().estimated_bytes = memory::BUDGET - 64;
    cache.trim(&key2);
    assert_eq!(cache.scoped_views.len(), 0);
    assert_eq!(cache.memory_bytes(), memory::BUDGET - 64);
}

fn impact_key(root: &str, _symbol: &str, params_key: &str) -> scoped_cache::ImpactCacheKey {
    scoped_cache::ImpactCacheKey {
        root: root.to_string(),
        language: "rust".to_string(),
        source_fingerprint: "fp-1".to_string(),
        boundary: "{\"boundary\":\"b1\"}".to_string(),
        params_key: params_key.to_string(),
        env_key: String::new(),
    }
}

/// `ImpactResultCache` 字节计入 `memory_bytes()`，严格受 32 条与 4 MiB 上限约束并按 LRU 淘汰。
#[test]
fn impact_results_counted_bounded_lru_and_native_stamp_isolated() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    let key1 = CacheKey {
        root: "/fixture/1".into(),
        language: "rust".into(),
        strict: false,
    };
    let (base_gv, base_res) = {
        let e = cache.entries.get(&key1).unwrap();
        (e.graph_view.clone(), e.analyze_result.clone())
    };
    let base_entries_only = cache.memory_bytes();

    let out = Arc::new(json!({"symbol": "alpha", "risk": "LOW"}));
    let k1 = impact_key("/fixture/1", "alpha", r#"{"symbol":"alpha"}"#);
    cache.impact_results.put(
        k1.clone(),
        &base_gv,
        &base_res,
        out.clone(),
        "native-1".into(),
        Vec::new(),
    );
    assert_eq!(cache.impact_results.len(), 1);
    assert!(cache.impact_results.bytes() >= memory::json_heap(&out));
    assert_eq!(
        cache.memory_bytes(),
        base_entries_only + cache.impact_results.bytes(),
        "memory_bytes must include impact_results bytes"
    );

    // 正常命中 + Weak/Arc::ptr_eq ABA 校验 + native_stamp/initial_native_stamp 三重一致校验。
    let got = cache
        .impact_results
        .get(&k1, &base_gv, &base_res, "native-1", "native-1")
        .expect("hit with same base and native stamp");
    assert!(Arc::ptr_eq(&got, &out));
    assert!(cache
        .impact_results
        .get(&k1, &base_gv, &base_res, "native-2", "native-2")
        .is_none());
    assert_eq!(cache.impact_results.len(), 0, "native stamp 失配剔除旧项");

    // live_stamp == cached.native_stamp 但偏离建图 initial_native_stamp（图 A 头文件变 B）：绝不命中。
    cache.impact_results.put(
        k1.clone(),
        &base_gv,
        &base_res,
        out.clone(),
        "native-1".into(),
        Vec::new(),
    );
    assert!(cache
        .impact_results
        .get(&k1, &base_gv, &base_res, "native-1", "native-0-initial")
        .is_none());

    cache.impact_results.put(
        k1.clone(),
        &base_gv,
        &base_res,
        out.clone(),
        "native-1".into(),
        Vec::new(),
    );
    let other_gv = Arc::new(base_gv.scoped_to(&ProjectSourceBoundary::default()));
    assert!(cache
        .impact_results
        .get(&k1, &other_gv, &base_res, "native-1", "native-1")
        .is_none());

    // 32 条上限 + LRU：重新插入新 key，队首最久未使用项被淘汰，刚 get 的项保持新鲜。
    let mut small = scoped_cache::ImpactResultCache::default();
    for i in 0..(scoped_cache::MAX_IMPACT_RESULT_CACHE + 2) {
        let k = impact_key(
            "/fixture/1",
            &format!("s{i}"),
            &format!(r#"{{"symbol":"s{i}"}}"#),
        );
        small.put(
            k,
            &base_gv,
            &base_res,
            Arc::new(json!({"i": i})),
            "n".into(),
            Vec::new(),
        );
    }
    assert_eq!(small.len(), scoped_cache::MAX_IMPACT_RESULT_CACHE);
    assert!(small
        .get(
            &impact_key("/fixture/1", "s0", r#"{"symbol":"s0"}"#),
            &base_gv,
            &base_res,
            "n",
            "n",
        )
        .is_none());
    assert!(small
        .get(
            &impact_key(
                "/fixture/1",
                &format!("s{}", scoped_cache::MAX_IMPACT_RESULT_CACHE + 1),
                &format!(
                    r#"{{"symbol":"s{}"}}"#,
                    scoped_cache::MAX_IMPACT_RESULT_CACHE + 1
                ),
            ),
            &base_gv,
            &base_res,
            "n",
            "n",
        )
        .is_some());

    // 4 MiB 字节硬顶：单条约 300 KiB，最多容纳约 13 条即触发字节 LRU，而非等到 32 条。
    let big_out = Arc::new(json!({"padding": "x".repeat(300 * 1024)}));
    let mut bytes_cache = scoped_cache::ImpactResultCache::default();
    for i in 0..40 {
        bytes_cache.put(
            impact_key("/fixture/1", &format!("big{i}"), &format!("{i}")),
            &base_gv,
            &base_res,
            big_out.clone(),
            "n".into(),
            Vec::new(),
        );
        assert!(bytes_cache.bytes() <= scoped_cache::MAX_IMPACT_RESULT_BYTES);
    }
    assert!(
        bytes_cache.len() < scoped_cache::MAX_IMPACT_RESULT_CACHE,
        "4 MiB budget must evict before 32-entry count cap, len={}",
        bytes_cache.len()
    );
    assert!(bytes_cache.bytes() <= scoped_cache::MAX_IMPACT_RESULT_BYTES);
    assert!(bytes_cache.len() > 4);

    // 单条超过 4 MiB 直接跳过且不驱逐现有条目。
    let prev_len = bytes_cache.len();
    let prev_bytes = bytes_cache.bytes();
    bytes_cache.put(
        impact_key("/fixture/1", "huge", "huge"),
        &base_gv,
        &base_res,
        Arc::new(json!({"padding": "y".repeat(5 * 1024 * 1024)})),
        "n".into(),
        Vec::new(),
    );
    assert_eq!(bytes_cache.len(), prev_len);
    assert_eq!(bytes_cache.bytes(), prev_bytes);
}

/// 真实 `handle_impact_preview` 热缓存：重复调用命中、字节计入，IdleTimer::tick 后归零并释放强引用。
#[test]
fn impact_hot_cache_idle_tick_zeroes_and_releases_output_arc() {
    let fixture = tempfile::tempdir().expect("temp fixture");
    let root = fixture.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"impact-idle-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn alpha() {}\npub fn beta() {}\n",
    )
    .unwrap();
    let canonical = root.canonicalize().unwrap();

    let raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 2, "nodeCount": 2, "edgeCount": 1},
        "graph": {
            "nodes": [
                {"id": "alpha", "kind": "function", "label": "symbol", "properties": {"sourcePath": "src/lib.rs", "name": "alpha", "symbolKind": "function", "lineStart": 1, "lineEnd": 1}},
                {"id": "beta", "kind": "function", "label": "symbol", "properties": {"sourcePath": "src/lib.rs", "name": "beta", "symbolKind": "function", "lineStart": 2, "lineEnd": 2}}
            ],
            "edges": [{"type": "CALLS", "source": "alpha", "target": "beta", "properties": {"reason": "direct"}}],
            "diagnostics": [],
            "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
        },
        "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
    });
    let file_mtimes = scan_file_mtimes(&canonical, "rust");
    let manifest_hashes = compute_manifest_hashes(&canonical);
    let docs_mtimes: HashMap<String, u64> = file_mtimes
        .iter()
        .filter(|(p, _)| p.ends_with(".md"))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let scheduler = build_scheduler_metadata(&canonical, "rust", false, None, None);

    let mut cache = McpCache::ephemeral();
    let base_res = Arc::new(raw);
    let base_gv = Arc::new(GraphView::build(&base_res));
    let base_res_weak = Arc::downgrade(&base_res);
    cache.insert_memory_entry(
        CacheKey {
            root: canonical.to_string_lossy().to_string(),
            language: "rust".to_string(),
            strict: false,
        },
        base_res.clone(),
        base_gv.clone(),
        file_mtimes,
        manifest_hashes,
        docs_mtimes,
        &canonical,
        1,
        scheduler.value,
        scheduler.file_snapshot,
    );
    drop(base_res);
    drop(base_gv);

    let params = json!({
        "root": canonical.to_string_lossy(),
        "language": "rust",
        "symbol": "alpha",
        "compact": true,
    });
    let r1 = handle_impact_preview(&mut cache, &params).expect("first impact");
    assert_eq!(
        cache.impact_results.len(),
        1,
        "first call must populate impact_results: {r1}"
    );
    assert!(cache.impact_results.bytes() > 0);
    assert_eq!(
        cache.memory_bytes(),
        cache.entries_bytes() + cache.scoped_views.bytes() + cache.impact_results.bytes()
    );
    let hits_before = cache.impact_results.hits;
    let r2 = handle_impact_preview(&mut cache, &params).expect("second impact");
    assert_eq!(
        cache.impact_results.hits,
        hits_before + 1,
        "second identical call must hit ImpactResultCache"
    );
    let t1 = unwrap_tool_result(&r1);
    let t2 = unwrap_tool_result(&r2);
    for key in [
        "risk",
        "targetId",
        "confirmedCallerCount",
        "impactReport",
        "callEvidence",
    ] {
        assert_eq!(t1[key], t2[key], "cached semantic field {key} must match");
    }

    // 取出缓存中 output Arc 的 Weak 引用，验证 idle tick 释放缓存持有的强引用。
    let output_weak = cache.impact_results.last_output_weak().expect("one entry");
    assert!(output_weak.upgrade().is_some());

    let shared = Mutex::new(cache);
    let mut timer = memory::IdleTimer::new();
    timer.expire_for_test();
    timer.tick(&shared, false);

    let guard = shared.lock().unwrap();
    assert_eq!(guard.impact_results.len(), 0);
    assert_eq!(guard.impact_results.bytes(), 0);
    assert_eq!(guard.scoped_views.len(), 0);
    assert_eq!(guard.memory_bytes(), 0);
    assert!(
        output_weak.upgrade().is_none(),
        "idle clear must release cached output Arc"
    );
    assert!(
        base_res_weak.upgrade().is_none(),
        "idle clear must release baseline JSON Arc"
    );
}

/// `trim` 淘汰主缓存条目时按结构化 (root, language) 100% 移除其关联 `impact_results` 字节，保留未淘汰条目。
#[test]
fn trim_removes_impact_results_of_evicted_bases() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    insert_fixture(&mut cache, 2);
    let key1 = CacheKey {
        root: "/fixture/1".into(),
        language: "rust".into(),
        strict: false,
    };
    let key2 = CacheKey {
        root: "/fixture/2".into(),
        language: "rust".into(),
        strict: false,
    };

    let evict_specs = [
        ("/fixture/1", "rust", "alpha"),
        ("/fixture/1", "cangjie", "beta"),
        ("/fixture/1-sub", "rust", "gamma"),
        ("/fixture/1", "rust", "delta"),
        ("/fixture/2", "rust", "epsilon"),
    ];
    let mut inserted: Vec<(
        scoped_cache::ImpactCacheKey,
        Arc<GraphView>,
        Arc<Value>,
        Arc<Value>,
    )> = Vec::new();
    for (idx, (root, lang, tag)) in evict_specs.iter().enumerate() {
        let (gv, res) = match lang.to_string().as_str() {
            "rust" if *root == "/fixture/1" => {
                let e = cache.entries.get(&key1).unwrap();
                (e.graph_view.clone(), e.analyze_result.clone())
            }
            "rust" if *root == "/fixture/2" => {
                let e = cache.entries.get(&key2).unwrap();
                (e.graph_view.clone(), e.analyze_result.clone())
            }
            _ => {
                let r = Arc::new(shared_graph_fixture());
                (Arc::new(GraphView::build(&r)), r)
            }
        };
        let mut k = impact_key(root, tag, &format!("{{\"root\":\"{root}\"}}\0{idx}"));
        k.language = (*lang).to_string();
        let payload =
            Arc::new(json!({"tag": tag, "root": root, "lang": lang, "pad": "z".repeat(80_000)}));
        cache.impact_results.put(
            k.clone(),
            &gv,
            &res,
            Arc::clone(&payload),
            "n".into(),
            Vec::new(),
        );
        inserted.push((k, gv, res, payload));
    }
    assert_eq!(cache.impact_results.len(), evict_specs.len());
    let total_before = cache.impact_results.bytes();
    assert!(total_before > 400_000);

    // 制造预算压力淘汰 key1（/fixture/1, rust；current = key2）。
    cache.entries.get_mut(&key1).unwrap().estimated_bytes = memory::BUDGET;
    cache.trim(&key2);
    assert!(!cache.entries.contains_key(&key1));
    assert!(cache.entries.contains_key(&key2));
    assert_eq!(cache.impact_results.len(), 3);

    // 100% 字节移除：用单条/逐条重放测量幸存项精确字节和（entries 无额外 memo/全局开销），
    // 必须与被 trim 后 bytes() 完全相等（1 字节都不残留），且被淘汰 2 条的字节和已被完整扣减。
    let mut expected_remaining = 0usize;
    for (k, gv, res, payload) in &inserted {
        let mut single = scoped_cache::ImpactResultCache::default();
        single.put(
            k.clone(),
            gv,
            res,
            Arc::clone(payload),
            "n".into(),
            Vec::new(),
        );
        assert_eq!(single.len(), 1);
        if !(k.root == "/fixture/1" && k.language == "rust") {
            expected_remaining += single.bytes();
        }
    }
    assert_eq!(
        cache.impact_results.bytes(),
        expected_remaining,
        "trim must remove 100% of evicted base bytes (no residual memo/aux bytes)"
    );

    for (idx, (k, gv, res, _)) in inserted.iter().enumerate() {
        let evicted = k.root == "/fixture/1" && k.language == "rust";
        let got = cache.impact_results.get(k, gv, res, "n", "n");
        assert_eq!(
            got.is_some(),
            !evicted,
            "entry #{idx} (root={}, lang={}) presence mismatch after trim",
            k.root,
            k.language
        );
        assert!(cache.impact_results.bytes() <= scoped_cache::MAX_IMPACT_RESULT_BYTES);
    }
    assert_eq!(cache.impact_results.len(), 3);

    cache.impact_results.enforce_budget(0);
    assert_eq!(cache.impact_results.len(), 0);
    assert_eq!(cache.impact_results.bytes(), 0);
}

fn rust_fn_node(id: &str, name: &str, path: &str, ls: u64, le: u64) -> Value {
    json!({
        "id": id, "kind": "function", "label": "symbol",
        "properties": {"sourcePath": path, "name": name, "symbolKind": "function", "lineStart": ls, "lineEnd": le}
    })
}

fn seed_rust_cache(canonical: &Path, raw: Value) -> McpCache {
    let file_mtimes = scan_file_mtimes(canonical, "rust");
    let manifest_hashes = compute_manifest_hashes(canonical);
    let docs_mtimes: HashMap<String, u64> = file_mtimes
        .iter()
        .filter(|(p, _)| p.ends_with(".md"))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let scheduler = build_scheduler_metadata(canonical, "rust", false, None, None);
    let mut cache = McpCache::ephemeral();
    cache.insert_memory_entry(
        CacheKey {
            root: canonical.to_string_lossy().to_string(),
            language: "rust".to_string(),
            strict: false,
        },
        Arc::new(raw.clone()),
        Arc::new(GraphView::build(&raw)),
        file_mtimes,
        manifest_hashes,
        docs_mtimes,
        canonical,
        1,
        scheduler.value,
        scheduler.file_snapshot,
    );
    cache
}

fn refresh_entry_freshness_metadata_only(cache: &mut McpCache, canonical: &Path, language: &str) {
    let fm = scan_file_mtimes(canonical, language);
    let mh = compute_manifest_hashes(canonical);
    let dm: HashMap<String, u64> = fm
        .iter()
        .filter(|(p, _)| p.ends_with(".md"))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let sc = build_scheduler_metadata(canonical, language, false, None, None);
    let key = CacheKey {
        root: canonical.to_string_lossy().to_string(),
        language: language.to_string(),
        strict: false,
    };
    let e = cache.entries.get_mut(&key).unwrap();
    e.file_mtimes = fm;
    e.manifest_hashes = mh;
    e.docs_mtimes = dm;
    e.scheduler = sc.value;
    e.scheduler_files = sc.file_snapshot;
}

fn set_file_mtime(path: &Path, time: std::time::SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(time))
        .unwrap();
}

fn plant_fresh_once_token(cache: &mut McpCache, canonical: &Path, language: &str) {
    let key = CacheKey {
        root: canonical.to_string_lossy().to_string(),
        language: language.to_string(),
        strict: false,
    };
    let e = cache.entries.get(&key).expect("seeded entry must exist");
    cache.fresh_once = Some(scoped_cache::FreshOnceToken {
        key,
        base_gv: Arc::downgrade(&e.graph_view),
        base_result: Arc::downgrade(&e.analyze_result),
        scheduler_value: e.scheduler.clone(),
        scheduler_files: e.scheduler_files.clone(),
        checked_at: std::time::Instant::now(),
    });
}

fn impact_inner(cache: &mut McpCache, params: &Value) -> Value {
    let res = handle_impact_preview(cache, params).expect("impact preview must succeed");
    unwrap_tool_result(&res)
}

/// P1 #4（预算元数据）：key/value/aux 元数据字节全部计入 4 MiB，32 条 / 4 MiB 上限永不超限。
#[test]
fn impact_results_budgets_key_and_aux_metadata_within_4mib() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    let key1 = CacheKey {
        root: "/fixture/1".into(),
        language: "rust".into(),
        strict: false,
    };
    let e = cache.entries.get(&key1).unwrap();
    let (base_gv, base_res) = (e.graph_view.clone(), e.analyze_result.clone());

    let mut ir = scoped_cache::ImpactResultCache::default();
    for i in 0..16 {
        let mut k = impact_key("/fixture/1", "meta", &"k".repeat(480 * 1024));
        k.params_key.push_str(&format!("-{i}"));
        k.boundary = "b".repeat(32 * 1024);
        let stamp = scoped_cache::LiveFileStamp {
            path: format!("/tmp/{}", "p".repeat(2048)),
            kind: 1,
            len: 10,
            sha256: "a".repeat(64),
            hash_limit: 4096,
        };
        ir.put(
            k,
            &base_gv,
            &base_res,
            Arc::new(json!({"i": i})),
            "n".repeat(64),
            vec![stamp; 4],
        );
        assert!(
            ir.bytes() <= scoped_cache::MAX_IMPACT_RESULT_BYTES,
            "iter {i} bytes={} exceeded 4 MiB",
            ir.bytes()
        );
        assert!(ir.len() <= scoped_cache::MAX_IMPACT_RESULT_CACHE);
    }
    assert!(
        ir.bytes() > 3 * 1024 * 1024,
        "bytes must include key/aux metadata (not just tiny result rows): {}",
        ir.bytes()
    );
    assert!(
        ir.len() < 16,
        "byte LRU must evict before 16 entries when keys are large: len={}",
        ir.len()
    );

    let before = ir.bytes();
    ir.put(
        impact_key("/fixture/1", "oversized", &"x".repeat(5 * 1024 * 1024)),
        &base_gv,
        &base_res,
        Arc::new(json!({})),
        "n".into(),
        Vec::new(),
    );
    assert_eq!(ir.bytes(), before);
}

/// P1 #1：失败的 impact / symbol_context 请求绝不留 fresh_once；forceSync / Review / CacheOnly 绝不消费遗留 token。
#[test]
fn fresh_once_never_survives_requests_or_force_sync_after_rename() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"oncefixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let lib_path = root.join("src/lib.rs");
    std::fs::write(
        &lib_path,
        "pub fn old_target() -> u32 { 1 }\npub fn caller() -> u32 { old_target() }\n",
    )
    .unwrap();
    let canonical = root.canonicalize().unwrap();
    let raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 2, "nodeCount": 2, "edgeCount": 1},
        "graph": {
            "nodes": [
                rust_fn_node("n_old", "old_target", "src/lib.rs", 1, 1),
                rust_fn_node("n_caller", "caller", "src/lib.rs", 2, 2),
            ],
            "edges": [{"type": "CALLS", "source": "n_caller", "target": "n_old", "properties": {"reason": "direct"}}],
            "diagnostics": [],
            "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
        },
        "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
    });
    let mut cache = seed_rust_cache(&canonical, raw);
    let root_str = canonical.to_string_lossy().to_string();

    let warm = impact_inner(
        &mut cache,
        &json!({"root": root_str, "language": "rust", "symbol": "old_target", "compact": true}),
    );
    assert_eq!(
        warm["targetId"], "n_old",
        "seeded warm graph must find old_target"
    );

    // 1. 真实失败请求路径：probe 在请求内写入 fresh_once，随后 handler 参数缺失提前 Err 返回。
    let failed_impact = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "codelattice_change_review", "arguments": {
            "root": root_str, "language": "rust", "mode": "impact", "asyncOnMiss": true
        }}
    });
    let resp = handle_request(&failed_impact, &mut cache).expect("response");
    assert_eq!(
        resp["result"]["isError"].as_bool(),
        Some(true),
        "impact must fail: {resp}"
    );
    assert!(
        cache.fresh_once.is_none(),
        "failed impact request must not leave fresh_once behind"
    );

    let failed_ctx = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "codelattice_symbol", "arguments": {
            "root": root_str, "language": "rust", "mode": "context"
        }}
    });
    let resp2 = handle_request(&failed_ctx, &mut cache).expect("response");
    assert_eq!(
        resp2["result"]["isError"].as_bool(),
        Some(true),
        "context must fail: {resp2}"
    );
    assert!(
        cache.fresh_once.is_none(),
        "failed symbol_context request must not leave fresh_once behind"
    );

    // 2. 即使人为植入未过期 token，forceSync 请求也绝不消费它（rename 目标符号后立即 forceSync）。
    plant_fresh_once_token(&mut cache, &canonical, "rust");
    std::fs::write(
        &lib_path,
        "pub fn new_target() -> u32 { 2 }\npub fn caller() -> u32 { new_target() }\n",
    )
    .unwrap();
    set_file_mtime(
        &lib_path,
        std::time::SystemTime::now() + std::time::Duration::from_secs(30),
    );
    // 查询旧符号：绝不能借助植入的 fresh_once 把它当作 fresh_snapshot 返回（Round 1 会返回 fresh_snapshot + n_old）。
    let after_old = impact_inner(
        &mut cache,
        &json!({"root": root_str, "language": "rust", "symbol": "old_target", "forceSync": true, "compact": true}),
    );
    assert!(
        !(after_old["freshness"] == "fresh_snapshot" && after_old["targetId"] == "n_old"),
        "forceSync after target rename must NOT return old_target as fresh_snapshot: {after_old}"
    );
    assert!(
        cache.fresh_once.is_none(),
        "forceSync impact must not leave fresh_once behind"
    );

    // 3. Review / CacheOnly ReadMode 在 lookup_analysis 入口一律 take 并丢弃 fresh_once。
    plant_fresh_once_token(&mut cache, &canonical, "rust");
    let _ = cache.lookup_analysis(&canonical, "rust", false, ReadMode::CacheOnly);
    assert!(
        cache.fresh_once.is_none(),
        "CacheOnly lookup must clear fresh_once and never leave it for later"
    );

    // 4. 直接验证 memory_freshness_for_lookup 的 allow_once 门控（在干净新鲜 entry 上用哨兵 scheduler_value=Null 区分）。
    let cur_lib = std::fs::read_to_string(&lib_path).unwrap();
    let fresh_raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 2, "nodeCount": 2, "edgeCount": 1},
        "graph": {
            "nodes": [
                rust_fn_node("n_new", "new_target", "src/lib.rs", 1, 1),
                rust_fn_node("n_caller2", "caller", "src/lib.rs", 2, 2),
            ],
            "edges": [{"type": "CALLS", "source": "n_caller2", "target": "n_new", "properties": {"reason": "direct"}}],
            "diagnostics": [],
            "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
        },
        "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
    });
    let fresh_cache = seed_rust_cache(&canonical, fresh_raw);
    assert_eq!(cur_lib.lines().count(), 2);
    let key = CacheKey {
        root: root_str.clone(),
        language: "rust".into(),
        strict: false,
    };
    let e = fresh_cache.entries.get(&key).unwrap();
    let sentinel_tok = scoped_cache::FreshOnceToken {
        key: key.clone(),
        base_gv: Arc::downgrade(&e.graph_view),
        base_result: Arc::downgrade(&e.analyze_result),
        scheduler_value: Value::Null,
        scheduler_files: Vec::new(),
        checked_at: std::time::Instant::now(),
    };
    let used = scoped_cache::memory_freshness_for_lookup(
        Some(&sentinel_tok),
        e,
        &key,
        &canonical,
        "rust",
        false,
        true,
    );
    assert_eq!(
        used.fresh_scheduler.as_ref().map(|s| &s.value),
        Some(&Value::Null)
    );
    let not_used = scoped_cache::memory_freshness_for_lookup(
        Some(&sentinel_tok),
        e,
        &key,
        &canonical,
        "rust",
        false,
        false,
    );
    assert_ne!(
        not_used.fresh_scheduler.as_ref().map(|s| &s.value),
        Some(&Value::Null),
        "allow_once=false must never reuse token scheduler value"
    );
}

/// P1 #2：嵌套清单（Cargo.toml / package.json / cjpm.toml）与嵌套 ignore 规则增删立即更新热 impact 边界，与冷查询一致。
#[test]
fn warm_impact_boundary_tracks_nested_manifests_and_ignore_rules() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    for sub in ["sub_cargo", "sub_npm", "sub_cj"] {
        std::fs::create_dir_all(root.join(sub)).unwrap();
        std::fs::write(
            root.join(sub).join("lib.rs"),
            format!("pub fn {sub}_fn() {{}}\n"),
        )
        .unwrap();
    }
    std::fs::write(root.join("src/lib.rs"), "pub fn root_fn() {}\n").unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"boundroot\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();

    let canonical = root.canonicalize().unwrap();
    let raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 4, "nodeCount": 4, "edgeCount": 0},
        "graph": {
            "nodes": [
                rust_fn_node("n_root", "root_fn", "src/lib.rs", 1, 1),
                rust_fn_node("n_cargo", "cargo_fn", "sub_cargo/lib.rs", 1, 1),
                rust_fn_node("n_npm", "npm_fn", "sub_npm/lib.rs", 1, 1),
                rust_fn_node("n_cj", "cj_fn", "sub_cj/lib.rs", 1, 1),
            ],
            "edges": [],
            "diagnostics": [],
            "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
        },
        "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
    });
    let mut warm_cache = seed_rust_cache(&canonical, raw.clone());

    // 保持 entry.graph_view / analyze_result Arc 不变，仅同步 mtime/manifest/scheduler 记录：
    // 模拟图基线本身已 fresh_snapshot 的场景，专门隔离检验 impact_results / 边界是否随嵌套清单/ignore 变化。
    let refresh_meta_only = |warm_cache: &mut McpCache| {
        refresh_entry_freshness_metadata_only(warm_cache, &canonical, "rust");
    };

    let symbols = [
        ("root_fn", "n_root"),
        ("cargo_fn", "n_cargo"),
        ("npm_fn", "n_npm"),
        ("cj_fn", "n_cj"),
    ];
    let check_warm_matches_cold_and_visibility =
        |warm_cache: &mut McpCache, label: &str, hidden: &[&str]| {
            refresh_meta_only(warm_cache);
            let cached_before = warm_cache.impact_results.len();
            let mut cold_cache = seed_rust_cache(&canonical, raw.clone());
            for (sym, expected_id) in symbols {
                let params = json!({"root": canonical.to_string_lossy(), "language": "rust", "symbol": sym, "compact": true});
                let hits0 = warm_cache.impact_results.hits;
                let w1 = impact_inner(warm_cache, &params);
                let w2 = impact_inner(warm_cache, &params);
                assert!(
                warm_cache.impact_results.hits > hits0 || w1["targetId"].is_null(),
                "{label} {sym}: repeated identical impact must HIT impact_results on second call"
            );
                let _ = hits0;
                let cold = impact_inner(&mut cold_cache, &params);
                for (tag, w) in [("w1", &w1), ("w2", &w2)] {
                    assert_eq!(
                        w["freshness"], "fresh_snapshot",
                        "{label} [{tag}] {sym} must run on fresh_snapshot base (test isolation)"
                    );
                    assert_eq!(
                        semantic_impact_fields(w),
                        semantic_impact_fields(&cold),
                        "{label} [{tag}] {sym} warm semantic must equal cold"
                    );
                    let should_be_visible = !hidden.contains(&sym);
                    assert_eq!(
                    w["targetId"].as_str().is_some(),
                    should_be_visible,
                    "{label} [{tag}] {sym} visibility mismatch: expected visible={should_be_visible}, got {w}"
                );
                    if should_be_visible {
                        assert_eq!(w["targetId"], expected_id);
                    }
                }
            }
            if !hidden.is_empty() {
                assert!(
                cached_before >= 4,
                "{label}: pre-existing warm impact_results entries must still be present before query (got {cached_before})"
            );
            }
        };

    check_warm_matches_cold_and_visibility(&mut warm_cache, "initial", &[]);
    assert!(warm_cache.impact_results.len() >= 4);

    std::fs::write(
        root.join("sub_cargo/Cargo.toml"),
        "[package]\nname = \"subc\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(root.join("sub_npm/package.json"), "{\"name\":\"subnpm\"}\n").unwrap();
    std::fs::write(
        root.join("sub_cj/cjpm.toml"),
        "[package]\nname='subcj'\nversion='0.1.0'\n",
    )
    .unwrap();
    let all_three_hidden = ["cargo_fn", "npm_fn", "cj_fn"];
    check_warm_matches_cold_and_visibility(
        &mut warm_cache,
        "after nested manifests added",
        &all_three_hidden,
    );

    std::fs::write(root.join("sub_cargo/.gitignore"), "Cargo.toml\n").unwrap();
    std::fs::write(root.join("sub_npm/.ignore"), "package.json\n").unwrap();
    std::fs::write(root.join("sub_cj/.gitignore"), "cjpm.toml\n").unwrap();
    check_warm_matches_cold_and_visibility(
        &mut warm_cache,
        "after nested ignore hides manifests",
        &[],
    );

    std::fs::remove_file(root.join("sub_cargo/.gitignore")).unwrap();
    check_warm_matches_cold_and_visibility(
        &mut warm_cache,
        "after removing cargo .gitignore",
        &["cargo_fn"],
    );

    std::fs::remove_file(root.join("sub_cargo/Cargo.toml")).unwrap();
    std::fs::remove_file(root.join("sub_npm/package.json")).unwrap();
    std::fs::remove_file(root.join("sub_cj/cjpm.toml")).unwrap();
    std::fs::remove_file(root.join("sub_npm/.ignore")).unwrap();
    std::fs::remove_file(root.join("sub_cj/.gitignore")).unwrap();
    check_warm_matches_cold_and_visibility(
        &mut warm_cache,
        "after removing all manifests and ignores",
        &[],
    );
}

fn snippet_text(inner: &Value) -> String {
    let mut out = String::new();
    let mut push_lines = |v: &Value| {
        if let Some(lines) = v["lines"].as_str() {
            out.push_str(lines);
            out.push('\n');
        }
    };
    if let Some(files) = inner["topImpactedFiles"].as_array() {
        for f in files {
            push_lines(&f["contextSnippet"]);
        }
    }
    if let Some(syms) = inner["impactedSymbols"].as_array() {
        for s in syms {
            push_lines(&s["sourceSnippet"]);
        }
    }
    out
}

fn semantic_impact_fields(inner: &Value) -> Value {
    // impactedSymbols 原实现取自 HashMap::values()，非缓存路径本身每次迭代顺序随机；测试比较按 id 排序后比内容。
    let mut symbols: Vec<Value> = inner["impactedSymbols"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    symbols.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    json!({
        "targetId": inner["targetId"],
        "risk": inner["risk"],
        "callEvidence": inner["callEvidence"],
        "impactReport": inner["impactReport"],
        "topImpactedFiles": inner["topImpactedFiles"],
        "impactedSymbols": symbols,
    })
}

/// P1 #4：codelattice.test.json 变 symlink、snippet+generated 头同尺寸保留 mtime 修改、CODELATTICE_SNIPPET_MAX_FILE_BYTES、snapshot.staleReason。
#[test]
fn impact_cache_revalidates_test_json_snippet_header_env_and_snapshot_meta() {
    let fixture = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"liveinputs\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let lib_path = root.join("src/lib.rs");
    let src_v1 = concat!(
        "// codelattice:generated v1 spec=spec/ui.yaml generator=gen_a1\n",
        "pub fn alpha() {}\n",
        "// snippet_v1\n",
        "pub fn target_fn() -> u32 { alpha(); 1 }\n",
        "pub fn caller_fn() -> u32 { target_fn() }\n"
    );
    std::fs::write(&lib_path, src_v1).unwrap();
    let cfg_path = root.join("codelattice.test.json");
    let cfg_body = "{\"testCommands\":[\"cargo test --lib\"]}\n";
    std::fs::write(&cfg_path, cfg_body).unwrap();

    let canonical = root.canonicalize().unwrap();
    let raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 3, "nodeCount": 3, "edgeCount": 2},
        "graph": {
            "nodes": [
                rust_fn_node("n_alpha", "alpha", "src/lib.rs", 2, 2),
                rust_fn_node("n_target", "target_fn", "src/lib.rs", 4, 4),
                rust_fn_node("n_caller", "caller_fn", "src/lib.rs", 5, 5),
            ],
            "edges": [
                {"type": "CALLS", "source": "n_target", "target": "n_alpha", "properties": {"reason": "direct"}},
                {"type": "CALLS", "source": "n_caller", "target": "n_target", "properties": {"reason": "direct"}}
            ],
            "diagnostics": [],
            "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
        },
        "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
    });
    let mut cache = seed_rust_cache(&canonical, raw.clone());
    let params = json!({
        "root": canonical.to_string_lossy(), "language": "rust", "symbol": "target_fn",
        "compact": false, "includeSnippet": true, "snippetContext": 10
    });

    let cold_now = |params: &Value| -> Value {
        let mut c = seed_rust_cache(&canonical, raw.clone());
        impact_inner(&mut c, params)
    };

    // 基线预热 + 确认第 2 次真实命中 HIT。
    let r1 = impact_inner(&mut cache, &params);
    let hits_after_1 = cache.impact_results.hits;
    let r2 = impact_inner(&mut cache, &params);
    assert_eq!(
        cache.impact_results.hits,
        hits_after_1 + 1,
        "baseline repeat must HIT impact_results"
    );
    assert_eq!(
        r1["callEvidence"]["tests"]["commands"][0]["command"],
        "cargo test --lib"
    );
    assert_eq!(
        r1["callEvidence"]["tests"]["commandBasis"],
        "explicit_config:codelattice.test.json"
    );
    assert_eq!(
        r2["callEvidence"]["tests"]["commands"],
        r1["callEvidence"]["tests"]["commands"]
    );
    let prov1 = &r2["callEvidence"]["generated"]["provenance"];
    assert!(
        prov1
            .as_array()
            .is_some_and(|a| a.iter().any(|p| p["generator"] == "gen_a1")),
        "generated header provenance must detect gen_a1: {prov1}"
    );
    let text1 = snippet_text(&r2);
    assert!(
        text1.contains("snippet_v1") && text1.contains("gen_a1"),
        "snippet text: {text1}"
    );
    assert_eq!(
        semantic_impact_fields(&r2),
        semantic_impact_fields(&cold_now(&params)),
        "warm HIT must equal cold uncached"
    );

    // (a) codelattice.test.json 替换为指向完全相同内容的外部 symlink → 立即拒绝热缓存并按 test_config_rejected 输出。
    let external_cfg = outside.path().join("cfg.json");
    std::fs::write(&external_cfg, cfg_body).unwrap();
    std::fs::remove_file(&cfg_path).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&external_cfg, &cfg_path).unwrap();
    // 同步 entry 的 mtime 记录（仅元数据，不改 base_gv Arc），使 lookup_analysis 报告 fresh_snapshot，
    // 专门验证 impact_results 自身的 LiveFileStamp (kind/sha256) 门禁能捕获 symlink 替换。
    refresh_entry_freshness_metadata_only(&mut cache, &canonical, "rust");
    let hits_before = cache.impact_results.hits;
    let r_symlink = impact_inner(&mut cache, &params);
    assert_eq!(
        r_symlink["freshness"], "fresh_snapshot",
        "test must exercise hot fresh_snapshot path"
    );
    assert_eq!(
        cache.impact_results.hits, hits_before,
        "symlink swap to identical content must NOT hit impact_results"
    );
    assert_eq!(
        r_symlink["callEvidence"]["tests"]["commands"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(
        r_symlink["callEvidence"]["tests"]["commandBasis"],
        "test_config_rejected"
    );
    assert_eq!(
        r_symlink["callEvidence"]["tests"],
        cold_now(&params)["callEvidence"]["tests"],
        "symlink state warm output must match cold"
    );

    // 恢复常规 test json 文件并再调一次（稳定缓存干净基线）。
    std::fs::remove_file(&cfg_path).unwrap();
    std::fs::write(&cfg_path, cfg_body).unwrap();
    refresh_entry_freshness_metadata_only(&mut cache, &canonical, "rust");
    let _ = impact_inner(&mut cache, &params);

    // (b) src/lib.rs 同尺寸 + 保留 mtime 修改（既是 snippet 文件又是 targetFile 的 generated header 文件）。
    let meta_before = std::fs::metadata(&lib_path).unwrap();
    let orig_mtime = meta_before.modified().unwrap();
    let src_v2 = src_v1
        .replace("gen_a1", "gen_b2")
        .replace("snippet_v1", "snippet_v2");
    assert_eq!(
        src_v2.len(),
        src_v1.len(),
        "edit must be byte-length preserving"
    );
    std::fs::write(&lib_path, &src_v2).unwrap();
    set_file_mtime(&lib_path, orig_mtime);
    let meta_after = std::fs::metadata(&lib_path).unwrap();
    assert_eq!(meta_after.len(), meta_before.len());
    assert_eq!(
        meta_after.modified().unwrap(),
        orig_mtime,
        "mtime must be preserved"
    );

    let hits_before = cache.impact_results.hits;
    let r_edited = impact_inner(&mut cache, &params);
    assert_eq!(
        r_edited["freshness"], "fresh_snapshot",
        "preserved-mtime edit must stay fresh_snapshot so only content hash catches it"
    );
    assert_eq!(
        cache.impact_results.hits, hits_before,
        "same-size preserved-mtime edit must bypass impact_results HIT"
    );
    let text2 = snippet_text(&r_edited);
    assert!(
        text2.contains("snippet_v2") && text2.contains("gen_b2"),
        "updated snippet must reflect disk edit: {text2}"
    );
    assert!(!text2.contains("snippet_v1"));
    let prov2 = &r_edited["callEvidence"]["generated"]["provenance"];
    assert!(
        prov2
            .as_array()
            .is_some_and(|a| a.iter().any(|p| p["generator"] == "gen_b2")),
        "generated header evidence must reflect gen_b2 after edit (fresh generated index): {prov2}"
    );
    assert_eq!(
        semantic_impact_fields(&r_edited),
        semantic_impact_fields(&cold_now(&params)),
        "after same-size edit warm output must equal cold uncached"
    );
}

/// P1 #4（环境预算变量）：CODELATTICE_SNIPPET_MAX_FILE_BYTES 在进程内变化必须立即改变 env_key 并拒绝旧 HIT。
/// 父测试在独立子进程中运行子用例，避免并行 --lib 测试中 set_var 污染其他用例的环境。
#[test]
fn snippet_max_env_change_bypasses_hot_cache() {
    let exe = std::env::current_exe().expect("current test exe");
    let status = std::process::Command::new(exe)
        .args([
            "--exact",
            "mcp_server::memory_tests::snippet_max_env_change_child",
            "--ignored",
            "--nocapture",
        ])
        .env("CODELATTICE_SNIPPET_MAX_FILE_BYTES", "1048576")
        .status()
        .expect("spawn isolated child test");
    assert!(
        status.success(),
        "child snippet_max_env_change_child failed: {status}"
    );
}

#[test]
#[ignore]
fn snippet_max_env_change_child() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"snippetenv\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn alpha() -> u32 { 1 }\npub fn target_fn() -> u32 { alpha() }\n",
    )
    .unwrap();
    let canonical = root.canonicalize().unwrap();
    let raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 2, "nodeCount": 2, "edgeCount": 1},
        "graph": {
            "nodes": [
                rust_fn_node("n_alpha", "alpha", "src/lib.rs", 1, 1),
                rust_fn_node("n_target", "target_fn", "src/lib.rs", 2, 2),
            ],
            "edges": [{"type": "CALLS", "source": "n_target", "target": "n_alpha", "properties": {"reason": "direct"}}],
            "diagnostics": [],
            "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
        },
        "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
    });
    let mut cache = seed_rust_cache(&canonical, raw);
    let params = json!({
        "root": canonical.to_string_lossy(), "language": "rust", "symbol": "target_fn",
        "compact": false, "includeSnippet": true, "snippetContext": 2
    });

    let r1 = impact_inner(&mut cache, &params);
    let hits1 = cache.impact_results.hits;
    let r2 = impact_inner(&mut cache, &params);
    assert_eq!(
        cache.impact_results.hits,
        hits1 + 1,
        "baseline repeat must HIT with large budget"
    );
    assert!(
        snippet_text(&r2).contains("alpha"),
        "baseline snippet must include source lines"
    );

    // 进程内调小 CODELATTICE_SNIPPET_MAX_FILE_BYTES 到 16（文件大于 16 字节）：不得命中旧 snippet。
    std::env::set_var("CODELATTICE_SNIPPET_MAX_FILE_BYTES", "16");
    let hits_before = cache.impact_results.hits;
    let r_small = impact_inner(&mut cache, &params);
    assert_eq!(
        cache.impact_results.hits, hits_before,
        "CODELATTICE_SNIPPET_MAX_FILE_BYTES change must not HIT old impact_results"
    );
    assert_eq!(
        r_small["impactedSymbols"][0]["sourceSnippet"]["reason"], "file_size_limit",
        "snippet must reflect reduced budget (file_size_limit): {}",
        r_small["impactedSymbols"][0]["sourceSnippet"]
    );
    let _ = r1;
}

/// P1 #3：FFI TOCTOU 与 A→B→A→B 头文件交换：绑定建图 initial_native_stamp，恢复 B 必须报 ffiSnapshotStale 而非缓存 confirmed。
#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
#[test]
fn ffi_impact_cache_rejects_toctou_and_abab_header_swaps() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("native")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let header_a = "int32_t gui_width(int32_t value);\nint32_t cj_push(int32_t value);\n";
    let header_b =
        "int32_t gui_width(int32_t value, int32_t extra);\nint32_t cj_push(int32_t value);\n";
    std::fs::write(root.join("native/gui.h"), header_a).unwrap();
    std::fs::write(
        root.join("native/display.c"),
        "int32_t gui_width(int32_t value) { return value; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("bindings.json"),
        r#"{
  "project": ".",
  "files": ["native/gui.h", "native/display.c"],
  "bindings": [
    {"name":"measure","externalName":"gui_width","marker":"foreign","signature":"i32(i32)","header":"native/gui.h","definition":"native/display.c"},
    {"name":"pushCj","externalName":"cj_push","marker":"@C","signature":"i32(i32)","header":"native/gui.h"}
  ]
}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='hotimpact'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let main_cj = concat!(
        "package hotimpact\n\n",
        "// l3\n",
        "foreign {\n",
        "    func measure(value: Int32): Int32\n",
        "}\n\n",
        "foreign {\n",
        "    @C func pushCj(value: Int32): Int32\n",
        "}\n\n",
        "public func render(): Int32 { return measure(1) + 0 }\n",
        "// l13\n",
        "// l14\n"
    );
    std::fs::write(root.join("src/main.cj"), main_cj).unwrap();
    let canonical = root.canonicalize().unwrap();

    let ffi_props = |id_name: &str, marker: &str, ls: u64, le: u64, decl_only: bool| {
        json!({
            "symbolKind": "function", "name": id_name, "sourcePath": "src/main.cj",
            "lineStart": ls, "lineEnd": le, "startLine": ls, "endLine": le,
            "visibility": "public", "abiMarker": marker, "declarationOnly": decl_only,
            "signature": "(value: Int32): Int32"
        })
    };
    let raw = json!({
        "language": "cangjie",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 3, "nodeCount": 3, "edgeCount": 1},
        "graph": {
            "nodes": [
                {"id": "cj-measure", "kind": "symbol", "label": "measure", "properties": ffi_props("measure", "foreign", 4, 4, true)},
                {"id": "cj-push", "kind": "symbol", "label": "pushCj", "properties": ffi_props("pushCj", "@C", 8, 8, false)},
                {"id": "render", "kind": "symbol", "label": "render", "properties": {
                    "symbolKind": "function", "name": "render", "sourcePath": "src/main.cj",
                    "lineStart": 11, "lineEnd": 11, "startLine": 11, "endLine": 11
                }},
            ],
            "edges": [
                {"type": "CALLS", "source": "render", "target": "cj-measure", "properties": {"reason": "cangjie-function-call", "confidence": 0.90, "line": 11}}
            ],
            "diagnostics": [],
            "analysis": {"complete": true, "analyzedFiles": ["src/main.cj"], "failedFiles": [], "skippedFiles": []}
        },
        "analysis": {"complete": true, "analyzedFiles": ["src/main.cj"], "failedFiles": [], "skippedFiles": []}
    });

    // 图 A 与基线 CacheEntry 在头文件 A 下构建。
    let base_res = Arc::new(raw);
    let base_gv = Arc::new(GraphView::build(&base_res));
    let file_mtimes = scan_file_mtimes(&canonical, "cangjie");
    let manifest_hashes = compute_manifest_hashes(&canonical);
    let docs_mtimes: HashMap<String, u64> = file_mtimes
        .iter()
        .filter(|(p, _)| p.ends_with(".md"))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let scheduler = build_scheduler_metadata(&canonical, "cangjie", false, None, None);
    let mut cache = McpCache::ephemeral();
    cache.insert_memory_entry(
        CacheKey {
            root: canonical.to_string_lossy().into_owned(),
            language: "cangjie".into(),
            strict: false,
        },
        base_res.clone(),
        base_gv.clone(),
        file_mtimes,
        manifest_hashes,
        docs_mtimes,
        &canonical,
        1,
        scheduler.value,
        scheduler.file_snapshot,
    );

    let params = json!({
        "root": canonical.to_string_lossy(), "language": "cangjie",
        "symbol": "measure", "compact": false
    });
    let r_a1 = impact_inner(&mut cache, &params);
    assert_eq!(
        r_a1["callEvidence"]["ffi"]["status"], "confirmed",
        "initial A ffi: {}",
        r_a1["callEvidence"]["ffi"]
    );
    assert_eq!(r_a1["callEvidence"]["ffi"]["snapshotCurrent"], true);
    assert_eq!(
        cache.impact_results.len(),
        1,
        "confirmed A impact must be cached"
    );
    let hits_a = cache.impact_results.hits;
    let r_a2 = impact_inner(&mut cache, &params);
    assert_eq!(cache.impact_results.hits, hits_a + 1, "repeat A must HIT");
    assert_eq!(r_a2["callEvidence"]["ffi"]["status"], "confirmed");

    let stamp_a = ffi_index::native_snapshot_stamp(&canonical);
    std::fs::write(root.join("native/gui.h"), header_b).unwrap();
    let stamp_b = ffi_index::native_snapshot_stamp(&canonical);
    assert_ne!(stamp_a, stamp_b, "header edit must change native stamp");

    // 准入谓词精确覆盖评审的 TOCTOU（stamp_before=B、计算期间恢复 A、stamp_after=A）以及纯 B 状态。
    assert!(scoped_cache::impact_store_admissible(
        &stamp_a, &stamp_a, &stamp_a, true
    ));
    assert!(
        !scoped_cache::impact_store_admissible(&stamp_b, &stamp_a, &stamp_a, true),
        "TOCTOU stamp_before(B) != stamp_after(A) must reject admission"
    );
    assert!(
        !scoped_cache::impact_store_admissible(&stamp_b, &stamp_b, &stamp_a, true),
        "stamp B != graph initial stamp A must reject admission"
    );
    assert!(!scoped_cache::impact_store_admissible(
        &stamp_a, &stamp_a, &stamp_a, false
    ));

    // 即便直接塞入 Round-1 式污染条目（native_stamp=B 且 output=confirmed），get 也绝不可返回它。
    let poisoned_key = scoped_cache::ImpactCacheKey {
        root: canonical.to_string_lossy().into_owned(),
        language: "cangjie".into(),
        source_fingerprint: "poisoned-fp".into(),
        boundary: String::new(),
        params_key: "{\"poison\":1}".into(),
        env_key: String::new(),
    };
    let mut raw_cache = scoped_cache::ImpactResultCache::default();
    raw_cache.put(
        poisoned_key.clone(),
        &base_gv,
        &base_res,
        Arc::new(json!({"ffi": {"status": "confirmed"}})),
        stamp_b.clone(),
        Vec::new(),
    );
    assert!(
        raw_cache
            .get(&poisoned_key, &base_gv, &base_res, &stamp_b, &stamp_a)
            .is_none(),
        "cached native_stamp==B while initial(A) mismatch must miss"
    );
    assert!(
        raw_cache
            .get(&poisoned_key, &base_gv, &base_res, &stamp_a, &stamp_a)
            .is_none(),
        "live A vs cached native_stamp B must miss"
    );

    let assert_stale_never_confirmed = |inner: &Value, label: &str| {
        let ffi = &inner["callEvidence"]["ffi"];
        assert_eq!(
            ffi["snapshotCurrent"], false,
            "{label} snapshotCurrent must be false: {ffi}"
        );
        assert_ne!(
            ffi["status"], "confirmed",
            "{label} ffi status must never be confirmed: {ffi}"
        );
        let gaps = ffi["gaps"].as_array().cloned().unwrap_or_default();
        assert!(
            gaps.iter().any(|g| g["kind"] == "ffiSnapshotStale"),
            "{label} must report ffiSnapshotStale gap: {ffi}"
        );
    };

    // B（第 1 次）：必须报 ffiSnapshotStale，且不得把 stale 结果写入缓存。
    let len_before_b = cache.impact_results.len();
    let hits_before_b = cache.impact_results.hits;
    let r_b1 = impact_inner(&mut cache, &params);
    assert_stale_never_confirmed(&r_b1, "B#1");
    assert_eq!(
        cache.impact_results.hits, hits_before_b,
        "B#1 must not HIT graph-A confirmed cache"
    );
    assert!(
        cache.impact_results.len() <= len_before_b,
        "stale FFI output must not be stored (old mismatched entry may be evicted)"
    );
    assert_eq!(
        cache.impact_results.len(),
        0,
        "A-confirmed entry must be evicted on native stamp mismatch and B stale result not stored"
    );
    // B（重复）：同样实时报 stale，不走缓存。
    let r_b2 = impact_inner(&mut cache, &params);
    assert_stale_never_confirmed(&r_b2, "B#2");
    assert_eq!(
        cache.impact_results.hits, hits_before_b,
        "B#2 must still bypass cache"
    );

    // 恢复 A：再次回到 confirmed 且与基线一致。
    std::fs::write(root.join("native/gui.h"), header_a).unwrap();
    let r_a_restore = impact_inner(&mut cache, &params);
    assert_eq!(r_a_restore["callEvidence"]["ffi"]["snapshotCurrent"], true);
    assert_eq!(
        r_a_restore["callEvidence"]["ffi"]["status"], "confirmed",
        "restored A must be confirmed"
    );
    // 与未缓存实时重算 oracle 逐字段比对。
    let (uncached_a, _, _) = impact_preview_inner_uncached(
        &base_gv,
        &base_res,
        &json!({"freshness": "fresh_snapshot"}),
        &params,
        "measure",
        &canonical,
    )
    .unwrap();
    assert_eq!(
        r_a_restore["callEvidence"]["ffi"]["status"],
        uncached_a["callEvidence"]["ffi"]["status"]
    );

    // 恢复 B（第 2 次回到 B）：评审核心断言 —— 必须报 ffiSnapshotStale，绝不返回缓存 confirmed。
    std::fs::write(root.join("native/gui.h"), header_b).unwrap();
    let hits_before_b_restore = cache.impact_results.hits;
    let r_b_restore = impact_inner(&mut cache, &params);
    assert_stale_never_confirmed(&r_b_restore, "B#restore");
    assert_eq!(
        cache.impact_results.hits, hits_before_b_restore,
        "restoring B must never serve cached confirmed HIT"
    );
}
