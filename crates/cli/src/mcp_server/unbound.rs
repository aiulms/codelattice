//! 同包、同名、同参数个数的未归属表达式。仅用于导航，不参与边、候选和风险。
use super::*;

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
    fn function<'a>(&self, gv: &'a GraphView) -> Option<&'a Value> {
        let id = self.site()["receiver"]["sameNameFunction"].as_str()?;
        Some(&gv.nodes_by_id.get(id)?["properties"])
    }
    // 声明上的返回拼写只作排序，不证明初始化调用绑定到此函数。
    fn rank(&self, gv: &GraphView, owner: &str) -> u8 {
        let Some((_, ty)) = self
            .function(gv)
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
impl Index {
    pub(super) fn bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<Entry>()
    }
    pub(super) fn build(nodes: &HashMap<String, Arc<Value>>, raw: &Value) -> Self {
        let mut entries = Vec::new();
        if raw["language"] != "cangjie" {
            return Self::default();
        }
        let limit = std::env::var("CODELATTICE_CJ_UNBOUND_LIMIT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(65536);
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
}
fn next(
    gv: &GraphView,
    node: &Value,
    page: usize,
    size: usize,
    raw: &Value,
    meta: &Value,
    platform: Option<&str>,
) -> Value {
    let mut call = json!({"mode":"callers","name":node["id"],"root":gv.root,"language":gv.language,"unboundOnly":true,"page":page,"pageSize":size});
    if let Some(platform) = platform
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "all")
    {
        call["platform"] = json!(platform);
    }
    cursor::attach_cursor(&mut call, "callers_unbound", gv, raw, meta);
    call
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
        let mut value = json!({
            "basis":"syntax_only_not_callers",
            "total":total,
            "nextCall":next(gv,node,0,12,raw,meta,platform)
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
    let (mut rows, filtered_total) = gv.unbound.matches_platform(gv, node, platform);
    let owner = node["properties"]["ownerName"].as_str().unwrap_or("");
    rows.sort_by_cached_key(|e| e.rank(gv, owner));
    let start = page.saturating_mul(size);
    let more = start.saturating_add(size) < rows.len();
    let mut sites = vec![];
    let mut declarations = Vec::<Value>::new();
    for e in rows.iter().skip(start).take(size) {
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
        if let Some(f) = e.function(gv) {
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
    let mut v = json!({"id":node["id"],"basis":"same package, member and argument count only; receiver and initializer binding unverified","freshness":meta["freshness"],"page":page,"pageSize":size,"total":rows.len(),"truncated":more,"sites":sites});
    if !declarations.is_empty() {
        v["sameNameInitializerDeclarations"] = Value::Array(declarations);
    }
    if more {
        v["nextCall"] = next(gv, node, page + 1, size, raw, meta, platform)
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
