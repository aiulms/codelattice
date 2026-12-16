//! 一页纸影响报告：固定短结构 + 严格字节上限 + 可续查入口。
//!
//! 验收只报告 UTF-8 字节数与明确“未测 tokenizer”，不把字节数冒充 token。
use super::*;
use serde_json::{json, Value};

const DEFAULT_REPORT_BYTES: usize = 12 * 1024;

fn report_limit(params: &Value) -> usize {
    params["reportMaxBytes"]
        .as_u64()
        .map(|v| v.clamp(2048, 64 * 1024) as usize)
        .or_else(|| {
            std::env::var("CODELATTICE_REPORT_MAX_BYTES")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
        })
        .unwrap_or(DEFAULT_REPORT_BYTES)
}

/// 把显式/行内变更信息归入 body/signature/visibility/condition/ABI/delete/unknown。
pub(super) fn classify_change_value(raw: &str) -> (&'static str, String) {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let kind = match lower.as_str() {
        "body" | "implementation" | "logic" => "body",
        "signature" | "params" | "parameters" | "return-type" => "signature",
        "visibility" | "access" | "public" | "private" => "visibility",
        "condition" | "platform" | "@when" | "os" => "condition",
        "abi" | "ffi" | "foreign" | "@c" | "linkage" => "abi",
        "delete" | "deleted" | "remove" | "removed" => "delete",
        _ if lower.contains("signature") || lower.contains("param") => "signature",
        _ if lower.contains("visibility") || lower.contains("access") => "visibility",
        _ if lower.contains("condition") || lower.contains("platform") => "condition",
        _ if lower.contains("abi") || lower.contains("ffi") || lower.contains("foreign") => "abi",
        _ if lower.contains("delete") || lower.contains("remove") => "delete",
        _ => "unknown",
    };
    (kind, trimmed.to_string())
}

pub(super) fn change_from_params(params: &Value) -> Value {
    if let Some(change) = params.get("change").or_else(|| params.get("changeKind")) {
        match change {
            Value::String(raw) => {
                let (kind, raw) = classify_change_value(raw);
                return json!({
                    "kind": kind,
                    "basis": "explicit_parameter",
                    "raw": raw,
                });
            }
            Value::Object(map) => {
                let kind = map
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(classify_change_value)
                    .map(|(k, _)| k)
                    .unwrap_or("unknown");
                let mut out = json!({
                    "kind": kind,
                    "basis": "explicit_parameter_object",
                });
                if let Some(raw) = map.get("raw").or_else(|| map.get("description")) {
                    out["raw"] = raw.clone();
                }
                return out;
            }
            _ => {}
        }
    }
    json!({
        "kind": "unknown",
        "basis": "no_change_details_in_static_impact_query",
        "note": "Static graph analysis cannot infer whether body/signature/visibility/condition/ABI changed.",
    })
}

pub(super) fn change_from_row(row: &Value) -> Value {
    if let Some(change) = row.get("change").filter(|v| !v.is_null()) {
        if let Some(kind) = change["kind"].as_str() {
            return json!({
                "kind": kind,
                "basis": change["basis"].as_str().unwrap_or("changed_symbol_row"),
                "raw": change.get("raw").cloned().unwrap_or(Value::Null),
            });
        }
        if let Some(raw) = change.as_str() {
            let (kind, raw) = classify_change_value(raw);
            return json!({"kind": kind, "basis": "changed_symbol_row", "raw": raw});
        }
    }
    let kinds: Vec<String> = row["changeKinds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if kinds.iter().any(|k| k == "deleted") {
        return json!({"kind": "delete", "basis": "git_file_deleted", "raw": kinds});
    }
    json!({
        "kind": "unknown",
        "basis": "changed_symbol_row_without_line_level_change_kind",
        "raw": kinds,
    })
}

fn compact_platform_map(value: &Value) -> Value {
    let Some(map) = value.as_object() else {
        return json!({});
    };
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = serde_json::Map::new();
    for (k, v) in entries.into_iter().take(12) {
        if *k == "*" || v.as_u64().unwrap_or(0) > 0 {
            out.insert(k.clone(), v.clone());
        }
    }
    // 若按数量裁剪后仍有平台，记录省略数量避免伪装完整。
    if map.len() > out.len() {
        out.insert("_omittedPlatformKeys".into(), json!(map.len() - out.len()));
    }
    Value::Object(out)
}

fn compact_gaps(gaps: &Value) -> Value {
    let items = gaps.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut out: Vec<Value> = Vec::new();
    let mut omitted = 0usize;
    for gap in items {
        if out.len() >= 8 {
            omitted += 1;
            continue;
        }
        // 保留 blocking 与关键 kind，去掉大段 examples 细节。
        let mut item = gap.clone();
        if let Some(obj) = item.as_object_mut() {
            let examples = obj.remove("examples");
            if let Some(examples) = examples.as_ref().and_then(Value::as_array) {
                obj.insert("exampleCount".into(), json!(examples.len()));
            }
        }
        out.push(item);
    }
    if omitted > 0 {
        out.push(json!({"kind": "moreGaps","omitted": omitted}));
    }
    Value::Array(out)
}

fn compact_binding(binding: &Value) -> Value {
    json!({
        "cjSymbolId": binding["cjSymbolId"],
        "cjName": binding["cjName"],
        "externalName": binding["externalName"],
        "marker": binding["marker"],
        "direction": binding["direction"],
        "status": binding["status"],
        "platforms": binding["platforms"],
        "signature": binding["signature"],
        "header": binding["header"],
        "definition": binding["definition"],
        "basis": binding["basis"],
        "reason": binding["reason"],
        "runtimeVerified": false,
    })
}

fn compact_ffi(ffi: &Value) -> Value {
    let bindings: Vec<Value> = ffi["bindings"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3)
        .map(compact_binding)
        .collect();
    let deps: Vec<Value> = ffi["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3)
        .map(|dep| {
            json!({
                "fromSymbolId": dep["fromSymbolId"],
                "foreignDeclarationId": dep["foreignDeclarationId"],
                "externalName": dep["externalName"],
                "direction": dep["direction"],
                "binding": compact_binding(&dep["binding"]),
            })
        })
        .collect();
    let dir_count = |key: &str| ffi["directions"][key].as_array().map_or(0, Vec::len);
    let scan_roles: Vec<Value> = ffi["scan"]["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            json!({
                "role": r["role"],
                "files": r["files"],
                "scanned": r["scanned"],
                "status": r["status"],
                "paths": r["paths"],
            })
        })
        .collect();
    let excluded_scopes: Vec<Value> = ffi["scan"]["excludedScopes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            json!({
                "prefix": e["prefix"],
                "nativeFiles": e["nativeFiles"],
                "reason": e["reason"],
            })
        })
        .collect();
    json!({
        "schemaVersion": ffi["schemaVersion"],
        "status": ffi["status"],
        "parserAvailable": ffi["parserAvailable"],
        "snapshotCurrent": ffi["snapshotCurrent"],
        "scan": {
            "roles": scan_roles,
            "excludedScopes": excluded_scopes,
            "nativeFilesScanned": ffi["scan"]["nativeFilesScanned"],
            "nativeFilesTotalEligible": ffi["scan"]["nativeFilesTotalEligible"],
            "budget": ffi["scan"]["budget"],
        },
        "bindings": bindings,
        "bindingsTotal": ffi["bindings"].as_array().map_or(0, Vec::len),
        "dependencies": deps,
        "dependenciesTotal": ffi["dependencies"].as_array().map_or(0, Vec::len),
        "directionCounts": {
            "cjToNative": dir_count("cjToNative"),
            "nativeToCj": dir_count("nativeToCj"),
        },
        "gaps": compact_gaps(&ffi["gaps"]),
        "runtimeVerified": false,
        "macroExpansion": false,
        "staticOnly": true,
    })
}

fn compact_generated(generated: &Value) -> Value {
    json!({
        "schemaVersion": generated["schemaVersion"],
        "status": generated["status"],
        "manifestPath": generated["manifestPath"],
        "manifestLoaded": generated["manifestLoaded"],
        "provenance": generated["provenance"],
        "specOutputs": generated["specOutputs"],
        "fileLevelOnly": generated["fileLevelOnly"],
        "gaps": compact_gaps(&generated["gaps"]),
        "generatorExecuted": false,
        "staticOnly": true,
    })
}

fn compact_representatives(list: &Value, limit: usize) -> Value {
    list.as_array()
        .map(|items| Value::Array(items.iter().take(limit).cloned().collect()))
        .unwrap_or_else(|| json!([]))
}

pub(super) fn render(evidence: &Value, params: &Value) -> Value {
    let limit = report_limit(params);
    let impact = &evidence["impact"];
    let unattributed_total = impact["unattributed"]["total"].clone();
    let mut report = json!({
        "reportVersion": "impactReport.v1",
        "schemaVersion": evidence["schemaVersion"],
        "target": {
            "id": evidence["target"]["id"],
            "name": evidence["target"]["name"],
            "kind": evidence["target"]["kind"],
            "file": evidence["target"]["file"],
            "line": evidence["target"]["line"],
            "column": evidence["target"]["column"],
            "declarationFile": evidence["target"]["declaration"]["file"],
            "declarationLine": evidence["target"]["declaration"]["line"],
            "signature": evidence["target"]["declaration"]["signature"],
        },
        "change": evidence["change"],
        "contract": evidence["contract"],
        "snapshot": evidence["snapshot"],
        "fanIn": evidence["fanIn"],
        "fanInBasis": "confirmed_edges_only",
        "confirmedCallerCount": evidence["confirmedCallerCount"],
        "pendingCallerSiteCount": evidence["pendingCallerSiteCount"],
        "unattributedSiteCount": evidence["unattributedSiteCount"],
        "excludedSiteCount": evidence["excludedSiteCount"],
        "coverageStatus": evidence["coverageStatus"],
        "reviewRequired": evidence["reviewRequired"],
        "decisionStatus": evidence["decisionStatus"],
        "impact": {
            "confirmed": {
                "total": impact["confirmed"]["total"],
                "shown": impact["confirmed"]["representatives"].as_array().map_or(0, Vec::len),
                "representatives": compact_representatives(&impact["confirmed"]["representatives"], 3),
                "continuation": "codelattice_symbol mode=callers with exact ID",
            },
            "candidate": {
                "total": impact["candidate"]["total"],
                "shown": impact["candidate"]["representatives"].as_array().map_or(0, Vec::len),
                "representatives": compact_representatives(&impact["candidate"]["representatives"], 3),
                "continuation": evidence["nextCall"],
            },
            "unattributed": {
                "total": unattributed_total,
                "foldedByDefault": true,
                "representatives": [],
                "note": "Folded for display only; still counted in totals, groups, coverage and test selection.",
                "continuation": {
                    "mode": "callers",
                    "unboundOnly": true,
                    "name": evidence["target"]["id"],
                    "root": evidence["snapshot"]["root"],
                    "language": evidence["snapshot"]["language"],
                    "platform": evidence["platform"],
                    "page": 0,
                    "pageSize": 12,
                },
                "basis": impact["unattributed"]["basis"],
            },
            "excluded": {
                "total": impact["excluded"]["total"],
                "shown": impact["excluded"]["representatives"].as_array().map_or(0, Vec::len),
                "representatives": compact_representatives(&impact["excluded"]["representatives"], 3),
                "note": "Each excluded entry carries receiver/owner/signature/visibility/platform evidence.",
            },
            "groups": impact["groups"],
            "byPlatform": {
                "confirmed": compact_platform_map(&impact["byPlatform"]["confirmed"]),
                "candidate": compact_platform_map(&impact["byPlatform"]["candidate"]),
                "unattributed": compact_platform_map(&impact["byPlatform"]["unattributed"]),
                "excluded": compact_platform_map(&impact["byPlatform"]["excluded"]),
                "basis": impact["byPlatform"]["basis"],
            },
        },
        "tests": evidence["tests"],
        "gaps": compact_gaps(&evidence["gaps"]),
        "ffi": compact_ffi(&evidence["ffi"]),
        "generated": compact_generated(&evidence["generated"]),
        "ffiStatus": evidence["ffi"]["status"],
        "generatedStatus": evidence["generated"]["status"],
        "nextCall": evidence["nextCall"],
        "truncated": evidence["truncated"],
        "displayTruncated": evidence["displayTruncated"],
        "indexLimited": evidence["indexLimited"],
        "staleCursor": evidence["staleCursor"],
        "traversalTruncated": evidence["traversalTruncated"],
        "platformFilteredOut": evidence["platformFilteredOut"],
        "targetNotApplicableOnPlatform": evidence["targetNotApplicableOnPlatform"],
        "analysisSemantics": evidence["analysisSemantics"],
        "reportBudget": {
            "limitBytes": limit,
            "tokenizer": "not-measured",
            "tokenCounting": "No tokenizer was run; only UTF-8 bytes are measured. Bytes are not tokens.",
        },
    });
    if report["platformFilteredOut"]["total"].as_u64().unwrap_or(0) == 0 {
        if let Some(obj) = report.as_object_mut() {
            obj.remove("platformFilteredOut");
        }
    }
    bound_report(report, limit)
}

fn bound_report(mut report: Value, limit: usize) -> Value {
    let measure = |v: &Value| {
        serde_json::to_string(v)
            .map(|s| s.len())
            .unwrap_or(usize::MAX)
    };
    // 保守预留 reportBudget.utf8Bytes 数字变化余量。
    let target = limit.saturating_sub(48);
    let steps: [&str; 9] = [
        "excluded_reps",
        "confirmed_reps",
        "candidate_reps",
        "tests_evidence",
        "gaps",
        "ffi_generated",
        "tests_files",
        "by_platform",
        "declaration_extra",
    ];
    for step in steps {
        if measure(&report) <= target {
            break;
        }
        match step {
            "excluded_reps" => {
                if let Some(o) = report["impact"]["excluded"].as_object_mut() {
                    o.insert("representatives".into(), json!([]));
                    o.insert("representativesOmitted".into(), json!(true));
                }
            }
            "confirmed_reps" => {
                if let Some(o) = report["impact"]["confirmed"].as_object_mut() {
                    o.insert("representatives".into(), json!([]));
                    o.insert("representativesOmitted".into(), json!(true));
                }
            }
            "candidate_reps" => {
                if let Some(o) = report["impact"]["candidate"].as_object_mut() {
                    o.insert("representatives".into(), json!([]));
                    o.insert("representativesOmitted".into(), json!(true));
                }
            }
            "tests_evidence" => {
                if let Some(files) = report["tests"]["files"].as_array_mut() {
                    for f in files {
                        if let Some(obj) = f.as_object_mut() {
                            obj.insert("evidence".into(), json!([]));
                            obj.insert("evidenceOmitted".into(), json!(true));
                        }
                    }
                }
                if let Some(obj) = report["tests"].as_object_mut() {
                    obj.insert("evidenceOmitted".into(), json!(true));
                }
            }
            "gaps" => {
                report["gaps"] = json!([{
                    "kind": "gapsOmitted",
                    "totalGaps": report["gaps"].as_array().map_or(0, Vec::len),
                    "note": "Use compact=false for full gaps.",
                }]);
            }
            "ffi_generated" => {
                if let Some(obj) = report["ffi"].as_object_mut() {
                    obj.insert("bindings".into(), json!([]));
                    obj.insert("dependencies".into(), json!([]));
                }
                if let Some(obj) = report["generated"].as_object_mut() {
                    obj.insert("provenance".into(), json!([]));
                    obj.insert("specOutputs".into(), json!([]));
                    obj.insert("gaps".into(), json!([]));
                }
            }
            "tests_files" => {
                if let Some(obj) = report["tests"].as_object_mut() {
                    let total = obj
                        .get("files")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    obj.insert("files".into(), json!([]));
                    obj.insert("filesOmitted".into(), json!(total));
                }
            }
            "by_platform" => {
                if let Some(o) = report["impact"]["byPlatform"].as_object_mut() {
                    o.retain(|k, _| k == "basis");
                    o.insert("detailOmitted".into(), json!(true));
                }
            }
            "declaration_extra" => {
                if let Some(o) = report["target"].as_object_mut() {
                    o.remove("signature");
                    o.remove("declarationLine");
                }
                if let Some(o) = report.as_object_mut() {
                    o.remove("nextCall");
                    o.remove("analysisSemantics");
                }
            }
            _ => {}
        }
    }
    // 最后写入 UTF-8 字节数（明确不换算 token）。更新到稳定。
    for _ in 0..3 {
        let measured = measure(&report);
        report["reportBudget"]["utf8Bytes"] = json!(measured);
    }
    let over = measure(&report) > limit;
    if over {
        if let Some(o) = report.as_object_mut() {
            if o.get("truncated").and_then(Value::as_bool) != Some(true) {
                o.insert("truncated".into(), json!(true));
                o.insert("truncationReason".into(), json!("report_byte_budget"));
            }
        }
    }
    report
}

/// changed_symbols 的固定短报告：目标列表 + change/contract/impact 摘要 + gaps/nextCall。
pub(super) fn render_changed_one_page(
    gv: &GraphView,
    raw: &Value,
    meta: &Value,
    data: &Value,
    params: &Value,
) -> Value {
    let limit = report_limit(params);
    let rows = data["changedSymbols"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let target_limit = if params.get("pageSize").is_some() || params.get("page").is_some() {
        1
    } else {
        3
    };
    let mut targets: Vec<Value> = Vec::new();
    for row in rows.iter().take(target_limit) {
        let id = row["id"].as_str().unwrap_or("");
        let node = gv.nodes_by_id.get(id);
        let coverage = row.get("callCoverage").cloned().unwrap_or(json!({}));
        let contract = node
            .map(|n| {
                let full = call_evidence::target_contract(gv, n);
                json!({
                    "public": full["public"],
                    "exported": full["exported"],
                    "foreign": full["foreign"],
                    "platform": full["platform"],
                    "platforms": full["platforms"],
                })
            })
            .unwrap_or(Value::Null);
        let change = change_from_row(row);
        let change = json!({
            "kind": change["kind"],
            "basis": change["basis"],
            "parts": change["parts"],
        });
        let groups = {
            let g = &coverage["groups"];
            json!({
                "production": g["production"],
                "test": g["test"],
                "example": g["example"],
                "sdkSnapshot": g["sdkSnapshot"],
            })
        };
        targets.push(json!({
            "target": {
                "id": id,
                "name": row["name"],
                "kind": row["kind"],
                "file": row["file"],
                "line": row["line"],
            },
            "change": change,
            "contract": contract,
            "impact": {
                "confirmed": coverage["confirmedCallerCount"],
                "candidate": coverage["pendingCallerSiteCount"],
                "unattributed": coverage["unattributedSiteCount"],
                "excluded": coverage["excludedSiteCount"],
                "groups": groups,
                "byPlatform": coverage["countsByPlatform"],
            },
            "risk": row["risk"],
            "coverageStatus": coverage["coverageStatus"],
            "reviewRequired": coverage["reviewRequired"],
            "decisionStatus": coverage["decisionStatus"],
        }));
    }
    let report = json!({
        "reportVersion": "changedSymbolsReport.v1",
        "schemaVersion": call_evidence::SCHEMA_VERSION,
        "snapshot": {
            "root": gv.root,
            "language": gv.language,
            "sourceFingerprint": call_evidence::snapshot_fingerprint(raw, meta),
            "freshness": meta["freshness"],
            "complete": call_evidence::analysis_report(raw)["complete"],
            "platform": params["platform"].as_str().unwrap_or("all"),
        },
        "totalTargets": rows.len(),
        "targetsShown": targets.len(),
        "targets": targets,
        "targetsOmitted": rows.len().saturating_sub(targets.len()),
        "gaps": {
            "unknownHunkCount": data["summary"]["unknownHunkCount"],
            "analysisComplete": data["analysisComplete"],
            "possiblyTruncated": data["possiblyTruncated"],
            "failedFileCount": call_evidence::analysis_report(raw)["failedFiles"].as_array().map_or(0, Vec::len),
        },
        "tests": {
            "commandsBasis": "explicit_manifest_or_config_only",
            "selection": "see callCoverage / mode=impact",
        },
        "nextCall": data.get("nextCall").or_else(|| data.get("startCall")).cloned().unwrap_or(Value::Null),
        "startCall": data.get("startCall").cloned().unwrap_or(Value::Null),
        "truncated": data["possiblyTruncated"] == true,
        "staleCursor": meta["freshness"].as_str() != Some("fresh_snapshot"),
        "reportBudget": {
            "limitBytes": limit,
            "tokenizer": "not-measured",
        },
    });
    bound_report(report, limit)
}
