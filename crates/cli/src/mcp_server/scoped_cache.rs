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

// ────────────────────────────────────────────────────────────────
// impact 热结果缓存（有界 LRU + 强新鲜度门禁 + Weak 基线 ABA 防护）
// ────────────────────────────────────────────────────────────────

/// impact 结果缓存最大条数（LRU 淘汰）。
pub(super) const MAX_IMPACT_RESULT_CACHE: usize = 32;
/// impact 结果缓存估算总字节硬上限（4 MiB，含全部 key/value/辅助元数据字节，独立于 256 MiB 主图预算）。
pub(super) const MAX_IMPACT_RESULT_BYTES: usize = 4 * 1024 * 1024;

/// 递归排序对象键后生成规范 JSON 字符串：不依赖 serde_json `preserve_order` feature，
/// 且完整保留所有入参字段（含 change、platform、游标、分页、边界前缀等），杜绝参数碰撞。
pub(super) fn canonical_json_string(value: &Value) -> String {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort_unstable();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).unwrap_or_default());
                    out.push(':');
                    write(&map[*k], out);
                }
                out.push('}');
            }
            Value::Array(arr) => {
                out.push('[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            other => {
                out.push_str(&serde_json::to_string(other).unwrap_or_default());
            }
        }
    }
    let mut out = String::with_capacity(128);
    write(value, &mut out);
    out
}

/// 收集不体现在 params 中、但会影响 handle_impact_preview 输出的环境变量预算参数。
pub(super) fn impact_env_key() -> String {
    let names = [
        "CODELATTICE_GRAPH_MAX_VISITED",
        "CODELATTICE_GRAPH_MAX_QUEUE",
        "CODELATTICE_REPORT_MAX_BYTES",
        "CODELATTICE_SNIPPET_MAX_FILE_BYTES",
        "CODELATTICE_TEST_TRANSITIVE_DEPTH",
        "CODELATTICE_TEST_TRANSITIVE_MAX_NODES",
        "CODELATTICE_TEST_HEURISTIC_MAX_EDGES",
        "CODELATTICE_CALL_SITE_LIMIT",
        "CODELATTICE_MCP_DAILY",
        "CODELATTICE_FFI_MAX_NATIVE_FILES",
        "CODELATTICE_FFI_MAX_NODES",
        "CODELATTICE_FFI_MAX_TOTAL_BYTES",
        "CODELATTICE_FFI_MAX_MANIFEST_BYTES",
    ];
    names
        .iter()
        .map(|name| std::env::var(name).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\u{1f}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ImpactCacheKey {
    pub root: String,
    pub language: String,
    pub source_fingerprint: String,
    pub boundary: String,
    pub params_key: String,
    pub env_key: String,
}

/// 缓存条目记录的「直接读盘小文件实时戳」：文件类型（不跟随 symlink）+ 长度 + 内容 SHA-256。
/// - `kind`：0=不存在/stat 失败，1=常规文件，2=符号链接，3=其他文件类型；
/// - 预算内哈希全文，超预算仍校验生成标记所在的文件头；
/// - 符号链接记录 `read_link` 目标字节哈希，常规文件换成指向相同内容的 symlink 会因 `kind` 改变而失配。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LiveFileStamp {
    pub path: String,
    pub kind: u8,
    pub len: u64,
    pub sha256: String,
    pub hash_limit: u64,
}

impl LiveFileStamp {
    pub(super) fn capture(path: &Path, hash_limit: u64) -> Self {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let path_str = path.to_string_lossy().into_owned();
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => {
                return Self {
                    path: path_str,
                    kind: 0,
                    len: 0,
                    sha256: String::new(),
                    hash_limit,
                };
            }
        };
        let ft = meta.file_type();
        let len = meta.len();
        if ft.is_symlink() {
            let link_hash = std::fs::read_link(path)
                .ok()
                .map(|p| format!("{:x}", Sha256::digest(p.as_os_str().as_encoded_bytes())))
                .unwrap_or_default();
            return Self {
                path: path_str,
                kind: 2,
                len,
                sha256: link_hash,
                hash_limit,
            };
        }
        if !ft.is_file() {
            return Self {
                path: path_str,
                kind: 3,
                len,
                sha256: String::new(),
                hash_limit,
            };
        }
        // header_for 不受 snippet 大小限制。超预算文件只读文件头，避免每次命中扫描大文件。
        let budget = if len > hash_limit {
            HEADER_HASH_LIMIT.min(hash_limit)
        } else {
            hash_limit
        };
        let mut buf = Vec::with_capacity(len.min(budget).min(64 * 1024) as usize);
        let sha256 =
            match std::fs::File::open(path).and_then(|f| f.take(budget).read_to_end(&mut buf)) {
                Ok(_) => format!("{:x}", Sha256::digest(&buf)),
                Err(_) => "__read_error__".to_string(),
            };
        Self {
            path: path_str,
            kind: 1,
            len,
            sha256,
            hash_limit,
        }
    }

    fn still_matches(&self) -> bool {
        // header_for 会跟随源文件链接，单凭链接文本或读失败无法确认内容，保守重算。
        self.kind != 2
            && self.sha256 != "__read_error__"
            && *self == Self::capture(Path::new(&self.path), self.hash_limit)
    }

    fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.path.capacity() + self.sha256.capacity()
    }
}

struct ImpactResultEntry {
    key: ImpactCacheKey,
    // 基线只持 Weak，不阻止 McpCache 淘汰全图；命中时 upgrade + Arc::ptr_eq 校验。
    base_gv: Weak<GraphView>,
    base_result: Weak<Value>,
    /// 未合并 cache_meta 的内部输出 Value：每次返回前用最新 cache_meta 合并并刷新 snapshot 字段。
    output: Arc<Value>,
    /// 估算堆字节（json_heap(output) + key/native_stamp/live_files 全部 key/value/aux 元数据字节）。
    bytes: usize,
    /// 写入时验证通过的 native_snapshot_stamp（== initial_native_stamp）。
    native_stamp: String,
    /// 计算直接读取的磁盘小文件戳（test json、generated 清单/头文件、snippet 源文件）。
    live_files: Vec<LiveFileStamp>,
}

/// 有界 LRU impact 结果缓存：严格只存结果行，最多 32 条且总估算字节（含全部 key/value/aux 元数据）<= 4 MiB。
/// 内存计入 `McpCache::memory_bytes()`，并随 `IdleTimer` / `trim` / `clear` 清理。
#[derive(Default)]
pub(super) struct ImpactResultCache {
    entries: VecDeque<ImpactResultEntry>,
    #[cfg(test)]
    pub(super) hits: u64,
}

impl ImpactResultCache {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn last_output_weak(&self) -> Option<Weak<Value>> {
        self.entries.back().map(|e| Arc::downgrade(&e.output))
    }

    fn entries_bytes(&self) -> usize {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    pub(super) fn bytes(&self) -> usize {
        self.entries_bytes()
    }

    /// 主缓存淘汰 `(root, language)` 条目时按结构化字段精确移除关联 impact 结果（绝不用 JSON 字符串前缀匹配），
    /// 并顺带清理 Weak 基线已释放的项。
    pub(super) fn remove_for_evicted_base(&mut self, root: &str, language: &str) {
        self.entries.retain(|e| {
            let same_base = e.key.root == root && e.key.language == language;
            let base_alive = e.base_gv.strong_count() > 0 && e.base_result.strong_count() > 0;
            !same_base && base_alive
        });
    }

    /// 预算收敛：仅淘汰最久未使用条目直到 entries 字节不超过 `budget`（`put` 已自限 4 MiB）。
    #[cfg(test)]
    pub(super) fn enforce_budget(&mut self, budget: usize) {
        while !self.entries.is_empty() && self.entries_bytes() > budget {
            self.entries.pop_front();
        }
    }

    pub(super) fn get(
        &mut self,
        key: &ImpactCacheKey,
        base_gv: &Arc<GraphView>,
        base_result: &Arc<Value>,
        live_native_stamp: &str,
        initial_native_stamp: &str,
    ) -> Option<Arc<Value>> {
        let pos = self.entries.iter().position(|e| &e.key == key)?;
        let base_matches = {
            let entry = &self.entries[pos];
            !initial_native_stamp.is_empty()
                && entry.native_stamp == live_native_stamp
                && entry.native_stamp == initial_native_stamp
                && entry
                    .base_gv
                    .upgrade()
                    .is_some_and(|g| Arc::ptr_eq(&g, base_gv))
                && entry
                    .base_result
                    .upgrade()
                    .is_some_and(|r| Arc::ptr_eq(&r, base_result))
        };
        if !base_matches {
            // 同 key 但基线 Arc 或 native FFI 戳已变化/偏离建图基线：剔除旧项按 miss 处理。
            self.entries.remove(pos);
            return None;
        }
        // 命中前逐文件核对直接读盘输入的类型与内容哈希；任一失配立即剔除旧项，绝不返回陈旧结果。
        if !self.entries[pos]
            .live_files
            .iter()
            .all(LiveFileStamp::still_matches)
        {
            self.entries.remove(pos);
            return None;
        }
        let entry = self.entries.remove(pos).expect("entry position found");
        #[cfg(test)]
        {
            self.hits += 1;
        }
        let out = Arc::clone(&entry.output);
        self.entries.push_back(entry);
        Some(out)
    }

    pub(super) fn put(
        &mut self,
        key: ImpactCacheKey,
        base_gv: &Arc<GraphView>,
        base_result: &Arc<Value>,
        output: Arc<Value>,
        native_stamp: String,
        live_files: Vec<LiveFileStamp>,
    ) {
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            self.entries.remove(pos);
        }
        let live_files_bytes = live_files.capacity() * std::mem::size_of::<LiveFileStamp>()
            + live_files
                .iter()
                .map(LiveFileStamp::estimated_bytes)
                .sum::<usize>();
        let entry_bytes = super::memory::json_heap(&output)
            + std::mem::size_of::<ImpactResultEntry>()
            + key.root.capacity()
            + key.language.capacity()
            + key.source_fingerprint.capacity()
            + key.boundary.capacity()
            + key.params_key.capacity()
            + key.env_key.capacity()
            + native_stamp.capacity()
            + live_files_bytes;
        // 单条超出 4 MiB 时跳过缓存，不驱逐既有有用条目。
        if entry_bytes > MAX_IMPACT_RESULT_BYTES {
            return;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_IMPACT_RESULT_CACHE
                || self.entries_bytes() + entry_bytes > MAX_IMPACT_RESULT_BYTES)
        {
            self.entries.pop_front();
        }
        self.entries.push_back(ImpactResultEntry {
            key,
            base_gv: Arc::downgrade(base_gv),
            base_result: Arc::downgrade(base_result),
            output,
            bytes: entry_bytes,
            native_stamp,
            live_files,
        });
    }
}

/// `get_scoped_analysis` 的后半段（已完成 `get_or_analyze` 与 `effective_boundary` 后复用），
/// 供 `handle_impact_preview` 未命中结果缓存时直接复用已验证的基线 `(gv, result)`，不重复跑新鲜度检查。
pub(super) fn scoped_view_for(
    cache: &mut McpCache,
    root: &Path,
    language: &str,
    gv: Arc<GraphView>,
    result: Arc<Value>,
    cache_meta: &Value,
    boundary: ProjectSourceBoundary,
    had_explicit: bool,
) -> (Arc<GraphView>, Arc<Value>) {
    if boundary.is_empty() && !had_explicit {
        return (gv, result);
    }
    let source_fingerprint =
        call_evidence::snapshot_fingerprint(&result, cache_meta).unwrap_or_default();
    let root_key = root
        .canonicalize()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| root.to_string_lossy().into_owned());
    let cache_key = ScopedViewKey {
        root: root_key,
        language: language.to_string(),
        source_fingerprint,
        boundary: boundary_key(&boundary),
    };
    if let Some((scoped_gv, scoped_result)) = cache.scoped_views.get(&cache_key, &gv, &result) {
        return (scoped_gv, scoped_result);
    }
    let scoped_result = scope_analysis_result_fast(&boundary, &result, &gv)
        .unwrap_or_else(|| Arc::new(boundary.scope_analysis_result(&result)));
    let mut scoped = gv.scoped_to(&boundary);
    scoped.source_boundary = Some(boundary);
    let scoped_gv = Arc::new(scoped);
    let remaining_budget = memory::BUDGET.saturating_sub(cache.entries_bytes());
    cache.scoped_views.put(
        cache_key,
        &gv,
        &result,
        Arc::clone(&scoped_gv),
        Arc::clone(&scoped_result),
        remaining_budget,
    );
    (scoped_gv, scoped_result)
}

// ────────────────────────────────────────────────────────────────
// impact 热缓存编排、实时盘输入校验与单次请求 fresh_once 作用域策略
// ────────────────────────────────────────────────────────────────

const TEST_CONFIG_REL: &str = "codelattice.test.json";
const GENERATED_MANIFEST_RELS: [&str; 2] =
    ["codelattice.generated.json", ".codelattice/generated.json"];
/// 分别对齐 load_test_commands、generated::Index::load 和 header_for 的读取范围。
const CONFIG_HASH_LIMIT: u64 = 64 * 1024;
const MANIFEST_HASH_LIMIT: u64 = 512 * 1024;
const HEADER_HASH_LIMIT: u64 = 2048;

fn snippet_max_file_bytes() -> u64 {
    std::env::var("CODELATTICE_SNIPPET_MAX_FILE_BYTES")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(8 * 1024 * 1024)
}

/// forceSync / forceRefresh / force 请求绝不消费此前 probe 遗留的 fresh_once。
pub(super) fn clear_fresh_once_for_force_params(cache: &mut McpCache, params: &Value) {
    if params["forceSync"].as_bool() == Some(true)
        || params["forceRefresh"].as_bool() == Some(true)
        || params["force"].as_bool() == Some(true)
    {
        cache.fresh_once = None;
    }
}

/// 将 fresh_once 严格约束在单次请求闭包内：进入前清空残留，闭包退出（含错误早退或 panic unwind）再次清空。
/// 与 McpCache Mutex 配合，即便多 worker 并发共享同一 McpCache 也不会跨请求泄漏新鲜度证明。
pub(super) fn run_with_fresh_once_scope<T>(
    cache: &mut McpCache,
    f: impl FnOnce(&mut McpCache) -> T,
) -> T {
    cache.fresh_once = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(cache)));
    cache.fresh_once = None;
    match result {
        Ok(v) => v,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn push_watch(map: &mut std::collections::BTreeMap<PathBuf, u64>, path: PathBuf, limit: u64) {
    map.entry(path)
        .and_modify(|cur| *cur = (*cur).max(limit))
        .or_insert(limit);
}

/// 每次 impact 计算都会读取的根级配置/清单路径（test json + generated 清单候选）。
fn config_watch_paths(root: &Path) -> Vec<(PathBuf, u64)> {
    let mut map = std::collections::BTreeMap::new();
    push_watch(&mut map, root.join(TEST_CONFIG_REL), CONFIG_HASH_LIMIT);
    for rel in GENERATED_MANIFEST_RELS {
        push_watch(&mut map, root.join(rel), MANIFEST_HASH_LIMIT);
    }
    map.into_iter().collect()
}

/// 收集本次 inner 输出实际读取过的磁盘小文件路径（snippet 文件 + generated 头文件 + 配置文件）。
/// 清单溯源与目标、snippet 可能重叠，按路径去重并保留最大读取预算。
fn impact_watch_paths(
    root: &Path,
    inner: &Value,
    generated: &Value,
    params: &Value,
) -> Vec<(PathBuf, u64)> {
    let mut map = std::collections::BTreeMap::new();
    for (p, limit) in config_watch_paths(root) {
        push_watch(&mut map, p, limit);
    }
    if let Some(target_file) = inner
        .get("targetFile")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        push_watch(&mut map, root.join(target_file), HEADER_HASH_LIMIT);
    }
    // 两组路径均来自 generated 已校验的相对路径，关闭 snippet 时仍需监视。
    for key in ["provenance", "specOutputs"] {
        for entry in generated[key].as_array().into_iter().flatten() {
            for field in ["generatedFile", "spec"] {
                if let Some(file) = entry[field].as_str().filter(|s| !s.is_empty()) {
                    push_watch(&mut map, root.join(file), HEADER_HASH_LIMIT);
                }
            }
        }
    }
    let include_snippet = !params["compact"].as_bool().unwrap_or(false)
        && params["includeSnippet"].as_bool().unwrap_or(true);
    if include_snippet {
        let max_bytes = snippet_max_file_bytes();
        if let Some(files) = inner.get("topImpactedFiles").and_then(Value::as_array) {
            for item in files {
                if item.get("contextSnippet").is_some() {
                    if let Some(file) = item
                        .get("file")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        push_watch(&mut map, root.join(file), max_bytes);
                    }
                }
            }
        }
        if let Some(symbols) = inner.get("impactedSymbols").and_then(Value::as_array) {
            for item in symbols {
                if item.get("sourceSnippet").is_some() {
                    if let Some(file) = item
                        .get("file")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        push_watch(&mut map, root.join(file), max_bytes);
                    }
                }
            }
        }
    }
    map.into_iter().collect()
}

fn capture_live_files(paths: &[(PathBuf, u64)]) -> Vec<LiveFileStamp> {
    paths
        .iter()
        .map(|(p, limit)| LiveFileStamp::capture(p, *limit))
        .collect()
}

/// MISS 重算时使用全新的 generated 索引（headers 惰性缓存为空、清单重新读取），
/// 避免同一基线 Arc 上旧的 generated.headers memo 掩盖头文件磁盘变更。
fn with_fresh_generated_index(gv: &GraphView) -> GraphView {
    let mut view = gv.clone_shallow();
    view.generated = Arc::new(generated::Index::load(Path::new(&gv.root), &gv.nodes_by_id));
    view
}

/// 查找本次 get_or_analyze 返回基线对应的 CacheEntry，取其建图时记录的 initial_native_stamp。
fn base_initial_native_stamp(
    cache: &McpCache,
    base_gv: &Arc<GraphView>,
    base_result: &Arc<Value>,
) -> Option<String> {
    cache
        .entries
        .values()
        .find(|e| {
            Arc::ptr_eq(&e.graph_view, base_gv) && Arc::ptr_eq(&e.analyze_result, base_result)
        })
        .and_then(|e| e.initial_native_stamp.clone())
}

/// FFI 缓存写入准入：FFI 证据当前且 stamp_before == stamp_after == initial_native_stamp。
/// stamp_before/after 任一偏离 initial 或前后不等（计算期间头文件 A→B→A 抖动）都拒绝入缓存。
pub(super) fn impact_store_admissible(
    stamp_before: &str,
    stamp_after: &str,
    initial_native_stamp: &str,
    native_fresh: bool,
) -> bool {
    native_fresh
        && !initial_native_stamp.is_empty()
        && stamp_before == stamp_after
        && stamp_after == initial_native_stamp
}

/// 用当前 base_meta 刷新 inner 内嵌的 snapshot 元数据字段，保证 HIT 与实时 uncached 逐字段一致。
fn refresh_live_snapshot_fields(inner: &mut Value, cache_meta: &Value) {
    let freshness = json!(cache_meta["freshness"].as_str().unwrap_or("unknown"));
    let stale_reason = cache_meta["staleReason"].clone();
    if let Some(obj) = inner.as_object_mut() {
        for path in [
            &["callEvidence", "snapshot"][..],
            &["impactReport", "snapshot"][..],
            &["snapshot"][..],
        ] {
            if let Some(snap) = obj
                .get_mut(path[0])
                .and_then(|v| v.get_mut(path[1]))
                .and_then(Value::as_object_mut)
            {
                snap.insert("freshness".to_string(), freshness.clone());
                snap.insert("staleReason".to_string(), stale_reason.clone());
            }
        }
        if obj.contains_key("freshness") {
            obj.insert(
                "freshness".to_string(),
                cache_meta
                    .get("freshness")
                    .cloned()
                    .unwrap_or(json!("unknown")),
            );
        }
    }
}

/// 单次克隆 inner 后原地刷新 snapshot 字段并合并最新 cache_meta，避免缓存 HIT 双份深拷贝。
fn wrap_with_live_cache_meta(inner: &Value, cache_meta: &Value) -> Value {
    let mut enriched = inner.clone();
    refresh_live_snapshot_fields(&mut enriched, cache_meta);
    if let (Some(obj), Some(meta)) = (enriched.as_object_mut(), cache_meta.as_object()) {
        for (k, v) in meta {
            obj.insert(k.clone(), v.clone());
        }
    }
    tool_result(&enriched)
}

/// `handle_impact_preview` 的完整热缓存编排（缓存资格、边界、native/live_files 校验、snapshot 刷新全部集中在此，
/// 保持 mcp_server.rs 冻结文件 hook 最小）。
pub(super) fn impact_preview_cached(
    cache: &mut McpCache,
    validated: &Path,
    language: &str,
    params: &Value,
    symbol: &str,
) -> Result<Value, Value> {
    clear_fresh_once_for_force_params(cache, params);
    // 必须先拿到最新基线 (base_gv, base_raw, base_meta)，再决定能否命中结果缓存。
    let (base_gv, base_raw, base_meta) = cache.get_or_analyze(validated, language, false)?;
    let fresh_fp = if base_meta["freshness"].as_str() == Some("fresh_snapshot") {
        call_evidence::snapshot_fingerprint(&base_raw, &base_meta).filter(|s| !s.is_empty())
    } else {
        None
    };

    if let Some(fp) = fresh_fp {
        let had_explicit = params.get("sourceBoundaryExcludedPrefixes").is_some();
        let fp_arg = base_meta["sourceFingerprint"].as_str().unwrap_or("");
        // 派生边界每次通过完整 inventory 计算（unbound::effective_boundary），与冷查询完全一致，不做浅层 memo。
        let boundary = unbound::effective_boundary(cache, validated, params, fp_arg);
        let root_key = validated
            .canonicalize()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| validated.to_string_lossy().into_owned());
        let key = ImpactCacheKey {
            root: root_key,
            language: language.to_string(),
            source_fingerprint: fp,
            boundary: boundary_key(&boundary),
            params_key: canonical_json_string(params),
            env_key: impact_env_key(),
        };
        let native_root = Path::new(&base_gv.root);
        let initial_native_stamp =
            base_initial_native_stamp(cache, &base_gv, &base_raw).unwrap_or_default();

        // HIT 门禁：native_stamp == live_stamp == initial_native_stamp、Weak/Arc::ptr_eq 基线一致、
        // live_files 类型与 SHA-256 未变（全部在 ImpactResultCache::get 内强制执行）。
        if !initial_native_stamp.is_empty() {
            let live_stamp = ffi_index::native_snapshot_stamp(native_root);
            if let Some(cached) = cache.impact_results.get(
                &key,
                &base_gv,
                &base_raw,
                &live_stamp,
                &initial_native_stamp,
            ) {
                return Ok(wrap_with_live_cache_meta(&cached, &base_meta));
            }
        }

        // MISS：派生裁剪视图（不重复 get_or_analyze），并捕获 stamp_before 后执行 inner、再捕获 stamp_after。
        let (gv, raw) = scoped_view_for(
            cache,
            validated,
            language,
            Arc::clone(&base_gv),
            Arc::clone(&base_raw),
            &base_meta,
            boundary,
            had_explicit,
        );
        let cfg_before = if initial_native_stamp.is_empty() {
            Vec::new()
        } else {
            capture_live_files(&config_watch_paths(validated))
        };
        let stamp_before = if initial_native_stamp.is_empty() {
            String::new()
        } else {
            ffi_index::native_snapshot_stamp(native_root)
        };
        let (inner, native_fresh, generated) = {
            let fresh_gen_gv = with_fresh_generated_index(&gv);
            impact_preview_inner_uncached(
                &fresh_gen_gv,
                &raw,
                &base_meta,
                params,
                symbol,
                validated,
            )?
        };
        let inner = Arc::new(inner);
        if !initial_native_stamp.is_empty() {
            let stamp_after = ffi_index::native_snapshot_stamp(native_root);
            let cfg_after = capture_live_files(&config_watch_paths(validated));
            // 仅当 native 戳前后一致且等于建图基线戳、配置文件未变、非带 staleReason 的重建首响应时入缓存。
            if impact_store_admissible(
                &stamp_before,
                &stamp_after,
                &initial_native_stamp,
                native_fresh,
            ) && cfg_before == cfg_after
                && base_meta["staleReason"].is_null()
            {
                let watch_paths = impact_watch_paths(validated, &inner, &generated, params);
                let live_files = capture_live_files(&watch_paths);
                cache.impact_results.put(
                    key,
                    &base_gv,
                    &base_raw,
                    Arc::clone(&inner),
                    stamp_after,
                    live_files,
                );
            }
        }
        return Ok(wrap_with_live_cache_meta(&inner, &base_meta));
    }

    // 非 fresh_snapshot 或无指纹：与原 get_scoped_analysis 完全一致的派生路径，不读写 impact_results。
    let had_explicit = params.get("sourceBoundaryExcludedPrefixes").is_some();
    let boundary = unbound::effective_boundary(
        cache,
        validated,
        params,
        base_meta["sourceFingerprint"].as_str().unwrap_or(""),
    );
    let (gv, raw) = scoped_view_for(
        cache,
        validated,
        language,
        base_gv,
        base_raw,
        &base_meta,
        boundary,
        had_explicit,
    );
    // 绕过结果缓存时仍可能复用旧图，清单与文件头都必须按本次请求重读。
    let gv = with_fresh_generated_index(&gv);
    let (inner, _, _) =
        impact_preview_inner_uncached(&gv, &raw, &base_meta, params, symbol, validated)?;
    Ok(wrap_with_live_cache_meta(&inner, &base_meta))
}

// ────────────────────────────────────────────────────────────────
// 单次请求内共享的完整新鲜度核验（合并 Cangjie 重复 build_project_model / scan_file_mtimes）
// ────────────────────────────────────────────────────────────────

pub(super) struct FreshSchedulerMeta {
    pub value: Value,
    pub files: Vec<FileSnapshot>,
}

pub(super) struct MemoryFreshnessOutcome {
    /// 与 `freshness::file_changes` 返回完全一致的文件级 StaleReason（供 delta/require_full 分支使用）。
    pub file_stale_reason: Option<StaleReason>,
    /// 与 legacy `stale_reason_code` 一致的 reason code 字符串；None 表示 fresh_snapshot。
    pub stale_reason_code: Option<String>,
    /// fresh_snapshot 时对应的最新 scheduler Value 与 file_snapshot。
    pub fresh_scheduler: Option<FreshSchedulerMeta>,
}

/// probe_analysis_cache 刚完成的完整新鲜度证明：单次消费、短时有效、Arc::ptr_eq 绑定具体基线条目。
/// 仅在同一请求调用栈内（probe → get_or_analyze，间隔亚毫秒）消除重复磁盘全量扫描；
/// 跨请求无法命中（超过 25ms 即失效并在 lookup_analysis 入口 take 掉，IdleTimer/clear 同步清空）。
pub(super) struct FreshOnceToken {
    pub key: CacheKey,
    pub base_gv: Weak<GraphView>,
    pub base_result: Weak<Value>,
    pub scheduler_value: Value,
    pub scheduler_files: Vec<FileSnapshot>,
    pub checked_at: Instant,
}

pub(super) fn fresh_once_matches(
    token: &FreshOnceToken,
    key: &CacheKey,
    entry_gv: &Arc<GraphView>,
    entry_raw: &Arc<Value>,
) -> bool {
    if token.key != *key || token.checked_at.elapsed() > Duration::from_millis(25) {
        return false;
    }
    let gv_ok = token
        .base_gv
        .upgrade()
        .is_some_and(|g| Arc::ptr_eq(&g, entry_gv));
    let raw_ok = token
        .base_result
        .upgrade()
        .is_some_and(|r| Arc::ptr_eq(&r, entry_raw));
    gv_ok && raw_ok
}

/// 对内存候选条目执行完整新鲜度核验（语义与 lookup_analysis 原内联 4 步完全一致，短路与 reason 码不变）。
pub(super) fn memory_freshness_outcome(
    entry: &CacheEntry,
    root: &Path,
    language: &str,
    strict: bool,
) -> MemoryFreshnessOutcome {
    #[cfg(feature = "tree-sitter-cangjie")]
    if matches!(language, "cangjie" | "cj") {
        if let Some(out) = cangjie_memory_freshness(entry, root, language, strict) {
            return out;
        }
    }
    legacy_memory_freshness(entry, root, language, strict)
}

/// `lookup_analysis` Layer 1 的新鲜度策略入口：
/// - 仅 `allow_once`（普通 `ReadMode::Query`）且 token 与 key/Arc 基线匹配时才复用 probe 证明；
/// - `ReadMode::Review` / `ReadMode::CacheOnly` 或任何非匹配场景一律执行实时磁盘新鲜度核验。
pub(super) fn memory_freshness_for_lookup(
    fresh_once: Option<&FreshOnceToken>,
    entry: &CacheEntry,
    key: &CacheKey,
    root: &Path,
    language: &str,
    strict: bool,
    allow_once: bool,
) -> MemoryFreshnessOutcome {
    let reused = if allow_once {
        fresh_once
            .filter(|tok| fresh_once_matches(tok, key, &entry.graph_view, &entry.analyze_result))
            .map(|tok| FreshSchedulerMeta {
                value: tok.scheduler_value.clone(),
                files: tok.scheduler_files.clone(),
            })
    } else {
        None
    };
    if let Some(sched) = reused {
        MemoryFreshnessOutcome {
            file_stale_reason: None,
            stale_reason_code: None,
            fresh_scheduler: Some(sched),
        }
    } else {
        memory_freshness_outcome(entry, root, language, strict)
    }
}

fn legacy_memory_freshness(
    entry: &CacheEntry,
    root: &Path,
    language: &str,
    strict: bool,
) -> MemoryFreshnessOutcome {
    let file_stale_reason = freshness::file_changes(entry, root, language);
    if let Some(reason) = &file_stale_reason {
        let code = reason.reason_code().to_string();
        return MemoryFreshnessOutcome {
            file_stale_reason,
            stale_reason_code: Some(code),
            fresh_scheduler: None,
        };
    }
    let manifest_stale = check_manifest_stale(root, &entry.manifest_hashes);
    let docs_stale = check_docs_stale(root, &entry.docs_mtimes, language);
    if let Some(reason) = manifest_stale.or(docs_stale) {
        return MemoryFreshnessOutcome {
            file_stale_reason: None,
            stale_reason_code: Some(reason.reason_code().to_string()),
            fresh_scheduler: None,
        };
    }
    let previous_fingerprint = scheduler_fingerprint(&entry.scheduler);
    let scheduler = build_scheduler_metadata(
        root,
        language,
        strict,
        previous_fingerprint.clone(),
        Some(entry.scheduler_files.clone()),
    );
    if scheduler_decision_action(&scheduler.value) != Some("reuse") {
        return MemoryFreshnessOutcome {
            file_stale_reason: None,
            stale_reason_code: Some(
                StaleReason::SchedulerFingerprintChanged
                    .reason_code()
                    .to_string(),
            ),
            fresh_scheduler: None,
        };
    }
    MemoryFreshnessOutcome {
        file_stale_reason: None,
        stale_reason_code: None,
        fresh_scheduler: Some(FreshSchedulerMeta {
            value: scheduler.value,
            files: scheduler.file_snapshot,
        }),
    }
}

#[cfg(feature = "tree-sitter-cangjie")]
fn cangjie_current_mtimes(
    root: &Path,
    root_canonical: &Path,
    paths: &[PathBuf],
) -> HashMap<String, u64> {
    let mut mtimes = HashMap::new();
    for path in paths {
        if let (Ok(rel), Ok(time)) = (
            path.strip_prefix(root_canonical),
            std::fs::metadata(path).and_then(|m| m.modified()),
        ) {
            mtimes.insert(
                rel.to_string_lossy().into_owned(),
                time.duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
            );
        }
    }
    // 与 scan_file_mtimes 中 walk_dir(docs_only=true, canonical_identity=false) 逐分支等价，
    // 用 entry.file_type()（Unix 即 lstat 类型）省去非 symlink 上重复的 symlink_metadata + stat。
    fn walk_docs(
        dir: &Path,
        root: &Path,
        root_canonical: &Path,
        mtimes: &mut HashMap<String, u64>,
    ) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                let outside_root = if ft.is_symlink() {
                    std::fs::canonicalize(&path)
                        .map(|target| !target.starts_with(root_canonical))
                        .unwrap_or(true)
                } else {
                    false
                };
                if outside_root {
                    continue;
                }
                let is_dir = if ft.is_dir() {
                    true
                } else if ft.is_symlink() {
                    path.is_dir()
                } else {
                    false
                };
                if is_dir {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if name.starts_with('.') || IGNORED_DIR_NAMES.contains(&name) {
                            continue;
                        }
                    }
                    walk_docs(&path, root, root_canonical, mtimes);
                } else {
                    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if file_name.ends_with(".tmp")
                        || file_name.ends_with(".swp")
                        || file_name.ends_with('~')
                        || file_name == ".DS_Store"
                    {
                        continue;
                    }
                    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if ext == "md" {
                        if let Ok(meta) = std::fs::metadata(&path) {
                            if let Ok(modified) = meta.modified() {
                                let ms = modified
                                    .duration_since(SystemTime::UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_millis() as u64;
                                if let Ok(rel) = path.strip_prefix(root) {
                                    mtimes.insert(rel.to_string_lossy().to_string(), ms);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    walk_docs(root, root, root_canonical, &mut mtimes);
    mtimes
}

#[cfg(feature = "tree-sitter-cangjie")]
fn manifest_hashes_with_project(
    root: &Path,
    project: &gitnexus_cangjie::project::CangjieProject,
    options: &gitnexus_cangjie::project::CangjieProjectOptions,
) -> HashMap<String, u64> {
    use std::hash::{Hash, Hasher};
    let mut hashes = HashMap::new();
    for manifest_name in MANIFEST_FILES {
        let path = root.join(manifest_name);
        if path.exists() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                let mut hash: u64 = 0xcbf29ce484222325;
                for byte in content.bytes() {
                    hash ^= byte as u64;
                    hash = hash.wrapping_mul(0x100000001b3);
                }
                hashes.insert(manifest_name.to_string(), hash);
            }
        }
    }
    if root.join("cjpm.toml").is_file() {
        // 与 source_schedule::cache_inputs 逐项同序哈希（DefaultHasher::new 固定种子，结果逐位一致）。
        let mut state = std::collections::hash_map::DefaultHasher::new();
        gitnexus_cangjie::graph::CANGJIE_REFERENCE_VERSION.hash(&mut state);
        options.normalized_scopes().hash(&mut state);
        project.consumer_scopes.hash(&mut state);
        serde_json::to_vec(&project.unindexed_consumers)
            .ok()
            .hash(&mut state);
        for path in project.manifest_files.iter().chain(
            project
                .source_files
                .iter()
                .filter(|p| !p.starts_with(&project.root)),
        ) {
            path.hash(&mut state);
            std::fs::read(path).ok().hash(&mut state);
        }
        hashes.insert("cangjie:project".into(), state.finish());
    }
    hashes
}

#[cfg(feature = "tree-sitter-cangjie")]
fn cangjie_memory_freshness(
    entry: &CacheEntry,
    root: &Path,
    language: &str,
    strict: bool,
) -> Option<MemoryFreshnessOutcome> {
    let root_canonical = root.canonicalize().ok()?;
    let options = gitnexus_cangjie::project::CangjieProjectOptions::from_env();
    let project =
        gitnexus_cangjie::project::build_project_model_with_options(&root_canonical, &options)
            .ok()?;
    // source_schedule::inputs 遇到 discovery_errors 返回 Err，走 legacy 分支保证 fallback 行为一致。
    if !project.discovery_errors.is_empty() {
        return None;
    }
    let mut paths = project.source_files.clone();
    paths.extend(project.manifest_files.iter().cloned());
    paths.sort();
    paths.dedup();

    let current_mtimes = cangjie_current_mtimes(root, &root_canonical, &paths);
    // 与 freshness::file_changes 完全一致（check_stale = freshness::classify 对比 scan_file_mtimes）。
    let change = freshness::classify(root, &entry.file_mtimes, current_mtimes.clone());
    let file_stale_reason = if !entry.delta.applied {
        change
    } else {
        let covered = match &change {
            Some(StaleReason::FileAdded(files) | StaleReason::FileModified(files)) => {
                entry.delta.removed_files.is_empty()
                    && delta_covers(files, &entry.delta.replaced_files)
            }
            Some(StaleReason::FileRemoved(files)) => {
                entry.delta.replaced_files.is_empty()
                    && delta_covers(files, &entry.delta.removed_files)
            }
            _ => false,
        };
        if covered {
            change
        } else {
            Some(StaleReason::MixedFiles)
        }
    };
    if let Some(reason) = &file_stale_reason {
        let code = reason.reason_code().to_string();
        return Some(MemoryFreshnessOutcome {
            file_stale_reason,
            stale_reason_code: Some(code),
            fresh_scheduler: None,
        });
    }

    let current_manifests = manifest_hashes_with_project(root, &project, &options);
    let manifest_stale = if current_manifests != entry.manifest_hashes {
        Some(StaleReason::ManifestChanged)
    } else {
        None
    };
    let docs_now: HashMap<String, u64> = current_mtimes
        .into_iter()
        .filter(|(p, _)| p.ends_with(".md"))
        .collect();
    let docs_stale = if docs_now != entry.docs_mtimes {
        Some(StaleReason::DocsChanged)
    } else {
        None
    };
    if let Some(reason) = manifest_stale.or(docs_stale) {
        return Some(MemoryFreshnessOutcome {
            file_stale_reason: None,
            stale_reason_code: Some(reason.reason_code().to_string()),
            fresh_scheduler: None,
        });
    }

    // 与 source_schedule::build_schedule（cangjie 分支，传入预计算 paths）+
    // build_scheduler_metadata 序列化后处理完全一致。
    let mut request = AnalysisRequest::new(&root_canonical, language)
        .with_scope(AnalysisScope::Graph)
        .with_strict(strict)
        .with_cache_intent(CacheIntent::ReusePreferred);
    if let Some(fp) = scheduler_fingerprint(&entry.scheduler) {
        request = request.with_previous_fingerprint(fp);
    }
    request = request.with_previous_files(entry.scheduler_files.clone());

    let mut base = root_canonical.as_path();
    for path in &paths {
        while !path.starts_with(base) {
            let Some(parent) = base.parent() else {
                return None;
            };
            base = parent;
        }
    }
    let mut scoped_req = request.clone();
    scoped_req.root = base.to_string_lossy().into_owned();
    let schedule_res =
        gitnexus_analysis_scheduler::build_schedule_with_files(&scoped_req, Some(&paths)).map(
            |mut schedule| {
                schedule.request.root = root_canonical.to_string_lossy().into_owned();
                schedule
            },
        );
    let (schedule_value, file_snapshot) = match schedule_res {
        Ok(schedule) => {
            let file_snapshot = schedule.file_snapshot.clone();
            match serde_json::to_value(schedule) {
                Ok(mut schedule_value) => {
                    let phase_count = schedule_value
                        .get("phases")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0);
                    if let Some(obj) = schedule_value.as_object_mut() {
                        obj.insert("phaseCount".to_string(), json!(phase_count));
                        obj.insert("scriptsExecuted".to_string(), json!(false));
                        obj.insert("runtimeExecuted".to_string(), json!(false));
                    }
                    (schedule_value, file_snapshot)
                }
                Err(err) => (
                    json!({"error":"scheduler_metadata_failed","message":err.to_string()}),
                    Vec::new(),
                ),
            }
        }
        Err(err) => (
            json!({
                "error": "scheduler_metadata_failed",
                "message": err.to_string(),
                "scriptsExecuted": false,
                "runtimeExecuted": false
            }),
            Vec::new(),
        ),
    };
    if scheduler_decision_action(&schedule_value) != Some("reuse") {
        return Some(MemoryFreshnessOutcome {
            file_stale_reason: None,
            stale_reason_code: Some(
                StaleReason::SchedulerFingerprintChanged
                    .reason_code()
                    .to_string(),
            ),
            fresh_scheduler: None,
        });
    }
    Some(MemoryFreshnessOutcome {
        file_stale_reason: None,
        stale_reason_code: None,
        fresh_scheduler: Some(FreshSchedulerMeta {
            value: schedule_value,
            files: file_snapshot,
        }),
    })
}

#[cfg(feature = "tree-sitter-cangjie")]
fn delta_covers(files: &[String], previous: &BTreeSet<String>) -> bool {
    let paths: BTreeSet<_> = files.iter().collect();
    previous.iter().all(|file| paths.contains(file))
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

    #[cfg(feature = "tree-sitter-cangjie")]
    #[test]
    fn cangjie_consolidated_freshness_matches_legacy_step_by_step() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(
            root.join("cjpm.toml"),
            "[package]\nname='freshfix'\nversion='0.1.0'\nsrc-dir='src'\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/main.cj"),
            "package freshfix\npublic func targetFn(): Int64 { return 1 }\n",
        )
        .unwrap();
        std::fs::write(root.join("docs/guide.md"), "# Guide v1\n").unwrap();
        std::fs::write(root.join(".hidden/skip.md"), "# hidden\n").unwrap();
        let canonical = root.canonicalize().unwrap();

        let raw = json!({
            "language": "cangjie",
            "root": canonical.to_string_lossy(),
            "summary": {"symbolCount": 1, "nodeCount": 1, "edgeCount": 0},
            "graph": {
                "nodes": [{"id": "n1", "kind": "function", "label": "symbol", "properties": {"name": "targetFn", "symbolKind": "function", "sourcePath": "src/main.cj", "lineStart": 2, "lineEnd": 2}}],
                "edges": [],
                "diagnostics": [],
                "analysis": {"complete": true, "analyzedFiles": ["src/main.cj"], "failedFiles": [], "skippedFiles": []}
            },
            "analysis": {"complete": true, "analyzedFiles": ["src/main.cj"], "failedFiles": [], "skippedFiles": []}
        });
        let mut cache = McpCache::ephemeral();
        let (_fp, _) = seed_memory_cache(&mut cache, &canonical, raw);
        // seed_memory_cache 使用 language="rust" 键与 scheduler，这里重新按 cangjie 播种。
        cache.clear(None, None, "memory");
        let file_mtimes = scan_file_mtimes(&canonical, "cangjie");
        let manifest_hashes = compute_manifest_hashes(&canonical);
        let docs_mtimes: HashMap<String, u64> = file_mtimes
            .iter()
            .filter(|(p, _)| p.ends_with(".md"))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let scheduler = build_scheduler_metadata(&canonical, "cangjie", false, None, None);
        cache.insert_memory_entry(
            CacheKey {
                root: canonical.to_string_lossy().into_owned(),
                language: "cangjie".to_string(),
                strict: false,
            },
            Arc::new(json!({"language":"cangjie","root":canonical.to_string_lossy(),"graph":{"nodes":[],"edges":[]}})),
            Arc::new(GraphView::build(&json!({"language":"cangjie","root":canonical.to_string_lossy(),"graph":{"nodes":[],"edges":[]}}))),
            file_mtimes,
            manifest_hashes,
            docs_mtimes,
            &canonical,
            1,
            scheduler.value,
            scheduler.file_snapshot,
        );

        let ckey = CacheKey {
            root: canonical.to_string_lossy().into_owned(),
            language: "cangjie".to_string(),
            strict: false,
        };
        // 直接验证 current_mtimes 与 manifest_hashes 与 legacy 函数逐位一致。
        let project = gitnexus_cangjie::project::build_project_model(&canonical).unwrap();
        let mut paths = project.source_files.clone();
        paths.extend(project.manifest_files.iter().cloned());
        paths.sort();
        paths.dedup();
        assert_eq!(
            cangjie_current_mtimes(&canonical, &canonical, &paths),
            scan_file_mtimes(&canonical, "cangjie")
        );
        assert_eq!(
            manifest_hashes_with_project(
                &canonical,
                &project,
                &gitnexus_cangjie::project::CangjieProjectOptions::from_env()
            ),
            compute_manifest_hashes(&canonical)
        );

        let compare = |cache: &McpCache, label: &str| {
            let e = cache.entries.get(&ckey).unwrap();
            let fast = memory_freshness_outcome(e, &canonical, "cangjie", false);
            let slow = legacy_memory_freshness(e, &canonical, "cangjie", false);
            assert_eq!(
                fast.stale_reason_code, slow.stale_reason_code,
                "{label} stale code"
            );
            assert_eq!(
                fast.file_stale_reason.as_ref().map(|r| r.reason_code()),
                slow.file_stale_reason.as_ref().map(|r| r.reason_code()),
                "{label} file_stale_reason"
            );
            assert_eq!(
                fast.fresh_scheduler.is_some(),
                slow.fresh_scheduler.is_some(),
                "{label} fresh presence"
            );
            if let (Some(f), Some(s)) = (&fast.fresh_scheduler, &slow.fresh_scheduler) {
                assert_eq!(
                    scheduler_fingerprint(&f.value),
                    scheduler_fingerprint(&s.value),
                    "{label} scheduler fingerprint"
                );
            }
            fast.stale_reason_code
        };

        // 1. 初始新鲜：必须 fresh_snapshot 且与 legacy 一致。
        assert_eq!(compare(&cache, "initial"), None);

        // 2. 修改 .cj 源文件（同字节长度修改也可被 content_digest 捕获）。
        std::fs::write(
            canonical.join("src/main.cj"),
            "package freshfix\npublic func targetFn(): Int64 { return 2 }\n",
        )
        .unwrap();
        let code = compare(&cache, "after cj edit");
        assert!(code.is_some(), "source edit must be stale");

        // 重新 seed 为当前磁盘新鲜状态后验证 docs 变化。
        cache.clear(None, None, "memory");
        let fm = scan_file_mtimes(&canonical, "cangjie");
        let mh = compute_manifest_hashes(&canonical);
        let dm: HashMap<String, u64> = fm
            .iter()
            .filter(|(p, _)| p.ends_with(".md"))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let sc = build_scheduler_metadata(&canonical, "cangjie", false, None, None);
        cache.insert_memory_entry(
            ckey.clone(),
            Arc::new(json!({"language":"cangjie","root":canonical.to_string_lossy(),"graph":{"nodes":[],"edges":[]}})),
            Arc::new(GraphView::build(&json!({"language":"cangjie","root":canonical.to_string_lossy(),"graph":{"nodes":[],"edges":[]}}))),
            fm,
            mh,
            dm,
            &canonical,
            1,
            sc.value,
            sc.file_snapshot,
        );
        assert_eq!(compare(&cache, "reseeded"), None);

        // 3. 新增 MANIFEST_FILES（codelattice.test.json）→ manifest_changed。
        std::fs::write(
            canonical.join("codelattice.test.json"),
            "{\"testCommands\":[\"cjpm test\"]}\n",
        )
        .unwrap();
        assert_eq!(
            compare(&cache, "test json added").as_deref(),
            Some("manifest_changed")
        );
    }

    #[test]
    fn canonical_json_key_order_and_param_isolation() {
        let a = json!({"b": 1, "a": {"y": 2, "x": [1, {"k": "v"}]}});
        let b = json!({"a": {"x": [1, {"k": "v"}], "y": 2}, "b": 1});
        assert_eq!(canonical_json_string(&a), canonical_json_string(&b));
        let c = json!({"b": 1, "a": {"y": 3, "x": [1, {"k": "v"}]}});
        assert_ne!(canonical_json_string(&a), canonical_json_string(&c));
    }

    #[test]
    fn compact_impact_watches_generated_paths_and_large_manifest_without_snippets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = root.join("codelattice.generated.json");
        let padding = " ".repeat(70 * 1024);
        std::fs::write(&manifest, format!("{padding}gen_a1")).unwrap();
        let paths = impact_watch_paths(
            root,
            &json!({"targetFile":"src/lib.rs"}),
            &json!({
                "provenance":[{"generatedFile":"src/a.rs","spec":"ui.yaml"}],
                "specOutputs":[{"generatedFile":"src/b.rs","spec":"ui.yaml"}]
            }),
            &json!({"compact":true,"includeSnippet":false}),
        );
        for file in ["src/lib.rs", "src/a.rs", "src/b.rs", "ui.yaml"] {
            assert!(paths.contains(&(root.join(file), HEADER_HASH_LIMIT)));
        }
        let stamps = capture_live_files(&paths);
        assert!(stamps.iter().all(LiveFileStamp::still_matches));
        // 变更位于 64 KiB 之后，必须校验完整清单而非仅校验前缀。
        std::fs::write(&manifest, format!("{padding}gen_b2")).unwrap();
        assert!(!stamps.iter().all(LiveFileStamp::still_matches));
    }

    #[test]
    fn live_file_stamp_catches_symlink_swap_and_same_size_edits() {
        let dir = tempfile::tempdir().unwrap();
        let regular = dir.path().join("codelattice.test.json");
        let target = dir.path().join("external_target.json");
        let body = "{\"testCommands\":[\"cjpm test\"]}\n";
        std::fs::write(&regular, body).unwrap();
        std::fs::write(&target, body).unwrap();

        let s_reg = LiveFileStamp::capture(&regular, 64 * 1024);
        assert_eq!(s_reg.kind, 1);
        assert!(s_reg.still_matches());

        // 删除常规文件并替换为指向完全相同内容的外部 symlink：kind 必须改变，戳立即失配。
        std::fs::remove_file(&regular).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &regular).unwrap();
        #[cfg(unix)]
        {
            let s_link = LiveFileStamp::capture(&regular, 64 * 1024);
            assert_eq!(s_link.kind, 2);
            assert!(
                !s_reg.still_matches(),
                "regular -> symlink identical content must invalidate"
            );
        }

        // 删除 symlink 再写回同长度但内容不同的常规文件：sha256 改变。
        std::fs::remove_file(&regular).unwrap();
        std::fs::write(&regular, body.replace("cjpm", "npm_")).unwrap();
        assert!(
            !s_reg.still_matches(),
            "same-size content edit must change sha256"
        );
    }

    #[test]
    fn wrap_with_live_cache_meta_refreshes_snapshot_stale_reason_and_freshness() {
        let inner = json!({
            "freshness": "fresh_snapshot",
            "callEvidence": {"snapshot": {"freshness": "fresh_snapshot", "staleReason": "file_modified"}},
            "impactReport": {"snapshot": {"freshness": "fresh_snapshot", "staleReason": "file_modified"}}
        });
        let live_meta =
            json!({"freshness": "fresh_snapshot", "cacheHit": true, "cacheLayer": "memory"});
        let out = wrap_with_live_cache_meta(&inner, &live_meta);
        let v = unwrap_tool_result(&out);
        assert_eq!(v["freshness"], "fresh_snapshot");
        assert_eq!(v["callEvidence"]["snapshot"]["staleReason"], Value::Null);
        assert_eq!(v["impactReport"]["snapshot"]["staleReason"], Value::Null);
        assert_eq!(v["callEvidence"]["snapshot"]["freshness"], "fresh_snapshot");
        assert_eq!(v["cacheHit"], true);

        // 反方向：live_meta 带 staleReason 时也必须如实同步，不残留缓存旧值。
        let inner2 = json!({
            "freshness": "fresh_snapshot",
            "callEvidence": {"snapshot": {"freshness": "fresh_snapshot", "staleReason": Value::Null}}
        });
        let live_meta2 = json!({"freshness": "fresh_snapshot", "staleReason": "manifest_changed"});
        let v2 = unwrap_tool_result(&wrap_with_live_cache_meta(&inner2, &live_meta2));
        assert_eq!(
            v2["callEvidence"]["snapshot"]["staleReason"],
            "manifest_changed"
        );
    }
}
