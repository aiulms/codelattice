//! 日常查询只投影现有门面证据，不创建新工具或第二份图。
use super::*;

pub(super) fn enabled() -> bool {
    std::env::var("CODELATTICE_MCP_DAILY").as_deref() == Ok("1")
}

pub(super) fn brief(params: &Value) -> bool {
    enabled()
        && params["compact"] != false
        && params.get("responseProfile").is_none()
        && [
            "page",
            "pageSize",
            "includeSnippet",
            "direction",
            "depth",
            "kind",
            "limit",
            "maxEdges",
        ]
        .iter()
        .all(|k| params.get(*k).is_none())
}

// 保留原工具名与参数类型，去掉重复说明。完整声明仍由默认模式提供。
pub(super) fn shorten(tools: &mut [Value]) {
    for tool in tools {
        let role=match tool["name"].as_str().unwrap_or("") {
            "codelattice_symbol"=>"按 query 搜索。用 name 或 symbol 传名称或精确 ID 查 callers/callees/call_chains，仓颉 evidence 查接口平台差异、注册回调与 bindings.json，重载可用 page 和 pageSize 翻页，同时返回定位、双向调用和风险。compact=false 展开。",
            "codelattice_change_review"=>"impact 按 symbol 评估静态影响，compact=false 展开。changed_symbols 查变更。",
            "codelattice_project"=>"项目概览与 job 分析。用 jobId 续查 job_status/job_detail。",
            "codelattice_workflow"=>"项目入门、提问与审阅。",
            "codelattice_workspace"=>"工作区项目与依赖关系。",
            _=>"缓存状态和预热。"
        };
        tool["description"] = json!(role);
        if let Some(props) = tool["inputSchema"]["properties"].as_object_mut() {
            if let Some(compact) = props.get_mut("compact") {
                compact["default"] = json!(true);
            }
            for value in props.values_mut() {
                if let Some(obj) = value.as_object_mut() {
                    obj.remove("description");
                }
            }
        }
    }
}

pub(super) fn targets(gv: &GraphView, query: &str) -> Vec<Value> {
    // 仓颉声明 ID 是快照内的精确位置，已失效或残缺的 ID 不能回落到子串匹配。
    if gv.language == "cangjie"
        && query.trim().starts_with("sym:")
        && !gv.nodes_by_id.contains_key(query.trim())
    {
        return Vec::new();
    }
    let mut nodes = gv.find_symbols(query, None, 5);
    // 同名分支必须保留，但 save 不能混入 saveAs 等子串。
    if gv.language == "cangjie" {
        let exact = |n: &Value| node_display_name(n) == query.trim_end_matches("()");
        if nodes.iter().any(exact) {
            nodes.retain(exact);
        }
    }
    nodes
}

pub(super) fn annotate(card: &mut Value, node: &Value) {
    for k in [
        "condition",
        "package",
        "declarationOnly",
        "declaredBases",
        "abiMarker",
        "signature",
    ] {
        if let Some(v) = node["properties"].get(k) {
            card[k] = v.clone();
        }
    }
}

/// 把旧 legacy 字段（status/sites/possibleCallerIds/接口候选）装饰到已有证据对象上。
/// 统一证据由 analyze 一次生成；这里不再重新计算计数，避免 impact 热路径重复 analyze。
pub(super) fn decorate_evidence(
    gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    result: &mut Value,
) {
    let p = &node["properties"];
    let id = node["id"].as_str().unwrap_or("");
    let gaps = p["unresolvedCalls"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut sites = Vec::new();
    for gap in gaps.iter().take(8) {
        let mut site = gap.clone();
        site["candidates"] = json!(gap["candidateIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| gv.nodes_by_id.get(v.as_str()?))
            .map(|n| symbol_candidate_card(n))
            .collect::<Vec<_>>());
        site.as_object_mut().unwrap().remove("candidateIds");
        sites.push(site);
    }
    let report = raw.get("analysis").unwrap_or(&raw["graph"]["analysis"]);
    let count = gv
        .outgoing
        .get(id)
        .map(|edges| edges.iter().filter(|e| e["type"] == "CALLS").count())
        .unwrap_or(0);
    // 仅对完整且新鲜的仓颉函数体给出静态直接调用的空集结论。
    let state = if !gaps.is_empty() {
        "unresolved"
    } else if meta["freshness"] != "fresh_snapshot" || report["complete"] != true {
        "unknown"
    } else if count > 0 {
        "resolved"
    } else if gv.language == "cangjie"
        && p["signature"].is_string()
        && p["declarationOnly"] != true
        && matches!(
            p["symbolKind"].as_str(),
            Some("function" | "method" | "init")
        )
    {
        "no_direct_calls"
    } else {
        "unknown"
    };
    let legacy = json!({
        "status": state,
        "resolvedCount": count,
        "unresolvedCount": gaps.len(),
        "sites": sites,
        "possibleCallerIds": p["possibleCallerIds"].as_array().into_iter().flatten()
            .filter(|v| v.as_str().is_some_and(|id| gv.nodes_by_id.contains_key(id)))
            .collect::<Vec<_>>(),
        "outgoingSitesTruncated": gaps.len() > sites.len(),
    });
    if let (Some(dst), Some(src)) = (result.as_object_mut(), legacy.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    // 仅展示同文件中显式列出该接口名的声明，不声称编译器已验证接口实现。
    if gv.language == "cangjie" && p["symbolKind"] == "interface" {
        let name = node_display_name(node);
        let mut candidates: Vec<_> = gv
            .nodes_by_id
            .values()
            .filter(|other| {
                let props = &other["properties"];
                props["sourcePath"] == p["sourcePath"]
                    && props["declaredBases"]
                        .as_array()
                        .is_some_and(|bases| bases.iter().any(|v| v == &name))
            })
            .map(|other| symbol_candidate_card(other))
            .collect();
        candidates.sort_by_key(|item| item["line"].as_u64());
        result["sameFileBaseCount"] = json!(candidates.len());
        candidates.truncate(8);
        result["declaredBaseCandidates"] = json!(candidates);
    }
}

pub(super) fn evidence(gv: &GraphView, node: &Value, raw: &Value, meta: &Value) -> Value {
    let mut result = review_evidence::counts(gv, node, raw, meta, true);
    decorate_evidence(gv, node, raw, meta, &mut result);
    result
}

pub(super) fn search(inner: &Value) -> Value {
    let contract = &inner["resultContract"];
    let complete = &contract["completeness"];
    let matches = inner["matches"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let truncated = matches.len() > 5 || complete["resultTruncatedByLimit"] == true;
    tool_result(
        &json!({"staticOnly":true, "analysisStatus":complete["analysisStatus"],
        "freshness":inner["freshness"],"scope":contract["scopeSelection"], "truncated":truncated,
        "page":inner["page"],"pageSize":inner["pageSize"],"total":inner["total"],"nextPage":inner["nextPage"],"matches":&matches[..matches.len().min(5)], "suggestions":inner["suggestions"],
        "nextCall":inner["nextCall"],"next":if truncated {"传 nextPage 作为 page，保持 pageSize 与 query。"} else {"用精确 ID 查 callers 或 callees。"}}),
    )
}

// 默认每日短答保留兼容字段但去掉完整证据里的代表项/测试/缺口大数组；
// 一页报告本体在 impactReport 中提供。
fn compact_coverage(evidence: &Value) -> Value {
    const KEYS: [&str; 47] = [
        "schemaVersion",
        "status",
        "resolvedCount",
        "unresolvedCount",
        "sites",
        "outgoingSitesTruncated",
        "incomingEdges",
        "lowConfidenceIncoming",
        "pendingCallerSites",
        "outgoingUnresolved",
        "analysisComplete",
        "failedFileCount",
        "conditional",
        "uncertain",
        "candidateIndexIncomplete",
        "freshDeltaCaller",
        "receiverCoverageUnknown",
        "sourceCall",
        "outgoingResolved",
        "pendingCallersTruncated",
        "nextCall",
        "pendingPage",
        "pendingPageSize",
        "pendingCallers",
        "unattributed",
        "possibleCallerIds",
        "fanInBasis",
        "confirmedCallerCount",
        "confirmedCallerSymbolCount",
        "pendingCallerSiteCount",
        "unattributedSiteCount",
        "excludedSiteCount",
        "coverageStatus",
        "reviewRequired",
        "decisionStatus",
        "groups",
        "countsByPlatform",
        "platformConditionUnknownSites",
        "truncated",
        "indexLimited",
        "evidence",
        "staleCursor",
        "platform",
        "platformFilteredOut",
        "targetNotApplicableOnPlatform",
        "parseFailedSiteCount",
        "unverifiedCallSites",
    ];
    let mut out = serde_json::Map::new();
    for key in KEYS {
        if let Some(v) = evidence.get(key).filter(|v| !v.is_null()) {
            if key == "platformFilteredOut" && v["total"].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            out.insert(key.to_string(), v.clone());
        }
    }
    Value::Object(out)
}

pub(super) fn answer(impact: &Value) -> Value {
    let focus = &impact["reviewFocus"];
    let mut result =
        json!({"staticOnly":true,"risk":impact["risk"],"freshness":impact["freshness"]});
    if impact["targetId"].is_null() {
        result["candidates"] = impact
            .get("candidates")
            .cloned()
            .unwrap_or_else(|| json!([]));
        for key in [
            "candidateCount",
            "truncated",
            "page",
            "pageSize",
            "nextPage",
        ] {
            if let Some(v) = impact.get(key) {
                result[key] = v.clone();
            }
        }
        result["next"] = if impact["nextPage"].is_number() {
            json!("用 nextPage 作为 page 继续，或传精确 ID。")
        } else {
            json!("用候选的精确 ID 再查，未命中时先 search。")
        };
        // 目标缺失/歧义时仍保留基线降级字段（baseline.available=false），
        // 避免 daily 短答吞掉比较请求的不可用原因。
        for key in [
            "baseline",
            "bucketDelta",
            "siteChanges",
            "gapDelta",
            "scopeDrift",
            "testDelta",
        ] {
            if let Some(value) = impact.get(key).filter(|value| !value.is_null()) {
                result[key] = value.clone();
            }
        }
    } else {
        result["symbol"] = impact["target"].clone();
        result["callers"] = focus["topCallers"].clone();
        result["callees"] = focus["topCallees"].clone();
        result["fanIn"] = impact["fanIn"].clone();
        result["fanOut"] = impact["fanOut"].clone();
        result["coverage"] = compact_coverage(&impact["callEvidence"]);
        if impact["impactReport"].is_object() {
            result["impactReport"] = impact["impactReport"].clone();
        }
        // 变更前后对比字段原样透传，避免 daily 短答吞掉 baseline/delta 证据。
        for key in [
            "baseline",
            "bucketDelta",
            "siteChanges",
            "gapDelta",
            "scopeDrift",
            "testDelta",
        ] {
            if let Some(value) = impact.get(key) {
                result[key] = value.clone();
            }
        }
        result["coverageStatus"] = impact["coverageStatus"].clone();
        result["reviewRequired"] = impact["reviewRequired"].clone();
        result["decisionStatus"] = impact["decisionStatus"].clone();
        result["fanInBasis"] = json!("confirmed_edges_only");
        result["confirmedCallerCount"] = impact["confirmedCallerCount"].clone();
        result["pendingCallerSiteCount"] = impact["pendingCallerSiteCount"].clone();
        result["unattributedSiteCount"] = impact["unattributedSiteCount"].clone();
        result["excludedSiteCount"] = impact["excludedSiteCount"].clone();
        if let Some(next) = impact["impactReport"]
            .get("nextCall")
            .filter(|v| v.is_object())
        {
            result["nextCall"] = next.clone();
        }
        if impact.get("traversalTruncated").is_some() {
            result["traversalTruncated"] = impact["traversalTruncated"].clone();
        }
        if let Some(report) = impact.get("impactReport") {
            for key in [
                "truncated",
                "displayTruncated",
                "indexLimited",
                "staleCursor",
            ] {
                if let Some(value) = report.get(key) {
                    result[key] = value.clone();
                }
            }
        }
        review_evidence::bound(&mut result);
        if impact["risk"] == "UNKNOWN"
            || impact["fanIn"].as_u64().unwrap_or(0) > 5
            || impact["fanOut"].as_u64().unwrap_or(0) > 5
            || impact["reviewRequired"] == true
        {
            result["next"] = json!(
                "核对 impactReport 的 gaps（失败文件/平台/动态分派/截断）与 pendingCallerSites；compact=false 展开，调用列表可按页续查。"
            );
        }
    }
    tool_result(&result)
}

pub(super) fn overview(cache: &mut McpCache, params: &Value) -> Result<Value, Value> {
    let mut args = params.clone();
    args["symbol"] = params
        .get("symbol")
        .or_else(|| params.get("query"))
        .or_else(|| params.get("name"))
        .or_else(|| params.get("symbolId"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut impact = unwrap_tool_result(&handle_impact_preview(cache, &args)?);
    // 反查保留出向计数和明确续查，不用大段候选签名覆盖入向位置。
    if params["mode"] == "callers"
        && impact["callEvidence"]["sites"]
            .as_array()
            .is_some_and(|s| s.len() > 2)
    {
        let id = impact["target"]["id"].clone();
        let coverage = &mut impact["callEvidence"];
        coverage["sites"] = json!([]);
        coverage["outgoingSitesTruncated"] = json!(true);
        coverage["outgoingCall"] =
            json!({"mode":"callees","name":id,"root":params["root"],"language":params["language"]});
    }
    Ok(answer(&impact))
}

pub(super) fn exported(gv: &GraphView, node: &Value) -> bool {
    gv.language != "cangjie" || node["properties"]["visibility"] == "public"
}

// 重载先在同名索引中计数，再投影一页。最后一页只有一项也不能自动选择。
pub(super) fn overloads(gv: &GraphView, query: &str, params: &Value) -> Option<Value> {
    if gv.language != "cangjie" || query.starts_with("sym:") {
        return None;
    }
    let name = query.trim().trim_end_matches("()");
    let group = gv.symbols_by_name.get(&name.to_lowercase())?;
    if group.len() < 2 {
        return None;
    }
    let mut exact: Vec<_> = group
        .iter()
        .filter(|v| node_display_name(v) == name)
        .collect();
    if exact.len() < 2 {
        return None;
    }
    exact.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let size = params["pageSize"].as_u64().unwrap_or(5).clamp(1, 100) as usize;
    let page = params["page"].as_u64().unwrap_or(0) as usize;
    let start = page.saturating_mul(size);
    let nodes: Vec<_> = exact
        .iter()
        .skip(start)
        .take(size)
        .map(|n| n.as_ref().clone())
        .collect();
    let cards: Vec<_> = nodes.iter().map(symbol_candidate_card).collect();
    let next = (start.saturating_add(size) < exact.len()).then(|| page + 1);
    let mut result = json!({"symbol":query,"candidateCount":exact.len(),"page":page,"pageSize":size,
        "nextPage":next,"truncated":next.is_some(),"resolution":"ambiguous","risk":"UNKNOWN",
        "reasons":["Multiple declarations. Select an exact ID."],"selectionPolicy":{"selectedBy":"none"},
        "edges":[],"edgeCount":0,"totalEdges":0,"impactedNodes":[],"impactedEdges":[],
        "scopeSelection":params["projectScopeSelection"],"note":"Use page and pageSize or choose an exact ID."});
    result["disambiguation"] = symbol_disambiguation_payload(
        params["root"].as_str().unwrap_or(""),
        "cangjie",
        query,
        &nodes,
        None,
        None,
    );
    result["candidates"] = Value::Array(cards);
    Some(result)
}
