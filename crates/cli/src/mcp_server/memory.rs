//! 单进程 facade 图谱缓存。权重只用于淘汰，不代表进程 RSS。
use super::*;
use std::mem::size_of;

pub(super) const BUDGET: usize = 256 * 1024 * 1024;

// 估计 serde_json 默认 BTreeMap 的节点空间（小对象也要分配整个叶节点）。
// 按约 8 个键一页、每页约 640 字节估计，字符串按 16 字节对齐。
// 不序列化或克隆整图。不同分配器、树填充率和容器预留空间都会引入误差。
pub(super) fn json_heap(v: &Value) -> usize {
    match v {
        Value::String(s) => s.capacity().next_multiple_of(16),
        Value::Array(a) => {
            a.capacity() * size_of::<Value>() + a.iter().map(json_heap).sum::<usize>()
        }
        Value::Object(o) => {
            o.len().div_ceil(8) * 640
                + o.iter()
                    .map(|(k, v)| k.capacity().next_multiple_of(16) + json_heap(v))
                    .sum::<usize>()
        }
        _ => 0,
    }
}

impl CacheEntry {
    pub(super) fn reweigh(&mut self) {
        let g = &self.graph_view;
        let mut bytes =
            size_of::<Self>() + json_heap(&self.analyze_result) + json_heap(&self.scheduler);
        // 初始基线与当前值共享，增量快照才有第二份完整 JSON。
        if !Arc::ptr_eq(&self.analyze_result, &self.baseline_analyze_result) {
            bytes += json_heap(&self.baseline_analyze_result);
        }
        // 两套索引共享节点和边。按 Arc 地址去重，也覆盖单向边与重复 id。
        let mut seen = std::collections::HashSet::new();
        let mut charge = |v: &Arc<Value>| {
            if seen.insert(Arc::as_ptr(v)) {
                48 + json_heap(v)
            } else {
                0
            }
        };
        bytes += g.unbound.bytes();
        bytes += g.nodes_by_id.capacity() * 40;
        for (k, v) in &g.nodes_by_id {
            bytes += k.capacity() + charge(v);
        }
        for index in [&g.symbols_by_name, &g.outgoing, &g.incoming] {
            bytes += index.capacity() * 56;
            for (k, vs) in index {
                bytes += k.capacity()
                    + vs.capacity() * size_of::<Arc<Value>>()
                    + vs.iter().map(&mut charge).sum::<usize>();
            }
        }
        bytes += g.diagnostics.capacity() * size_of::<Arc<Value>>()
            + g.diagnostics.iter().map(charge).sum::<usize>();
        if let Some(scan) = &g.doc_scanner {
            for d in &scan.docs {
                bytes += size_of::<ScannedDoc>()
                    + d.path.capacity()
                    + d.sections.capacity() * size_of::<DocSection>()
                    + d.references.capacity() * size_of::<DocRef>();
                bytes += d
                    .sections
                    .iter()
                    .map(|s| s.heading.capacity())
                    .sum::<usize>();
                for r in &d.references {
                    bytes += r.path.capacity()
                        + r.match_type.capacity()
                        + r.matched_text.capacity()
                        + r.reason.capacity()
                        + r.section.capacity();
                }
            }
        }
        for map in [&self.file_mtimes, &self.docs_mtimes, &self.manifest_hashes] {
            bytes += map.capacity() * 40 + map.keys().map(String::capacity).sum::<usize>();
        }
        bytes += self
            .delta
            .notices
            .iter()
            .map(String::capacity)
            .sum::<usize>();
        bytes += self
            .delta
            .replaced_files
            .iter()
            .chain(&self.delta.removed_files)
            .map(|s| s.capacity() + 40)
            .sum::<usize>();
        bytes += self
            .delta
            .failures
            .iter()
            .map(|(k, (stage, reason))| k.capacity() + stage.capacity() + reason.capacity() + 96)
            .sum::<usize>();
        bytes += size_of::<Option<String>>()
            + self
                .initial_native_stamp
                .as_ref()
                .map_or(0, String::capacity);
        bytes = bytes
            + self.scheduler_files.capacity() * size_of::<FileSnapshot>()
            + self
                .scheduler_files
                .iter()
                .map(|f| f.path.capacity() + f.extension.as_ref().map_or(0, String::capacity))
                .sum::<usize>();
        // macOS 合成样本中，按容器估算约 247 MiB，活跃堆约 301 MiB。预留 25%。
        self.estimated_bytes = bytes + bytes / 4;
    }
}

/// 估算派生裁剪视图相对未裁剪基线新增的堆字节，口径与 `CacheEntry::reweigh` 一致：
/// - no-op 快路径下 `scoped_result` 与 `base_result` 共享同一 `Arc`（`Arc::ptr_eq`），JSON 增量为 0，绝不重复计费；
/// - `scoped_to` 只新建索引 HashMap / Vec 容器与键字符串，节点/边/诊断的 `Arc<Value>` 与基线共享，
///   因此只统计容器与不在基线 `base_ptrs` 中的独有 `Arc<Value>` JSON；
/// - 确被过滤的新 `scoped_result` 是全新 serde_json 树，用同一个 `json_heap` 估计器完整计入。
pub(super) fn estimate_scoped_view_bytes(
    base_gv: &GraphView,
    base_result: &Arc<Value>,
    scoped_gv: &GraphView,
    scoped_result: &Arc<Value>,
) -> usize {
    let mut bytes = size_of::<GraphView>();
    if !Arc::ptr_eq(scoped_result, base_result) {
        bytes += json_heap(scoped_result);
    }

    let mut base_ptrs = std::collections::HashSet::new();
    for v in base_gv.nodes_by_id.values() {
        base_ptrs.insert(Arc::as_ptr(v));
    }
    for vs in base_gv.symbols_by_name.values() {
        for v in vs {
            base_ptrs.insert(Arc::as_ptr(v));
        }
    }
    for index in [&base_gv.outgoing, &base_gv.incoming] {
        for vs in index.values() {
            for v in vs {
                base_ptrs.insert(Arc::as_ptr(v));
            }
        }
    }
    for v in &base_gv.diagnostics {
        base_ptrs.insert(Arc::as_ptr(v));
    }

    let mut seen_new = std::collections::HashSet::new();
    let mut charge_new = |v: &Arc<Value>| {
        let ptr = Arc::as_ptr(v);
        if base_ptrs.contains(&ptr) {
            0
        } else if seen_new.insert(ptr) {
            48 + json_heap(v)
        } else {
            0
        }
    };
    bytes += scoped_gv.nodes_by_id.capacity() * 40;
    for (k, v) in &scoped_gv.nodes_by_id {
        bytes += k.capacity() + charge_new(v);
    }
    for index in [
        &scoped_gv.symbols_by_name,
        &scoped_gv.outgoing,
        &scoped_gv.incoming,
    ] {
        bytes += index.capacity() * 56;
        for (k, vs) in index {
            bytes += k.capacity()
                + vs.capacity() * size_of::<Arc<Value>>()
                + vs.iter().map(&mut charge_new).sum::<usize>();
        }
    }
    bytes += scoped_gv.diagnostics.capacity() * size_of::<Arc<Value>>()
        + scoped_gv.diagnostics.iter().map(charge_new).sum::<usize>();
    bytes += scoped_gv.language.capacity() + scoped_gv.root.capacity();
    if let Some(boundary) = &scoped_gv.source_boundary {
        bytes += boundary.excluded_prefixes.capacity() * size_of::<String>()
            + boundary
                .excluded_prefixes
                .iter()
                .map(String::capacity)
                .sum::<usize>();
        if let Some(scope) = &boundary.project_scope {
            bytes += json_heap(scope);
        }
    }
    bytes + bytes / 4
}

impl McpCache {
    /// 仅主图缓存条目字节（不含派生边界视图）。
    pub(super) fn entries_bytes(&self) -> usize {
        self.entries.values().map(|e| e.estimated_bytes).sum()
    }
    pub(super) fn memory_bytes(&self) -> usize {
        self.entries_bytes() + self.scoped_views.bytes() + self.impact_results.bytes()
    }
    pub(super) fn admit(&mut self, key: CacheKey, mut entry: CacheEntry) {
        entry.reweigh();
        entry.last_used_at = Instant::now();
        // 先替换同键再计量，替换不算淘汰。
        self.entries.insert(key.clone(), entry);
        self.trim(&key);
    }
    pub(super) fn trim(&mut self, current: &CacheKey) {
        // 当前请求还会就地更新持久恢复的快照。单图超预算时独占，避免连续重建。
        while self.entries.len() > 1
            && (self.entries.len() > CACHE_MAX_ENTRIES || self.memory_bytes() > BUDGET)
        {
            let oldest = self
                .entries
                .iter()
                .filter(|(k, _)| *k != current)
                .min_by_key(|(_, e)| e.last_used_at)
                .unwrap()
                .0
                .clone();
            self.entries.remove(&oldest);
            // 主条目淘汰时同步释放其派生裁剪视图与 impact 结果缓存，避免旧数据继续占住堆内存。
            self.scoped_views
                .remove_for_evicted_base(&oldest.root, &oldest.language);
            self.impact_results
                .remove_for_evicted_base(&oldest.root, &oldest.language);
            self.total_evictions += 1;
        }
        // 主条目收敛后若派生视图仍挤占 256 MiB 总预算，继续淘汰最久未使用的派生视图。
        let remaining = BUDGET.saturating_sub(self.entries_bytes());
        self.scoped_views.enforce_budget(remaining);
    }
}

pub(super) struct IdleTimer {
    last: Instant,
    timeout: Duration,
}
impl IdleTimer {
    #[cfg(test)]
    pub(super) fn expire_for_test(&mut self) {
        self.timeout = Duration::from_secs(600);
        self.last = Instant::now() - self.timeout;
    }
    pub(super) fn new() -> Self {
        let seconds = std::env::var("CODELATTICE_MCP_IDLE_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(600);
        Self {
            last: Instant::now(),
            timeout: Duration::from_secs(seconds),
        }
    }
    pub(super) fn touch(&mut self) {
        self.last = Instant::now();
    }
    pub(super) fn tick(&mut self, cache: &Mutex<McpCache>, busy: bool) {
        if busy {
            self.touch();
            return;
        }
        if self.last.elapsed() < self.timeout {
            return;
        }
        // 服务循环在没有任何输入时也会超时唤醒；不等待 worker 持有的锁。
        if let Ok(mut cache) = cache.try_lock() {
            self.touch();
            cache.total_evictions += cache.entries.len() as u64;
            cache.entries.clear();
            // 空闲清空必须连同派生视图、impact 热结果、边界/匹配辅助缓存与 token 一起释放。
            cache.scoped_views.clear();
            cache.impact_results.clear();
            cache.derived_boundaries.clear();
            cache.unbound_matches.clear();
            cache.fresh_once = None;
        }
    }
}
