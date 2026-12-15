//! 在仓颉门面已裁剪的 CALLS 邻接表上查路径。条件、重载和未知接收者仅作证据。
use super::*;

struct Walk<'a> {
    graph: &'a GraphView,
    depth: usize,
    limit: usize,
    chains: Vec<Value>,
    seen: BTreeSet<String>,
    truncated: bool,
}

impl Walk<'_> {
    fn visit(&mut self, path: &mut Vec<String>, up: bool) {
        let id = path.last().unwrap().clone();
        self.seen.insert(id.clone());
        let index = if up {
            &self.graph.incoming
        } else {
            &self.graph.outgoing
        };
        let mut extended = false;
        for edge in index
            .get(&id)
            .into_iter()
            .flatten()
            .filter(|e| e["type"] == "CALLS")
        {
            let Some(next) = edge[if up { "source" } else { "target" }].as_str() else {
                continue;
            };
            if path.len() > self.depth || self.chains.len() >= self.limit {
                self.truncated = true;
                break;
            }
            if !self.graph.nodes_by_id.contains_key(next) {
                self.truncated = true;
                continue;
            }
            let cycle = path.iter().any(|part| part == next);
            extended = true;
            path.push(next.into());
            if cycle {
                self.record(path, up, true)
            } else {
                self.visit(path, up)
            }
            path.pop();
        }
        if !extended && path.len() > 1 && self.chains.len() < self.limit {
            self.record(path, up, false);
        }
    }

    fn record(&mut self, path: &[String], up: bool, cycle: bool) {
        // 上游遍历也是按调用发生方向显示，不能把调用者次序倒置。
        let mut ids = path.to_vec();
        if up {
            ids.reverse()
        }
        let nodes: Vec<_> = ids
            .iter()
            .map(|key| self.graph.nodes_by_id[key].as_ref())
            .collect();
        let names: Vec<_> = nodes.iter().map(|n| node_display_name(n)).collect();
        let files: Vec<_> = nodes.iter().map(|n| node_source_path(n)).collect();
        self.chains.push(json!({"chain":names,"ids":ids,"depth":path.len()-1,
            "direction":if up {"upstream"}else{"downstream"},"cycle":cycle,
            "entryFile":files.first(),"exitFile":files.last(),"files":files,
            "edgeKinds":vec!["CALLS";path.len()-1],"confidenceReason":"static-call-graph-heuristic"}));
    }
}

pub(super) fn trace(
    gv: &GraphView,
    raw: &Value,
    meta: &Value,
    query: &str,
    direction: &str,
    depth: usize,
    limit: usize,
    params: &Value,
) -> Value {
    let page = daily::overloads(gv, query, params);
    let candidates = if let Some(ref page) = page {
        page["candidates"].as_array().unwrap().clone()
    } else {
        daily::targets(gv, query)
            .iter()
            .map(symbol_candidate_card)
            .collect::<Vec<_>>()
    };
    let count = page
        .as_ref()
        .and_then(|v| v["candidateCount"].as_u64())
        .unwrap_or(candidates.len() as u64);
    let mut walk = Walk {
        graph: gv,
        depth,
        limit,
        chains: vec![],
        seen: BTreeSet::new(),
        truncated: false,
    };
    let mut gaps = Vec::new();
    let mut read = Vec::new();
    let mut files = BTreeSet::new();
    if count == 0 {
        gaps.push(json!({"kind":"symbol_not_found","explanation":"请先用 search 核对名称、项目或当前快照 ID。"}));
    } else if count > 1 {
        gaps.push(json!({"kind":"ambiguous_definition","explanation":"存在多个声明，请按条件和签名选择精确 ID。"}));
    } else if let Some(id) = candidates[0]["id"].as_str() {
        let mut path = vec![id.to_owned()];
        if matches!(direction, "both" | "upstream") {
            walk.visit(&mut path, true)
        }
        if matches!(direction, "both" | "downstream") {
            walk.visit(&mut path, false)
        }
        if !matches!(direction, "both" | "upstream" | "downstream") {
            gaps.push(json!({"kind":"invalid_direction"}));
        }
        for key in std::iter::once(&path[0]).chain(walk.seen.iter().filter(|k| **k != path[0])) {
            let node = &gv.nodes_by_id[key];
            let card = symbol_candidate_card(node);
            let p = &node["properties"];
            files.insert(node_source_path(node));
            read.push(json!({"order":read.len()+1,"kind":"source","path":card["file"],"symbol":card["name"],
                "line":card["line"],"id":key,"condition":card["condition"]}));
            if !p["condition"].is_null() {
                gaps.push(json!({"kind":"platform_unknown","id":key,"condition":p["condition"]}));
            }
            if p["unresolvedCalls"].is_array()
                || p["possibleCallerIds"].is_array()
                || p["declarationOnly"] == true
            {
                gaps.push(json!({"kind":"incomplete_binding","id":key,"coverage":daily::evidence(gv,node,raw,meta)}));
            }
        }
    }
    if meta["freshness"] != "fresh_snapshot"
        || raw.get("analysis").unwrap_or(&raw["graph"]["analysis"])["complete"] != true
    {
        gaps.push(json!({"kind":"incomplete_analysis"}));
    }
    if walk.truncated {
        gaps.push(json!({"kind":"traversal_limit","maxDepth":depth,"limit":limit}));
    }
    let endpoints = |first: bool| {
        walk.chains
            .iter()
            .map(|c| {
                let ids = c["ids"].as_array().unwrap();
                let id = if first { ids.first() } else { ids.last() }
                    .unwrap()
                    .as_str()
                    .unwrap();
                symbol_candidate_card(&gv.nodes_by_id[id])
            })
            .collect::<Vec<_>>()
    };
    let mut result = json!({"schemaVersion":"codelattice.callChains.v1","target":query,
        "candidates":candidates,"candidateCount":count,"truncated":walk.truncated||count>candidates.len() as u64,
        "cacheLayer":meta["cacheLayer"],"freshness":meta["freshness"],"callChains":walk.chains,"scopeSelection":params["projectScopeSelection"],"filesInvolved":files,
        "entryPoints":endpoints(true),"exitPoints":endpoints(false),"readFirst":read.first(),"readOrder":read,
        "chainSummary":format!("{} static chain(s), {} evidence gap(s)",walk.chains.len(),gaps.len()),
        "ambiguity":if count>1 {"Select an exact symbol ID."}else{""},"missingEvidence":gaps,
        "generatedFrom":"static-call-graph","analysisSemantics":{"staticAnalysis":true,"runtimeVerified":false,
        "targetCodeExecuted":false,"scriptsExecuted":false},"nextActions":[],
        "detailHint":if walk.truncated {"Increase maxDepth or limit, or continue from an endpoint ID."}else{""}});
    result["readFirst"] = json!(read.iter().take(1).collect::<Vec<_>>());
    if let Some(page) = page {
        for k in ["page", "pageSize", "nextPage"] {
            result[k] = page[k].clone();
        }
        result["nextActions"] = page["disambiguation"]["recommendedNextCalls"].clone();
    }
    result
}
