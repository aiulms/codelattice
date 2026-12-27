//! 项目源码边界（ProjectSourceBoundary）裁剪的零分配快路径与有界 LRU 缓存。
//!
//! 设计要点：
//! 1. `path_matches_prefix` / `boundary_excludes_node` 直接借用 `&str` 比较，不做 `format!` 或 `Vec<String>` 分配；
//! 2. `scope_analysis_result_fast` / `scoped_to` 先扫描是否真有节点、边或诊断被边界排除；
//!    无实际剔除（no-op）时直接共享原 `Arc<Value>` 或浅拷贝视图，避免每次深拷贝整图 JSON；
//! 3. `ScopedViewCache` 按 `(root, language, sourceFingerprint, boundaryKey)` 隔离不同快照与边界，
//!    仅缓存裁剪后的 `(Arc<GraphView>, Arc<Value>)`，对未裁剪基线只持 `Weak`，并在命中时校验
//!    `Arc::ptr_eq` 确保基线实例未被增量改写、淘汰或替换。

use super::*;
use std::collections::VecDeque;
use std::sync::Weak;

/// 派生边界视图缓存容量上限（LRU 淘汰）。
pub(super) const MAX_SCOPED_VIEW_CACHE: usize = 8;

/// 参与节点边界判定的 10 个属性路径键（与 legacy `ProjectSourceBoundary::excludes_node` 一致）。
const NODE_PATH_KEYS: [&str; 10] = [
    "sourcePath",
    "file",
    "path",
    "manifestPath",
    "packageRoot",
    "sourceRootDir",
    "crateRootFile",
    "repoRoot",
    "workspaceRoot",
    "moduleDir",
];

/// 零分配路径前缀匹配：精确等价于
/// `let f = file.trim_start_matches("./"); f.starts_with(&format!("{prefix}/")) || f.contains(&format!("/{prefix}/"))`。
/// 全程只切分字节切片，不构造任何堆字符串。
pub(super) fn path_matches_prefix(file: &str, prefix: &str) -> bool {
    let bytes = file.trim_start_matches("./").as_bytes();
    let needle = prefix.as_bytes();
    // 匹配开头的 "{prefix}/"：后面必须紧跟 '/'，避免把 foobar 误配成 foo。
    if bytes.len() > needle.len() && bytes.starts_with(needle) && bytes[needle.len()] == b'/' {
        return true;
    }
    // 匹配任意位置 "/{prefix}/"：逐个 '/' 检查其后是否紧跟 prefix + '/'（支持重叠斜杠）。
    let mut rest = bytes;
    while let Some(pos) = rest.iter().position(|&b| b == b'/') {
        rest = &rest[pos + 1..];
        if rest.len() > needle.len() && rest.starts_with(needle) && rest[needle.len()] == b'/' {
            return true;
        }
    }
    false
}

/// 零分配的 `excludes_path`（与 `ProjectSourceBoundary::excludes_path` 语义完全一致）。
fn excludes_path(boundary: &ProjectSourceBoundary, path: &str) -> bool {
    let path = path.trim_start_matches("./");
    !path.is_empty()
        && boundary
            .excluded_prefixes
            .iter()
            .any(|prefix| path == prefix || path_matches_prefix(path, prefix))
}

/// 诊断排除口径与原 `scope_analysis_result` / `scoped_to` 一致：
/// `sourcePath` 优先回退 `file`；缺失或空路径不视为被排除（`excludes_path("") == false`）。
fn diagnostic_excluded(boundary: &ProjectSourceBoundary, diagnostic: &Value) -> bool {
    diagnostic["sourcePath"]
        .as_str()
        .or_else(|| diagnostic["file"].as_str())
        .is_some_and(|path| excludes_path(boundary, path))
}

/// 零分配节点排除判定：直接借用 `&str` 检查 `node_source_path` 与 10 个属性键，不分配 `Vec<String>`。
pub(super) fn boundary_excludes_node(boundary: &ProjectSourceBoundary, node: &Value) -> bool {
    let properties = &node["properties"];
    // 与 node_source_path 一致：sourcePath 优先，缺省回退 file（即便为空串也遵循原 Some 分支语义）。
    if let Some(path) = properties["sourcePath"]
        .as_str()
        .or_else(|| properties["file"].as_str())
    {
        if excludes_path(boundary, path) {
            return true;
        }
    }
    // 原实现同时遍历 sourcePath/file，重复检查不改变 any 结果，这里统一按 10 个键遍历即可。
    NODE_PATH_KEYS.iter().any(|key| {
        properties[*key]
            .as_str()
            .is_some_and(|path| excludes_path(boundary, path))
    })
}

/// 边界身份键：同时覆盖 `excluded_prefixes`、`project_scope` 与 `explicit_prefixes`（后者会写回 `GraphView.source_boundary`）。
/// 元组位置固定、JSON 无分隔符歧义，不同边界不会碰撞。
pub(super) fn boundary_key(boundary: &ProjectSourceBoundary) -> String {
    serde_json::to_string(&(
        &boundary.excluded_prefixes,
        &boundary.project_scope,
        boundary.explicit_prefixes,
    ))
    .unwrap_or_default()
}

/// `GraphView::scoped_to` 的 no-op 判定：没有任何节点、符号索引项、边或诊断会被裁剪时成立。
/// 与原过滤版结果保持完全一致（原实现会剔除空列表项及端点不在 kept_ids 内的边）。
pub(super) fn graph_view_scope_is_noop(view: &GraphView, boundary: &ProjectSourceBoundary) -> bool {
    if view
        .nodes_by_id
        .values()
        .any(|node| boundary_excludes_node(boundary, node))
    {
        return false;
    }
    // 原 scoped_to 对 symbols_by_name 仅按 kept_ids（此处即 nodes_by_id 键集合）过滤并丢弃空 Vec。
    let symbols_kept = view.symbols_by_name.iter().all(|(_, nodes)| {
        !nodes.is_empty()
            && nodes.iter().all(|node| {
                node["id"]
                    .as_str()
                    .is_some_and(|id| view.nodes_by_id.contains_key(id))
            })
    });
    if !symbols_kept {
        return false;
    }
    let edges_kept = |edges: &HashMap<String, Vec<Arc<Value>>>| {
        edges.iter().all(|(_, list)| {
            !list.is_empty()
                && list.iter().all(|edge| {
                    edge["source"]
                        .as_str()
                        .is_some_and(|id| view.nodes_by_id.contains_key(id))
                        && edge["target"]
                            .as_str()
                            .is_some_and(|id| view.nodes_by_id.contains_key(id))
                })
        })
    };
    if !edges_kept(&view.outgoing) || !edges_kept(&view.incoming) {
        return false;
    }
    !view
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic_excluded(boundary, diagnostic))
}

/// 单遍快路径边界裁剪：
/// - `boundary.is_empty()` 或 `graph` 非对象：与原实现一致返回原内容；
/// - 无节点被排除、无 dangling/越界边被剔除、无诊断被剔除，且 `nodes`/`edges` 本身为数组（与原输出逐值相等）：
///   直接返回 `Some(Arc::clone(result))`，零深拷贝；
/// - 确有内容需剔除：只克隆非 `graph` 的顶层键一次，`graph` 的 `nodes`/`edges`/`diagnostics` 各过滤克隆一次，
///   不再做 `result.clone()` + `nodes.clone()` + `edges.clone()` 的多重深拷贝。
pub(super) fn scope_analysis_result_fast(
    boundary: &ProjectSourceBoundary,
    result: &Arc<Value>,
    gv: &GraphView,
) -> Option<Arc<Value>> {
    if boundary.is_empty() {
        return Some(Arc::clone(result));
    }
    // 传入的 gv 若已绑定源码边界则交回 legacy 路径，避免重复派生语义混淆。
    if gv.source_boundary.is_some() {
        return None;
    }
    let result_obj = result.as_object()?;
    let Some(graph_obj) = result_obj.get("graph").and_then(Value::as_object) else {
        // 原实现找不到 graph 对象时直接返回 result.clone()。
        return Some(Arc::clone(result));
    };

    // 第一遍：只收集借用引用（8B 指针）与 `&str` 键集合，不克隆任何节点/边 JSON。
    let nodes_arr = graph_obj.get("nodes").and_then(Value::as_array);
    let nodes_slice: &[Value] = nodes_arr.map_or(&[], Vec::as_slice);
    let mut kept_node_refs: Vec<&Value> = Vec::with_capacity(nodes_slice.len());
    let mut kept_ids: std::collections::HashSet<&str> =
        std::collections::HashSet::with_capacity(nodes_slice.len());
    for node in nodes_slice {
        if !boundary_excludes_node(boundary, node) {
            kept_node_refs.push(node);
            if let Some(id) = node["id"].as_str() {
                kept_ids.insert(id);
            }
        }
    }

    let edges_arr = graph_obj.get("edges").and_then(Value::as_array);
    let edges_slice: &[Value] = edges_arr.map_or(&[], Vec::as_slice);
    let mut kept_edge_refs: Vec<&Value> = Vec::with_capacity(edges_slice.len());
    for edge in edges_slice {
        // 只保留两端都在边界内的边，杜绝裁剪后产生 dangling edge。
        let keep = edge["source"]
            .as_str()
            .is_some_and(|id| kept_ids.contains(id))
            && edge["target"]
                .as_str()
                .is_some_and(|id| kept_ids.contains(id));
        if keep {
            kept_edge_refs.push(edge);
        }
    }

    let diags_arr = graph_obj.get("diagnostics").and_then(Value::as_array);
    let mut kept_diag_refs: Vec<&Value> = Vec::with_capacity(diags_arr.map_or(0, Vec::len));
    if let Some(list) = diags_arr {
        for diagnostic in list {
            if !diagnostic_excluded(boundary, diagnostic) {
                kept_diag_refs.push(diagnostic);
            }
        }
    }

    // 原实现仅在 nodes/edges 为数组、元素全部被保留且诊断全部被保留时与原 JSON 完全相等。
    let nodes_unchanged = nodes_arr.is_some() && kept_node_refs.len() == nodes_slice.len();
    let edges_unchanged = edges_arr.is_some() && kept_edge_refs.len() == edges_slice.len();
    let diags_unchanged = diags_arr.is_none_or(|list| kept_diag_refs.len() == list.len());
    if nodes_unchanged && edges_unchanged && diags_unchanged {
        return Some(Arc::clone(result));
    }

    // 确有排除：非 graph 顶层键克隆一次，graph 内仅非数组键克隆一次、三个目标数组各克隆一次。
    let mut graph_map = serde_json::Map::with_capacity(graph_obj.len());
    for (key, value) in graph_obj {
        match key.as_str() {
            "nodes" | "edges" => {}
            "diagnostics" if diags_arr.is_some() => {}
            _ => {
                graph_map.insert(key.clone(), value.clone());
            }
        }
    }
    graph_map.insert(
        "nodes".to_string(),
        Value::Array(kept_node_refs.into_iter().cloned().collect()),
    );
    graph_map.insert(
        "edges".to_string(),
        Value::Array(kept_edge_refs.into_iter().cloned().collect()),
    );
    if diags_arr.is_some() {
        graph_map.insert(
            "diagnostics".to_string(),
            Value::Array(kept_diag_refs.into_iter().cloned().collect()),
        );
    }

    let mut graph_slot = Some(Value::Object(graph_map));
    let mut scoped_map = serde_json::Map::with_capacity(result_obj.len());
    for (key, value) in result_obj {
        if key == "graph" {
            scoped_map.insert(
                key.clone(),
                graph_slot.take().expect("graph slot inserted once"),
            );
        } else {
            scoped_map.insert(key.clone(), value.clone());
        }
    }
    if let Some(rest) = graph_slot {
        scoped_map.insert("graph".to_string(), rest);
    }
    Some(Arc::new(Value::Object(scoped_map)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScopedViewKey {
    pub root: String,
    pub language: String,
    pub source_fingerprint: String,
    pub boundary: String,
}

struct ScopedViewEntry {
    key: ScopedViewKey,
    // 未裁剪基线只持 Weak：不阻止 McpCache 淘汰旧全图；命中时 upgrade + Arc::ptr_eq 做 ABA 安全校验。
    base_gv: Weak<GraphView>,
    base_result: Weak<Value>,
    scoped_gv: Arc<GraphView>,
    scoped_result: Arc<Value>,
    /// 相对基线新增的估算堆字节（no-op 共享基线 JSON 不重复计费）。
    bytes: usize,
}

/// 有界 LRU 缓存（队首最久未使用、队尾最近使用），最多 `MAX_SCOPED_VIEW_CACHE` 条，
/// 同时受 `McpCache` 256 MiB 总预算约束。
#[derive(Default)]
pub(super) struct ScopedViewCache {
    entries: VecDeque<ScopedViewEntry>,
}

impl ScopedViewCache {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// 所有派生视图估算增量字节之和（最多 8 条，线性求和避免增量记账漂移）。
    pub(super) fn bytes(&self) -> usize {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    /// 主缓存淘汰 `(root, language)` 条目时同步移除关联派生视图，并顺带清理 Weak 基线已释放的条目。
    pub(super) fn remove_for_evicted_base(&mut self, root: &str, language: &str) {
        self.entries.retain(|e| {
            let same_base = e.key.root == root && e.key.language == language;
            let base_alive = e.base_gv.strong_count() > 0 && e.base_result.strong_count() > 0;
            !same_base && base_alive
        });
    }

    /// 淘汰最久未使用的派生视图，直到当前总增量字节不超过 `remaining_budget`。
    pub(super) fn enforce_budget(&mut self, remaining_budget: usize) {
        while !self.entries.is_empty() && self.bytes() > remaining_budget {
            self.entries.pop_front();
        }
    }

    pub(super) fn get(
        &mut self,
        key: &ScopedViewKey,
        base_gv: &Arc<GraphView>,
        base_result: &Arc<Value>,
    ) -> Option<(Arc<GraphView>, Arc<Value>)> {
        let pos = self.entries.iter().position(|e| &e.key == key)?;
        let base_matches = {
            let entry = &self.entries[pos];
            entry
                .base_gv
                .upgrade()
                .is_some_and(|g| Arc::ptr_eq(&g, base_gv))
                && entry
                    .base_result
                    .upgrade()
                    .is_some_and(|r| Arc::ptr_eq(&r, base_result))
        };
        if !base_matches {
            // 同 key 但底层基线 Arc 已变化（如就地 delta 更新或同指纹碰撞）：移除旧项按 miss 处理。
            self.entries.remove(pos);
            return None;
        }
        let entry = self.entries.remove(pos).expect("entry position found");
        let out = (
            Arc::clone(&entry.scoped_gv),
            Arc::clone(&entry.scoped_result),
        );
        self.entries.push_back(entry);
        Some(out)
    }

    pub(super) fn put(
        &mut self,
        key: ScopedViewKey,
        base_gv: &Arc<GraphView>,
        base_result: &Arc<Value>,
        scoped_gv: Arc<GraphView>,
        scoped_result: Arc<Value>,
        remaining_budget: usize,
    ) {
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            self.entries.remove(pos);
        }
        let entry_bytes = super::memory::estimate_scoped_view_bytes(
            base_gv,
            base_result,
            &scoped_gv,
            &scoped_result,
        ) + std::mem::size_of::<ScopedViewKey>()
            + key.root.capacity()
            + key.language.capacity()
            + key.source_fingerprint.capacity()
            + key.boundary.capacity();
        // 单条派生视图超出剩余预算时跳过缓存（不驱逐仍有用的既有条目）。
        if entry_bytes > remaining_budget {
            return;
        }
        // 先淘汰最久未使用的派生视图，直到条数与总字节同时落入容量和剩余预算内。
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_SCOPED_VIEW_CACHE
                || self.bytes() + entry_bytes > remaining_budget)
        {
            self.entries.pop_front();
        }
        self.entries.push_back(ScopedViewEntry {
            key,
            base_gv: Arc::downgrade(base_gv),
            base_result: Arc::downgrade(base_result),
            scoped_gv,
            scoped_result,
            bytes: entry_bytes,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_path_matches_prefix(file: &str, prefix: &str) -> bool {
        let file = file.trim_start_matches("./");
        file.starts_with(&format!("{prefix}/")) || file.contains(&format!("/{prefix}/"))
    }

    fn legacy_excludes_node(boundary: &ProjectSourceBoundary, node: &Value) -> bool {
        let properties = &node["properties"];
        let mut paths = vec![node_source_path(node)];
        for key in NODE_PATH_KEYS {
            if let Some(path) = properties[key].as_str() {
                paths.push(path.to_string());
            }
        }
        paths.iter().any(|path| {
            let p = path.trim_start_matches("./");
            !p.is_empty()
                && boundary
                    .excluded_prefixes
                    .iter()
                    .any(|prefix| p == prefix || legacy_path_matches_prefix(p, prefix))
        })
    }

    fn boundary(prefixes: &[&str]) -> ProjectSourceBoundary {
        ProjectSourceBoundary {
            excluded_prefixes: prefixes.iter().map(|s| s.to_string()).collect(),
            project_scope: None,
            explicit_prefixes: true,
        }
    }

    fn sample_result() -> Value {
        json!({
            "language": "rust",
            "root": "/repo",
            "summary": {"symbolCount": 3},
            "graph": {
                "nodes": [
                    {"id": "a", "kind": "function", "label": "a", "properties": {"sourcePath": "src/a.rs", "name": "a"}},
                    {"id": "b", "kind": "function", "label": "b", "properties": {"sourcePath": "src/b.rs", "name": "b"}},
                    {"id": "c", "kind": "function", "label": "c", "properties": {"sourcePath": "artifacts/c.rs", "name": "c"}}
                ],
                "edges": [
                    {"type": "CALLS", "source": "a", "target": "b"},
                    {"type": "CALLS", "source": "a", "target": "c"},
                    {"type": "CALLS", "source": "c", "target": "b"}
                ],
                "diagnostics": [
                    {"sourcePath": "src/a.rs", "message": "in scope"},
                    {"sourcePath": "artifacts/c.rs", "message": "excluded diag"}
                ]
            }
        })
    }

    #[test]
    fn path_matches_prefix_matches_legacy_on_edge_cases() {
        let explicit_cases = [
            ("./foo/bar", "foo", true),
            ("a/foo/bar", "foo", true),
            ("foobar/x", "foo", false),
            ("foo", "foo", false),
            ("", "foo", false),
            ("", "", false),
            ("././foo/bar", "foo", true),
            (".//foo/bar", "foo", true),
            ("a//foo//b", "foo", true),
            ("foo/", "foo", true),
            ("/foo/bar", "foo", true),
            ("a/foobar/b", "foo", false),
            ("src/nested/foo/bar.cj", "foo", true),
            ("foo/bar/baz", "foo/bar", true),
            ("x/foo/bar/baz", "foo/bar", true),
            ("x/foobar/baz", "foo/bar", false),
            ("./foo", "./foo", false),
            ("//", "", true),
            ("/", "", true),
        ];
        for (file, prefix, expected) in explicit_cases {
            assert_eq!(
                path_matches_prefix(file, prefix),
                expected,
                "case file={file:?} prefix={prefix:?}"
            );
            assert_eq!(
                path_matches_prefix(file, prefix),
                legacy_path_matches_prefix(file, prefix),
                "legacy equivalence file={file:?} prefix={prefix:?}"
            );
        }

        // 穷举交叉验证边界字符组合（空串、点、嵌套斜杠、前后缀重合等）。
        let corpus = [
            "",
            ".",
            "./",
            "././",
            "/",
            "//",
            "foo",
            "foo/",
            "/foo",
            "/foo/",
            "./foo",
            "././foo",
            "a/foo",
            "a/foo/b",
            "a/foobar",
            "foobar/b",
            "foo/bar",
            "foo//bar",
            "foo///bar",
            "x/foo//bar/y",
            "a//foo/",
            "foo/bar/baz",
            "x/foobar/y",
            "a/./foo/b",
            "源/foo/文件",
            "源/afoo/b",
        ];
        let prefixes = [
            "", ".", "./", "/", "foo", "foo/", "/foo", "foo/bar", "bar", "源", "foo//bar",
        ];
        for f in corpus {
            for p in prefixes {
                assert_eq!(
                    path_matches_prefix(f, p),
                    legacy_path_matches_prefix(f, p),
                    "brute force file={f:?} prefix={p:?}"
                );
            }
        }
    }

    #[test]
    fn boundary_excludes_node_matches_legacy_without_allocation() {
        let b = boundary(&["artifacts", "vendor/nested"]);
        let keys = [
            "sourcePath",
            "file",
            "path",
            "manifestPath",
            "packageRoot",
            "sourceRootDir",
            "crateRootFile",
            "repoRoot",
            "workspaceRoot",
            "moduleDir",
        ];
        for key in keys {
            let node = json!({"id": "n", "properties": {key: "x/artifacts/y"}});
            assert!(
                boundary_excludes_node(&b, &node),
                "key {key} should exclude"
            );
            assert_eq!(
                boundary_excludes_node(&b, &node),
                legacy_excludes_node(&b, &node)
            );
        }
        let samples = [
            json!({"id": "1", "properties": {"sourcePath": "src/ok.rs", "file": "artifacts/a.rs"}}),
            json!({"id": "2", "properties": {"sourcePath": "", "file": "artifacts/a.rs"}}),
            json!({"id": "3", "properties": {"sourcePath": "vendor/nested/a.rs"}}),
            json!({"id": "4", "properties": {"sourcePath": "./vendor/nested/a.rs"}}),
            json!({"id": "5", "properties": {"path": "vendor/nested2/a.rs"}}),
            json!({"id": "6", "properties": {}}),
            json!({"id": "7"}),
        ];
        for node in samples {
            assert_eq!(
                boundary_excludes_node(&b, &node),
                legacy_excludes_node(&b, &node)
            );
        }
    }

    #[test]
    fn scope_analysis_result_fast_noop_shares_arc_and_filters_without_dangling() {
        let result = Arc::new(sample_result());
        let gv = GraphView::build(&result);

        // 1. 无排除命中（前缀存在但图内无文件匹配）→ 必须 Arc::ptr_eq 共享原 JSON。
        let noop_b = boundary(&["nonexistent_prefix"]);
        let fast_noop = scope_analysis_result_fast(&noop_b, &result, &gv).unwrap();
        assert!(
            Arc::ptr_eq(&fast_noop, &result),
            "no-op must share original Arc"
        );
        assert_eq!(fast_noop.as_ref(), &noop_b.scope_analysis_result(&result));

        // 显式空边界同样走 Arc::clone(result)。
        let empty_b = boundary(&[]);
        let fast_empty = scope_analysis_result_fast(&empty_b, &result, &gv).unwrap();
        assert!(Arc::ptr_eq(&fast_empty, &result));

        // 2. 有排除命中 → 不共享原 Arc，过滤结果与 legacy 完全一致且无 dangling edge。
        let b = boundary(&["artifacts"]);
        let filtered = scope_analysis_result_fast(&b, &result, &gv).unwrap();
        assert!(!Arc::ptr_eq(&filtered, &result));
        assert_eq!(filtered.as_ref(), &b.scope_analysis_result(&result));
        let nodes = filtered["graph"]["nodes"].as_array().unwrap();
        let node_ids: std::collections::HashSet<&str> =
            nodes.iter().filter_map(|n| n["id"].as_str()).collect();
        assert_eq!(node_ids.len(), 2);
        for edge in filtered["graph"]["edges"].as_array().unwrap() {
            assert!(node_ids.contains(edge["source"].as_str().unwrap()));
            assert!(node_ids.contains(edge["target"].as_str().unwrap()));
        }
        assert_eq!(filtered["graph"]["edges"].as_array().unwrap().len(), 1);
        assert_eq!(
            filtered["graph"]["diagnostics"].as_array().unwrap().len(),
            1
        );
        assert_eq!(filtered["summary"]["symbolCount"], 3, "非 graph 顶层键保留");

        // 3. 节点全保留但存在指向图外的 dangling 输入边：原实现会剔除该边，快路径不得误走 Arc 共享。
        let mut dangling = sample_result();
        dangling["graph"]["edges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "CALLS", "source": "a", "target": "external-missing"}));
        let dangling_arc = Arc::new(dangling);
        let out =
            scope_analysis_result_fast(&noop_b, &dangling_arc, &GraphView::build(&dangling_arc))
                .unwrap();
        assert_eq!(out.as_ref(), &noop_b.scope_analysis_result(&dangling_arc));
        assert_eq!(out["graph"]["edges"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn scoped_to_noop_matches_legacy_and_drops_dangling_external_edges() {
        let result = sample_result();
        let gv = GraphView::build(&result);

        // 前缀未命中任何节点/诊断：走 clone_shallow + source_boundary 路径。
        let b = boundary(&["nonexistent"]);
        let scoped = gv.scoped_to(&b);
        assert_eq!(scoped.nodes_by_id.len(), gv.nodes_by_id.len());
        assert_eq!(scoped.outgoing.len(), gv.outgoing.len());
        assert_eq!(scoped.incoming.len(), gv.incoming.len());
        assert_eq!(scoped.diagnostics.len(), gv.diagnostics.len());
        assert_eq!(
            scoped
                .source_boundary
                .as_ref()
                .map(|x| &x.excluded_prefixes),
            Some(&b.excluded_prefixes)
        );
        assert!(graph_view_scope_is_noop(&gv, &b));

        // 仅诊断命中排除前缀 → 不能走 no-op。
        let diag_b = boundary(&["artifacts"]);
        assert!(!graph_view_scope_is_noop(&gv, &diag_b));

        // 图外 target 边：即使无节点/诊断被排除，原 scoped_to 也会把 external 边滤掉，no-op 判定必须为 false。
        let mut raw = sample_result();
        raw["graph"]["edges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "CALLS", "source": "a", "target": "outside-not-in-nodes"}));
        let gv2 = GraphView::build(&raw);
        assert!(gv2.outgoing.contains_key("a"));
        assert!(!graph_view_scope_is_noop(&gv2, &b));
        let scoped2 = gv2.scoped_to(&b);
        assert!(
            scoped2
                .outgoing
                .get("a")
                .is_none_or(|list| list.iter().all(|e| e["target"] != "outside-not-in-nodes")),
            "dangling/external edge must not leak from no-op path"
        );
    }

    fn cache_key(fingerprint: &str, b: &ProjectSourceBoundary) -> ScopedViewKey {
        ScopedViewKey {
            root: "/repo".to_string(),
            language: "rust".to_string(),
            source_fingerprint: fingerprint.to_string(),
            boundary: boundary_key(b),
        }
    }

    #[test]
    fn scoped_view_cache_hit_miss_boundary_isolation_eviction_and_clear() {
        let base_result = Arc::new(sample_result());
        let base_gv = Arc::new(GraphView::build(&base_result));
        let scoped_gv = Arc::new(base_gv.scoped_to(&boundary(&["artifacts"])));
        let scoped_res = Arc::new(boundary(&["artifacts"]).scope_analysis_result(&base_result));

        let mut cache = ScopedViewCache::default();
        let b1 = boundary(&["artifacts"]);
        let k1 = cache_key("fp-1", &b1);
        assert!(cache.get(&k1, &base_gv, &base_result).is_none());
        cache.put(
            k1.clone(),
            &base_gv,
            &base_result,
            scoped_gv.clone(),
            scoped_res.clone(),
            memory::BUDGET,
        );

        // 命中：相同 key + 相同基线 Arc。
        let (hg, hr) = cache.get(&k1, &base_gv, &base_result).expect("cache hit");
        assert!(Arc::ptr_eq(&hg, &scoped_gv));
        assert!(Arc::ptr_eq(&hr, &scoped_res));

        // sourceFingerprint 不同 → miss。
        assert!(cache
            .get(&cache_key("fp-2", &b1), &base_gv, &base_result)
            .is_none());

        // excluded_prefixes 不同 → boundary_key 不同 → miss。
        let b2 = boundary(&["target"]);
        assert_ne!(boundary_key(&b1), boundary_key(&b2));
        assert!(cache
            .get(&cache_key("fp-1", &b2), &base_gv, &base_result)
            .is_none());

        // project_scope 不同（excluded_prefixes 相同）→ boundary_key 不同 → miss。
        let mut b3 = b1.clone();
        b3.project_scope = Some(json!({"projectIdentity": {"name": "p1"}}));
        let mut b4 = b1.clone();
        b4.project_scope = Some(json!({"projectIdentity": {"name": "p2"}}));
        assert_ne!(boundary_key(&b3), boundary_key(&b4));
        assert_ne!(boundary_key(&b1), boundary_key(&b3));
        assert!(cache
            .get(&cache_key("fp-1", &b3), &base_gv, &base_result)
            .is_none());

        // 基线 Arc 替换（即使 key 字符串相同）→ Weak/Arc::ptr_eq 校验失败 → miss。
        let other_result = Arc::new(sample_result());
        let other_gv = Arc::new(GraphView::build(&other_result));
        assert!(cache.get(&k1, &other_gv, &other_result).is_none());
        // 上面的 get 已剔除失配项，重新放入后 clear 应清空。
        cache.put(
            k1.clone(),
            &base_gv,
            &base_result,
            scoped_gv.clone(),
            scoped_res.clone(),
            memory::BUDGET,
        );
        assert_eq!(cache.len(), 1);
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert!(cache.get(&k1, &base_gv, &base_result).is_none());

        // 容量淘汰：插入 MAX+2 条不同 key，容量恒为 MAX，最早条目被淘汰、最新条目保留。
        for i in 0..(MAX_SCOPED_VIEW_CACHE + 2) {
            let k = cache_key(&format!("fp-{i}"), &b1);
            cache.put(
                k,
                &base_gv,
                &base_result,
                scoped_gv.clone(),
                scoped_res.clone(),
                memory::BUDGET,
            );
        }
        assert_eq!(cache.len(), MAX_SCOPED_VIEW_CACHE);
        assert!(cache
            .get(&cache_key("fp-0", &b1), &base_gv, &base_result)
            .is_none());
        assert!(cache
            .get(
                &cache_key(&format!("fp-{}", MAX_SCOPED_VIEW_CACHE + 1), &b1),
                &base_gv,
                &base_result,
            )
            .is_some());
    }

    /// 种子化内存缓存（真实文件 + mtimes + scheduler），使 `get_or_analyze` 走新鲜内存命中，无需子进程。
    fn seed_memory_cache(
        cache: &mut McpCache,
        canonical: &Path,
        analyze_result: Value,
    ) -> (String, String) {
        let file_mtimes = scan_file_mtimes(canonical, "rust");
        let manifest_hashes = compute_manifest_hashes(canonical);
        let docs_mtimes: HashMap<String, u64> = file_mtimes
            .iter()
            .filter(|(p, _)| p.ends_with(".md"))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let scheduler = build_scheduler_metadata(canonical, "rust", false, None, None);
        let fp = scheduler_fingerprint(&scheduler.value).unwrap_or_default();
        let key = CacheKey {
            root: canonical.to_string_lossy().to_string(),
            language: "rust".to_string(),
            strict: false,
        };
        cache.insert_memory_entry(
            key,
            Arc::new(analyze_result.clone()),
            Arc::new(GraphView::build(&analyze_result)),
            file_mtimes,
            manifest_hashes,
            docs_mtimes,
            canonical,
            1,
            scheduler.value,
            scheduler.file_snapshot,
        );
        (fp, canonical.to_string_lossy().to_string())
    }

    #[test]
    fn get_scoped_analysis_caches_scoped_views_and_respects_freshness_and_clear() {
        let fixture = tempfile::tempdir().expect("temp fixture");
        let root = fixture.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("artifacts")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"scoped-cache-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();
        std::fs::write(root.join("artifacts/gen.rs"), "pub fn c() {}\n").unwrap();

        let canonical = root.canonicalize().unwrap();
        let mut raw = sample_result();
        raw["root"] = json!(canonical.to_string_lossy());
        raw["graph"]["nodes"][0]["properties"]["sourcePath"] = json!("src/lib.rs");
        raw["graph"]["nodes"][1]["properties"]["sourcePath"] = json!("src/lib.rs");
        raw["graph"]["nodes"][2]["properties"]["sourcePath"] = json!("artifacts/gen.rs");

        let mut cache = McpCache::ephemeral();
        let (fp1, root_key) = seed_memory_cache(&mut cache, &canonical, raw.clone());

        // 显式边界：只排除 artifacts，结果含 a、b 不含 c。
        let params = json!({
            "sourceBoundaryExcludedPrefixes": ["artifacts"],
        });
        let (gv1, raw1, _, _) =
            get_scoped_analysis(&mut cache, &canonical, "rust", &params).expect("first scoped");
        assert!(gv1.nodes_by_id.contains_key("a"));
        assert!(!gv1.nodes_by_id.contains_key("c"));
        assert_eq!(cache.scoped_views.len(), 1);
        assert!(cache.scoped_views.bytes() > 0);
        assert_eq!(
            cache.memory_bytes(),
            cache.entries_bytes() + cache.scoped_views.bytes()
        );

        // 重复调用命中 ScopedViewCache：返回同一个裁剪后 Arc。
        let (gv2, raw2, _, _) =
            get_scoped_analysis(&mut cache, &canonical, "rust", &params).expect("second scoped");
        assert!(
            Arc::ptr_eq(&gv1, &gv2),
            "repeated call must hit ScopedViewCache"
        );
        assert!(Arc::ptr_eq(&raw1, &raw2));
        assert_eq!(cache.scoped_views.len(), 1);

        // 不同 excluded_prefixes → 不命中旧边界缓存。
        let params_b = json!({"sourceBoundaryExcludedPrefixes": ["src"]});
        let (gvb, _, _, _) =
            get_scoped_analysis(&mut cache, &canonical, "rust", &params_b).expect("other boundary");
        assert!(!Arc::ptr_eq(&gv1, &gvb));
        assert!(!gvb.nodes_by_id.contains_key("a"));
        assert!(gvb.nodes_by_id.contains_key("c"));

        // 不同 project_scope（同 excluded_prefixes）→ 不命中。
        let params_scope = json!({
            "sourceBoundaryExcludedPrefixes": ["artifacts"],
            "projectScopeSelection": {"kind": "test-scope", "id": "p42"}
        });
        let (gvs, _, _, _) = get_scoped_analysis(&mut cache, &canonical, "rust", &params_scope)
            .expect("scoped with projectScope");
        assert!(!Arc::ptr_eq(&gv1, &gvs));
        assert_eq!(
            gvs.source_boundary
                .as_ref()
                .and_then(|b| b.project_scope.as_ref())
                .and_then(|s| s.get("id"))
                .and_then(Value::as_str),
            Some("p42")
        );

        // sourceFingerprint 变化（重新种子化新快照，指纹随之改变）→ miss 且反映新节点。
        let mut raw_new = raw.clone();
        raw_new["graph"]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "d", "kind": "function", "label": "d",
                "properties": {"sourcePath": "src/lib.rs", "name": "d"}
            }));
        raw_new["graph"]["edges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "CALLS", "source": "a", "target": "d"}));
        // 写入新源文件改变调度器文件指纹（rel_path 集合参与哈希），保证 sourceFingerprint 改变。
        std::fs::write(root.join("src/new_file.rs"), "pub fn d() {}\n").unwrap();
        let (fp2, _) = seed_memory_cache(&mut cache, &canonical, raw_new);
        assert_ne!(fp1, fp2, "new snapshot must produce new sourceFingerprint");
        let (gv_new, _, _, _) =
            get_scoped_analysis(&mut cache, &canonical, "rust", &params).expect("new fp scoped");
        assert!(!Arc::ptr_eq(&gv1, &gv_new));
        assert!(gv_new.nodes_by_id.contains_key("d"));
        let expected_new_key = ScopedViewKey {
            root: root_key,
            language: "rust".to_string(),
            source_fingerprint: fp2,
            boundary: boundary_key(&boundary(&["artifacts"])),
        };
        assert!(cache
            .scoped_views
            .entries
            .iter()
            .any(|e| e.key == expected_new_key));

        // McpCache::clear 清理内存层时必须同步清空 scoped_views。
        cache.clear(None, None, "both");
        assert_eq!(
            cache.scoped_views.len(),
            0,
            "clear must invalidate scoped_views"
        );
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn get_scoped_analysis_never_returns_stale_data_after_file_edit() {
        let fixture = tempfile::tempdir().expect("temp fixture");
        let root = fixture.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"scoped-freshness\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let lib_path = root.join("src/lib.rs");
        std::fs::write(&lib_path, "pub fn alpha() {}\n").unwrap();

        let canonical = root.canonicalize().unwrap();
        let mut raw = json!({
            "language": "rust",
            "root": canonical.to_string_lossy(),
            "graph": {
                "nodes": [
                    {"id": "alpha", "kind": "symbol", "label": "symbol", "properties": {"name": "alpha", "symbolKind": "function", "sourcePath": "src/lib.rs", "packageName": "scoped_freshness", "lineStart": 1, "lineEnd": 1}}
                ],
                "edges": [],
                "diagnostics": [],
                "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
            },
            "analysis": {"complete": true, "analyzedFiles": ["src/lib.rs"], "failedFiles": [], "skippedFiles": []}
        });
        // 让 summary/graph analysis 完整，避免增量契约报错。
        raw["summary"] = json!({"symbolCount": 1, "nodeCount": 1, "edgeCount": 0});

        let mut cache = McpCache::ephemeral();
        seed_memory_cache(&mut cache, &canonical, raw);

        // 非空前缀但图内无匹配（例如 vendor）：no-op 快路径，第一次查询建立 scoped cache 条目。
        let params = json!({"sourceBoundaryExcludedPrefixes": ["vendor"]});
        let (gv1, raw1, _, _) =
            get_scoped_analysis(&mut cache, &canonical, "rust", &params).expect("first");
        assert!(gv1.nodes_by_id.contains_key("alpha"));
        assert_eq!(raw1["graph"]["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(cache.scoped_views.len(), 1);

        // 确保 mtime（含秒/毫秒粒度）变化后修改源文件并新增 beta 符号。
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(&lib_path, "pub fn alpha() {}\npub fn beta() {}\n").unwrap();

        // get_or_analyze 的新鲜度检查必须先识别 stale 并重建/增量更新，ScopedViewCache 不得返回旧图。
        let (gv2, raw2, _, _) =
            get_scoped_analysis(&mut cache, &canonical, "rust", &params).expect("after edit");
        let has_beta = gv2
            .nodes_by_id
            .values()
            .any(|n| n["properties"]["name"].as_str() == Some("beta"))
            || raw2["graph"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|n| n["properties"]["name"].as_str() == Some("beta"));
        assert!(
            has_beta,
            "after editing file, scoped analysis must reflect new symbol beta, got {raw2}"
        );
    }

    /// 构造较大的样本图，拉开基线 JSON 与派生增量字节的差距，便于验证计费与预算。
    fn large_sample_result(node_count: usize) -> Value {
        let mut nodes = Vec::with_capacity(node_count);
        let mut edges = Vec::with_capacity(node_count.saturating_sub(1));
        for i in 0..node_count {
            let dir = if i % 2 == 0 { "src" } else { "artifacts" };
            nodes.push(json!({
                "id": format!("sym:{i}"),
                "kind": "function",
                "label": format!("func_{i}"),
                "properties": {
                    "sourcePath": format!("{dir}/module_{i}.rs"),
                    "name": format!("func_{i}"),
                    "signature": format!("pub fn func_{i}(arg: usize) -> Result<String, std::io::Error> {{ /* heap padding {i} */ }}")
                }
            }));
            if i > 0 {
                edges.push(json!({
                    "type": "CALLS",
                    "source": format!("sym:{}", i - 1),
                    "target": format!("sym:{i}"),
                    "properties": {"reason": "direct call heuristic padding text"}
                }));
            }
        }
        json!({
            "language": "rust",
            "root": "/repo",
            "summary": {"nodeCount": node_count},
            "graph": {"nodes": nodes, "edges": edges, "diagnostics": []}
        })
    }

    #[test]
    fn scoped_view_noop_does_not_double_count_baseline_json_bytes() {
        let base_result = Arc::new(large_sample_result(400));
        let base_gv = Arc::new(GraphView::build(&base_result));
        // 非空前缀但无节点/诊断命中 → no-op 快路径共享基线 JSON Arc。
        let noop_b = boundary(&["nonexistent_prefix"]);
        let scoped_result = scope_analysis_result_fast(&noop_b, &base_result, &base_gv).unwrap();
        assert!(Arc::ptr_eq(&scoped_result, &base_result));

        let mut cache = McpCache::ephemeral();
        cache.insert_memory_entry(
            CacheKey {
                root: "/repo".to_string(),
                language: "rust".to_string(),
                strict: false,
            },
            Arc::clone(&base_result),
            Arc::clone(&base_gv),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            Path::new("/repo"),
            1,
            Value::Null,
            vec![],
        );
        let entries_only = cache.entries_bytes();
        assert_eq!(cache.memory_bytes(), entries_only);

        let scoped_gv = Arc::new(base_gv.scoped_to(&noop_b));
        let remaining = memory::BUDGET.saturating_sub(entries_only);
        cache.scoped_views.put(
            cache_key("noop-fp", &noop_b),
            &base_gv,
            &base_result,
            scoped_gv,
            Arc::clone(&scoped_result),
            remaining,
        );

        let noop_bytes = cache.scoped_views.bytes();
        let baseline_json = memory::json_heap(&base_result);
        assert!(noop_bytes > 0, "index container overhead must be counted");
        assert!(
            noop_bytes < baseline_json / 4 && noop_bytes * 4 < entries_only,
            "no-op must not double-count baseline JSON: noop={noop_bytes}, json={baseline_json}, entry={entries_only}"
        );
        assert_eq!(cache.memory_bytes(), entries_only + noop_bytes);
    }

    #[test]
    fn filtered_scoped_view_bytes_counted_in_mcp_cache_total_and_budget() {
        let base_result = Arc::new(large_sample_result(400));
        let base_gv = Arc::new(GraphView::build(&base_result));
        let mut cache = McpCache::ephemeral();
        cache.insert_memory_entry(
            CacheKey {
                root: "/repo".to_string(),
                language: "rust".to_string(),
                strict: false,
            },
            Arc::clone(&base_result),
            Arc::clone(&base_gv),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            Path::new("/repo"),
            1,
            Value::Null,
            vec![],
        );

        let b = boundary(&["artifacts"]);
        let scoped_result = scope_analysis_result_fast(&b, &base_result, &base_gv).unwrap();
        assert!(!Arc::ptr_eq(&scoped_result, &base_result));
        let scoped_gv = Arc::new(base_gv.scoped_to(&b));
        assert!(scoped_gv.nodes_by_id.len() < base_gv.nodes_by_id.len());

        let entries_only = cache.entries_bytes();
        let remaining = memory::BUDGET.saturating_sub(entries_only);
        cache.scoped_views.put(
            cache_key("filtered-fp", &b),
            &base_gv,
            &base_result,
            Arc::clone(&scoped_gv),
            Arc::clone(&scoped_result),
            remaining,
        );

        let scoped_bytes = cache.scoped_views.bytes();
        assert!(
            scoped_bytes >= memory::json_heap(&scoped_result),
            "newly allocated filtered JSON must be counted: scoped={scoped_bytes}, json={}",
            memory::json_heap(&scoped_result)
        );
        assert_eq!(cache.memory_bytes(), entries_only + scoped_bytes);
        assert!(cache.memory_bytes() > entries_only);
    }

    #[test]
    fn scoped_view_budget_pressure_evicts_oldest_or_skips_oversized() {
        let base_result = Arc::new(large_sample_result(200));
        let base_gv = Arc::new(GraphView::build(&base_result));
        let b1 = boundary(&["artifacts"]);
        let b2 = boundary(&["src"]);
        let b3 = boundary(&["src/module_0.rs"]);
        let (g1, r1) = (
            Arc::new(base_gv.scoped_to(&b1)),
            scope_analysis_result_fast(&b1, &base_result, &base_gv).unwrap(),
        );
        let (g2, r2) = (
            Arc::new(base_gv.scoped_to(&b2)),
            scope_analysis_result_fast(&b2, &base_result, &base_gv).unwrap(),
        );
        let (g3, r3) = (
            Arc::new(base_gv.scoped_to(&b3)),
            scope_analysis_result_fast(&b3, &base_result, &base_gv).unwrap(),
        );
        let k1 = cache_key("fp-b1", &b1);
        let k2 = cache_key("fp-b2", &b2);
        let k3 = cache_key("fp-b3", &b3);

        // 分别测得 k1、k2 单条精确计费（不同保留文件路径长度会导致字节数略有差异）。
        let mut tmp = ScopedViewCache::default();
        tmp.put(
            k1.clone(),
            &base_gv,
            &base_result,
            g1.clone(),
            r1.clone(),
            memory::BUDGET,
        );
        let s1 = tmp.bytes();
        tmp.clear();
        tmp.put(
            k2.clone(),
            &base_gv,
            &base_result,
            g2.clone(),
            r2.clone(),
            memory::BUDGET,
        );
        let s2 = tmp.bytes();

        let mut cache = ScopedViewCache::default();
        cache.put(k1.clone(), &base_gv, &base_result, g1, r1, memory::BUDGET);
        assert!(cache.get(&k1, &base_gv, &base_result).is_some());

        // 剩余预算只够放任意一条派生视图（s1.max(s2)）：插入第二条时淘汰最久未使用的 k1。
        let single_view_budget = s1.max(s2);
        cache.put(
            k2.clone(),
            &base_gv,
            &base_result,
            g2,
            r2,
            single_view_budget,
        );
        assert_eq!(cache.len(), 1);
        assert!(cache.bytes() <= single_view_budget);
        assert!(cache.get(&k1, &base_gv, &base_result).is_none());
        assert!(cache.get(&k2, &base_gv, &base_result).is_some());

        // 单条派生视图超过剩余预算：直接跳过缓存，且不误删仍在预算内的现有条目。
        let before_bytes = cache.bytes();
        cache.put(k3, &base_gv, &base_result, g3, r3, 128);
        assert!(cache
            .get(&cache_key("fp-b3", &b3), &base_gv, &base_result)
            .is_none());
        assert!(cache.get(&k2, &base_gv, &base_result).is_some());
        assert_eq!(cache.bytes(), before_bytes);

        // enforce_budget 兜底：预算收紧到 0 时清空全部派生视图。
        cache.enforce_budget(0);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.bytes(), 0);
    }
}
