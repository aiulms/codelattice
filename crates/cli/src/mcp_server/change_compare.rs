//! 变更前后证据对比：在 `codelattice_change_review` 内保存有界 impact 基线，
//! 并在编辑后计算 bucket/site/gap/scope/test 差异。只做静态证据对比，不推断
//! 每个未变调用点都必须修改，也不执行任何项目代码或宏展开。
//!
//! 关键规则：
//! - 比较证据在 impactReport 展示裁剪/字节预算/测试分页之前捕获，避免从展示省略
//!   推导删除或缺口解决；证据不完整时显式标记 partial 并禁止推导删除。
//! - 调用点按调用方身份 + 文件位置匹配，不因新增调用方挤出代表项而误报删除。
//! - 基线按目标身份 + 最近可比较快照选择；native 快照身份纳入版本，避免 native-only
//!   编辑被误判为同一快照，也避免比较请求覆盖仍被显式引用的基线。
//! - `scopeDrift` 相对选定 Git 基线、按项目相对路径与 NUL 分隔输出计算 UTF-8 路径。
use super::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

const MAX_BASELINES: usize = 64;
const MAX_LATEST_KEYS: usize = 64;
const MAX_SITES: usize = 256;
const MAX_PREDICTED_FILES: usize = 64;
const MAX_COMPARED_SYMBOLS: usize = 3;
/// handle_impact_preview 在展示裁剪前附加的稳定比较证据；对比消费后移除。
pub(super) const COMPARISON_EVIDENCE_KEY: &str = "_comparisonEvidence";
/// 内部捕获标志：仅由 change_review/基线分析传入，不暴露在新工具 schema 中。
pub(super) const CAPTURE_FLAG: &str = "_captureComparison";
const BUCKETS: [&str; 4] = ["confirmed", "candidate", "unattributed", "excluded"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct CanonicalKey {
    source_path: String,
    owner_name: String,
    symbol_kind: String,
    name: String,
}

impl CanonicalKey {
    fn from_node(node: &Value) -> Self {
        let props = &node["properties"];
        Self {
            source_path: node_source_path(node),
            owner_name: props["ownerName"].as_str().unwrap_or("").to_string(),
            symbol_kind: node_symbol_kind(node),
            name: node_display_name(node),
        }
    }
    fn key_string(&self) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.source_path, self.owner_name, self.symbol_kind, self.name
        )
    }
    fn to_json(&self) -> Value {
        json!({
            "sourcePath": self.source_path,
            "ownerName": self.owner_name,
            "symbolKind": self.symbol_kind,
            "name": self.name,
        })
    }
}

/// 可空计数：unattributed 在索引受限时 total=null（未知），不能 coercion 为 0。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BucketCounts {
    confirmed: Option<u64>,
    candidate: Option<u64>,
    unattributed: Option<u64>,
    excluded: Option<u64>,
}

impl BucketCounts {
    fn from_capture(buckets: &Value) -> Self {
        let total = |bucket: &str| buckets[bucket]["total"].as_u64();
        Self {
            confirmed: total("confirmed"),
            candidate: total("candidate"),
            unattributed: total("unattributed"),
            excluded: total("excluded"),
        }
    }
    fn to_json(&self) -> Value {
        json!({
            "confirmed": self.confirmed,
            "candidate": self.candidate,
            "unattributed": self.unattributed,
            "excluded": self.excluded,
        })
    }
    fn delta_json(before: &Self, after: &Self) -> Value {
        let delta = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => Value::from(b as i64 - a as i64),
            _ => Value::Null,
        };
        json!({
            "confirmed": delta(before.confirmed, after.confirmed),
            "candidate": delta(before.candidate, after.candidate),
            "unattributed": delta(before.unattributed, after.unattributed),
            "excluded": delta(before.excluded, after.excluded),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SiteKey {
    bucket: String,
    /// 调用方身份（symbol id）；缺失时退回 siteId 前缀。
    caller: String,
    file: String,
    line: u64,
    column: u64,
    expression: String,
    platform: String,
}

impl SiteKey {
    fn to_json(&self) -> Value {
        json!({
            "bucket": self.bucket,
            "callerId": self.caller,
            "file": self.file,
            "line": self.line,
            "column": self.column,
            "expression": self.expression,
            "platform": self.platform,
        })
    }
}

fn normalized_platform(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// 复刻 call_evidence::Plat 的 JSON 形状（用于边属性平台规范化）。
fn edge_platform_value(props: &Value) -> Value {
    let known = |items: &Vec<Value>| -> Value {
        let mut set: BTreeSet<String> = items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        if set.is_empty() {
            return json!({"status":"unknown","condition": props["condition"].as_str()});
        }
        json!({"status":"known","platforms": set.iter().cloned().collect::<Vec<_>>()})
    };
    match props["platformStatus"].as_str() {
        Some("unknown") => json!({
            "status": "unknown",
            "condition": props["condition"].as_str().or_else(|| props["conditionRaw"].as_str()),
        }),
        Some("known") => props["platforms"].as_array().map(known).unwrap_or_else(
            || json!({"status":"unknown","condition": props["condition"].as_str()}),
        ),
        Some("all") => json!({"status": "all"}),
        _ => {
            if let Some(items) = props["platforms"].as_array() {
                known(items)
            } else if let Some(raw) = props["condition"]
                .as_str()
                .or_else(|| props["conditionRaw"].as_str())
            {
                json!({"status": "unknown", "condition": raw})
            } else {
                json!({"status": "all"})
            }
        }
    }
}

fn collect_gap_kinds(list: &Value, out: &mut BTreeSet<String>) {
    for gap in list.as_array().into_iter().flatten() {
        if let Some(kind) = gap["kind"]
            .as_str()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            out.insert(kind.to_string());
        }
    }
}

fn add_predicted(out: &mut BTreeSet<String>, truncated: &mut bool, value: &Value) {
    if let Some(path) = value
        .as_str()
        .map(|p| p.trim_start_matches("./"))
        .filter(|p| !p.is_empty())
    {
        if out.contains(path) {
            return;
        }
        if out.len() >= MAX_PREDICTED_FILES {
            *truncated = true;
            return;
        }
        out.insert(path.to_string());
    }
}

fn site_from_value(bucket: &str, rep: &Value) -> Option<SiteKey> {
    let file = rep["file"].as_str().unwrap_or("").to_string();
    let line = rep["line"].as_u64().unwrap_or(0);
    if file.is_empty() && line == 0 {
        return None;
    }
    let caller = rep["callerId"]
        .as_str()
        .or_else(|| {
            rep["siteId"]
                .as_str()
                .and_then(|site| site.split('#').next())
        })
        .unwrap_or("")
        .to_string();
    let expression = rep["expression"]
        .as_str()
        .or_else(|| rep["siteExpression"].as_str())
        .unwrap_or("")
        .to_string();
    Some(SiteKey {
        bucket: bucket.to_string(),
        caller,
        file,
        line,
        column: rep["column"].as_u64().unwrap_or(0),
        expression,
        platform: normalized_platform(&rep["platform"]),
    })
}

/// 在 impactReport 展示裁剪/预算/测试分页之前，从完整证据与图提取有界、稳定的
/// 比较证据。confirmed 站点来自真实 CALLS 入边（调用方身份 + 位置），其他桶保留
/// 未受展示预算影响的有界代表项并显式标注是否完整。
pub(super) fn capture_evidence(
    gv: &GraphView,
    target: &Value,
    evidence: &Value,
    raw: &Value,
    meta: &Value,
    params: &Value,
) -> Value {
    let target_id = target["id"].as_str().unwrap_or("");
    let platform_filter = call_evidence::PlatformFilter::from_params(params);
    let target_not_applicable = evidence["targetNotApplicableOnPlatform"] == true;
    let impact = &evidence["impact"];
    let complete = evidence["analysisComplete"] == true
        && evidence["failedFileCount"] == 0
        && evidence["indexLimited"] != true
        && evidence["candidateIndexIncomplete"] != true
        && evidence["traversalTruncated"] != true
        && impact["unattributed"]["total"].is_number();
    let mut bucket_json = serde_json::Map::new();
    let mut predicted: BTreeSet<String> = BTreeSet::new();
    let mut predicted_truncated = false;
    add_predicted(
        &mut predicted,
        &mut predicted_truncated,
        &evidence["target"]["file"],
    );

    // confirmed：真实 CALLS 入边（有界 MAX_SITES），不依赖 TopK 展示代表项。
    let mut confirmed_sites: Vec<Value> = Vec::new();
    let mut confirmed_seen = 0u64;
    let mut confirmed_truncated = false;
    if !target_not_applicable {
        for edge in gv.incoming.get(target_id).map(Vec::as_slice).unwrap_or(&[]) {
            if edge["type"].as_str() != Some("CALLS") {
                continue;
            }
            let props = edge
                .get("properties")
                .filter(|v| v.is_object())
                .unwrap_or(edge);
            if platform_filter.is_specific()
                && platform_filter.truth(edge) == call_evidence::PlatformTruth::False
            {
                continue;
            }
            confirmed_seen += 1;
            let source_id = edge["source"].as_str().unwrap_or("");
            let caller = gv.nodes_by_id.get(source_id);
            let file = caller
                .map(|c| node_source_path(c))
                .filter(|f| !f.is_empty())
                .or_else(|| props["sourcePath"].as_str().map(str::to_string))
                .unwrap_or_default();
            let line = [&props["line"], &props["callLine"], &props["lineStart"]]
                .into_iter()
                .filter_map(Value::as_u64)
                .find(|l| *l > 0)
                .or_else(|| caller.map(|c| node_line_start(c)))
                .unwrap_or(0);
            let column = props["column"].as_u64().unwrap_or(0);
            let file_value = Value::String(file.clone());
            add_predicted(&mut predicted, &mut predicted_truncated, &file_value);
            if confirmed_sites.len() >= MAX_SITES {
                confirmed_truncated = true;
                continue;
            }
            let site = SiteKey {
                bucket: "confirmed".to_string(),
                caller: source_id.to_string(),
                file,
                line,
                column,
                expression: String::new(),
                platform: normalized_platform(&edge_platform_value(props)),
            };
            confirmed_sites.push(site.to_json());
        }
    }
    let confirmed_total = impact["confirmed"]["total"].as_u64();
    let confirmed_complete = complete
        && !confirmed_truncated
        && confirmed_total == Some(confirmed_seen)
        && !target_not_applicable;
    bucket_json.insert(
        "confirmed".into(),
        json!({
            "total": impact["confirmed"]["total"],
            "complete": confirmed_complete,
            "sites": confirmed_sites,
        }),
    );

    for bucket in ["candidate", "unattributed", "excluded"] {
        let reps = impact[bucket]["representatives"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut sites: Vec<Value> = Vec::new();
        for rep in &reps {
            if let Some(site) = site_from_value(bucket, rep) {
                let file_value = Value::String(site.file.clone());
                add_predicted(&mut predicted, &mut predicted_truncated, &file_value);
                sites.push(site.to_json());
            }
        }
        let total = impact[bucket]["total"].as_u64();
        let complete = complete && total.is_some() && total == Some(sites.len() as u64);
        bucket_json.insert(
            bucket.into(),
            json!({
                "total": impact[bucket]["total"],
                "complete": complete,
                "sites": sites,
            }),
        );
    }

    // 展示页只覆盖部分测试时，独立按固定大小收齐文件名，达到比较上限则保持未知。
    let tests_obj = &evidence["tests"];
    let total_tests = tests_obj["totalTestFiles"].as_u64().unwrap_or(0);
    let mut test_rows = tests_obj["files"].as_array().cloned().unwrap_or_default();
    if total_tests > test_rows.len() as u64 {
        test_rows.clear();
        let mut query = params.clone();
        query["testsPageSize"] = json!(50);
        for page in 0..total_tests.min(MAX_SITES as u64).div_ceil(50) {
            query["testsPage"] = json!(page);
            let full = call_evidence::impact_evidence(
                gv,
                target,
                raw,
                meta,
                &query,
                impact_report::change_from_params(params),
            );
            test_rows.extend(
                full["tests"]["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(MAX_SITES - test_rows.len())
                    .cloned(),
            );
        }
    }
    let mut test_files: BTreeSet<String> = BTreeSet::new();
    for row in &test_rows {
        if let Some(file) = row["file"]
            .as_str()
            .map(|p| p.trim_start_matches("./"))
            .filter(|p| !p.is_empty())
        {
            test_files.insert(file.to_string());
        }
        add_predicted(&mut predicted, &mut predicted_truncated, &row["file"]);
    }
    for row in tests_obj["unverifiedFiles"]
        .as_array()
        .into_iter()
        .flatten()
    {
        add_predicted(&mut predicted, &mut predicted_truncated, &row["file"]);
    }
    let tests_complete = complete
        && tests_obj["totalTestFiles"].is_number()
        && total_tests == test_files.len() as u64
        && tests_obj["transitiveTruncated"] != true
        && tests_obj["heuristicTruncated"] != true;

    // 缺口集合：直接读完整 evidence（不是 budget 裁剪后的 impactReport.gaps）。
    let mut gaps: BTreeSet<String> = BTreeSet::new();
    collect_gap_kinds(&evidence["gaps"], &mut gaps);
    collect_gap_kinds(&evidence["ffi"]["gaps"], &mut gaps);
    collect_gap_kinds(&evidence["generated"]["gaps"], &mut gaps);
    if let Some(status) = evidence["ffi"]["status"].as_str() {
        if matches!(
            status,
            "unverified" | "stale" | "unavailable" | "dependency_unverified"
        ) {
            gaps.insert("ffiBindingIncomplete".to_string());
        }
    }

    // FFI 绑定/直接 native 调用方文件纳入预测集合（有界）。
    for binding in evidence["ffi"]["bindings"].as_array().into_iter().flatten() {
        add_predicted(
            &mut predicted,
            &mut predicted_truncated,
            &binding["header"]["file"],
        );
        add_predicted(
            &mut predicted,
            &mut predicted_truncated,
            &binding["definition"]["file"],
        );
        for caller in binding["nativeCallers"].as_array().into_iter().flatten() {
            add_predicted(&mut predicted, &mut predicted_truncated, &caller["file"]);
        }
        for decl in binding["nativeExternDeclarations"]
            .as_array()
            .into_iter()
            .flatten()
        {
            add_predicted(&mut predicted, &mut predicted_truncated, &decl["file"]);
        }
    }
    for dep in evidence["ffi"]["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
    {
        add_predicted(
            &mut predicted,
            &mut predicted_truncated,
            &dep["binding"]["header"]["file"],
        );
        add_predicted(
            &mut predicted,
            &mut predicted_truncated,
            &dep["binding"]["definition"]["file"],
        );
        for caller in dep["binding"]["nativeCallers"]
            .as_array()
            .into_iter()
            .flatten()
        {
            add_predicted(&mut predicted, &mut predicted_truncated, &caller["file"]);
        }
    }
    for item in evidence["generated"]["provenance"]
        .as_array()
        .into_iter()
        .flatten()
    {
        add_predicted(&mut predicted, &mut predicted_truncated, &item["file"]);
        add_predicted(
            &mut predicted,
            &mut predicted_truncated,
            &item["generatedFile"],
        );
    }
    // 任何桶的代表项只是样本（total > sampled）时，预测集合可能缺少未采样调用方文件，
    // 明确披露截断；测试文件不完整同样披露。
    if !tests_complete || !confirmed_complete {
        predicted_truncated = true;
    }
    if bucket_json.iter().any(|(_, v)| v["complete"] == false) {
        predicted_truncated = true;
    }

    if let Some(boundary) = &gv.source_boundary {
        predicted.retain(|path| !boundary.excludes_path(path));
    }
    let gaps_complete = tests_complete && !gaps.contains("ffiIndexLimited");
    let key = CanonicalKey::from_node(target);
    json!({
        "version": 1,
        "canonical":key.to_json(),
        "unique":canonical_key_count(gv,&key)==1,
        "signature":target["properties"]["signature"],
        "nativeStamp":super::ffi_index::native_snapshot_stamp(Path::new(&gv.root)),
        "boundary":gv.source_boundary.as_ref().map(|b|&b.excluded_prefixes).cloned().unwrap_or_default(),
        "platform":platform_filter.label(),
        "buckets": Value::Object(bucket_json),
        "gaps": gaps.into_iter().collect::<Vec<_>>(),
        "gapsComplete": gaps_complete,
        "tests": {
            "complete": tests_complete,
            "files": test_files.into_iter().collect::<Vec<_>>(),
            "totalTestFiles": total_tests,
        },
        "predictedFiles": predicted.into_iter().collect::<Vec<_>>(),
        "predictedFilesTruncated": predicted_truncated,
    })
}

#[derive(Clone)]
pub(super) struct ImpactBaseline {
    root_key: String,
    language: String,
    source_fingerprint: String,
    native_stamp: String,
    symbol_id: String,
    canonical_key: CanonicalKey,
    canonical_key_unique: bool,
    signature: Option<String>,
    bucket_counts: BucketCounts,
    sites: Vec<SiteKey>,
    complete_buckets: BTreeSet<String>,
    gaps: BTreeSet<String>,
    gaps_complete: bool,
    predicted_files: BTreeSet<String>,
    predicted_truncated: bool,
    recommended_tests: BTreeSet<String>,
    tests_complete: bool,
    // 同一源码指纹可能对应多个 native 版本，只有首个版本能被显式引用。
    fingerprint_owner: bool,
    seq: u64,
}

/// McpCache 内的有界基线缓存：按 (root, language, fingerprint, nativeStamp, symbolId)
/// 保留最近 64 条用于显式 baselineFingerprint；另按 (root, language, canonicalKey)
/// 保留最新一条，供签名/重载前缀变化后的自动匹配。
#[derive(Default)]
pub(super) struct BaselineStore {
    recent: VecDeque<ImpactBaseline>,
    latest: BTreeMap<String, ImpactBaseline>,
    latest_order: VecDeque<String>,
    next_seq: u64,
}

impl BaselineStore {
    pub(super) fn clear(&mut self) {
        self.recent.clear();
        self.latest.clear();
        self.latest_order.clear();
    }

    /// 按 (root, language) 过滤清理，避免清理项目 A 时误删项目 B 的基线。
    pub(super) fn clear_filtered(&mut self, filter_root: Option<&str>, filter_lang: Option<&str>) {
        if filter_root.is_none() && filter_lang.is_none() {
            self.clear();
            return;
        }
        let matches = |item: &ImpactBaseline| -> bool {
            let root_ok = filter_root.map_or(true, |r| item.root_key.contains(r));
            let lang_ok = filter_lang.map_or(true, |l| item.language == l);
            root_ok && lang_ok
        };
        self.recent.retain(|item| !matches(item));
        self.latest.retain(|_, item| !matches(item));
        let present = &self.latest;
        self.latest_order.retain(|key| present.contains_key(key));
    }

    fn record(&mut self, mut baseline: ImpactBaseline) {
        // 相同源码的不同 native 状态分别入库，显式指纹始终引用首次保存的版本。
        self.next_seq = self.next_seq.saturating_add(1);
        baseline.seq = self.next_seq;
        let same_target = |item: &ImpactBaseline| {
            item.root_key == baseline.root_key
                && item.language == baseline.language
                && item.source_fingerprint == baseline.source_fingerprint
                && item.symbol_id == baseline.symbol_id
        };
        // 重访时移动到队尾，保留首次证据。首版淘汰后不能把同指纹的后续版本提升为首版。
        let saved = if let Some(pos) = self
            .recent
            .iter()
            .position(|item| same_target(item) && item.native_stamp == baseline.native_stamp)
        {
            let mut saved = self.recent.remove(pos).unwrap();
            saved.seq = baseline.seq;
            saved
        } else {
            baseline.fingerprint_owner = !self
                .recent
                .iter()
                .chain(self.latest.values())
                .any(same_target);
            baseline.clone()
        };
        self.recent.push_back(saved);
        while self.recent.len() > MAX_BASELINES {
            self.recent.pop_front();
        }
        let latest_key = format!(
            "{}\u{1f}{}\u{1f}{}",
            baseline.root_key,
            baseline.language,
            baseline.canonical_key.key_string()
        );
        self.latest_order.retain(|key| key != &latest_key);
        self.latest.insert(latest_key.clone(), baseline);
        self.latest_order.push_back(latest_key);
        while self.latest_order.len() > MAX_LATEST_KEYS {
            if let Some(old) = self.latest_order.pop_front() {
                self.latest.remove(&old);
            }
        }
    }

    fn candidates(&self, root_key: &str, language: &str) -> Vec<ImpactBaseline> {
        let mut by_key: BTreeMap<(String, String, String, String), ImpactBaseline> =
            BTreeMap::new();
        for item in self
            .recent
            .iter()
            .chain(self.latest.values())
            .filter(|item| item.root_key == root_key && item.language == language)
        {
            let key = (
                item.source_fingerprint.clone(),
                item.native_stamp.clone(),
                item.symbol_id.clone(),
                item.canonical_key.key_string(),
            );
            match by_key.get(&key) {
                Some(existing) if existing.seq >= item.seq => {}
                _ => {
                    by_key.insert(key, item.clone());
                }
            }
        }
        let mut out: Vec<ImpactBaseline> = by_key.into_values().collect();
        out.sort_by_key(|item| item.seq);
        out
    }

    fn identity_matches(
        item: &ImpactBaseline,
        symbol_id: &str,
        canonical_key: &CanonicalKey,
        allow_canonical: bool,
    ) -> bool {
        item.symbol_id == symbol_id
            || (allow_canonical
                && item.canonical_key_unique
                && item.canonical_key == *canonical_key)
    }

    /// 先限定目标身份与最近可比较快照，再给出 exact_id / 唯一 canonical 匹配标签。
    fn pick_recent(
        pool: Vec<ImpactBaseline>,
        symbol_id: &str,
    ) -> Option<(ImpactBaseline, &'static str)> {
        let found = pool.into_iter().max_by_key(|item| item.seq)?;
        let identity = if found.symbol_id == symbol_id {
            "exact_id"
        } else {
            "canonical_signature_changed"
        };
        Some((found, identity))
    }

    fn lookup_fingerprint(
        &self,
        root_key: &str,
        language: &str,
        fingerprint: &str,
        symbol_id: &str,
        canonical_key: &CanonicalKey,
        allow_canonical: bool,
    ) -> Option<(ImpactBaseline, &'static str)> {
        let item = self.recent.iter().find(|item| {
            item.root_key == root_key
                && item.language == language
                && item.fingerprint_owner
                && item.source_fingerprint == fingerprint
                && Self::identity_matches(item, symbol_id, canonical_key, allow_canonical)
        })?;
        Self::pick_recent(vec![item.clone()], symbol_id)
    }

    fn lookup_latest(
        &self,
        root_key: &str,
        language: &str,
        symbol_id: &str,
        canonical_key: &CanonicalKey,
        current_fingerprint: &str,
        current_native_stamp: &str,
        allow_canonical: bool,
    ) -> Option<(ImpactBaseline, &'static str)> {
        let matches: Vec<ImpactBaseline> = self
            .candidates(root_key, language)
            .into_iter()
            .filter(|item| Self::identity_matches(item, symbol_id, canonical_key, allow_canonical))
            .collect();
        if matches.is_empty() {
            return None;
        }
        // 身份匹配后优先与当前证据版本不同的最近快照；若只有同版本基线则如实比较（零差异）。
        let prior: Vec<ImpactBaseline> = matches
            .iter()
            .filter(|item| {
                item.source_fingerprint != current_fingerprint
                    || item.native_stamp != current_native_stamp
            })
            .cloned()
            .collect();
        let pool = if !prior.is_empty() { prior } else { matches };
        Self::pick_recent(pool, symbol_id)
    }
}

// 续页绑定实际参与比较的版本，其他项目或符号的缓存活动不应使游标失效。
pub(super) fn comparison_snapshot(
    cache: &McpCache,
    params: &Value,
    root: &Path,
    gv: &GraphView,
    data: &Value,
    fp: &str,
) -> Value {
    let origin = cache
        .index_diff
        .as_ref()
        .map_or(root, |i| i.origin_root.as_path());
    let native = ffi_index::native_snapshot_stamp(root);
    let explicit = params["baselineFingerprint"]
        .as_str()
        .filter(|s| !s.is_empty());
    if explicit.is_none() {
        if let Some(reference) = params["baselineRef"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let oid = git_bytes(
                origin,
                &["rev-parse", "--verify", "--end-of-options", reference],
            );
            return json!([native, oid]);
        }
    }
    let platform = call_evidence::PlatformFilter::from_params(params);
    let boundary = gv
        .source_boundary
        .as_ref()
        .map(|b| b.excluded_prefixes.as_slice())
        .unwrap_or_default();
    let key = json!([origin, platform.label(), boundary]).to_string();
    let store = &cache.impact_baselines;
    let versions: Vec<_> = data["changedSymbols"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["id"].as_str())
        .take(MAX_COMPARED_SYMBOLS)
        .map(|id| {
            let node = gv.nodes_by_id.get(id)?;
            let canonical = CanonicalKey::from_node(node);
            let unique = canonical_key_count(gv, &canonical) == 1;
            let (item, _) = if let Some(fingerprint) = explicit {
                store.lookup_fingerprint(&key, &gv.language, fingerprint, id, &canonical, unique)
            } else {
                store.lookup_latest(&key, &gv.language, id, &canonical, fp, &native, unique)
            }?;
            Some(json!([
                item.symbol_id,
                item.source_fingerprint,
                item.native_stamp
            ]))
        })
        .collect();
    json!([native, versions])
}

fn canonical_root_key(root: &Path, inner: &Value) -> String {
    let capture = &inner[COMPARISON_EVIDENCE_KEY];
    let path = root
        .canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .to_string();
    json!([path, capture["platform"], capture["boundary"]]).to_string()
}

fn canonical_key_count(gv: &GraphView, key: &CanonicalKey) -> usize {
    gv.symbols_by_name
        .get(&key.name.to_lowercase())
        .into_iter()
        .flatten()
        .map(Arc::as_ref)
        .filter(|node| node["properties"]["symbolKind"].is_string())
        .filter(|node| CanonicalKey::from_node(node) == *key)
        .take(2)
        .count()
}

fn parse_capture_sites(capture: &Value) -> (Vec<SiteKey>, BTreeSet<String>) {
    let mut sites: Vec<SiteKey> = Vec::new();
    let mut complete_buckets: BTreeSet<String> = BTreeSet::new();
    for bucket in BUCKETS {
        let entry = &capture["buckets"][bucket];
        if entry["complete"] == true {
            complete_buckets.insert(bucket.to_string());
        }
        for item in entry["sites"].as_array().into_iter().flatten() {
            if let Some(mut site) = site_from_value(bucket, item) {
                site.bucket = bucket.to_string();
                sites.push(site);
            }
        }
    }
    sites.sort();
    sites.dedup();
    (sites, complete_buckets)
}

fn extract_baseline(inner: &Value, root_key: &str, language: &str) -> Option<ImpactBaseline> {
    let report = &inner["impactReport"];
    if !report.is_object() {
        return None;
    }
    let symbol_id = report["target"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())?
        .to_string();
    let captured = &inner[COMPARISON_EVIDENCE_KEY];
    let key = &captured["canonical"];
    let canonical_key = CanonicalKey {
        source_path: key["sourcePath"].as_str()?.into(),
        owner_name: key["ownerName"].as_str()?.into(),
        symbol_kind: key["symbolKind"].as_str()?.into(),
        name: key["name"].as_str()?.into(),
    };
    let canonical_key_unique = captured["unique"] == true;
    let signature = captured["signature"]
        .as_str()
        .or_else(|| report["target"]["signature"].as_str())
        .map(str::to_owned);
    let source_fingerprint = report["snapshot"]["sourceFingerprint"]
        .as_str()
        .or_else(|| inner["sourceFingerprint"].as_str())
        .unwrap_or("unknown")
        .to_string();
    let native_stamp = captured["nativeStamp"].as_str()?.to_owned();
    // 缺少内部捕获时上面的身份检查直接降级，不能从展示摘要反推完整集合。
    let (sites, complete_buckets) = parse_capture_sites(captured);
    let strings = |v: &Value| {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
    };
    let bucket_counts = BucketCounts::from_capture(&captured["buckets"]);
    let gaps = strings(&captured["gaps"]);
    let gaps_complete = captured["gapsComplete"] == true;
    let recommended_tests = strings(&captured["tests"]["files"]);
    let tests_complete = captured["tests"]["complete"] == true;
    let predicted_files = strings(&captured["predictedFiles"]);
    let predicted_truncated = captured["predictedFilesTruncated"] == true;
    Some(ImpactBaseline {
        root_key: root_key.to_string(),
        language: language.to_string(),
        source_fingerprint,
        native_stamp,
        symbol_id,
        canonical_key,
        canonical_key_unique,
        signature,
        bucket_counts,
        sites,
        complete_buckets,
        gaps,
        gaps_complete,
        predicted_files,
        predicted_truncated,
        recommended_tests,
        tests_complete,
        fingerprint_owner: true,
        seq: 0,
    })
}

fn find_baseline_node<'a>(
    gv: &'a GraphView,
    current_id: &str,
    key: &CanonicalKey,
    current_unique: bool,
) -> Result<&'a Value, String> {
    if let Some(exact) = gv.nodes_by_id.get(current_id) {
        if exact["properties"]["symbolKind"].is_string() {
            return Ok(exact);
        }
    }
    if !current_unique {
        return Err("baseline symbol identity is ambiguous (canonicalKey not unique)".into());
    }
    let matches: Vec<&Value> = gv
        .symbols_by_name
        .get(&key.name.to_lowercase())
        .into_iter()
        .flatten()
        .map(Arc::as_ref)
        .filter(|node| node["properties"]["symbolKind"].is_string())
        .filter(|node| CanonicalKey::from_node(node) == *key)
        .take(2)
        .collect();
    match matches.as_slice() {
        [node] => Ok(node),
        [] => Err("baseline symbol not found in git ref snapshot".into()),
        _ => Err("baseline canonicalKey is not unique in git ref snapshot".into()),
    }
}

struct GitLayout {
    repo: PathBuf,
    rel: String,
}

fn git_layout(root: &Path) -> Option<GitLayout> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let top = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string();
    if top.is_empty() {
        return None;
    }
    let repo = PathBuf::from(top);
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let repo_canon = repo.canonicalize().unwrap_or_else(|_| repo.clone());
    let rel_path = root_canon.strip_prefix(&repo_canon).ok()?;
    let rel = rel_path
        .components()
        .filter_map(|segment| match segment {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    Some(GitLayout {
        repo: repo_canon,
        rel,
    })
}

fn git_bytes(repo: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn parse_nul_names(bytes: &[u8], strip_prefix: Option<&str>) -> Vec<String> {
    let prefix = strip_prefix
        .filter(|rel| !rel.is_empty())
        .map(|rel| format!("{rel}/"));
    let mut out = Vec::new();
    for segment in bytes.split(|b| *b == 0) {
        if segment.is_empty() {
            continue;
        }
        let raw = String::from_utf8_lossy(segment);
        let normalized = raw.into_owned();
        if normalized.is_empty() {
            continue;
        }
        let cleaned = match &prefix {
            Some(prefix) => match normalized.strip_prefix(prefix.as_str()) {
                Some(rest) => rest.to_string(),
                None => continue,
            },
            None => normalized,
        };
        if !cleaned.is_empty() {
            out.push(cleaned);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn git_diff_names(layout: &GitLayout, cached: bool, ref_name: &str) -> Option<Vec<String>> {
    if ref_name.starts_with('-') {
        return None;
    }
    let mut args: Vec<String> = vec![
        "diff".into(),
        "--name-only".into(),
        "-z".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
    ];
    if cached {
        args.push("--cached".into());
    }
    args.push(ref_name.to_string());
    args.push("--".into());
    if !layout.rel.is_empty() {
        args.push(format!(":(literal){}/", layout.rel));
    }
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let bytes = git_bytes(&layout.repo, &borrowed)?;
    Some(parse_nul_names(&bytes, Some(&layout.rel)))
}

fn git_untracked_names(layout: &GitLayout) -> Vec<String> {
    let pathspec = format!(":(literal){}/", layout.rel);
    let mut args: Vec<&str> = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    if !layout.rel.is_empty() {
        args.push(&pathspec);
    }
    match git_bytes(&layout.repo, &args) {
        Some(bytes) => parse_nul_names(&bytes, Some(&layout.rel)),
        None => Vec::new(),
    }
}

fn git_status_names(layout: &GitLayout) -> Option<Vec<String>> {
    let bytes = git_bytes(
        &layout.repo,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    )?;
    let parts: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    let mut raw_paths: Vec<Vec<u8>> = Vec::new();
    let mut index = 0usize;
    while index < parts.len() {
        let record = parts[index];
        index += 1;
        if record.len() < 4 {
            continue;
        }
        let status = &record[..2];
        raw_paths.push(record[3..].to_vec());
        if status.iter().any(|b| *b == b'R' || *b == b'C') {
            // -z 先给新路径。跨项目移动时旧路径仍是原项目的删除，复制则不改变源文件。
            if status.contains(&b'R') {
                raw_paths.push(parts.get(index)?.to_vec());
            }
            index += 1;
        }
    }
    let joined = raw_paths
        .iter()
        .map(|item| {
            let mut bytes = item.clone();
            bytes.push(0);
            bytes
        })
        .flatten()
        .collect::<Vec<u8>>();
    Some(parse_nul_names(
        &joined,
        if layout.rel.is_empty() {
            None
        } else {
            Some(&layout.rel)
        },
    ))
}

fn normalize_rel_path(path: &str) -> String {
    path.strip_prefix("./").unwrap_or(path).to_owned()
}

fn copy_scope(from: &Value, to: &mut Value) {
    for key in ["platform", "sourceBoundaryExcludedPrefixes"] {
        if let Some(v) = from.get(key) {
            to[key] = v.clone();
        }
    }
}

fn baseline_from_git_ref(
    query: &Value,
    git_root: &Path,
    root_key: &str,
    language: &str,
    baseline_ref: &str,
    key: &CanonicalKey,
    current_id: &str,
    current_unique: bool,
) -> Result<(ImpactBaseline, &'static str), String> {
    let ref_name = baseline_ref.trim();
    if ref_name.is_empty()
        || ref_name.starts_with('-')
        || ref_name.chars().any(|c| c.is_whitespace() || c == '\0')
    {
        return Err("invalid baselineRef".into());
    }
    let layout = git_layout(git_root)
        .ok_or_else(|| format!("git archive {ref_name} failed: not a git repository"))?;
    let ref_spec = if layout.rel.is_empty() {
        ref_name.to_string()
    } else {
        format!("{ref_name}:{}", layout.rel)
    };
    let temp = tempfile::TempDir::new().map_err(|e| format!("baseline tempdir failed: {e}"))?;
    let tree = temp.path().join("tree");
    std::fs::create_dir_all(&tree).map_err(|e| format!("baseline tree dir failed: {e}"))?;
    let archive = temp.path().join("snapshot.tar");
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(&layout.repo)
        .args(["archive", "--format=tar", "-o"])
        .arg(&archive)
        .arg(&ref_spec)
        .output()
        .map_err(|e| format!("git unavailable: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "git archive {ref_name} failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    let status = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(&tree)
        .output()
        .map_err(|e| format!("tar unavailable: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "tar extract failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    // 临时基线分析使用禁用持久化的缓存实例：不写 HOME/cache，不修改进程环境变量。
    let mut temp_cache = McpCache::ephemeral();
    let (gv, _raw, _meta, _) = super::get_scoped_analysis(&mut temp_cache, &tree, language, query)
        .map_err(|err| {
            format!(
                "baseline analysis failed: {}",
                err["message"].as_str().unwrap_or("analyze_error")
            )
        })?;
    let base_node = find_baseline_node(&gv, current_id, key, current_unique)?;
    let base_id = base_node["id"]
        .as_str()
        .ok_or_else(|| "baseline node id unavailable".to_string())?
        .to_string();
    let identity = if base_id == current_id {
        "exact_id"
    } else {
        "canonical_signature_changed"
    };
    let mut params = json!({
        "root": tree.to_string_lossy(),
        "language": language,
        "symbol": base_id,
        "compact": true,
        CAPTURE_FLAG: true,
    });
    copy_scope(query, &mut params);
    let impact = super::handle_impact_preview(&mut temp_cache, &params)
        .map_err(|err| format!("baseline impact failed: {}", err))?;
    let inner = super::unwrap_tool_result(&impact);
    if canonical_root_key(git_root, &inner) != root_key {
        return Err("baseline analysis scope differs".into());
    }
    let baseline = extract_baseline(&inner, root_key, language)
        .ok_or_else(|| "baseline impact evidence unavailable".to_string())?;
    drop(temp);
    Ok((baseline, identity))
}

fn is_ffi_gap(kind: &str) -> bool {
    kind.to_ascii_lowercase().contains("ffi")
}

fn is_platform_gap(kind: &str) -> bool {
    kind.to_ascii_lowercase().contains("platform")
}

fn site_changes(before: &ImpactBaseline, after: &ImpactBaseline) -> Value {
    let mut modified: Vec<Value> = Vec::new();
    let mut added: Vec<SiteKey> = Vec::new();
    let mut removed: Vec<SiteKey> = Vec::new();
    let mut remaining: Vec<SiteKey> = Vec::new();
    let mut partial_buckets: Vec<String> = Vec::new();
    for bucket in BUCKETS {
        if !before.complete_buckets.contains(bucket) || !after.complete_buckets.contains(bucket) {
            // 证据不完整（展示样本/索引受限）时不推导该桶的增删。
            partial_buckets.push(bucket.to_string());
            continue;
        }
        let before_sites: Vec<&SiteKey> =
            before.sites.iter().filter(|s| s.bucket == bucket).collect();
        let after_sites: Vec<&SiteKey> =
            after.sites.iter().filter(|s| s.bucket == bucket).collect();
        let before_set: BTreeSet<&SiteKey> = before_sites.iter().copied().collect();
        let after_set: BTreeSet<&SiteKey> = after_sites.iter().copied().collect();
        for site in &after_sites {
            if before_set.contains(*site) {
                remaining.push((*site).clone());
            }
        }
        let mut remaining_before: Vec<SiteKey> = before_sites
            .iter()
            .filter(|site| !after_set.contains(*site))
            .map(|site| (*site).clone())
            .collect();
        let remaining_after: Vec<SiteKey> = after_sites
            .iter()
            .filter(|site| !before_set.contains(*site))
            .map(|site| (*site).clone())
            .collect();
        // 调用点按调用方身份 + 位置匹配；同一调用方在同一文件位置变化（行/列/表达式/平台）
        // 记为 modified，不同调用方即使同文件同行也不视为未变。
        let mut consumed_before: BTreeSet<usize> = BTreeSet::new();
        for site in remaining_after {
            let hit = remaining_before.iter().enumerate().find(|(idx, old)| {
                !consumed_before.contains(idx)
                    && old.bucket == site.bucket
                    && !old.caller.is_empty()
                    && old.caller == site.caller
                    && old.file == site.file
                    && ((old.expression.is_empty() && site.expression.is_empty())
                        || old.expression == site.expression)
            });
            if let Some((idx, old)) = hit {
                consumed_before.insert(idx);
                modified.push(json!({"before": old.to_json(), "after": site.to_json()}));
            } else {
                added.push(site);
            }
        }
        for (idx, site) in remaining_before.drain(..).enumerate() {
            if !consumed_before.contains(&idx) {
                removed.push(site);
            }
        }
    }
    modified.sort_by_key(|row| serde_json::to_string(row).unwrap_or_default());
    added.sort();
    removed.sort();
    remaining.sort();
    let partial = !partial_buckets.is_empty();
    let mut out = json!({
        "modified": modified,
        "removed": removed.iter().map(SiteKey::to_json).collect::<Vec<_>>(),
        "added": added.iter().map(SiteKey::to_json).collect::<Vec<_>>(),
        "remainingForReview": remaining.iter().map(SiteKey::to_json).collect::<Vec<_>>(),
        "reviewChecklistOnly": true,
        "partial": partial,
        "remainingForReviewNote": "Review checklist of unchanged call sites; it does not claim every unchanged site requires an edit.",
    });
    if partial {
        out["partialBuckets"] = json!(partial_buckets);
        out["partialNote"] = json!(
            "Some buckets are sampled or index-limited before display; their add/remove deltas are not derived from display omissions."
        );
    }
    out
}

fn gap_delta(before: &ImpactBaseline, after: &ImpactBaseline) -> Value {
    if !before.gaps_complete || !after.gaps_complete {
        // 证据不完整时不从展示省略推导缺口解决/新增。
        return json!({
            "newUnresolved": [],
            "newPlatformResiduals": [],
            "newFfiGaps": [],
            "resolvedGaps": [],
            "partial": true,
        });
    }
    let mut new_unresolved = Vec::new();
    let mut new_platform = Vec::new();
    let mut new_ffi = Vec::new();
    for kind in after.gaps.difference(&before.gaps) {
        if is_ffi_gap(kind) {
            new_ffi.push(kind.clone());
        } else if is_platform_gap(kind) {
            new_platform.push(kind.clone());
        } else {
            new_unresolved.push(kind.clone());
        }
    }
    let resolved: Vec<String> = before.gaps.difference(&after.gaps).cloned().collect();
    json!({
        "newUnresolved": new_unresolved,
        "newPlatformResiduals": new_platform,
        "newFfiGaps": new_ffi,
        "resolvedGaps": resolved,
    })
}

fn scope_drift(
    params: &Value,
    before: &ImpactBaseline,
    after: &ImpactBaseline,
    origin_root: &Path,
    baseline_ref: Option<&str>,
    staged: bool,
) -> Value {
    let mut predicted: BTreeSet<String> = before.predicted_files.clone();
    predicted.extend(after.predicted_files.iter().cloned());
    let predicted_truncated = before.predicted_truncated
        || after.predicted_truncated
        || predicted.len() > MAX_PREDICTED_FILES;
    let predicted_list: Vec<String> = predicted
        .iter()
        .take(MAX_PREDICTED_FILES)
        .cloned()
        .collect();
    let explicit: Option<Vec<String>> = ["changedFiles", "changed_files"]
        .iter()
        .find_map(|key| params.get(*key).and_then(Value::as_array))
        .map(|items| {
            let mut files: Vec<String> = items
                .iter()
                .filter_map(Value::as_str)
                .map(normalize_rel_path)
                .filter(|path| !path.is_empty())
                .collect();
            files.sort();
            files.dedup();
            files
        });
    let (mut actual, basis) = match explicit {
        Some(files) => (files, "explicit_changed_files"),
        None => match git_layout(origin_root) {
            Some(layout) if staged => {
                let reference = baseline_ref.unwrap_or("HEAD");
                (
                    git_diff_names(&layout, true, reference).unwrap_or_default(),
                    "git_cached_diff",
                )
            }
            Some(layout) => {
                if let Some(reference) = baseline_ref {
                    let mut files = git_diff_names(&layout, false, reference).unwrap_or_default();
                    files.extend(git_untracked_names(&layout));
                    files.sort();
                    files.dedup();
                    (files, "git_diff_baseline")
                } else {
                    match git_status_names(&layout) {
                        Some(files) => (files, "git_status"),
                        None => (Vec::new(), "unavailable"),
                    }
                }
            }
            None => (Vec::new(), "unavailable"),
        },
    };
    let boundary = ProjectSourceBoundary::from_params(params);
    actual.retain(|path| !boundary.excludes_path(path));
    let unexpected: Vec<String> = actual
        .iter()
        .filter(|file| !predicted.contains(*file))
        .cloned()
        .collect();
    let mut out = json!({
        "predictedFiles": predicted_list,
        "predictedFilesTruncated": predicted_truncated,
        "actualChangedFiles": actual,
        "unexpectedChangedFiles": unexpected,
        "actualChangedFilesBasis": basis,
    });
    if predicted_truncated {
        out["predictedFilesNote"] = json!(
            "Predicted files are bounded and may omit unsampled callers/tests; truncation is disclosed."
        );
    }
    out
}

fn test_delta(before: &ImpactBaseline, after: &ImpactBaseline) -> Value {
    let complete = before.tests_complete && after.tests_complete;
    let before_list: Vec<String> = before.recommended_tests.iter().cloned().collect();
    let after_list: Vec<String> = after.recommended_tests.iter().cloned().collect();
    let (added, removed) = if complete {
        (
            after
                .recommended_tests
                .difference(&before.recommended_tests)
                .cloned()
                .collect::<Vec<_>>(),
            before
                .recommended_tests
                .difference(&after.recommended_tests)
                .cloned()
                .collect::<Vec<_>>(),
        )
    } else {
        // 测试分页/证据不完整时，禁止从展示省略推导新增或删除。
        (Vec::new(), Vec::new())
    };
    json!({
        "before": before_list,
        "after": after_list,
        "added": added,
        "removed": removed,
        "partial": !complete,
    })
}

fn build_comparison(
    params: &Value,
    before: &ImpactBaseline,
    after: &ImpactBaseline,
    source: &str,
    baseline_ref: Option<&str>,
    baseline_fingerprint: Option<&str>,
    identity_match: &str,
    origin_root: &Path,
    staged: bool,
) -> Value {
    let mut baseline = json!({
        "available": true,
        "source": source,
        "sourceFingerprint": before.source_fingerprint,
        "identityMatch": identity_match,
        "symbolId": before.symbol_id,
        "signature": before.signature,
        "canonicalKey": before.canonical_key.to_json(),
    });
    // 只有 git ref 来源写 baselineRef；缓存指纹来源单独写 baselineFingerprint，
    // 避免把指纹误标成 git 引用。
    if let Some(reference) = baseline_ref {
        baseline["baselineRef"] = json!(reference);
    }
    if let Some(fingerprint) = baseline_fingerprint {
        baseline["baselineFingerprint"] = json!(fingerprint);
    }
    let mut bucket_delta = json!({
        "before": before.bucket_counts.to_json(),
        "after": after.bucket_counts.to_json(),
        "delta": BucketCounts::delta_json(&before.bucket_counts, &after.bucket_counts),
    });
    if before.bucket_counts.unattributed.is_none() || after.bucket_counts.unattributed.is_none() {
        bucket_delta["unattributedIndexLimited"] = json!(true);
        bucket_delta["unattributedIndexLimitedReason"] =
            json!("unattributed site index limited; total is unknown and delta stays null");
    }
    json!({
        "baseline": baseline,
        "bucketDelta": bucket_delta,
        "siteChanges": site_changes(before, after),
        "gapDelta": gap_delta(before, after),
        "scopeDrift": scope_drift(params, before, after, origin_root, baseline_ref, staged),
        "testDelta": test_delta(before, after),
    })
}

fn unavailable(reason: &str, baseline_ref: Option<&str>) -> Value {
    unavailable_with_source(reason, baseline_ref, "unavailable")
}

fn unavailable_with_source(reason: &str, baseline_ref: Option<&str>, source: &str) -> Value {
    let mut baseline = json!({
        "available": false,
        "source": source,
        "reason": reason,
    });
    if let Some(reference) = baseline_ref {
        baseline["baselineRef"] = json!(reference);
    }
    json!({"baseline": baseline})
}

fn attach(inner: &mut Value, comparison: Value) {
    if let (Some(target), Some(comparison)) = (inner.as_object_mut(), comparison.as_object()) {
        for (key, value) in comparison {
            target.insert(key.clone(), value.clone());
        }
    }
}

pub(super) fn wants_compare(params: &Value) -> bool {
    params["compareToBaseline"] == true
        || params
            .get("baselineFingerprint")
            .and_then(Value::as_str)
            .is_some()
        || params.get("baselineRef").and_then(Value::as_str).is_some()
}

fn compute_comparison(
    cache: &mut McpCache,
    root: &Path,
    language: &str,
    params: &Value,
    inner: &Value,
    record_current: bool,
) -> Value {
    // 暂存模式下分析根是临时物化目录，但仓库身份与 git 基线解析必须回到原始仓库根。
    let (origin_root, staged) = match cache.index_diff.as_ref() {
        Some(context) => (context.origin_root.clone(), true),
        None => (root.to_path_buf(), false),
    };
    let root_key = canonical_root_key(&origin_root, inner);
    let after = extract_baseline(inner, &root_key, language);
    let explicit_ref = params["baselineRef"].as_str().filter(|v| !v.is_empty());
    let explicit_fp = params["baselineFingerprint"]
        .as_str()
        .filter(|v| !v.is_empty());
    let result = match after.as_ref() {
        None => unavailable(
            "current impact evidence unavailable for target symbol",
            explicit_ref,
        ),
        Some(after) => {
            let resolved = if let Some(fingerprint) = explicit_fp {
                match cache.impact_baselines.lookup_fingerprint(
                    &root_key,
                    language,
                    fingerprint,
                    &after.symbol_id,
                    &after.canonical_key,
                    after.canonical_key_unique,
                ) {
                    Some((before, identity)) => {
                        Ok((before, "cached_snapshot", None, Some(fingerprint), identity))
                    }
                    None => Err(format!("baselineFingerprint not found: {fingerprint}")),
                }
            } else if let Some(baseline_ref) = explicit_ref {
                match baseline_from_git_ref(
                    params,
                    &origin_root,
                    &root_key,
                    language,
                    baseline_ref,
                    &after.canonical_key,
                    &after.symbol_id,
                    after.canonical_key_unique,
                ) {
                    Ok((before, identity)) => {
                        Ok((before, "git_ref", Some(baseline_ref), None, identity))
                    }
                    Err(reason) => Err(reason),
                }
            } else {
                match cache.impact_baselines.lookup_latest(
                    &root_key,
                    language,
                    &after.symbol_id,
                    &after.canonical_key,
                    &after.source_fingerprint,
                    &after.native_stamp,
                    after.canonical_key_unique,
                ) {
                    Some((before, identity)) => {
                        Ok((before, "cached_snapshot", None, None, identity))
                    }
                    None => Err(
                        "no cached baseline for symbol; run mode=impact before editing or pass baselineRef/baselineFingerprint"
                            .to_string(),
                    ),
                }
            };
            match resolved {
                Ok((before, source, baseline_ref, baseline_fp, identity)) => build_comparison(
                    params,
                    &before,
                    after,
                    source,
                    baseline_ref,
                    baseline_fp,
                    identity,
                    &origin_root,
                    staged,
                ),
                Err(reason) => {
                    if explicit_ref.is_some()
                        && explicit_fp.is_none()
                        && reason != "invalid baselineRef"
                    {
                        // git ref 解析成功但目标符号缺失/歧义：来源仍是 git_ref，
                        // 只是该目标没有可比对基线（available=false）。
                        unavailable_with_source(&reason, explicit_ref, "git_ref")
                    } else {
                        unavailable(&reason, explicit_ref)
                    }
                }
            }
        }
    };
    if record_current {
        if let Some(after) = after {
            cache.impact_baselines.record(after);
        }
    }
    result
}

/// mode=impact 始终保存当前基线快照；当请求对比（mode=compare_impact 或显式
/// baselineRef/baselineFingerprint/compareToBaseline）时，在保存前生成差异。
pub(super) fn finish_impact(
    cache: &mut McpCache,
    root: &Path,
    language: &str,
    params: &Value,
    inner: &mut Value,
    force_compare: bool,
) {
    let compare_requested = force_compare || wants_compare(params);
    if compare_requested {
        let comparison = compute_comparison(cache, root, language, params, inner, true);
        attach(inner, comparison);
    } else if let Some(after) = {
        let (origin_root, _) = match cache.index_diff.as_ref() {
            Some(context) => (context.origin_root.clone(), true),
            None => (root.to_path_buf(), false),
        };
        let root_key = canonical_root_key(&origin_root, inner);
        extract_baseline(inner, &root_key, language)
    } {
        cache.impact_baselines.record(after);
    }
    if let Some(object) = inner.as_object_mut() {
        object.remove(COMPARISON_EVIDENCE_KEY);
    }
}

/// changed_symbols 的可选基线对比：对变更符号逐个构造 impact 并比较（有界前 3 个），
/// 并显式披露覆盖上限与截断，不暗示未比较符号无影响。
pub(super) fn attach_changed_symbols(
    cache: &mut McpCache,
    root: &Path,
    language: &str,
    params: &Value,
    data: &mut Value,
) {
    if !wants_compare(params) {
        return;
    }
    let all_ids: Vec<String> = data["changedSymbols"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect();
    let total = all_ids.len();
    let ids: Vec<String> = all_ids.into_iter().take(MAX_COMPARED_SYMBOLS).collect();
    let truncated = total > ids.len();
    data["baselineComparisonCoverage"] = json!({
        "limit": MAX_COMPARED_SYMBOLS,
        "total": total,
        "compared": ids.len(),
        "truncated": truncated,
        "basis": "at most three changed symbols are compared per request",
    });
    if truncated {
        data["baselineComparisonsTruncated"] = json!(true);
        data["baselineComparisonLimit"] = json!(MAX_COMPARED_SYMBOLS);
        data["baselineComparisonsTotal"] = json!(total);
        data["baselineComparisonsCovered"] = json!(ids.len());
    }
    if ids.is_empty() {
        attach(
            data,
            unavailable(
                "no changed symbols available for baseline comparison",
                params["baselineRef"].as_str(),
            ),
        );
        return;
    }
    let mut comparisons: Vec<Value> = Vec::new();
    for id in &ids {
        let mut impact_params = json!({
            "root": root.to_string_lossy(),
            "language": language,
            "symbol": id,
            "compact": true,
            CAPTURE_FLAG: true,
        });
        copy_scope(params, &mut impact_params);
        let inner = match super::handle_impact_preview(cache, &impact_params) {
            Ok(result) => super::unwrap_tool_result(&result),
            Err(_) => continue,
        };
        // 每页都重算同一组符号，读取比较不能给后续页制造基线。
        let comparison = compute_comparison(cache, root, language, params, &inner, false);
        comparisons.push(json!({"symbolId": id, "comparison": comparison}));
    }
    if let Some(rows) = data["changedSymbols"].as_array_mut() {
        for row in rows {
            let id = row["id"].as_str().unwrap_or("");
            if let Some(found) = comparisons
                .iter()
                .find(|item| item["symbolId"].as_str() == Some(id))
            {
                row["baselineComparison"] = found["comparison"].clone();
            }
        }
    }
    if comparisons.len() == 1 {
        if let Some(comparison) = comparisons[0]["comparison"].as_object() {
            let mut merged = Value::Object(comparison.clone());
            attach(data, merged.take());
        }
    } else {
        data["baselineComparisons"] = Value::Array(comparisons);
    }
}
