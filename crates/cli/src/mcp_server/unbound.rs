//! 同包、同名、同参数个数的未归属表达式。仅用于导航，不参与边、候选和风险。
use super::*;
use sha2::Digest;

pub(super) struct Entry {
    group: u64,
    caller: Arc<Value>,
    offset: usize,
}
impl Entry {
    pub(super) fn site(&self) -> &Value {
        &self.caller["properties"]["unresolvedCalls"][self.offset]
    }
    pub(super) fn site_id(&self) -> String {
        format!(
            "{}#{}",
            self.caller["id"].as_str().unwrap_or(""),
            self.offset
        )
    }
    pub(super) fn condition(&self) -> Option<&str> {
        self.site()["conditionRaw"]
            .as_str()
            .or_else(|| self.site()["condition"].as_str())
            .or_else(|| self.caller["properties"]["condition"].as_str())
    }
    pub(super) fn pos(&self) -> (&str, u64, u64) {
        let s = self.site();
        (
            self.caller["properties"]["sourcePath"]
                .as_str()
                .unwrap_or(""),
            s["line"].as_u64().unwrap_or(0),
            s["column"].as_u64().unwrap_or(0),
        )
    }
    fn function<'a>(
        &self,
        gv: &'a GraphView,
        boundary: Option<&ProjectSourceBoundary>,
    ) -> Option<&'a Value> {
        let id = self.site()["receiver"]["sameNameFunction"].as_str()?;
        let node = gv.nodes_by_id.get(id)?;
        // 与 scoped_to 视图等价：边界外函数节点不可见，不提供 initializer 排序证据。
        if boundary.is_some_and(|b| b.excludes_node(node)) {
            return None;
        }
        Some(&node["properties"])
    }
    // 声明上的返回拼写只作排序，不证明初始化调用绑定到此函数。
    fn rank(&self, gv: &GraphView, owner: &str, boundary: Option<&ProjectSourceBoundary>) -> u8 {
        let Some((_, ty)) = self
            .function(gv, boundary)
            .and_then(|p| p["signature"].as_str())
            .and_then(|s| s.rsplit_once("):"))
        else {
            return 1;
        };
        if ty.trim() == owner {
            0
        } else {
            2
        }
    }
}
#[derive(Default)]
pub(super) struct Index {
    entries: Vec<Entry>,
    pub(super) limited: bool,
}

const MAX_UNBOUND_MATCH_CACHE: usize = 32;
/// 仓颉未归属索引默认上限：256K（旧默认 65,536 在大仓容易整表放弃）。
const DEFAULT_UNBOUND_LIMIT: usize = 262144;

struct CachedMatches {
    /// 不持有 Index 强引用，避免缓存延长旧图节点生命周期；升级后还需 Arc 指针相等。
    index: std::sync::Weak<Index>,
    /// 源码边界排除前缀指纹；同一快照下不同边界请求不能复用过滤/排序结果。
    scope: String,
    order: Arc<Vec<usize>>,
    filtered_total: u64,
}

fn scope_key(boundary: Option<&ProjectSourceBoundary>) -> String {
    boundary
        .filter(|b| !b.excluded_prefixes.is_empty())
        .map(|b| b.excluded_prefixes.join("\u{1f}"))
        .unwrap_or_default()
}

/// 每 (sourceFingerprint, nodeId, platform) 缓存已排序的未归属匹配索引。
/// 源指纹变化时整表失效；页渲染只取 O(pageSize) 行。
#[derive(Default)]
pub(super) struct MatchCache {
    fingerprint: String,
    entries: HashMap<(String, String, String), CachedMatches>,
}

impl MatchCache {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.fingerprint.clear();
    }
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
    fn get_or_compute(
        &mut self,
        fingerprint: &str,
        node_id: &str,
        platform_key: &str,
        gv: &GraphView,
        node: &Value,
        platform: Option<&str>,
        boundary: Option<&ProjectSourceBoundary>,
    ) -> (Arc<Vec<usize>>, u64) {
        if self.fingerprint != fingerprint {
            // 源指纹变化：清空全部旧快照排序结果，避免跨快照混用。
            self.entries.clear();
            self.fingerprint = fingerprint.to_string();
        }
        let key = (
            fingerprint.to_string(),
            node_id.to_string(),
            platform_key.to_string(),
        );
        let scope = scope_key(boundary);
        if let Some(cached) = self.entries.get(&key) {
            if cached.scope == scope
                && cached
                    .index
                    .upgrade()
                    .is_some_and(|index| Arc::ptr_eq(&index, &gv.unbound))
            {
                return (cached.order.clone(), cached.filtered_total);
            }
        }
        let (order, filtered_total) = gv
            .unbound
            .sorted_match_indices(gv, node, platform, boundary);
        let order = Arc::new(order);
        if self.entries.len() >= MAX_UNBOUND_MATCH_CACHE && !self.entries.contains_key(&key) {
            self.entries.clear();
        }
        self.entries.insert(
            key,
            CachedMatches {
                index: Arc::downgrade(&gv.unbound),
                scope,
                order: order.clone(),
                filtered_total,
            },
        );
        (order, filtered_total)
    }
}
impl Index {
    pub(super) fn bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<Entry>()
    }
    pub(super) fn build(nodes: &HashMap<String, Arc<Value>>, raw: &Value) -> Self {
        let limit = std::env::var("CODELATTICE_CJ_UNBOUND_LIMIT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_UNBOUND_LIMIT);
        Self::build_with_limit(nodes, raw, limit)
    }

    fn build_with_limit(nodes: &HashMap<String, Arc<Value>>, raw: &Value, limit: usize) -> Self {
        let mut entries = Vec::new();
        if raw["language"] != "cangjie" {
            return Self::default();
        }
        for caller in nodes.values() {
            for (offset, s) in caller["properties"]["unresolvedCalls"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                if let Some(group) = s["unboundGroup"]
                    .as_u64()
                    .filter(|_| s["candidateCount"] == 0 && s["receiver"]["type"].is_null())
                {
                    // 超限整表放弃，不把 HashMap 的随机前缀呈现成完整位置。
                    if entries.len() >= limit {
                        return Self {
                            limited: true,
                            ..Self::default()
                        };
                    }
                    entries.push(Entry {
                        group,
                        caller: caller.clone(),
                        offset,
                    });
                }
            }
        }
        entries.sort_unstable_by(|a, b| {
            (a.group, a.pos(), a.caller["id"].as_str(), a.offset).cmp(&(
                b.group,
                b.pos(),
                b.caller["id"].as_str(),
                b.offset,
            ))
        });
        Self {
            entries,
            limited: false,
        }
    }
    pub(super) fn matches<'a>(&'a self, gv: &GraphView, node: &Value) -> Vec<&'a Entry> {
        let p = &node["properties"];
        let Some(key) = p["unboundGroup"].as_u64() else {
            return vec![];
        };
        let start = self.entries.partition_point(|e| e.group < key);
        let mut rows: Vec<_> = self.entries[start..]
            .iter()
            .take_while(|e| e.group == key)
            .filter(|e| {
                // scoped_to 与完整图共享索引，仅保留当前边界内的节点。
                super::call_evidence::arity_compatible(e.site(), node)
                    && e.caller["id"]
                        .as_str()
                        .is_some_and(|id| gv.nodes_by_id.contains_key(id))
            })
            .collect();
        rows.dedup_by_key(|e| e.pos());
        rows
    }

    /// 平台视图过滤后的 active rows 与被平台条件过滤掉的数量。
    pub(super) fn matches_platform<'a>(
        &'a self,
        gv: &GraphView,
        node: &Value,
        platform: Option<&str>,
    ) -> (Vec<&'a Entry>, u64) {
        let requested = platform
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "all");
        let rows = self.matches(gv, node);
        let Some(requested) = requested else {
            return (rows, 0);
        };
        let filter = super::call_evidence::PlatformFilter {
            requested: Some(requested.to_string()),
        };
        let mut active = Vec::new();
        let mut filtered = 0u64;
        for row in rows {
            if filter.truth(row.site()) == super::call_evidence::PlatformTruth::False {
                filtered += 1;
            } else {
                active.push(row);
            }
        }
        (active, filtered)
    }

    /// 按 group 定位并保留既有 arity/存在性/边界过滤与相邻位置去重语义，返回 entries 下标。
    fn matched_indices(
        &self,
        gv: &GraphView,
        node: &Value,
        boundary: Option<&ProjectSourceBoundary>,
    ) -> Vec<usize> {
        let p = &node["properties"];
        let Some(key) = p["unboundGroup"].as_u64() else {
            return vec![];
        };
        let start = self.entries.partition_point(|e| e.group < key);
        let raw: Vec<usize> = self.entries[start..]
            .iter()
            .enumerate()
            .take_while(|(_, e)| e.group == key)
            .filter(|(_, e)| {
                // 完整图快速路径用 boundary 谓词过滤，等价于 scoped_to 后的 nodes_by_id。
                super::call_evidence::arity_compatible(e.site(), node)
                    && e.caller["id"].as_str().is_some_and(|id| {
                        gv.nodes_by_id.get(id).is_some_and(|caller| {
                            !boundary.is_some_and(|b| b.excludes_node(caller))
                        })
                    })
            })
            .map(|(offset, _)| start + offset)
            .collect();
        // 与 Vec<&Entry>::dedup_by_key(|e| e.pos()) 相同：只合并相邻同位置行。
        let mut rows: Vec<usize> = Vec::with_capacity(raw.len());
        let mut last: Option<(&str, u64, u64)> = None;
        for index in raw {
            let pos = self.entries[index].pos();
            if last == Some(pos) {
                continue;
            }
            last = Some(pos);
            rows.push(index);
        }
        rows
    }

    /// 平台过滤 + rank 稳定排序（与原 matches_platform + sort_by_cached_key 等价）。
    pub(super) fn sorted_match_indices(
        &self,
        gv: &GraphView,
        node: &Value,
        platform: Option<&str>,
        boundary: Option<&ProjectSourceBoundary>,
    ) -> (Vec<usize>, u64) {
        let mut rows = self.matched_indices(gv, node, boundary);
        let mut filtered = 0u64;
        if let Some(requested) = platform
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "all")
        {
            let filter = super::call_evidence::PlatformFilter {
                requested: Some(requested.to_string()),
            };
            rows.retain(|&index| {
                if filter.truth(self.entries[index].site())
                    == super::call_evidence::PlatformTruth::False
                {
                    filtered += 1;
                    false
                } else {
                    true
                }
            });
        }
        let owner = node["properties"]["ownerName"].as_str().unwrap_or("");
        rows.sort_by_cached_key(|&index| self.entries[index].rank(gv, owner, boundary));
        (rows, filtered)
    }
}
fn next(
    gv: &GraphView,
    node: &Value,
    page: usize,
    size: usize,
    raw: &Value,
    meta: &Value,
    platform: Option<&str>,
    boundary: Option<&ProjectSourceBoundary>,
) -> Value {
    let mut call = json!({"mode":"callers","name":node["id"],"root":gv.root,"language":gv.language,"unboundOnly":true,"page":page,"pageSize":size});
    if let Some(platform) = platform
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "all")
    {
        call["platform"] = json!(platform);
    }
    if let Some(boundary) = boundary {
        if boundary.explicit_prefixes {
            // 仅显式排除前缀随 nextCall 保留；派生范围不能固化进续页调用，
            // 否则嵌套 manifest 新增/删除时旧游标不会触发 stale_cursor。
            call["sourceBoundaryExcludedPrefixes"] = json!(boundary.excluded_prefixes);
        }
    }
    let token = boundary
        .map(|b| scope_token(&b.excluded_prefixes))
        .unwrap_or_default();
    if !token.is_empty() {
        // 项目边界变化时旧游标必须失效；游标 payload 会绑定该字段。
        call["boundaryScope"] = json!(token);
    }
    cursor::attach_cursor(&mut call, "callers_unbound", gv, raw, meta);
    call
}

fn scope_token(prefixes: &[String]) -> String {
    if prefixes.is_empty() {
        return String::new();
    }
    let mut sorted: Vec<&str> = prefixes.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut hasher = sha2::Sha256::new();
    hasher.update(sorted.join("\u{1f}").as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn stale_boundary_error(params: &Value) -> Value {
    let mut restart = params.clone();
    if let Some(obj) = restart.as_object_mut() {
        obj.remove("cursor");
        obj.remove("boundaryScope");
        obj.insert("page".into(), json!(0));
    }
    json!({
        "error": "stale_cursor",
        "message": "Cursor no longer matches project source boundary. Restart from page 0.",
        "reason": "boundary_changed",
        "staleCursor": true,
        "restartCall": restart,
    })
}

fn verify_unbound_cursor(
    params: &Value,
    gv: &GraphView,
    raw: &Value,
    meta: &Value,
    boundary: &ProjectSourceBoundary,
) -> Result<(), Value> {
    if params["cursor"]
        .as_str()
        .is_some_and(|cursor| !cursor.is_empty())
    {
        let expected = scope_token(&boundary.excluded_prefixes);
        match params.get("boundaryScope").and_then(Value::as_str) {
            Some(actual) if actual != expected => return Err(stale_boundary_error(params)),
            None if !expected.is_empty() => return Err(stale_boundary_error(params)),
            _ => {}
        }
    }
    cursor::verify(params, "callers_unbound", gv, raw, meta)
}

fn lookup_target<'a>(
    gv: &'a GraphView,
    id: &str,
    boundary: &ProjectSourceBoundary,
) -> Result<&'a Value, Value> {
    if let Some(node) = gv.nodes_by_id.get(id) {
        if boundary.excludes_node(node.as_ref()) {
            return Err(mcp_error(
                "symbol_not_found",
                "Use exact ID from search for caller pages",
            ));
        }
        return Ok(node.as_ref());
    }
    if !id.contains('.') {
        return Err(mcp_error(
            "symbol_not_found",
            "Use exact ID from search for caller pages",
        ));
    }
    // 与 scoped_to 视图一致：先剔除边界外候选，再判断限定名是否唯一。
    let kept: Vec<&Value> = gv
        .symbols_by_name
        .get(&id.to_lowercase())
        .map(|list| {
            list.iter()
                .map(Arc::as_ref)
                .filter(|node| !boundary.excludes_node(node))
                .collect()
        })
        .unwrap_or_default();
    match kept.as_slice() {
        [node] if node_display_name(node) == id => Ok(node),
        _ => Err(mcp_error(
            "symbol_not_found",
            "Use exact ID from search for caller pages",
        )),
    }
}
pub(super) fn hint(
    gv: &GraphView,
    node: &Value,
    out: &mut Value,
    raw: &Value,
    meta: &Value,
    platform: Option<&str>,
) {
    if gv.unbound.limited {
        out["unattributed"] = json!({"indexLimited":true,"total":null});
        return;
    }
    let (rows, filtered) = gv.unbound.matches_platform(gv, node, platform);
    let total = rows.len();
    if total > 0 {
        // 与 callers 分页入口共用当前视图的有效边界（含显式排除前缀），
        // 避免刚生成的续页游标因缺少 boundaryScope 立即 stale_cursor。
        let boundary = gv.source_boundary.as_ref();
        let mut value = json!({
            "basis":"syntax_only_not_callers",
            "total":total,
            "nextCall":next(gv,node,0,12,raw,meta,platform,boundary)
        });
        if filtered > 0 {
            value["platformFilteredOut"] = json!(filtered);
            value["platform"] = json!(platform.unwrap_or("all"));
        }
        out["unattributed"] = value;
    } else if filtered > 0 {
        out["unattributed"] = json!({
            "basis":"syntax_only_not_callers",
            "total":0,
            "platformFilteredOut":filtered,
            "platform":platform.unwrap_or("all")
        });
    }
}
fn render_page(
    gv: &GraphView,
    node: &Value,
    page: usize,
    size: usize,
    raw: &Value,
    meta: &Value,
    platform: Option<&str>,
    boundary: Option<&ProjectSourceBoundary>,
    selected: &[&Entry],
    total: usize,
    filtered_total: u64,
) -> Value {
    let start = page.saturating_mul(size);
    let more = start.saturating_add(size) < total;
    let mut sites = vec![];
    let mut declarations = Vec::<Value>::new();
    for e in selected.iter().copied() {
        let (file, line, column) = e.pos();
        let r = &e.site()["receiver"];
        let mut row =
            json!({"file":file,"line":line,"column":column,"expression":e.site()["expression"]});
        if let Some(m) = super::call_evidence::argument_matching(e.site(), node) {
            row["argumentMatching"] = json!(m);
        }
        if row["expression"].as_str().is_some_and(|s| s.len() > 160) {
            row.as_object_mut().unwrap().remove("expression");
            row["expressionOmitted"] = json!(true);
        }
        if r["line"].is_number() {
            row["bindingLine"] = r["line"].clone();
            if r["file"].is_string() {
                row["bindingFile"] = r["file"].clone();
            }
        }
        if let Some(f) = e.function(gv, boundary) {
            // 页内重复声明只给一次，避免长签名反复占用上下文。
            let mut d =
                json!({"file":f["sourcePath"],"line":f["lineStart"],"name":r["initializer"]});
            if let Some(ty) = f["signature"]
                .as_str()
                .and_then(|s| s.rsplit_once("):"))
                .map(|(_, t)| t.trim())
                .filter(|t| t.len() <= 100)
            {
                d["writtenReturn"] = json!(ty);
            }
            let i = declarations
                .iter()
                .position(|old| old == &d)
                .unwrap_or_else(|| {
                    declarations.push(d);
                    declarations.len() - 1
                });
            row["initializerRef"] = json!(i);
        }
        sites.push(row)
    }
    let mut v = json!({"id":node["id"],"basis":"same package, member and argument count only; receiver and initializer binding unverified","freshness":meta["freshness"],"page":page,"pageSize":size,"total":total,"truncated":more,"sites":sites});
    if !declarations.is_empty() {
        v["sameNameInitializerDeclarations"] = Value::Array(declarations);
    }
    if more {
        v["nextCall"] = next(gv, node, page + 1, size, raw, meta, platform, boundary)
    }
    if filtered_total > 0 {
        v["platformFilteredOut"] = json!(filtered_total);
        v["platform"] = json!(platform.unwrap_or("all"));
    }
    if let Some(s) = sites.first() {
        v["sourceCall"] = json!({"mode":"source","root":gv.root,"language":gv.language,"file":s.get("bindingFile").unwrap_or(&s["file"]),"line":s.get("bindingLine").unwrap_or(&s["line"])});
    }
    v
}

pub(super) fn page(
    gv: &GraphView,
    node: &Value,
    page: usize,
    size: usize,
    raw: &Value,
    meta: &Value,
    platform: Option<&str>,
) -> Value {
    if gv.unbound.limited {
        return json!({"indexLimited":true,"total":null,"next":"Use source by member name"});
    }
    let boundary = gv.source_boundary.as_ref();
    let (mut rows, filtered_total) = gv.unbound.matches_platform(gv, node, platform);
    let owner = node["properties"]["ownerName"].as_str().unwrap_or("");
    rows.sort_by_cached_key(|e| e.rank(gv, owner, boundary));
    let start = page.saturating_mul(size);
    let selected: Vec<&Entry> = rows.iter().skip(start).take(size).copied().collect();
    render_page(
        gv,
        node,
        page,
        size,
        raw,
        meta,
        platform,
        boundary,
        &selected,
        rows.len(),
        filtered_total,
    )
}

/// 缓存版分页：按 (sourceFingerprint, nodeId, platform) 复用已排序匹配，只渲染 O(pageSize)。
/// boundary 以谓词过滤替代 scoped_to 全图重建，并写入缓存条目 scope 校验。
pub(super) fn page_cached(
    cache: &mut McpCache,
    gv: &GraphView,
    node: &Value,
    page_num: usize,
    size: usize,
    raw: &Value,
    meta: &Value,
    platform: Option<&str>,
    boundary: Option<&ProjectSourceBoundary>,
) -> Value {
    if gv.unbound.limited {
        return json!({"indexLimited":true,"total":null,"next":"Use source by member name"});
    }
    let fingerprint =
        super::call_evidence::snapshot_fingerprint(raw, meta).unwrap_or_else(|| "unknown".into());
    let platform_key = platform
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "all")
        .unwrap_or("all");
    let node_id = node["id"].as_str().unwrap_or("");
    let (indices, filtered_total) = cache.unbound_matches.get_or_compute(
        &fingerprint,
        node_id,
        platform_key,
        gv,
        node,
        platform,
        boundary,
    );
    let entries = &gv.unbound.entries;
    let start = page_num.saturating_mul(size);
    let selected: Vec<&Entry> = indices
        .iter()
        .skip(start)
        .take(size)
        .map(|&index| &entries[index])
        .collect();
    render_page(
        gv,
        node,
        page_num,
        size,
        raw,
        meta,
        platform,
        boundary,
        &selected,
        indices.len(),
        filtered_total,
    )
}

// 父目录已覆盖的路径不改变边界身份，按完整路径段判断，避免误删同名前缀。
fn normalize_prefixes(prefixes: &mut Vec<String>) {
    prefixes.sort();
    prefixes.dedup();
    let all: std::collections::HashSet<_> = prefixes.iter().cloned().collect();
    prefixes.retain(|path| {
        !path
            .match_indices('/')
            .any(|(i, _)| all.contains(&path[..i]))
    });
}

/// 解析当前请求的有效项目边界：显式 `sourceBoundaryExcludedPrefixes` 按集合归一化；
/// 未显式给出时重新派生（含 inventory/manifest 变化检测），边界变化会清空已排序
/// 匹配缓存，旧分页游标由 boundaryScope 校验拒绝。fast/pending/hint 全部复用此实现。
pub(super) fn effective_boundary(
    cache: &mut McpCache,
    canonical: &Path,
    p: &Value,
    fingerprint: &str,
) -> ProjectSourceBoundary {
    let explicit = p.get("sourceBoundaryExcludedPrefixes").is_some()
        && p.get("sourceBoundaryDerived").and_then(Value::as_bool) != Some(true);
    if explicit {
        let mut boundary = ProjectSourceBoundary::from_params(p);
        normalize_prefixes(&mut boundary.excluded_prefixes);
        return boundary;
    }
    let mut derived = super::derive_unrouted_source_boundary(canonical);
    normalize_prefixes(&mut derived.excluded_prefixes);
    let key = canonical.to_string_lossy().to_string();
    let changed = cache
        .derived_boundaries
        .get(&key)
        .is_some_and(|(_, previous)| *previous != derived.excluded_prefixes);
    if changed {
        cache.unbound_matches.clear();
        cache.scoped_views.clear();
    }
    if cache.derived_boundaries.len() >= 32 && !cache.derived_boundaries.contains_key(&key) {
        cache.derived_boundaries.clear();
    }
    cache.derived_boundaries.insert(
        key,
        (fingerprint.to_string(), derived.excluded_prefixes.clone()),
    );
    ProjectSourceBoundary {
        excluded_prefixes: derived.excluded_prefixes,
        project_scope: p
            .get("projectScopeSelection")
            .filter(|value| value.is_object())
            .cloned(),
        explicit_prefixes: false,
    }
}

/// 仅当内存缓存已新鲜命中时接管 unboundOnly 查询。
/// 返回 None 交回既有 facade_auto_job_check / 全量分析路径，保持冷启动与 stale 契约。
pub(super) fn fast_symbol_query(
    cache: &mut McpCache,
    root: &Path,
    lang: &str,
    p: &Value,
) -> Option<Result<Value, Value>> {
    let (gv, raw, meta) = fresh_memory_analysis(cache, root, lang)?;
    let canonical = root.canonicalize().ok()?;
    let fingerprint =
        super::call_evidence::snapshot_fingerprint(&raw, &meta).unwrap_or_else(|| "unknown".into());
    let boundary = effective_boundary(cache, &canonical, p, &fingerprint);
    let page_num = p["page"].as_u64().unwrap_or(0) as usize;
    let size = p["pageSize"].as_u64().unwrap_or(6).clamp(1, 50) as usize;
    // 先校验 cursor（含 boundaryScope），目标被重命名/删除时旧游标仍返回 stale_cursor。
    if let Err(err) = verify_unbound_cursor(p, &gv, &raw, &meta, &boundary) {
        return Some(Err(err));
    }
    let id = p["name"]
        .as_str()
        .or_else(|| p["symbol"].as_str())
        .unwrap_or_default();
    let node = match lookup_target(&gv, id, &boundary) {
        Ok(node) => node,
        Err(err) => return Some(Err(err)),
    };
    let platform = p["platform"].as_str();
    let rendered = page_cached(
        cache,
        &gv,
        node,
        page_num,
        size,
        &raw,
        &meta,
        platform,
        Some(&boundary),
    );
    Some(Ok(tool_result(&rendered)))
}

/// cold/miss/stale 的 unboundOnly 路径：与 fast path 共用目标解析、边界过滤与
/// 游标校验顺序，避免两条路径行为分化。
pub(super) fn pending_query(
    cache: &mut McpCache,
    root: &Path,
    lang: &str,
    p: &Value,
) -> Result<Value, Value> {
    let mut owned = p.clone();
    let had_explicit = p.get("sourceBoundaryExcludedPrefixes").is_some()
        && p.get("sourceBoundaryDerived").and_then(Value::as_bool) != Some(true);
    if !had_explicit {
        let canonical = root.canonicalize().map_err(|_| {
            mcp_error(
                "path_not_found",
                &format!("Cannot canonicalize: {}", root.display()),
            )
        })?;
        let effective = effective_boundary(cache, &canonical, p, "");
        owned["sourceBoundaryExcludedPrefixes"] = json!(effective.excluded_prefixes);
        owned["sourceBoundaryDerived"] = json!(true);
        if owned.get("projectScopeSelection").is_none() {
            if let Some(scope) = effective.project_scope {
                owned["projectScopeSelection"] = scope;
            }
        }
    }
    let (gv, raw, meta, mut boundary) = super::get_scoped_analysis(cache, root, lang, &owned)?;
    // 内部补写的派生前缀不能被当成显式范围序列化进 nextCall。
    boundary.explicit_prefixes = had_explicit;
    if let Err(err) = verify_unbound_cursor(p, &gv, &raw, &meta, &boundary) {
        return Err(err);
    }
    let id = p["name"]
        .as_str()
        .or_else(|| p["symbol"].as_str())
        .unwrap_or_default();
    let node = lookup_target(&gv, id, &boundary)?;
    let page_num = p["page"].as_u64().unwrap_or(0) as usize;
    let size = p["pageSize"].as_u64().unwrap_or(6).clamp(1, 50) as usize;
    let rendered = page_cached(
        cache,
        &gv,
        node,
        page_num,
        size,
        &raw,
        &meta,
        p["platform"].as_str(),
        Some(&boundary),
    );
    Ok(tool_result(&rendered))
}

/// 与 lookup_analysis 的新鲜内存命中契约一致：每次请求都校验 freshness/scheduler，
/// 但不重复 facade_auto_job_check probe，也不触发 boundary 全图克隆或证据构建。
fn fresh_memory_analysis(
    cache: &mut McpCache,
    root: &Path,
    language: &str,
) -> Option<(Arc<GraphView>, Arc<Value>, Value)> {
    let canonical = root.canonicalize().ok()?;
    let key = cache.review_cache_key(&canonical, language, false);
    let cache_key_str = format!("{}:{}:{}", key.root, key.language, key.strict);
    let (gv, analyze_result, meta) = {
        let entry = cache.entries.get_mut(&key)?;
        let root_path = Path::new(&entry.root_canonical).to_path_buf();
        if freshness::file_changes(entry, &root_path, language).is_some() {
            return None;
        }
        if check_manifest_stale(&root_path, &entry.manifest_hashes).is_some() {
            return None;
        }
        if check_docs_stale(&root_path, &entry.docs_mtimes, language).is_some() {
            return None;
        }
        let previous_fingerprint = scheduler_fingerprint(&entry.scheduler);
        let scheduler = build_scheduler_metadata(
            &root_path,
            language,
            false,
            previous_fingerprint.clone(),
            Some(entry.scheduler_files.clone()),
        );
        if scheduler_decision_action(&scheduler.value) != Some("reuse") {
            return None;
        }
        entry.scheduler = scheduler.value.clone();
        entry.scheduler_files = scheduler.file_snapshot;
        entry.hit_count += 1;
        entry.last_used_at = Instant::now();
        let meta = json!({
            "cacheHit": true,
            "cacheLayer": "memory",
            "cacheKey": cache_key_str,
            "cachedAtMs": entry.created_at.elapsed().as_millis() as u64,
            "analysisDurationMs": entry.analysis_duration_ms,
            "freshness": "fresh_snapshot",
            "schedule": scheduler.value,
        });
        (entry.graph_view.clone(), entry.analyze_result.clone(), meta)
    };
    cache.total_hits += 1;
    Some((gv, analyze_result, meta))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(id: &str, name: &str, kind: &str, file: &str, line: u64, props: Value) -> Value {
        let mut properties = json!({
            "symbolKind": kind,
            "name": name,
            "sourcePath": file,
            "lineStart": line,
            "lineEnd": line + 2,
            "startLine": line,
            "endLine": line + 2,
            "visibility": "public",
        });
        if let (Some(dst), Some(src)) = (properties.as_object_mut(), props.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        json!({"id": id, "kind": "symbol", "label": name, "properties": properties})
    }

    fn build_gv(nodes: Vec<Value>) -> GraphView {
        GraphView::build(&json!({
            "language": "cangjie",
            "root": "",
            "graph": {"nodes": nodes, "edges": []},
            "analysis": {"complete": true, "failedFiles": [], "reasons": []},
        }))
    }

    fn meta(fp: &str) -> Value {
        json!({"freshness": "fresh_snapshot", "schedule": {"fingerprint": {"fingerprint": fp}}})
    }

    fn unbound_fixture() -> (GraphView, Value) {
        let target = sym(
            "target",
            "Target.push",
            "method",
            "src/main.cj",
            3,
            json!({
                "ownerName": "Target",
                "arity": 1,
                "signature": "(v: Int64): Unit",
                "unboundGroup": 7,
            }),
        );
        let mut nodes = vec![target.clone()];
        let sites = [
            ("c1", "src/a.cj", 10, "all", Value::Null),
            ("c1b", "src/a.cj", 11, "all", Value::Null),
            ("c2", "src/b.cj", 20, "known", json!(["Linux"])),
            ("c3", "src/c.cj", 30, "known", json!(["Linux"])),
            ("c4", "src/d.cj", 40, "known", json!(["macOS"])),
            ("c5", "src/e.cj", 50, "all", Value::Null),
            ("c6", "tests/f_test.cj", 60, "all", Value::Null),
        ];
        for (id, file, line, status, platforms) in sites {
            let mut site = json!({
                "line": line,
                "column": 3,
                "expression": "makeTarget().push",
                "reason": "receiver_unknown",
                "argumentCount": 1,
                "argumentFormUnknown": false,
                "candidateIds": [],
                "candidateCount": 0,
                "unboundGroup": 7,
                "receiver": {"kind": "unknown", "type": null, "member": "push"},
                "platformStatus": status,
            });
            if !platforms.is_null() {
                site["platforms"] = platforms;
            }
            nodes.push(sym(
                &format!("caller-{id}"),
                id,
                "function",
                file,
                line,
                json!({"unresolvedCalls": [site]}),
            ));
        }
        let gv = build_gv(nodes);
        (gv, target)
    }

    #[test]
    fn unbound_pagination_cache_is_complete_consistent_and_fingerprint_bound() {
        let (gv, _target) = unbound_fixture();
        let node = gv.nodes_by_id.get("target").unwrap();
        let raw = json!({"language": "cangjie"});
        let meta1 = meta("fp-1");
        let mut cache = McpCache::new();
        let size = 2usize;
        let mut visited: Vec<(String, u64, u64)> = Vec::new();
        let mut page_num = 0usize;
        loop {
            let page = page_cached(
                &mut cache,
                &gv,
                node,
                page_num,
                size,
                &raw,
                &meta1,
                None,
                Some(&ProjectSourceBoundary::default()),
            );
            assert_eq!(page["total"], 7, "{page}");
            let sites = page["sites"].as_array().unwrap();
            for row in sites {
                visited.push((
                    row["file"].as_str().unwrap().to_string(),
                    row["line"].as_u64().unwrap(),
                    row["column"].as_u64().unwrap(),
                ));
            }
            let more = page["truncated"].as_bool().unwrap();
            if more {
                let next = page["nextCall"].clone();
                assert!(
                    cursor::verify(&next, "callers_unbound", &gv, &raw, &meta1).is_ok(),
                    "cursor must verify: {next}"
                );
                page_num += 1;
            } else {
                assert!(page.get("nextCall").is_none());
                break;
            }
        }
        assert_eq!(page_num, 3, "7 sites / pageSize 2 = 4 pages");
        assert_eq!(visited.len(), 7);
        let unique: std::collections::HashSet<_> = visited.iter().cloned().collect();
        assert_eq!(unique.len(), 7, "pages must not duplicate sites");

        // 重复页保持完全一致，且缓存只保留一个 (fp,node,platform) 条目。
        let first_a = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            size,
            &raw,
            &meta1,
            None,
            Some(&ProjectSourceBoundary::default()),
        );
        let first_b = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            size,
            &raw,
            &meta1,
            None,
            Some(&ProjectSourceBoundary::default()),
        );
        assert_eq!(first_a, first_b);
        assert_eq!(
            first_a,
            page_cached(
                &mut cache,
                &gv,
                node,
                0,
                size,
                &raw,
                &meta1,
                None,
                Some(&ProjectSourceBoundary::default())
            )
        );
        assert_eq!(cache.unbound_matches.len(), 1);

        // 源指纹变化：旧 cursor 被拒绝，缓存整表失效并按新指纹重建。
        let meta2 = meta("fp-2");
        let stale = first_a["nextCall"].clone();
        assert!(cursor::verify(&stale, "callers_unbound", &gv, &raw, &meta2).is_err());
        let refreshed = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            size,
            &raw,
            &meta2,
            None,
            Some(&ProjectSourceBoundary::default()),
        );
        assert_eq!(refreshed["total"], 7);
        assert_eq!(cache.unbound_matches.len(), 1);
        assert_eq!(cache.unbound_matches.fingerprint, "fp-2");

        // 不同 platform 单独缓存且过滤计数一致；缓存版与未缓存版 JSON 完全相同。
        let linux = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            10,
            &raw,
            &meta2,
            Some("Linux"),
            Some(&ProjectSourceBoundary::default()),
        );
        assert_eq!(linux["total"], 6, "{linux}");
        assert_eq!(linux["platformFilteredOut"], 1);
        assert_eq!(cache.unbound_matches.len(), 2);
        assert_eq!(linux, page(&gv, node, 0, 10, &raw, &meta2, Some("Linux")));
        let mac = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            10,
            &raw,
            &meta2,
            Some("macOS"),
            Some(&ProjectSourceBoundary::default()),
        );
        assert_eq!(mac["total"], 5, "{mac}");
        assert_eq!(mac["platformFilteredOut"], 2);
        assert_eq!(mac, page(&gv, node, 0, 10, &raw, &meta2, Some("macOS")));
        // all 视图各页也与未缓存版一致。
        for p in 0..4usize {
            let cached = page_cached(
                &mut cache,
                &gv,
                node,
                p,
                2,
                &raw,
                &meta1,
                None,
                Some(&ProjectSourceBoundary::default()),
            );
            let plain = page(&gv, node, p, 2, &raw, &meta1, None);
            assert_eq!(cached, plain, "page {p}");
        }
    }

    #[test]
    fn unbound_page_cached_boundary_filter_matches_scoped_view_and_cache_scope() {
        let (gv, _target) = unbound_fixture();
        let node = gv.nodes_by_id.get("target").unwrap();
        let raw = json!({"language": "cangjie"});
        let meta1 = meta("fp-boundary");
        let mut cache = McpCache::new();
        let boundary = ProjectSourceBoundary {
            excluded_prefixes: vec!["src/d.cj".into()],
            project_scope: None,
            explicit_prefixes: true,
        };
        let cached = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            10,
            &raw,
            &meta1,
            None,
            Some(&boundary),
        );
        assert_eq!(cached["total"], 6, "{cached}");
        let scoped = gv.scoped_to(&boundary);
        let scoped_target = scoped.nodes_by_id.get("target").unwrap();
        let plain = page(&scoped, scoped_target, 0, 10, &raw, &meta1, None);
        assert_eq!(cached, plain, "boundary filter must match scoped_to view");
        // 同指纹不同 scope 不复用旧排序结果；key 仍是 (fp,node,platform)。
        let unscoped = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            10,
            &raw,
            &meta1,
            None,
            Some(&ProjectSourceBoundary::default()),
        );
        assert_eq!(unscoped["total"], 7);
        assert_eq!(cache.unbound_matches.len(), 1);
    }
    #[test]
    fn lookup_target_filters_boundary_before_qualified_name_uniqueness() {
        let target_root = sym(
            "target-root",
            "Target.push",
            "method",
            "src/main.cj",
            3,
            json!({"ownerName": "Target", "arity": 1, "signature": "(v: Int64): Unit"}),
        );
        let target_sub = sym(
            "target-sub",
            "Target.push",
            "method",
            "src/sub/caller.cj",
            4,
            json!({"ownerName": "Target", "arity": 1, "signature": "(v: Int64): Unit"}),
        );
        let gv = build_gv(vec![target_root, target_sub]);
        let boundary = ProjectSourceBoundary {
            excluded_prefixes: vec!["src/sub".into()],
            project_scope: None,
            explicit_prefixes: true,
        };
        // 边界外同名候选先被过滤：限定名在边界内唯一，命中 src/main.cj。
        let node = lookup_target(&gv, "Target.push", &boundary).unwrap();
        assert_eq!(node["id"], "target-root");
        // 无边界时同名限定名不唯一，必须拒绝而不是任取其一。
        assert!(lookup_target(&gv, "Target.push", &ProjectSourceBoundary::default()).is_err());
        // 精确 ID 位于边界外时与 scoped_to 一样不可见。
        assert!(lookup_target(&gv, "target-sub", &boundary).is_err());
    }

    #[test]
    fn boundary_scope_change_rejects_stale_unbound_cursor() {
        let (gv, _target) = unbound_fixture();
        let node = gv.nodes_by_id.get("target").unwrap();
        let raw = json!({"language": "cangjie"});
        let meta1 = meta("fp-boundary-cursor");
        let mut cache = McpCache::new();
        let before = ProjectSourceBoundary {
            excluded_prefixes: vec!["src/d.cj".into()],
            project_scope: None,
            explicit_prefixes: true,
        };
        let page = page_cached(
            &mut cache,
            &gv,
            node,
            0,
            2,
            &raw,
            &meta1,
            None,
            Some(&before),
        );
        let next = page["nextCall"].clone();
        assert!(next["boundaryScope"].as_str().is_some(), "{next}");
        assert!(verify_unbound_cursor(&next, &gv, &raw, &meta1, &before).is_ok());
        // 边界变化后旧游标必须 stale_cursor，并给出重启第 0 页。
        let after = ProjectSourceBoundary {
            excluded_prefixes: vec!["src/caller-new".into()],
            project_scope: None,
            explicit_prefixes: true,
        };
        let err = verify_unbound_cursor(&next, &gv, &raw, &meta1, &after).unwrap_err();
        assert_eq!(err["error"], "stale_cursor");
        assert_eq!(err["staleCursor"], true);
        assert_eq!(err["restartCall"]["page"], 0);
        assert!(err["restartCall"].get("boundaryScope").is_none());
        // 缺少 boundaryScope 的旧游标在非空边界下同样拒绝。
        let mut legacy = next.clone();
        legacy.as_object_mut().unwrap().remove("boundaryScope");
        assert!(verify_unbound_cursor(&legacy, &gv, &raw, &meta1, &before).is_err());
    }

    fn nodes_with_unbound_sites(counts: &[usize]) -> HashMap<String, Arc<Value>> {
        let mut nodes = HashMap::new();
        for (i, &count) in counts.iter().enumerate() {
            let sites: Vec<Value> = (0..count)
                .map(|j| {
                    json!({
                        "line": j + 1,
                        "column": 1,
                        "unboundGroup": 9,
                        "candidateCount": 0,
                        "receiver": {"type": null, "member": "push"},
                        "argumentCount": 1
                    })
                })
                .collect();
            nodes.insert(
                format!("caller-{i:04}"),
                Arc::new(json!({
                    "id": format!("caller-{i:04}"),
                    "properties": {"sourcePath": format!("src/c{i}.cj"), "unresolvedCalls": sites}
                })),
            );
        }
        nodes
    }

    #[test]
    fn unbound_index_default_limit_is_262144_and_limit_abandons_whole_table() {
        assert_eq!(DEFAULT_UNBOUND_LIMIT, 262_144);
        let raw = json!({"language": "cangjie"});

        // 70,000 条未归属表达式：超过旧默认 65,536，但在新默认 262,144 内不应 limited。
        let nodes = nodes_with_unbound_sites(&[35_000, 35_000]);
        if std::env::var_os("CODELATTICE_CJ_UNBOUND_LIMIT").is_none() {
            let default_idx = Index::build(&nodes, &raw);
            assert!(!default_idx.limited);
            assert_eq!(default_idx.entries.len(), 70_000);
        }

        // 精确 262,144 默认上限：恰好装满不 limited；再多 1 条整表放弃并标 limited。
        let exact_nodes = nodes_with_unbound_sites(&[131_072, 131_072]);
        let exact = Index::build_with_limit(&exact_nodes, &raw, DEFAULT_UNBOUND_LIMIT);
        assert!(!exact.limited);
        assert_eq!(exact.entries.len(), 262_144);

        let over_nodes = nodes_with_unbound_sites(&[131_072, 131_073]);
        let over = Index::build_with_limit(&over_nodes, &raw, DEFAULT_UNBOUND_LIMIT);
        assert!(over.limited);
        assert!(over.entries.is_empty(), "超限整表放弃，不暴露随机前缀");

        // 非仓颉语言即使传显式 limit 也不建索引。
        let ts_raw = json!({"language": "typescript"});
        let ts_idx = Index::build_with_limit(&over_nodes, &ts_raw, 2);
        assert!(!ts_idx.limited && ts_idx.entries.is_empty());
    }
}
