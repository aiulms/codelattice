//! 单进程 facade 图谱缓存。权重只用于淘汰，不代表进程 RSS。
use super::*;
use std::mem::size_of;

pub(super) const BUDGET: usize = 256 * 1024 * 1024;

// 估计 serde_json 默认 BTreeMap 的节点空间（小对象也要分配整个叶节点）。
// 按约 8 个键一页、每页约 640 字节估计，字符串按 16 字节对齐。
// 不序列化或克隆整图。不同分配器、树填充率和容器预留空间都会引入误差。
fn json_heap(v: &Value) -> usize {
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

impl McpCache {
    pub(super) fn memory_bytes(&self) -> usize {
        self.entries.values().map(|e| e.estimated_bytes).sum()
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
            self.total_evictions += 1;
        }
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
        }
    }
}
