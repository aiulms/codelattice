//! 版本化调用证据模型（callEvidence.v1）。
//!
//! 统一 confirmed / candidate / unattributed / excluded / coverage gap 五类证据，
//! 供 impact、changed_symbols、symbol 与 workflow 门面共用。CALLS 只表示已证明的静态
//! 绑定；候选、未归属与排除必须独立计量，不能用 fanIn=0 推导真实零影响。
use super::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(super) const SCHEMA_VERSION: &str = "callEvidence.v1";
const REPRESENTATIVES: usize = 3;
const MAX_TEST_FILES: usize = 8;
const MAX_TEST_SITES: usize = 5;
const MAX_TEST_EVIDENCE_STORED: usize = 4096;
const DEFAULT_SITE_LIMIT: usize = 262144;
const MAX_TEST_COMMANDS_BYTES: u64 = 64 * 1024;

fn env_limit(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

// ────────────────────────────────────────────────────────────────
// Call-site index：按成员名反查 unresolvedCalls 位置，用于 excluded 证据与测试选择。
// 只保存 Arc 引用 + offset，不复制完整调用点；超预算明确 limited，不冒充完整。
// ────────────────────────────────────────────────────────────────

pub(super) struct SiteRef {
    caller: Arc<Value>,
    offset: usize,
}

impl SiteRef {
    pub(super) fn caller_id(&self) -> &str {
        self.caller["id"].as_str().unwrap_or("")
    }
    pub(super) fn offset(&self) -> usize {
        self.offset
    }
    pub(super) fn site(&self) -> &Value {
        &self.caller["properties"]["unresolvedCalls"][self.offset]
    }
    fn site_id(&self) -> String {
        format!("{}#{}", self.caller_id(), self.offset)
    }
}

pub(super) struct CallSiteIndex {
    by_member: HashMap<String, Vec<SiteRef>>,
    pub limited: bool,
    pub indexed_sites: usize,
    pub total_sites: usize,
}

fn site_member(site: &Value) -> Option<&str> {
    if let Some(member) = site["receiver"]["member"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        return Some(member);
    }
    let expr = site["expression"].as_str()?.trim();
    let head = expr.split('(').next().unwrap_or(expr).trim();
    let member = head.rsplit('.').next().unwrap_or(head).trim();
    (!member.is_empty()).then_some(member)
}

impl CallSiteIndex {
    pub(super) fn build(nodes: &HashMap<String, Arc<Value>>) -> Self {
        let limit = env_limit("CODELATTICE_CALL_SITE_LIMIT", DEFAULT_SITE_LIMIT);
        Self::build_with_limit(nodes, limit)
    }

    fn build_with_limit(nodes: &HashMap<String, Arc<Value>>, limit: usize) -> Self {
        let mut ordered: Vec<&Arc<Value>> = nodes.values().collect();
        ordered.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        let mut by_member: HashMap<String, Vec<SiteRef>> = HashMap::new();
        let mut indexed = 0usize;
        let mut total = 0usize;
        let mut limited = false;
        for caller in ordered {
            let Some(sites) = caller["properties"]["unresolvedCalls"].as_array() else {
                continue;
            };
            for (offset, site) in sites.iter().enumerate() {
                total += 1;
                if indexed >= limit {
                    limited = true;
                    continue;
                }
                if let Some(member) = site_member(site) {
                    // 先按借用 &str 查已有桶，命中不分配 String；仅新成员键才 to_string。
                    if let Some(list) = by_member.get_mut(member) {
                        list.push(SiteRef {
                            caller: caller.clone(),
                            offset,
                        });
                    } else {
                        by_member.insert(
                            member.to_string(),
                            vec![SiteRef {
                                caller: caller.clone(),
                                offset,
                            }],
                        );
                    }
                    indexed += 1;
                }
            }
        }
        for list in by_member.values_mut() {
            list.sort_by(|a, b| (a.caller_id(), a.offset()).cmp(&(b.caller_id(), b.offset())));
        }
        Self {
            by_member,
            limited,
            indexed_sites: indexed,
            total_sites: total,
        }
    }

    pub(super) fn sites_for_member(&self, member: &str) -> &[SiteRef] {
        self.by_member.get(member).map(Vec::as_slice).unwrap_or(&[])
    }
}

// ────────────────────────────────────────────────────────────────
// 平台 / 文件角色 / 计数容器
// ────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Plat {
    All,
    Known(BTreeSet<String>),
    Unknown(Option<String>),
}

impl Plat {
    pub(super) fn from_value(v: &Value) -> Self {
        match v["platformStatus"].as_str() {
            Some("unknown") => {
                let raw = v["condition"]
                    .as_str()
                    .or_else(|| v["conditionRaw"].as_str())
                    .map(str::to_string);
                return Self::Unknown(raw);
            }
            Some("known") => {
                if let Some(items) = v["platforms"].as_array() {
                    return Self::Known(
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect(),
                    );
                }
                return Self::Unknown(v["condition"].as_str().map(str::to_string));
            }
            Some("all") => return Self::All,
            _ => {}
        }
        if let Some(items) = v["platforms"].as_array() {
            return Self::Known(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            );
        }
        if let Some(raw) = v["condition"]
            .as_str()
            .or_else(|| v["conditionRaw"].as_str())
        {
            return Self::Unknown(Some(raw.to_string()));
        }
        Self::All
    }

    fn keys(&self) -> Vec<String> {
        match self {
            Self::All => vec!["*".to_string()],
            Self::Known(set) => {
                if set.is_empty() {
                    vec!["unknown".to_string()]
                } else {
                    set.iter().cloned().collect()
                }
            }
            Self::Unknown(_) => vec!["unknown".to_string()],
        }
    }

    fn json(&self) -> Value {
        match self {
            Self::All => json!({"status": "all"}),
            Self::Known(set) => json!({"status": "known", "platforms": set}),
            Self::Unknown(raw) => json!({"status": "unknown", "condition": raw}),
        }
    }

    fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown(_))
    }
}

pub(super) fn disjoint_known(site: &Plat, target: &Plat) -> Option<(Vec<String>, Vec<String>)> {
    match (site, target) {
        (Plat::Known(a), Plat::Known(b)) if a.is_disjoint(b) => {
            Some((a.iter().cloned().collect(), b.iter().cloned().collect()))
        }
        _ => None,
    }
}

// ── 平台视图：三值求值 + active/platformFilteredOut 分离 ──
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlatformTruth {
    True,
    False,
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PlatformFilter {
    pub(super) requested: Option<String>,
}

impl PlatformFilter {
    pub(super) fn from_params(params: &Value) -> Self {
        let requested = params["platform"]
            .as_str()
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "all")
            .map(str::to_string);
        Self { requested }
    }

    pub(super) fn is_specific(&self) -> bool {
        self.requested.is_some()
    }

    pub(super) fn label(&self) -> &str {
        self.requested.as_deref().unwrap_or("all")
    }

    /// 站点/目标/边在请求平台上的三值真值；all 视图不筛选，但保留 unknown 计数。
    pub(super) fn truth(&self, value: &Value) -> PlatformTruth {
        let fields = value
            .get("properties")
            .filter(|v| v.is_object())
            .unwrap_or(value);
        match &self.requested {
            Some(platform) => value_platform_truth(fields, platform),
            None => {
                if Plat::from_value(fields).is_unknown() {
                    PlatformTruth::Unknown
                } else {
                    PlatformTruth::True
                }
            }
        }
    }

    #[allow(dead_code)]
    pub(super) fn truth_for_raw(&self, raw: Option<&str>) -> PlatformTruth {
        match &self.requested {
            Some(platform) => match raw {
                Some(raw) => eval_platform_condition(raw, platform),
                None => PlatformTruth::True,
            },
            None => {
                if raw.is_some() {
                    // all 视图不强行枚举补集；无法用集合表达的保持 unknown。
                    match raw {
                        Some(r) => eval_platform_condition(r, "*"),
                        None => PlatformTruth::True,
                    }
                } else {
                    PlatformTruth::True
                }
            }
        }
    }
}

fn truth_and(a: PlatformTruth, b: PlatformTruth) -> PlatformTruth {
    match (a, b) {
        (PlatformTruth::False, _) | (_, PlatformTruth::False) => PlatformTruth::False,
        (PlatformTruth::True, PlatformTruth::True) => PlatformTruth::True,
        _ => PlatformTruth::Unknown,
    }
}

fn truth_or(a: PlatformTruth, b: PlatformTruth) -> PlatformTruth {
    match (a, b) {
        (PlatformTruth::True, _) | (_, PlatformTruth::True) => PlatformTruth::True,
        (PlatformTruth::False, PlatformTruth::False) => PlatformTruth::False,
        _ => PlatformTruth::Unknown,
    }
}

fn value_platform_truth(value: &Value, platform: &str) -> PlatformTruth {
    if let Some(raw) = value["conditionRaw"]
        .as_str()
        .or_else(|| value["condition"].as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let truth = eval_platform_condition(raw, platform);
        if truth != PlatformTruth::Unknown {
            return truth;
        }
        // raw 无法求值（非 os 条件/复杂表达式）时，除非显式 known 集合能证明？
        // 保持保守 Unknown，不用不完整的 platforms 字段猜测。
        return PlatformTruth::Unknown;
    }
    match value["platformStatus"].as_str() {
        Some("known") => {
            if let Some(items) = value["platforms"].as_array() {
                if items.iter().any(|v| v.as_str() == Some(platform)) {
                    PlatformTruth::True
                } else {
                    PlatformTruth::False
                }
            } else {
                PlatformTruth::Unknown
            }
        }
        Some("unknown") => PlatformTruth::Unknown,
        Some("all") => PlatformTruth::True,
        _ => {
            if let Some(items) = value["platforms"].as_array() {
                if items.iter().any(|v| v.as_str() == Some(platform)) {
                    PlatformTruth::True
                } else {
                    PlatformTruth::False
                }
            } else {
                PlatformTruth::True
            }
        }
    }
}

#[derive(Clone, Debug)]
enum PlatformExpr {
    OsEq(String),
    OsNe(String),
    Unknown,
    And(Box<PlatformExpr>, Box<PlatformExpr>),
    Or(Box<PlatformExpr>, Box<PlatformExpr>),
}

fn eval_platform_expr(expr: &PlatformExpr, platform: &str) -> PlatformTruth {
    match expr {
        PlatformExpr::OsEq(v) => {
            if v == platform {
                PlatformTruth::True
            } else {
                PlatformTruth::False
            }
        }
        PlatformExpr::OsNe(v) => {
            if v != platform {
                PlatformTruth::True
            } else {
                PlatformTruth::False
            }
        }
        PlatformExpr::Unknown => PlatformTruth::Unknown,
        PlatformExpr::And(a, b) => truth_and(
            eval_platform_expr(a, platform),
            eval_platform_expr(b, platform),
        ),
        PlatformExpr::Or(a, b) => truth_or(
            eval_platform_expr(a, platform),
            eval_platform_expr(b, platform),
        ),
    }
}

struct PlatformExprParser<'a> {
    src: &'a str,
    pos: usize,
}
impl<'a> PlatformExprParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }
    fn skip_ws(&mut self) {
        while let Some(ch) = self.rest().chars().next() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    fn eat(&mut self, token: &str) -> bool {
        self.skip_ws();
        if self.rest().starts_with(token) {
            self.pos += token.len();
            true
        } else {
            false
        }
    }
    fn peek(&mut self, token: &str) -> bool {
        self.skip_ws();
        self.rest().starts_with(token)
    }
    fn parse_expr(&mut self) -> Option<PlatformExpr> {
        let mut left = self.parse_term()?;
        while self.peek("||") {
            self.eat("||");
            let right = self.parse_term()?;
            left = PlatformExpr::Or(Box::new(left), Box::new(right));
        }
        Some(left)
    }
    fn parse_term(&mut self) -> Option<PlatformExpr> {
        let mut left = self.parse_factor()?;
        while self.peek("&&") {
            self.eat("&&");
            let right = self.parse_factor()?;
            left = PlatformExpr::And(Box::new(left), Box::new(right));
        }
        Some(left)
    }
    fn parse_factor(&mut self) -> Option<PlatformExpr> {
        self.skip_ws();
        if self.eat("(") {
            let inner = self.parse_expr()?;
            if !self.eat(")") {
                return None;
            }
            return Some(inner);
        }
        self.skip_ws();
        let ident = self.parse_ident()?;
        if ident == "os" {
            let is_ne = if self.eat("==") {
                false
            } else if self.eat("!=") {
                true
            } else {
                return None;
            };
            let value = self.parse_string()?;
            if value.is_empty()
                || !value
                    .chars()
                    .all(|c| c == '_' || c == '-' || c == '.' || c.is_alphanumeric())
            {
                return None;
            }
            return Some(if is_ne {
                PlatformExpr::OsNe(value)
            } else {
                PlatformExpr::OsEq(value)
            });
        }
        if self.eat("==") || self.eat("!=") {
            let _ = self.parse_string()?;
            return Some(PlatformExpr::Unknown);
        }
        None
    }
    fn parse_ident(&mut self) -> Option<String> {
        self.skip_ws();
        let rest = self.rest();
        let mut end = 0usize;
        for (i, ch) in rest.char_indices() {
            if ch == '_' || ch.is_alphanumeric() || ch == '.' {
                end = i + ch.len_utf8();
            } else {
                break;
            }
        }
        if end == 0 {
            return None;
        }
        let out = rest[..end].to_string();
        self.pos += end;
        Some(out)
    }
    fn parse_string(&mut self) -> Option<String> {
        self.skip_ws();
        if !self.rest().starts_with('"') {
            return None;
        }
        self.pos += 1;
        let start = self.pos;
        let mut end = None;
        for (offset, ch) in self.rest().char_indices() {
            if ch == '"' {
                end = Some(start + offset);
                break;
            }
            if ch == '\\' || ch == '\n' || ch == '\r' {
                return None;
            }
        }
        let end = end?;
        let value = self.src[start..end].to_string();
        self.pos = end + 1;
        Some(value)
    }
}

fn split_platform_tag_body(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_string = !in_string,
            b'\\' if in_string => return None,
            b']' if !in_string => return Some((&input[..i], &input[i + 1..])),
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_platform_condition_expr(src: &str) -> Option<PlatformExpr> {
    let mut p = PlatformExprParser::new(src);
    let expr = p.parse_expr()?;
    p.skip_ws();
    if p.pos != src.len() {
        return None;
    }
    Some(expr)
}

fn eval_platform_condition(raw: &str, platform: &str) -> PlatformTruth {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PlatformTruth::True;
    }
    let mut bodies = Vec::new();
    let mut rest = trimmed;
    let mut saw_tag = false;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(after) = rest.strip_prefix("@When[") {
            saw_tag = true;
            let Some((body, remainder)) = split_platform_tag_body(after) else {
                return PlatformTruth::Unknown;
            };
            bodies.push(body);
            rest = remainder;
        } else if !saw_tag && bodies.is_empty() {
            bodies.push(trimmed);
            break;
        } else {
            return PlatformTruth::Unknown;
        }
    }
    if bodies.is_empty() {
        return PlatformTruth::True;
    }
    let mut result = PlatformTruth::True;
    for body in bodies {
        let Some(expr) = parse_platform_condition_expr(body) else {
            return PlatformTruth::Unknown;
        };
        result = truth_and(result, eval_platform_expr(&expr, platform));
    }
    result
}

// named/default 参数匹配：只有站点参数形式和目标签名都固定时，才能用
// argumentCount == arity 做排除；未知参数形式或目标含 named/default 时必须保守保留。
pub(super) fn target_has_named_or_default(target: &Value) -> bool {
    let props = &target["properties"];
    if props["hasNamedParameters"] == true {
        return true;
    }
    props["signature"]
        .as_str()
        .is_some_and(|sig| sig.contains("!:") || sig.contains('='))
}

pub(super) fn argument_form_known(site: &Value) -> bool {
    site["argumentFormUnknown"] != true && site["argumentCount"].as_u64().is_some()
}

pub(super) fn argument_matching(site: &Value, target: &Value) -> Option<&'static str> {
    if site["argumentFormUnknown"] == true
        || target_has_named_or_default(target)
        || site["argumentCount"].as_u64().is_none()
        || target["properties"]["arity"].as_u64().is_none()
    {
        return Some("unknown_named_or_default");
    }
    None
}

/// 保守参数个数兼容：未知/named/default 时不得用 arity 简单相等丢弃。
pub(super) fn arity_compatible(site: &Value, target: &Value) -> bool {
    if argument_matching(site, target).is_some() {
        return true;
    }
    site["argumentCount"].as_u64() == target["properties"]["arity"].as_u64()
}

#[derive(Clone, Debug)]
pub(super) struct FileClass {
    pub role: String,
    #[allow(dead_code)]
    pub surface: Option<String>,
    #[allow(dead_code)]
    pub basis: String,
}

pub(super) fn classify_file(file: &str, generated: &generated::Index) -> FileClass {
    if let Some((role, surface, basis)) = generated.file_override(file) {
        return FileClass {
            role,
            surface,
            basis,
        };
    }
    let normalized = file.trim_start_matches("./").replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let segments: Vec<&str> = lower.split('/').collect();
    let name = segments.last().copied().unwrap_or("");
    let test_segments = [
        "test",
        "tests",
        "__tests__",
        "__test__",
        "spec",
        "specs",
        "e2e",
        "fixtures",
        "fixture",
        "unittest",
        "unittests",
    ];
    let is_test = segments
        .iter()
        .take(segments.len().saturating_sub(1))
        .any(|s| test_segments.contains(s))
        || name.starts_with("test_")
        || name.ends_with("_test.cj")
        || name.ends_with("test.cj")
        || name.ends_with("_tests.cj")
        || name.ends_with("_test.rs")
        || name.ends_with("_test.py")
        || name.ends_with("_test.go")
        || name.contains(".test.")
        || name.contains(".spec.");
    if is_test {
        return FileClass {
            role: "test".into(),
            surface: None,
            basis: "path_role:test".into(),
        };
    }
    let example_segments = [
        "example", "examples", "sample", "samples", "demo", "demos", "showcase",
    ];
    if segments
        .iter()
        .take(segments.len().saturating_sub(1))
        .any(|s| example_segments.contains(s))
    {
        return FileClass {
            role: "example".into(),
            surface: None,
            basis: "path_role:example".into(),
        };
    }
    let sdk_segments = ["sdk", "sdk-snapshot", "sdk_snapshots", "sdk-snapshots"];
    let snapshot_segments = ["snapshot", "snapshots"];
    if segments
        .iter()
        .take(segments.len().saturating_sub(1))
        .any(|s| sdk_segments.contains(s))
    {
        return FileClass {
            role: "sdkSnapshot".into(),
            surface: Some("independent".into()),
            basis: "path_role:sdk-snapshot".into(),
        };
    }
    if segments
        .iter()
        .take(segments.len().saturating_sub(1))
        .any(|s| snapshot_segments.contains(s))
    {
        return FileClass {
            role: "sdkSnapshot".into(),
            surface: Some("independent".into()),
            basis: "path_role:snapshot".into(),
        };
    }
    if segments
        .iter()
        .take(segments.len().saturating_sub(1))
        .any(|s| matches!(*s, "artifact" | "artifacts"))
    {
        return FileClass {
            role: "sdkSnapshot".into(),
            surface: Some("unknown".into()),
            basis: "path_role:artifacts;manifest_required_for_surface".into(),
        };
    }
    FileClass {
        role: "production".into(),
        surface: None,
        basis: "path_role:default".into(),
    }
}

#[derive(Clone, Default)]
struct Classes {
    total: u64,
    production: u64,
    test: u64,
    example: u64,
    sdk_snapshot: u64,
    by_platform: BTreeMap<String, u64>,
}

impl Classes {
    fn add(&mut self, class: &FileClass, plat: &Plat) {
        self.total += 1;
        match class.role.as_str() {
            "test" => self.test += 1,
            "example" => self.example += 1,
            "sdkSnapshot" => self.sdk_snapshot += 1,
            _ => self.production += 1,
        }
        for key in plat.keys() {
            *self.by_platform.entry(key).or_default() += 1;
        }
    }

    fn add_entries(&mut self, other: &Classes) {
        self.total += other.total;
        self.production += other.production;
        self.test += other.test;
        self.example += other.example;
        self.sdk_snapshot += other.sdk_snapshot;
        for (k, v) in &other.by_platform {
            *self.by_platform.entry(k.clone()).or_default() += *v;
        }
    }

    #[allow(dead_code)]
    fn json(&self) -> Value {
        json!({
            "total": self.total,
            "production": self.production,
            "test": self.test,
            "example": self.example,
            "sdkSnapshot": self.sdk_snapshot,
            "byPlatform": self.by_platform,
        })
    }
}

#[derive(Clone, Default)]
struct FilteredOut {
    confirmed: Classes,
    candidate: Classes,
    unattributed: Classes,
    excluded: Classes,
    sites: Vec<Value>,
}

impl FilteredOut {
    fn add(
        &mut self,
        bucket: &str,
        class: &FileClass,
        plat: &Plat,
        file: &str,
        line: u64,
        column: u64,
        condition: Option<&str>,
    ) {
        let target = match bucket {
            "confirmed" => &mut self.confirmed,
            "candidate" => &mut self.candidate,
            "unattributed" => &mut self.unattributed,
            _ => &mut self.excluded,
        };
        target.add(class, plat);
        if self.sites.len() < 8 {
            self.sites.push(json!({
                "bucket": bucket,
                "file": file,
                "line": line,
                "column": column,
                "platform": plat.json(),
                "condition": condition,
            }));
        }
    }
    #[allow(dead_code)]
    fn is_empty(&self) -> bool {
        self.confirmed.total == 0
            && self.candidate.total == 0
            && self.unattributed.total == 0
            && self.excluded.total == 0
    }
    fn json(&self, platform: &str) -> Value {
        let mut combined = Classes::default();
        for c in [
            &self.confirmed,
            &self.candidate,
            &self.unattributed,
            &self.excluded,
        ] {
            combined.add_entries(c);
        }
        json!({
            "platform": platform,
            "basis": "platform_condition_excludes_requested_platform",
            "total": combined.total,
            "counts": {
                "confirmed": self.confirmed.total,
                "candidate": self.candidate.total,
                "unattributed": self.unattributed.total,
                "excluded": self.excluded.total,
            },
            "groups": {
                "production": combined.production,
                "test": combined.test,
                "example": combined.example,
                "sdkSnapshot": combined.sdk_snapshot,
                "byPlatform": combined.by_platform,
            },
            "sites": self.sites,
        })
    }
}

struct TopK {
    limit: usize,
    items: Vec<(String, Value)>,
}

impl TopK {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            items: Vec::new(),
        }
    }
    // 先判断是否落在 Top-K 内，避免为海量扇入/候选构造随后被丢弃的大 JSON。
    fn would_accept(&self, key: &str) -> bool {
        if self.limit == 0 {
            return false;
        }
        if self.items.len() < self.limit {
            return true;
        }
        self.items
            .last()
            .is_some_and(|(last, _)| key < last.as_str())
    }
    fn add(&mut self, key: String, value: Value) {
        if self.limit == 0 {
            return;
        }
        let pos = self.items.partition_point(|(k, _)| k < &key);
        if self.items.len() < self.limit {
            self.items.insert(pos, (key, value));
        } else if pos < self.limit {
            self.items.insert(pos, (key, value));
            self.items.pop();
        }
    }
    fn into_values(self) -> Vec<Value> {
        self.items.into_iter().map(|(_, v)| v).collect()
    }
}

fn entry_key(file: &str, line: u64, column: u64, id: &str) -> String {
    format!("{file}\u{0}{line:010}\u{0}{column:010}\u{0}{id}")
}

fn site_truncated(site: &Value) -> (bool, bool) {
    let index_limited = site["candidateIndexIncomplete"] == true || site["indexLimited"] == true;
    let truncated = index_limited || site["candidatesTruncated"] == true;
    (truncated, index_limited)
}

fn declaration_ref(node: &Value) -> Value {
    json!({
        "symbolId": node["id"],
        "file": node_source_path(node),
        "line": node_line_start(node),
    })
}

// ────────────────────────────────────────────────────────────────
// 快照与契约
// ────────────────────────────────────────────────────────────────

pub(super) fn snapshot_fingerprint(raw: &Value, meta: &Value) -> Option<String> {
    meta["sourceFingerprint"]
        .as_str()
        .or_else(|| meta["schedule"]["fingerprint"]["fingerprint"].as_str())
        .or_else(|| raw["analysisTrace"]["sourceFingerprint"].as_str())
        .or_else(|| raw["sourceFingerprint"].as_str())
        .or_else(|| raw["analysis"]["sourceFingerprint"].as_str())
        .map(str::to_string)
}

pub(super) fn analysis_report(raw: &Value) -> &Value {
    raw.get("analysis").unwrap_or(&raw["graph"]["analysis"])
}

pub(super) fn target_platform(node: &Value) -> Plat {
    Plat::from_value(&node["properties"])
}

pub(super) fn target_declaration(node: &Value) -> Value {
    let props = &node["properties"];
    json!({
        "symbolId": node["id"],
        "name": node_display_name(node),
        "kind": node_symbol_kind(node),
        "file": node_source_path(node),
        "line": node_line_start(node),
        "lineEnd": props["lineEnd"],
        "signature": props["signature"],
        "visibility": props["visibility"],
        "owner": props["ownerName"],
        "condition": props["condition"],
        "platform": target_platform(node).json(),
        "abiMarker": props["abiMarker"],
        "declarationOnly": props["declarationOnly"],
        "package": props["package"],
    })
}

pub(super) fn target_contract(gv: &GraphView, node: &Value) -> Value {
    let props = &node["properties"];
    let visibility = props["visibility"].as_str().unwrap_or("unknown");
    let public = daily::exported(gv, node) && visibility != "private";
    let foreign = matches!(props["abiMarker"].as_str(), Some("foreign" | "@C"));
    let platform = target_platform(node);
    json!({
        "public": public,
        "exported": public,
        "foreign": foreign,
        "visibility": visibility,
        "platform": match platform {
            Plat::All => "unconditional",
            Plat::Known(_) => "conditional",
            Plat::Unknown(_) => "unknown",
        },
        "platforms": match &platform {
            Plat::Known(set) => json!(set),
            _ => Value::Null,
        },
    })
}

pub(super) fn snapshot_info(gv: &GraphView, raw: &Value, meta: &Value, params: &Value) -> Value {
    let report = analysis_report(raw);
    let freshness = meta["freshness"].as_str().unwrap_or("unknown");
    let complete = report["complete"] == true;
    let failed = report["failedFiles"].as_array().map_or(0, Vec::len);
    json!({
        "root": gv.root,
        "language": gv.language,
        "sourceFingerprint": snapshot_fingerprint(raw, meta),
        "freshness": freshness,
        "complete": complete,
        "staleReason": meta["staleReason"],
        "failedFileCount": failed,
        "platform": params["platform"].as_str().unwrap_or("all"),
    })
}

fn coverage_from(raw: &Value, meta: &Value, index_limited: bool) -> &'static str {
    let report = analysis_report(raw);
    let freshness = meta["freshness"].as_str().unwrap_or("unknown");
    // freshness=fresh_snapshot 表示全量重建后的新快照；staleReason 可能仅记录
    // 本次重建原因，不应把完整新快照误判为 stale。
    if freshness != "fresh_snapshot" {
        return "stale";
    }
    if report["complete"] != true
        || report["failedFiles"]
            .as_array()
            .is_some_and(|f| !f.is_empty())
        || index_limited
    {
        return "partial";
    }
    "complete"
}

// ────────────────────────────────────────────────────────────────
// 测试选择
// ────────────────────────────────────────────────────────────────

struct TestFileBuilder {
    bases: BTreeSet<String>,
    evidence: BTreeMap<String, Value>,
    total: u64,
    evidence_store_truncated: bool,
}

impl Default for TestFileBuilder {
    fn default() -> Self {
        Self {
            bases: BTreeSet::new(),
            evidence: BTreeMap::new(),
            total: 0,
            evidence_store_truncated: false,
        }
    }
}

impl TestFileBuilder {
    fn add(&mut self, basis: &str, evidence: Value, key: String) {
        self.bases.insert(basis.to_string());
        self.total += 1;
        if self.evidence.len() < MAX_TEST_EVIDENCE_STORED {
            self.evidence.entry(key).or_insert(evidence);
        } else {
            self.evidence_store_truncated = true;
        }
    }
}

fn load_test_commands(root: &str) -> Value {
    if root.is_empty() {
        return json!({"commands": [], "basis": "root_unavailable"});
    }
    let path = Path::new(root).join("codelattice.test.json");
    let Ok(meta) = path.symlink_metadata() else {
        return json!({
            "commands": [],
            "basis": "no_explicit_test_configuration",
            "note": "Only manifest/explicit configuration may provide test commands; directory names are never converted into commands."
        });
    };
    if !meta.is_file() || meta.len() > MAX_TEST_COMMANDS_BYTES {
        return json!({
            "commands": [],
            "basis": "test_config_rejected",
            "note": "codelattice.test.json must be a regular file up to 64 KiB",
        });
    }
    let parsed: Value = match std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
    {
        Some(v) => v,
        None => {
            return json!({
                "commands": [],
                "basis": "test_config_invalid",
                "note": "codelattice.test.json is not valid JSON",
            })
        }
    };
    let mut commands = Vec::new();
    if let Some(items) = parsed["testCommands"].as_array() {
        for item in items.iter().take(16) {
            match item {
                Value::String(cmd) if !cmd.trim().is_empty() => {
                    commands.push(json!({"command": cmd}))
                }
                Value::Object(map) => {
                    if let Some(cmd) = map.get("command").and_then(Value::as_str) {
                        if !cmd.trim().is_empty() {
                            let mut obj = json!({"command": cmd});
                            if let Some(cwd) = map.get("cwd").and_then(Value::as_str) {
                                obj["cwd"] = json!(cwd);
                            }
                            if let Some(name) = map.get("name").and_then(Value::as_str) {
                                obj["name"] = json!(name);
                            }
                            commands.push(obj);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    json!({
        "commands": commands,
        "basis": "explicit_config:codelattice.test.json",
        "executed": false,
    })
}

// ────────────────────────────────────────────────────────────────
// 分析核心
// ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
pub(super) struct TestSelectionConfig {
    pub transitive_depth: usize,
    pub transitive_max_nodes: usize,
    pub heuristic_max_edges: usize,
}

impl TestSelectionConfig {
    fn from_env() -> Self {
        let env_pos = |name: &str, default: usize| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|v| *v > 0)
                .unwrap_or(default)
        };
        Self {
            transitive_depth: env_pos("CODELATTICE_TEST_TRANSITIVE_DEPTH", 2).min(5),
            transitive_max_nodes: env_pos("CODELATTICE_TEST_TRANSITIVE_MAX_NODES", 1000),
            heuristic_max_edges: env_pos("CODELATTICE_TEST_HEURISTIC_MAX_EDGES", 1000),
        }
    }
}

struct AnalyzeOpts<'a> {
    gv: &'a GraphView,
    node: &'a Value,
    raw: &'a Value,
    #[allow(dead_code)]
    meta: &'a Value,
    details: bool,
    page: usize,
    page_size: usize,
    collect_legacy_page: bool,
    include_tests: bool,
    test_config_override: Option<TestSelectionConfig>,
    platform_filter: PlatformFilter,
}

struct Analysis {
    confirmed: Classes,
    candidate: Classes,
    unattributed: Classes,
    excluded: Classes,
    confirmed_top: Vec<Value>,
    candidate_top: Vec<Value>,
    unattributed_top: Vec<Value>,
    excluded_top: Vec<Value>,
    confirmed_total: u64,
    candidate_total: u64,
    unattributed_total: Option<u64>,
    excluded_total: Option<u64>,
    fan_in_edges: u64,
    confirmed_sources: usize,
    low_confidence_incoming: u64,
    fresh_delta_in: bool,
    outgoing_unresolved: usize,
    outgoing_resolved: usize,
    candidate_index_incomplete: bool,
    unbound_limited: bool,
    site_index_limited: bool,
    platform_unknown_sites: u64,
    platform_residual_sites: u64,
    dynamic_risk: Option<&'static str>,
    transitive_truncated: bool,
    heuristic_truncated: bool,
    test_config: TestSelectionConfig,
    tests: BTreeMap<String, TestFileBuilder>,
    filtered_out: FilteredOut,
    target_not_applicable: bool,
    syntax_only_sites: Vec<Value>,
    legacy_page_sites: Vec<Value>,
    #[allow(dead_code)]
    pending_total_for_page: u64,
}

fn candidate_contains(site: &Value, target_id: &str) -> bool {
    site["candidateIds"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|v| v.as_str() == Some(target_id)))
}

fn listed_offset(offsets: Option<&Value>, index: usize) -> bool {
    offsets.and_then(Value::as_array).is_some_and(|items| {
        items
            .binary_search_by_key(&(index as u64), |v| v.as_u64().unwrap_or(u64::MAX))
            .is_ok()
    })
}

fn test_add_site(
    tests: &mut BTreeMap<String, TestFileBuilder>,
    class: &FileClass,
    basis: &str,
    file: &str,
    line: u64,
    column: u64,
    value: Value,
) {
    if class.role != "test" {
        return;
    }
    let key = entry_key(file, line, column, &value["siteId"].as_str().unwrap_or(""));
    tests
        .entry(file.to_string())
        .or_default()
        .add(basis, value, key);
}

fn dynamic_dispatch_risk(gv: &GraphView, node: &Value) -> Option<&'static str> {
    if node_symbol_kind(node) != "method" {
        return None;
    }
    let props = &node["properties"];
    if let Some(mods) = props["declaredModifiers"].as_array() {
        if mods
            .iter()
            .filter_map(Value::as_str)
            .any(|m| matches!(m, "open" | "override" | "abstract" | "redef"))
        {
            return Some("target_method_open_override_or_abstract");
        }
    }
    let owner = props["ownerName"].as_str()?;
    let owners = gv.symbols_by_name.get(&owner.to_lowercase())?;
    let owner_node = owners.iter().find(|n| {
        matches!(
            node_symbol_kind(n).as_str(),
            "class" | "struct" | "interface" | "enum"
        ) && node_display_name(n) == owner
    })?;
    if node_symbol_kind(owner_node) == "interface" {
        return Some("owner_is_interface");
    }
    let op = &owner_node["properties"];
    if op["declaredBases"]
        .as_array()
        .is_some_and(|b| !b.is_empty())
    {
        return Some("owner_has_declared_bases");
    }
    if op["declaredModifiers"].as_array().is_some_and(|mods| {
        mods.iter()
            .filter_map(Value::as_str)
            .any(|m| matches!(m, "open" | "abstract" | "sealed" | "redef"))
    }) {
        return Some("owner_type_open_or_abstract");
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn excluded_evidence_for_site(
    target: &Value,
    caller: &Value,
    site: &Value,
    site_plat: &Plat,
    target_plat: &Plat,
) -> Option<(&'static str, Value)> {
    let target_kind = node_symbol_kind(target);
    let target_props = &target["properties"];
    let target_id = target["id"].as_str().unwrap_or("");
    let target_owner = target_props["ownerName"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            (target_kind == "method")
                .then(|| {
                    node_display_name(target)
                        .rsplit_once('.')
                        .map(|(o, _)| o.to_string())
                })
                .flatten()
        });
    let target_arity = target_props["arity"].as_u64();
    let target_fixed =
        target_props["signature"].is_string() && !target_has_named_or_default(target);
    let target_vis = target_props["visibility"].as_str().unwrap_or("unknown");
    let caller_props = &caller["properties"];
    let caller_owner = caller_props["ownerName"].as_str();
    let caller_file = node_source_path(caller);
    let target_file = node_source_path(target);

    if let Some((sp, tp)) = disjoint_known(site_plat, target_plat) {
        return Some((
            "platform_condition_disjoint",
            json!({
                "sitePlatforms": sp,
                "targetPlatforms": tp,
                "condition": site["conditionRaw"].as_str().or_else(|| site["condition"].as_str()),
                "siteId": target_id,
            }),
        ));
    }

    let receiver = &site["receiver"];
    let explicit = receiver.is_object() && receiver["kind"] != "this";
    let this_receiver = receiver.is_object() && receiver["kind"] == "this";
    if target_kind == "method" {
        if let Some(owner) = target_owner.as_deref() {
            if this_receiver {
                if let Some(caller_owner) = caller_owner {
                    if caller_owner != owner {
                        return Some((
                            "receiver_owner_mismatch",
                            json!({
                                "receiverKind": "this",
                                "callerOwner": caller_owner,
                                "targetOwner": owner,
                                "targetSymbolId": target_id,
                            }),
                        ));
                    }
                }
            }
            if explicit {
                let resolved = receiver["resolvedOwner"].as_str();
                if let Some(resolved) = resolved {
                    if resolved != owner {
                        return Some((
                            "receiver_owner_mismatch",
                            json!({
                                "receiverKind": receiver["kind"],
                                "receiverType": receiver["type"],
                                "receiverOwner": resolved,
                                "targetOwner": owner,
                                "receiverTypeFile": receiver["resolvedTypeFile"],
                                "receiverTypeLine": receiver["resolvedTypeLine"],
                                "receiverBindingFile": receiver["bindingFile"],
                                "receiverBindingLine": receiver["bindingLine"],
                                "targetSymbolId": target_id,
                            }),
                        ));
                    }
                } else {
                    // 无解析 owner 时不能仅凭同名排除。
                    return None;
                }
            } else if !this_receiver {
                // 无 receiver 的裸调用只能隐式指向调用者自身 owner 的方法。
                let owner_matches = caller_owner == Some(owner);
                if !owner_matches && (caller_owner.is_some() || receiver.is_object()) {
                    if receiver.is_object() || !owner_matches {
                        return Some((
                            "receiver_required_or_owner_mismatch",
                            json!({
                                "callerOwner": caller_owner,
                                "targetOwner": owner,
                                "receiverPresent": receiver.is_object(),
                                "targetSymbolId": target_id,
                            }),
                        ));
                    }
                }
            }
        }
    } else if target_kind == "function" && explicit {
        return Some((
            "receiver_dispatch_mismatch",
            json!({
                "receiverKind": receiver["kind"],
                "receiverType": receiver["type"],
                "targetKind": "function",
                "targetSymbolId": target_id,
            }),
        ));
    }

    if let (Some(arg_count), Some(t_arity)) = (site["argumentCount"].as_u64(), target_arity) {
        if argument_form_known(site) && target_fixed && arg_count != t_arity {
            return Some((
                "signature_arity_mismatch",
                json!({
                    "argumentCount": arg_count,
                    "targetArity": t_arity,
                    "argumentFormFixed": true,
                    "targetSignaturePresent": true,
                    "targetSymbolId": target_id,
                }),
            ));
        }
    }

    if target_kind == "method" && target_vis == "private" {
        let same_owner =
            target_owner.as_deref().is_some() && target_owner.as_deref() == caller_owner;
        let same_file = !target_file.is_empty() && target_file == caller_file;
        if explicit || this_receiver {
            if !(same_owner && same_file) {
                return Some((
                    "visibility_private_mismatch",
                    json!({
                        "targetVisibility": "private",
                        "callerOwner": caller_owner,
                        "targetOwner": target_owner,
                        "callerFile": caller_file,
                        "targetFile": target_file,
                        "targetSymbolId": target_id,
                    }),
                ));
            }
        }
    }
    None
}

// 非 CALLS 依赖边的路径/命名启发式扫描：预算耗尽必须显式 heuristic_truncated，
// 不能静默丢弃第 budget 条之后的测试依赖。
#[cfg(test)]
thread_local! {
    // 单测探针：纯 counts 路径（include_tests=false）不得触发任何测试选择扫描。
    static TEST_SELECTION_SELECTION_PROBE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn probe_test_selection_call() {
    TEST_SELECTION_SELECTION_PROBE.with(|c| c.set(c.get() + 1));
}

#[cfg(not(test))]
#[inline]
fn probe_test_selection_call() {}

fn collect_heuristic_tests(
    gv: &GraphView,
    target_id: &str,
    generated: &generated::Index,
    budget: usize,
    tests: &mut BTreeMap<String, TestFileBuilder>,
    platform_filter: &PlatformFilter,
) -> bool {
    probe_test_selection_call();
    let mut seen = 0usize;
    let mut truncated = false;
    for edge in gv.incoming.get(target_id).map(Vec::as_slice).unwrap_or(&[]) {
        if edge["type"].as_str() == Some("CALLS") {
            continue;
        }
        let Some(source_id) = edge["source"].as_str() else {
            continue;
        };
        let Some(source) = gv.nodes_by_id.get(source_id) else {
            continue;
        };
        if platform_filter.is_specific() && platform_filter.truth(source) == PlatformTruth::False {
            continue;
        }
        if seen >= budget {
            truncated = true;
            break;
        }
        seen += 1;
        let file = node_source_path(source);
        let class = classify_file(&file, generated);
        if class.role != "test" {
            continue;
        }
        let line = edge["properties"]["line"]
            .as_u64()
            .or_else(|| edge["properties"]["callLine"].as_u64())
            .or_else(|| edge["properties"]["lineStart"].as_u64())
            .unwrap_or_else(|| node_line_start(source));
        let value = json!({
            "kind": "dependency-edge",
            "basis": "path-or-manifest-heuristic",
            "edgeType": edge["type"],
            "file": file,
            "line": line,
            "column": 0,
            "sourceId": source_id,
        });
        let key = entry_key(&file, line, 0, source_id);
        tests
            .entry(file.clone())
            .or_default()
            .add("path-or-manifest-heuristic", value, key);
    }
    truncated
}

// 传递依赖测试：沿已确认 CALLS 反向有界 BFS，保存从当前节点到目标的完整路径，
// 使 depth>2 的证据 path 与 hops 始终一致；节点预算耗尽时显式返回 truncated。
fn collect_transitive_tests(
    gv: &GraphView,
    target_id: &str,
    generated: &generated::Index,
    depth: usize,
    max_nodes: usize,
    tests: &mut BTreeMap<String, TestFileBuilder>,
    platform_filter: &PlatformFilter,
) -> bool {
    probe_test_selection_call();
    if depth < 2 {
        return false;
    }
    let mut visited: BTreeSet<String> = BTreeSet::new();
    visited.insert(target_id.to_string());
    let mut queue: std::collections::VecDeque<(String, Vec<String>, usize)> =
        std::collections::VecDeque::new();
    for edge in gv.incoming.get(target_id).map(Vec::as_slice).unwrap_or(&[]) {
        if edge["type"].as_str() != Some("CALLS") {
            continue;
        }
        let Some(src) = edge["source"].as_str() else {
            continue;
        };
        if !gv.nodes_by_id.contains_key(src) || !visited.insert(src.to_string()) {
            continue;
        }
        if platform_filter.is_specific() {
            let src_node = &gv.nodes_by_id[src];
            if platform_filter.truth(src_node) == PlatformTruth::False {
                continue;
            }
        }
        if visited.len() > max_nodes {
            return true;
        }
        queue.push_back((
            src.to_string(),
            vec![src.to_string(), target_id.to_string()],
            1,
        ));
    }
    while let Some((nid, path, hops)) = queue.pop_front() {
        if hops >= depth {
            continue;
        }
        if platform_filter.is_specific() {
            if let Some(node) = gv.nodes_by_id.get(&nid) {
                if platform_filter.truth(node) == PlatformTruth::False {
                    continue;
                }
            }
        }
        for edge in gv.incoming.get(&nid).map(Vec::as_slice).unwrap_or(&[]) {
            if edge["type"].as_str() != Some("CALLS") {
                continue;
            }
            let Some(src_id) = edge["source"].as_str() else {
                continue;
            };
            let Some(src_node) = gv.nodes_by_id.get(src_id) else {
                continue;
            };
            if platform_filter.is_specific()
                && platform_filter.truth(src_node) == PlatformTruth::False
            {
                continue;
            }
            if !visited.insert(src_id.to_string()) {
                continue;
            }
            if visited.len() > max_nodes {
                return true;
            }
            let mut full_path = Vec::with_capacity(path.len() + 1);
            full_path.push(src_id.to_string());
            full_path.extend(path.iter().cloned());
            let new_hops = full_path.len() - 1;
            let file = node_source_path(src_node);
            let class = classify_file(&file, generated);
            if class.role == "test" {
                let line = edge["properties"]["line"]
                    .as_u64()
                    .or_else(|| edge["properties"]["callLine"].as_u64())
                    .or_else(|| edge["properties"]["lineStart"].as_u64())
                    .unwrap_or_else(|| node_line_start(src_node));
                let column = edge["properties"]["column"].as_u64().unwrap_or(0);
                let site_id = format!("path:{}", full_path.join("->"));
                let value = json!({
                    "kind": "call-path",
                    "basis": "transitive-dependent",
                    "relation": "transitive",
                    "hops": new_hops,
                    "path": full_path,
                    "siteId": site_id,
                    "file": file,
                    "line": line,
                    "column": column,
                    "sourceId": src_id,
                    "intermediateId": path.first().map(String::as_str),
                    "targetId": target_id,
                });
                let key = entry_key(&file, line, column, &format!("trans:{src_id}:{nid}"));
                tests
                    .entry(file.clone())
                    .or_default()
                    .add("transitive-dependent", value, key);
            }
            if new_hops < depth {
                if queue.len() + visited.len() > max_nodes {
                    return true;
                }
                queue.push_back((src_id.to_string(), full_path, new_hops));
            }
        }
    }
    false
}

fn raw_syntax_only_sites(raw: &Value) -> &[Value] {
    raw.get("graph")
        .and_then(|g| g.get("syntaxOnlyCallSites"))
        .or_else(|| raw.get("syntaxOnlyCallSites"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn analyze(opts: AnalyzeOpts<'_>) -> Analysis {
    let gv = opts.gv;
    let node = opts.node;
    let target_id = node["id"].as_str().unwrap_or("");
    let target_name = node_display_name(node);
    let target_member = target_name.rsplit('.').next().unwrap_or("").to_string();
    let target_plat = target_platform(node);
    let decl = declaration_ref(node);
    let report = analysis_report(opts.raw);
    let generated = &gv.generated;
    let platform_filter = &opts.platform_filter;
    let target_not_applicable =
        platform_filter.is_specific() && platform_filter.truth(node) == PlatformTruth::False;
    let mut filtered_out = FilteredOut::default();

    let mut confirmed = Classes::default();
    let mut candidate = Classes::default();
    let mut unattributed = Classes::default();
    let mut excluded = Classes::default();
    let mut confirmed_top = TopK::new(REPRESENTATIVES);
    let mut candidate_top = TopK::new(REPRESENTATIVES);
    let mut unattributed_top = TopK::new(REPRESENTATIVES);
    let mut excluded_top = TopK::new(REPRESENTATIVES);
    let mut tests: BTreeMap<String, TestFileBuilder> = BTreeMap::new();
    let mut confirmed_sources = BTreeSet::new();
    let mut platform_unknown_sites = 0u64;
    let mut platform_residual_sites = 0u64;
    let mut candidate_index_incomplete = report["reasons"].as_array().is_some_and(|rs| {
        rs.iter().any(|r| {
            r.as_str()
                .is_some_and(|s| s.starts_with("candidate-index:"))
        })
    });
    let mut unbound_limited = false;
    let site_index_limited = gv.call_sites.limited;
    let mut legacy_page_sites = Vec::new();
    let mut pending_total_for_page = 0u64;

    // ── confirmed ──
    // 直接借用 GraphView 的 Arc 边，不在热查询中复制全部入边 JSON。
    let incoming: Vec<&Value> = gv
        .incoming
        .get(target_id)
        .into_iter()
        .flatten()
        .filter(|e| e["type"].as_str() == Some("CALLS"))
        .map(|e| e.as_ref())
        .collect();
    let mut fan_in_edges = 0u64;
    let mut low_confidence_incoming = 0u64;
    let mut fresh_delta_in = false;
    for edge in &incoming {
        if target_not_applicable {
            break;
        }
        let props = &edge["properties"];
        let source_id = edge["source"].as_str().unwrap_or("").to_string();
        let caller = gv.nodes_by_id.get(&source_id);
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
        let plat = Plat::from_value(props);
        let class = classify_file(&file, generated);
        let truth = platform_filter.truth(props);
        if platform_filter.is_specific() && truth == PlatformTruth::False {
            filtered_out.add(
                "confirmed",
                &class,
                &plat,
                &file,
                line,
                column,
                props["condition"]
                    .as_str()
                    .or_else(|| props["conditionRaw"].as_str()),
            );
            continue;
        }
        fan_in_edges += 1;
        if props["confidence"].as_f64().is_some_and(|v| v < 0.7) {
            low_confidence_incoming += 1;
        }
        if props["evidenceSource"] == "fresh_delta" || props["source"] == "fresh_delta" {
            fresh_delta_in = true;
        }
        confirmed_sources.insert(source_id.clone());
        if truth == PlatformTruth::Unknown {
            platform_unknown_sites += 1;
        }
        confirmed.add(&class, &plat);
        let site_id = format!("edge:{}:{}:{}", source_id, target_id, line);
        let key = entry_key(&file, line, column, &site_id);
        if confirmed_top.would_accept(&key) {
            let entry = json!({
                "siteId": site_id,
                "callerId": source_id,
                "callerName": caller.map(|c| node_display_name(c)).unwrap_or_else(|| source_id.clone()),
                "file": file,
                "line": line,
                "column": column,
                "platform": plat.json(),
                "basis": props["reason"].as_str().unwrap_or("CALLS"),
                "confidence": props["confidence"],
                "confidenceBasis": props["confidenceBasis"].as_str().unwrap_or("rule_grade_not_probability"),
                "dispatch": props["dispatch"],
                "bindingBasis": props["bindingBasis"],
                "declaration": decl,
                "truncated": false,
                "indexLimited": false,
            });
            confirmed_top.add(key, entry);
        }
        if opts.include_tests && class.role == "test" {
            test_add_site(
                &mut tests,
                &class,
                "direct-confirmed",
                &file,
                line,
                column,
                json!({
                    "kind": "call-site",
                    "basis": "direct-confirmed",
                    "siteId": site_id,
                    "file": file,
                    "line": line,
                    "column": column,
                    "callerId": source_id,
                }),
            );
        }
    }

    let target_offsets_map = &node["properties"]["additionalCallerOffsets"];
    let mut excluded_seen: BTreeSet<(String, usize)> = BTreeSet::new();

    // ── candidate sites（来自反向候选索引 + 额外 offset） ──
    let possible_callers: Vec<&Value> = node["properties"]["possibleCallerIds"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    for caller_id_val in possible_callers {
        if target_not_applicable {
            break;
        }
        let Some(caller_id) = caller_id_val.as_str() else {
            continue;
        };
        let Some(caller) = gv.nodes_by_id.get(caller_id) else {
            continue;
        };
        let offsets = target_offsets_map.get(caller_id);
        let Some(sites) = caller["properties"]["unresolvedCalls"].as_array() else {
            continue;
        };
        for (index, site) in sites.iter().enumerate() {
            let matched = listed_offset(offsets, index) || candidate_contains(site, target_id);
            if !matched {
                continue;
            }
            let (truncated, index_limited) = site_truncated(site);
            candidate_index_incomplete |= index_limited;
            let site_plat = Plat::from_value(site);
            // 平台分区残留（confirmed 之外的分区）按实际残留平台归组，不把
            // Linux 已确认的平台混进候选全局计数。
            let entry_plat = if let Some(parts) = site["platformPartitions"].as_array() {
                let mut residual = BTreeSet::new();
                for part in parts {
                    if matches!(part["status"].as_str(), Some("candidate" | "unresolved")) {
                        for key in part["platforms"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                        {
                            residual.insert(key.to_string());
                        }
                    }
                }
                if residual.is_empty() {
                    site_plat.clone()
                } else {
                    Plat::Known(residual)
                }
            } else {
                site_plat.clone()
            };
            let file = node_source_path(caller);
            let line = site["line"].as_u64().unwrap_or(0);
            let column = site["column"].as_u64().unwrap_or(0);
            let class = classify_file(&file, generated);
            let truth = platform_filter.truth(site);
            if platform_filter.is_specific() && truth == PlatformTruth::False {
                filtered_out.add(
                    "candidate",
                    &class,
                    &site_plat,
                    &file,
                    line,
                    column,
                    site["conditionRaw"]
                        .as_str()
                        .or_else(|| site["condition"].as_str())
                        .or_else(|| caller["properties"]["condition"].as_str()),
                );
                continue;
            }
            // 平台已知且与目标平台集合不相交：归入 excluded（带平台证据），不冒充候选。
            if let Some((sp, tp)) = disjoint_known(&site_plat, &target_plat) {
                let site_id = format!("{caller_id}#{index}");
                excluded_seen.insert((caller_id.to_string(), index));
                excluded.add(&class, &site_plat);
                let entry = json!({
                    "siteId": site_id,
                    "callerId": caller_id,
                    "callerName": node_display_name(caller),
                    "file": file,
                    "line": line,
                    "column": column,
                    "platform": site_plat.json(),
                    "basis": "platform_condition_disjoint",
                    "reason": site["reason"],
                    "siteExpression": site["expression"],
                    "declaration": decl,
                    "evidence": {
                        "sitePlatforms": sp,
                        "targetPlatforms": tp,
                        "condition": site["conditionRaw"].as_str().or_else(|| site["condition"].as_str()),
                    },
                    "truncated": truncated,
                    "indexLimited": index_limited,
                });
                let key = entry_key(&file, line, column, &site_id);
                excluded_top.add(key, entry);
                continue;
            }
            candidate_total_for_page_add(&mut pending_total_for_page);
            let site_id = format!("{caller_id}#{index}");
            let key = entry_key(&file, line, column, &site_id);
            if site["platformPartitions"].is_array() {
                platform_residual_sites += 1;
            }
            if truth == PlatformTruth::Unknown {
                platform_unknown_sites += 1;
            }
            candidate.add(&class, &entry_plat);
            if candidate_top.would_accept(&key) {
                let mut entry = json!({
                    "siteId": site_id,
                    "callerId": caller_id,
                    "callerName": node_display_name(caller),
                    "file": file,
                    "line": line,
                    "column": column,
                    "platform": entry_plat.json(),
                    "basis": site["reason"].as_str().or(site["candidateBasis"].as_str()).unwrap_or("candidate"),
                    "candidateBasis": site["candidateBasis"],
                    "reason": site["reason"],
                    "dispatch": site["dispatch"],
                    "receiver": site["receiver"],
                    "declaration": decl,
                    "truncated": truncated,
                    "indexLimited": index_limited,
                });
                if site["platformPartitions"].is_array() {
                    entry["platformPartitions"] = site["platformPartitions"].clone();
                }
                if let Some(m) = argument_matching(site, node) {
                    entry["argumentMatching"] = json!(m);
                }
                candidate_top.add(key, entry);
            }
            if opts.include_tests && class.role == "test" {
                test_add_site(
                    &mut tests,
                    &class,
                    "candidate-dependent",
                    &file,
                    line,
                    column,
                    json!({
                        "kind": "call-site",
                        "basis": "candidate-dependent",
                        "siteId": site_id,
                        "file": file,
                        "line": line,
                        "column": column,
                        "callerId": caller_id,
                        "reason": site["reason"],
                    }),
                );
            }
            if opts.collect_legacy_page && opts.details {
                let start = opts.page.saturating_mul(opts.page_size);
                if pending_total_for_page > start as u64 && legacy_page_sites.len() < opts.page_size
                {
                    legacy_page_sites.push(json!({
                        "id": caller_id,
                        "file": file,
                        "line": site["line"],
                        "column": site["column"],
                        "reason": site["reason"],
                        "expression": site["expression"],
                        "receiver": site["receiver"],
                        "condition": caller["properties"]["condition"],
                        "platform": entry_plat.json(),
                        "platformPartitions": site["platformPartitions"],
                        "argumentMatching": argument_matching(site, node),
                    }));
                }
            }
        }
    }
    let candidate_total = candidate.total;

    // ── unattributed（同包同名同参数个数，仅导航证据） ──
    let unattributed_total = if target_not_applicable {
        Some(0)
    } else if gv.unbound.limited {
        unbound_limited = true;
        None
    } else if node["properties"]["unboundGroup"].is_u64() {
        let rows = gv.unbound.matches(gv, node);
        let mut active_total = 0u64;
        for entry in rows {
            let (file, line, column) = entry.pos();
            let site = entry.site();
            let plat = Plat::from_value(site);
            let class = classify_file(file, generated);
            let truth = platform_filter.truth(site);
            if platform_filter.is_specific() && truth == PlatformTruth::False {
                filtered_out.add(
                    "unattributed",
                    &class,
                    &plat,
                    file,
                    line,
                    column,
                    entry.condition(),
                );
                continue;
            }
            active_total += 1;
            if truth == PlatformTruth::Unknown {
                platform_unknown_sites += 1;
            }
            unattributed.add(&class, &plat);
            let site_id = entry.site_id();
            let key = entry_key(file, line, column, &site_id);
            if unattributed_top.would_accept(&key) {
                let mut value = json!({
                    "siteId": site_id,
                    "file": file,
                    "line": line,
                    "column": column,
                    "expression": site["expression"],
                    "platform": plat.json(),
                    "basis": "same_package_member_and_arity_only; receiver and initializer binding unverified",
                    "receiver": site["receiver"],
                    "declaration": decl,
                    "truncated": false,
                    "indexLimited": false,
                });
                if let Some(m) = argument_matching(site, node) {
                    value["argumentMatching"] = json!(m);
                }
                unattributed_top.add(key, value);
            }
            if opts.include_tests && class.role == "test" {
                test_add_site(
                    &mut tests,
                    &class,
                    "candidate-dependent",
                    file,
                    line,
                    column,
                    json!({
                        "kind": "call-site",
                        "basis": "candidate-dependent",
                        "relation": "unattributed",
                        "siteId": site_id,
                        "file": file,
                        "line": line,
                        "column": column,
                    }),
                );
            }
        }
        Some(active_total)
    } else {
        Some(0)
    };

    // ── excluded（每个排除都必须带 receiver/owner/signature/visibility/platform 证据） ──
    let excluded_total = if target_not_applicable {
        Some(0)
    } else if gv.call_sites.limited {
        None
    } else {
        let target_group = node["properties"]["unboundGroup"].as_u64();
        for site_ref in gv.call_sites.sites_for_member(&target_member) {
            let caller_id = site_ref.caller_id();
            if !gv.nodes_by_id.contains_key(caller_id) {
                continue;
            }
            if excluded_seen.contains(&(caller_id.to_string(), site_ref.offset())) {
                continue;
            }
            let site = site_ref.site();
            let caller = site_ref.caller.as_ref();
            // 已是该目标的候选/未归属，分别由对应类别计数。
            if candidate_contains(site, target_id)
                || listed_offset(
                    node["properties"]["additionalCallerOffsets"].get(caller_id),
                    site_ref.offset(),
                )
            {
                continue;
            }
            let site_plat = Plat::from_value(site);
            let same_unbound = target_group.is_some()
                && site["unboundGroup"].as_u64() == target_group
                && site["candidateCount"].as_u64() == Some(0)
                && site["receiver"]["type"].is_null();
            let arity_match = arity_compatible(site, node);
            if same_unbound && arity_match {
                continue;
            }
            let file = node_source_path(caller);
            let line = site["line"].as_u64().unwrap_or(0);
            let column = site["column"].as_u64().unwrap_or(0);
            let class = classify_file(&file, generated);
            let truth = platform_filter.truth(site);
            if platform_filter.is_specific() && truth == PlatformTruth::False {
                filtered_out.add(
                    "excluded",
                    &class,
                    &site_plat,
                    &file,
                    line,
                    column,
                    site["conditionRaw"]
                        .as_str()
                        .or_else(|| site["condition"].as_str())
                        .or_else(|| caller["properties"]["condition"].as_str()),
                );
                continue;
            }
            let Some((basis, evidence)) =
                excluded_evidence_for_site(node, caller, site, &site_plat, &target_plat)
            else {
                continue;
            };
            excluded.add(&class, &site_plat);
            let (truncated, index_limited) = site_truncated(site);
            candidate_index_incomplete |= index_limited;
            let value = json!({
                "siteId": site_ref.site_id(),
                "callerId": caller_id,
                "callerName": node_display_name(caller),
                "file": file,
                "line": line,
                "column": column,
                "platform": site_plat.json(),
                "basis": basis,
                "reason": site["reason"],
                "siteExpression": site["expression"],
                "declaration": decl,
                "evidence": evidence,
                "truncated": truncated,
                "indexLimited": index_limited,
            });
            let key = entry_key(&file, line, column, &site_ref.site_id());
            excluded_top.add(key, value);
        }
        Some(excluded.total)
    };

    let test_config = opts
        .test_config_override
        .unwrap_or_else(TestSelectionConfig::from_env);
    let mut heuristic_truncated = false;
    let mut transitive_truncated = false;
    if opts.include_tests && !target_not_applicable {
        heuristic_truncated = collect_heuristic_tests(
            gv,
            target_id,
            generated,
            test_config.heuristic_max_edges,
            &mut tests,
            platform_filter,
        );
        transitive_truncated = collect_transitive_tests(
            gv,
            target_id,
            generated,
            test_config.transitive_depth,
            test_config.transitive_max_nodes,
            &mut tests,
            platform_filter,
        );
    }
    let mut syntax_only_sites: Vec<Value> = Vec::new();
    if !target_not_applicable {
        for site in raw_syntax_only_sites(opts.raw) {
            if site["member"].as_str() != Some(target_member.as_str()) {
                continue;
            }
            let file = site["file"].as_str().unwrap_or("");
            let line = site["line"].as_u64().unwrap_or(0);
            let column = site["column"].as_u64().unwrap_or(0);
            let mut normalized = site.clone();
            normalized["basis"] = json!("parse_failed_syntax_only");
            normalized["reason"] = json!("parse_failed_syntax_only");
            normalized["confirmed"] = json!(false);
            normalized["receiverInferred"] = json!(false);
            syntax_only_sites.push(normalized);
            if opts.include_tests {
                let class = classify_file(file, generated);
                if class.role == "test" {
                    let site_id = format!(
                        "parse-failed:{}:{}:{}:{}",
                        file,
                        line,
                        column,
                        site["member"].as_str().unwrap_or("")
                    );
                    test_add_site(
                        &mut tests,
                        &class,
                        "parse_failed_syntax_only",
                        file,
                        line,
                        column,
                        json!({
                            "kind": "call-site",
                            "basis": "parse_failed_syntax_only",
                            "relation": "parse_failed_file",
                            "siteId": site_id,
                            "file": file,
                            "line": line,
                            "column": column,
                            "expression": site["expression"],
                            "member": site["member"],
                            "reason": "parse_failed_syntax_only",
                            "confirmed": false,
                            "receiverInferred": false,
                        }),
                    );
                }
            }
        }
    }

    // ── 动态分派风险 ──
    let dynamic_risk = dynamic_dispatch_risk(gv, node);

    let outgoing_unresolved = node["properties"]["unresolvedCalls"]
        .as_array()
        .map_or(0, Vec::len);
    let outgoing_resolved = gv
        .outgoing
        .get(target_id)
        .map(|edges| {
            edges
                .iter()
                .filter(|e| e["type"].as_str() == Some("CALLS"))
                .count()
        })
        .unwrap_or(0);

    Analysis {
        confirmed,
        candidate,
        unattributed,
        excluded,
        confirmed_top: confirmed_top.into_values(),
        candidate_top: candidate_top.into_values(),
        unattributed_top: unattributed_top.into_values(),
        excluded_top: excluded_top.into_values(),
        confirmed_total: fan_in_edges,
        candidate_total,
        unattributed_total,
        excluded_total,
        fan_in_edges,
        confirmed_sources: confirmed_sources.len(),
        low_confidence_incoming,
        fresh_delta_in,
        outgoing_unresolved,
        outgoing_resolved,
        candidate_index_incomplete,
        unbound_limited,
        site_index_limited,
        platform_unknown_sites,
        platform_residual_sites,
        dynamic_risk,
        transitive_truncated,
        heuristic_truncated,
        test_config,
        tests,
        filtered_out,
        target_not_applicable,
        syntax_only_sites,
        legacy_page_sites,
        pending_total_for_page,
    }
}

fn candidate_total_for_page_add(counter: &mut u64) {
    *counter += 1;
}

fn groups_combined(a: &Analysis) -> Value {
    let mut combined = Classes::default();
    combined.add_entries(&a.confirmed);
    combined.add_entries(&a.candidate);
    combined.add_entries(&a.unattributed);
    json!({
        "production": combined.production,
        "test": combined.test,
        "example": combined.example,
        "sdkSnapshot": combined.sdk_snapshot,
        "byPlatform": combined.by_platform,
    })
}

fn evidence_blocking(
    a: &Analysis,
    node: &Value,
    raw: &Value,
    meta: &Value,
    extra_blocking: bool,
    platform_filter: &PlatformFilter,
) -> bool {
    let report = analysis_report(raw);
    let failed = report["failedFiles"].as_array().map_or(0, Vec::len);
    let freshness = meta["freshness"].as_str().unwrap_or("unknown");
    let partial = failed > 0 || report["complete"] != true || freshness != "fresh_snapshot";
    let target_unknown = platform_filter.truth(node) == PlatformTruth::Unknown;
    a.target_not_applicable
        || a.candidate_total > 0
        || a.unattributed_total.unwrap_or(1) > 0
        || a.unbound_limited
        || a.site_index_limited
        || a.candidate_index_incomplete
        || a.site_index_limited
        || a.platform_unknown_sites > 0
        || a.platform_residual_sites > 0
        || a.dynamic_risk.is_some()
        || node["properties"]["receiverCoverageUnknown"] == true
        || target_unknown
        || partial
        || extra_blocking
}

fn decision_status(review_required: bool, confirmed: u64) -> &'static str {
    if review_required {
        "needs_review"
    } else if confirmed > 0 {
        "static_impact_confirmed_within_indexed_scope"
    } else {
        "no_static_impact_in_indexed_scope"
    }
}

/// 统一最终门禁推导：所有 gaps（含图遍历截断追加）完成后调用。
/// - blocking gap 决定 reviewRequired；
/// - decisionStatus 明确限定在 indexed scope（不再使用 no_known_gaps 措辞）；
/// - coverageStatus 仅由覆盖类 blocking gap / stale 推导，test-only 非阻塞缺口不改变。
pub(super) fn finalize_gate(evidence: &mut Value) {
    let gaps: Vec<Value> = evidence["gaps"].as_array().cloned().unwrap_or_default();
    let blocking = gaps.iter().any(|g| g["blocking"] == true);
    let stale_gap = gaps.iter().any(|g| g["kind"] == "staleSnapshot");
    let snapshot_stale = evidence["snapshot"]["freshness"]
        .as_str()
        .is_some_and(|f| f != "fresh_snapshot");
    let coverage_gap = gaps.iter().any(|g| {
        g["blocking"] == true
            && !matches!(
                g["kind"].as_str(),
                Some("pendingCandidateSites" | "unattributedSitesPending")
            )
    });
    let confirmed = evidence["confirmedCallerCount"].as_u64().unwrap_or(0);
    evidence["reviewRequired"] = json!(blocking);
    evidence["decisionStatus"] = json!(if blocking {
        "needs_review"
    } else if confirmed > 0 {
        "static_impact_confirmed_within_indexed_scope"
    } else {
        "no_static_impact_in_indexed_scope"
    });
    let coverage = if snapshot_stale || stale_gap {
        "stale"
    } else if coverage_gap {
        "partial"
    } else if evidence["snapshot"]["complete"] == true {
        "complete"
    } else {
        "partial"
    };
    evidence["coverageStatus"] = json!(coverage);
}

fn uncertain_flag(a: &Analysis, node: &Value, raw: &Value, meta: &Value) -> bool {
    let report = analysis_report(raw);
    let failed = report["failedFiles"].as_array().map_or(0, Vec::len);
    let partial = failed > 0 || report["complete"] != true || meta["freshness"] != "fresh_snapshot";
    let conditional = node["properties"]["condition"].is_string();
    a.target_not_applicable
        || node["properties"]["receiverCoverageUnknown"] == true
        || partial
        || conditional
        || a.candidate_total > 0
        || a.unattributed_total.unwrap_or(0) > 0
        || a.unbound_limited
        || a.low_confidence_incoming > 0
        || a.outgoing_unresolved > 0
        || report["complete"] != true
        || a.candidate_index_incomplete
        || a.platform_unknown_sites > 0
        || a.platform_residual_sites > 0
        || a.dynamic_risk.is_some()
}

#[allow(dead_code)]
fn unified_summary(
    _gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    a: &Analysis,
) -> Value {
    let coverage = coverage_from(
        raw,
        meta,
        a.candidate_index_incomplete || a.unbound_limited || a.site_index_limited,
    );
    let review_required = evidence_blocking(a, node, raw, meta, false, &PlatformFilter::default());
    let fan_in = a.confirmed_total;
    json!({
        "schemaVersion": SCHEMA_VERSION,
        "fanIn": fan_in,
        "fanInBasis": "confirmed_edges_only",
        "confirmedCallerCount": a.confirmed_total,
        "confirmedCallerSymbolCount": a.confirmed_sources,
        "pendingCallerSiteCount": a.candidate_total,
        "unattributedSiteCount": a.unattributed_total,
        "excludedSiteCount": a.excluded_total,
        "coverageStatus": coverage,
        "reviewRequired": review_required,
        "decisionStatus": decision_status(review_required, a.confirmed_total),
        "groups": groups_combined(a),
        "counts": {
            "confirmed": a.confirmed.json(),
            "candidate": a.candidate.json(),
            "unattributed": a.unattributed.json(),
            "excluded": a.excluded.json(),
        },
        "countsByPlatform": {
            "confirmed": a.confirmed.by_platform,
            "candidate": a.candidate.by_platform,
            "unattributed": a.unattributed.by_platform,
            "excluded": a.excluded.by_platform,
        },
        "platformConditionUnknownSites": a.platform_unknown_sites,
        "truncated": a.candidate_index_incomplete || a.unbound_limited || a.site_index_limited,
        "indexLimited": a.candidate_index_incomplete || a.unbound_limited || a.site_index_limited,
    })
}

/// 供 review_evidence::counts / daily::evidence 使用的兼容 summary + 统一字段。
pub(super) fn counts_page(
    gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    details: bool,
    page: usize,
    size: usize,
) -> Value {
    counts_page_with_platform(gv, node, raw, meta, details, page, size, None)
}

pub(super) fn counts_page_with_platform(
    gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    details: bool,
    page: usize,
    size: usize,
    platform: Option<&str>,
) -> Value {
    let platform_filter = PlatformFilter {
        requested: platform
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "all")
            .map(str::to_string),
    };
    let platform_label = platform_filter.label().to_string();
    let a = analyze(AnalyzeOpts {
        gv,
        node,
        raw,
        meta,
        details,
        page,
        page_size: size,
        collect_legacy_page: true,
        include_tests: false,
        test_config_override: None,
        platform_filter: platform_filter.clone(),
    });
    let report = analysis_report(raw);
    let id = node["id"].as_str().unwrap_or("");
    let failed = report["failedFiles"].as_array().map_or(0, Vec::len);
    let gaps = node["properties"]["unresolvedCalls"]
        .as_array()
        .map_or(0, Vec::len);
    let pending = a.candidate_total;
    let fresh_in = a.fresh_delta_in;
    let partial = failed > 0 || report["complete"] != true || meta["freshness"] != "fresh_snapshot";
    let conditional = node["properties"]["condition"].is_string();
    let weak = a.low_confidence_incoming;
    let uncertain = uncertain_flag(&a, node, raw, meta);
    let mut groups = groups_combined(&a);
    if !details {
        if let Some(obj) = groups.as_object_mut() {
            obj.remove("byPlatform");
        }
    }
    let mut by_platform = json!({
        "confirmed": a.confirmed.by_platform,
        "candidate": a.candidate.by_platform,
        "unattributed": a.unattributed.by_platform,
        "excluded": a.excluded.by_platform,
    });
    if !details {
        if let Some(obj) = by_platform.as_object_mut() {
            obj.retain(|_, v| v.as_object().is_some_and(|m| !m.is_empty()));
        }
    }
    let mut coverage = coverage_from(
        raw,
        meta,
        a.candidate_index_incomplete || a.unbound_limited || a.site_index_limited,
    );
    // 与 impact 的统一门禁保持同一覆盖口径：平台/接收者覆盖缺口使覆盖降为 partial；
    // pending candidate/unattributed 只触发 review，不改变快照覆盖结论。
    let target_unknown = platform_filter.truth(node) == PlatformTruth::Unknown;
    if coverage == "complete"
        && (a.target_not_applicable
            || node["properties"]["receiverCoverageUnknown"] == true
            || target_unknown
            || a.platform_unknown_sites > 0
            || a.platform_residual_sites > 0
            || a.dynamic_risk.is_some())
    {
        coverage = "partial";
    }
    let review_required = evidence_blocking(&a, node, raw, meta, false, &platform_filter);
    let mut v = json!({
        "incomingEdges": a.fan_in_edges,
        "lowConfidenceIncoming": weak,
        "pendingCallerSites": pending,
        "outgoingUnresolved": gaps,
        "analysisComplete": report["complete"],
        "failedFileCount": failed,
        "conditional": conditional,
        "uncertain": uncertain,
        "fanInBasis": "confirmed_edges_only",
        "confirmedCallerCount": a.confirmed_total,
        "confirmedCallerSymbolCount": a.confirmed_sources,
        "pendingCallerSiteCount": a.candidate_total,
        "unattributedSiteCount": a.unattributed_total,
        "excludedSiteCount": a.excluded_total,
        "coverageStatus": coverage,
        "reviewRequired": review_required,
        "decisionStatus": decision_status(review_required, a.confirmed_total),
        "groups": groups,
        "countsByPlatform": by_platform,
        "platform": platform_label,
        "platformFilteredOut": a.filtered_out.json(&platform_label),
        "targetNotApplicableOnPlatform": a.target_not_applicable,
        "schemaVersion": SCHEMA_VERSION,
    });
    if a.candidate_index_incomplete {
        v["candidateIndexIncomplete"] = json!(true);
    }
    if fresh_in {
        v["freshDeltaCaller"] = json!(true);
    }
    v["parseFailedSiteCount"] = json!(a.syntax_only_sites.len());
    if !a.syntax_only_sites.is_empty() {
        v["unverifiedCallSites"] = json!({
            "basis": "parse_failed_syntax_only",
            "total": a.syntax_only_sites.len(),
            "sites": a.syntax_only_sites,
        });
    }
    if node["properties"]["receiverCoverageUnknown"] == true {
        v["receiverCoverageUnknown"] = json!(true);
        if details && page == 0 {
            unbound::hint(
                gv,
                node,
                &mut v,
                raw,
                meta,
                platform_filter.requested.as_deref(),
            );
        }
        v["sourceCall"] = json!({
            "mode": "source",
            "root": gv.root,
            "language": gv.language,
            "query": node_display_name(node).rsplit('.').next()
        });
    }
    if node["properties"]["abiMarker"].is_string() {
        let ffi = gv.ffi.evidence_for(gv, node);
        let status = ffi["status"].as_str().unwrap_or("unknown").to_string();
        v["ffiStatus"] = json!(status);
        if matches!(
            status.as_str(),
            "unverified" | "stale" | "unavailable" | "dependency_unverified"
        ) {
            v["ffiUnverified"] = json!(true);
            v["uncertain"] = json!(true);
            if v["reviewRequired"] != true {
                v["reviewRequired"] = json!(true);
                v["decisionStatus"] = json!("needs_review");
            }
            if v["coverageStatus"] == "complete" {
                v["coverageStatus"] = json!("partial");
            }
        }
    }
    if details {
        v["outgoingResolved"] = json!(a.outgoing_resolved);
        let start = page.saturating_mul(size);
        let next = start.saturating_add(size) < pending as usize;
        v["pendingCallersTruncated"] = json!(next);
        if next {
            let mut call = json!({
                "mode": "callers",
                "pendingOnly": true,
                "name": id,
                "root": gv.root,
                "language": gv.language,
                "page": page + 1,
                "pageSize": size
            });
            if let Some(p) = platform_filter.requested.as_deref() {
                call["platform"] = json!(p);
            }
            cursor::attach_cursor(&mut call, "callers_pending", gv, raw, meta);
            v["nextCall"] = call;
        }
        if pending as usize > size || page > 0 {
            v["pendingPage"] = json!(page);
            v["pendingPageSize"] = json!(size);
        }
        v["pendingCallers"] = json!(a.legacy_page_sites);
    }
    let _ = partial;
    v
}

fn tests_page_params(params: &Value) -> (usize, usize) {
    let page = params["testsPage"]
        .as_u64()
        .or_else(|| params["page"].as_u64())
        .unwrap_or(0) as usize;
    let size = params["testsPageSize"]
        .as_u64()
        .or_else(|| params["pageSize"].as_u64())
        .unwrap_or(MAX_TEST_FILES as u64)
        .clamp(1, 50) as usize;
    (page, size)
}

fn evidence_page_params(params: &Value) -> usize {
    params["testEvidencePageSize"]
        .as_u64()
        .or_else(|| params["evidencePageSize"].as_u64())
        .unwrap_or(MAX_TEST_SITES as u64)
        .clamp(1, 50) as usize
}

fn normalized_cursor_identity(
    gv: &GraphView,
    target_id: &str,
    params: &Value,
    platform_filter: &PlatformFilter,
    tests_page_size: usize,
    evidence_file: Option<(&str, usize)>,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("mode".into(), json!("impact"));
    map.insert("language".into(), json!(gv.language));
    map.insert("symbol".into(), json!(target_id));
    map.insert("platform".into(), json!(platform_filter.label()));
    map.insert("testsPageSize".into(), json!(tests_page_size));
    if let Some(change) = params.get("change").or_else(|| params.get("changeKind")) {
        if !change.is_null() {
            map.insert("change".into(), change.clone());
        }
    }
    if let Some((file, ev_size)) = evidence_file {
        map.insert("testFile".into(), json!(file));
        map.insert("testEvidencePageSize".into(), json!(ev_size));
    }
    Value::Object(map)
}

fn base_impact_next_call(
    gv: &GraphView,
    target_id: &str,
    params: &Value,
    platform_filter: &PlatformFilter,
    tests_page_size: usize,
) -> Value {
    let mut call = json!({
        "mode": "impact",
        "root": gv.root,
        "language": gv.language,
        "symbol": target_id,
        "testsPageSize": tests_page_size,
    });
    if let Some(change) = params.get("change").or_else(|| params.get("changeKind")) {
        if !change.is_null() {
            call["change"] = change.clone();
        }
    }
    if let Some(p) = platform_filter.requested.as_deref() {
        call["platform"] = json!(p);
    }
    if let Some(compact) = params.get("compact").filter(|v| v.is_boolean()) {
        call["compact"] = compact.clone();
    }
    call
}

fn make_tests_files_next_call(
    gv: &GraphView,
    target_id: &str,
    params: &Value,
    platform_filter: &PlatformFilter,
    tests_page: usize,
    tests_page_size: usize,
    raw: &Value,
    meta: &Value,
    next_page: usize,
) -> Value {
    let mut norm = normalized_cursor_identity(
        gv,
        target_id,
        params,
        platform_filter,
        tests_page_size,
        None,
    );
    cursor::attach_cursor(&mut norm, "impact_tests_files", gv, raw, meta);
    let token = norm["cursor"].as_str().unwrap_or("").to_string();
    let mut call = base_impact_next_call(gv, target_id, params, platform_filter, tests_page_size);
    call["testsPage"] = json!(next_page);
    call["testsCursor"] = json!(token);
    let _ = tests_page;
    call
}

fn make_test_evidence_next_call(
    gv: &GraphView,
    target_id: &str,
    params: &Value,
    platform_filter: &PlatformFilter,
    tests_page: usize,
    tests_page_size: usize,
    file: &str,
    evidence_page_size: usize,
    next_page: usize,
    raw: &Value,
    meta: &Value,
) -> Value {
    let mut norm = normalized_cursor_identity(
        gv,
        target_id,
        params,
        platform_filter,
        tests_page_size,
        Some((file, evidence_page_size)),
    );
    cursor::attach_cursor(&mut norm, "impact_tests_evidence", gv, raw, meta);
    let token = norm["cursor"].as_str().unwrap_or("").to_string();
    let mut call = base_impact_next_call(gv, target_id, params, platform_filter, tests_page_size);
    call["testsPage"] = json!(tests_page);
    call["testFile"] = json!(file);
    call["testEvidencePage"] = json!(next_page);
    call["testEvidencePageSize"] = json!(evidence_page_size);
    call["testEvidenceCursor"] = json!(token);
    call
}

/// 校验 impact 测试文件/文件内 evidence 的 cursor；绑定 snapshot/platform/target/页大小/schema。
pub(super) fn verify_tests_cursors(
    gv: &GraphView,
    raw: &Value,
    meta: &Value,
    params: &Value,
    target_id: &str,
) -> Option<Value> {
    let platform_filter = PlatformFilter::from_params(params);
    let (_, tests_page_size) = tests_page_params(params);
    if let Some(token) = params["testsCursor"].as_str() {
        let mut norm = normalized_cursor_identity(
            gv,
            target_id,
            params,
            &platform_filter,
            tests_page_size,
            None,
        );
        norm["cursor"] = json!(token);
        if let Err(mut err) = cursor::verify(&norm, "impact_tests_files", gv, raw, meta) {
            if let Some(obj) = err.get_mut("restartCall").and_then(Value::as_object_mut) {
                obj.insert("testsPage".into(), json!(0));
                obj.remove("cursor");
            }
            return Some(err);
        }
    }
    if let Some(token) = params["testEvidenceCursor"].as_str() {
        let file = params["testFile"]
            .as_str()
            .or_else(|| params["testsFile"].as_str())
            .unwrap_or("");
        let ev_size = evidence_page_params(params);
        let mut norm = normalized_cursor_identity(
            gv,
            target_id,
            params,
            &platform_filter,
            tests_page_size,
            Some((file, ev_size)),
        );
        norm["cursor"] = json!(token);
        if let Err(mut err) = cursor::verify(&norm, "impact_tests_evidence", gv, raw, meta) {
            if let Some(obj) = err.get_mut("restartCall").and_then(Value::as_object_mut) {
                obj.insert("testFile".into(), json!(file));
                obj.insert("testEvidencePage".into(), json!(0));
                obj.remove("cursor");
            }
            return Some(err);
        }
    }
    None
}

fn test_selection_json(
    gv: &GraphView,
    a: &Analysis,
    raw: &Value,
    meta: &Value,
    node: &Value,
    params: &Value,
    platform_filter: &PlatformFilter,
) -> Value {
    let target_id = node["id"].as_str().unwrap_or("");
    let (tests_page, tests_page_size) = tests_page_params(params);
    let evidence_page_size = evidence_page_params(params);
    let evidence_page = params["testEvidencePage"]
        .as_u64()
        .or_else(|| params["evidencePage"].as_u64())
        .unwrap_or(0) as usize;
    let focus_file = params["testFile"]
        .as_str()
        .or_else(|| params["testsFile"].as_str());
    let total_files = a.tests.len();
    let start_file = tests_page.saturating_mul(tests_page_size);
    let has_more_files = start_file.saturating_add(tests_page_size) < total_files;
    let mut rows: Vec<Value> = Vec::new();
    let mut any_evidence_more = false;
    let mut any_store_truncated = false;
    for (file, builder) in a.tests.iter().skip(start_file).take(tests_page_size) {
        let bases: Vec<String> = builder.bases.iter().cloned().collect();
        let primary = if builder.bases.contains("direct-confirmed") {
            "direct-confirmed"
        } else if builder.bases.contains("candidate-dependent") {
            "candidate-dependent"
        } else if builder.bases.contains("transitive-dependent") {
            "transitive-dependent"
        } else if builder.bases.contains("parse_failed_syntax_only") {
            "parse_failed_syntax_only"
        } else {
            "path-or-manifest-heuristic"
        };
        let is_focus = focus_file == Some(file.as_str());
        let ev_page = if is_focus { evidence_page } else { 0 };
        let ev_size = if is_focus {
            evidence_page_size
        } else {
            MAX_TEST_SITES
        };
        let total_ev = builder.total as usize;
        let start_ev = ev_page.saturating_mul(ev_size);
        let evidence_values: Vec<Value> = builder
            .evidence
            .values()
            .skip(start_ev)
            .take(ev_size)
            .cloned()
            .collect();
        let shown = evidence_values.len();
        let has_more_ev = start_ev.saturating_add(shown) < total_ev;
        any_evidence_more |= has_more_ev;
        any_store_truncated |= builder.evidence_store_truncated;
        let mut row = json!({
            "file": file,
            "basis": primary,
            "bases": bases,
            "evidenceCount": builder.total,
            "evidencePage": ev_page,
            "evidencePageSize": ev_size,
            "evidenceShown": shown,
            "evidence": evidence_values,
            "truncated": has_more_ev,
            "evidenceTruncated": has_more_ev,
            "evidenceStoreTruncated": builder.evidence_store_truncated,
        });
        if has_more_ev {
            let next_call = make_test_evidence_next_call(
                gv,
                target_id,
                params,
                platform_filter,
                tests_page,
                tests_page_size,
                file,
                ev_size,
                ev_page + 1,
                raw,
                meta,
            );
            row["evidenceNextCall"] = next_call.clone();
            row["nextCall"] = next_call;
        }
        rows.push(row);
    }
    let commands = load_test_commands(&gv.root);
    let next_call = if has_more_files {
        make_tests_files_next_call(
            gv,
            target_id,
            params,
            platform_filter,
            tests_page,
            tests_page_size,
            raw,
            meta,
            tests_page + 1,
        )
    } else {
        Value::Null
    };
    // failedFiles 中的 parse 失败测试文件若没有匹配的 syntax-only 位置，进入 unverifiedFiles。
    let mut unverified_files: Vec<Value> = Vec::new();
    if let Some(failures) = analysis_report(raw)["failedFiles"].as_array() {
        for failure in failures {
            if failure["stage"].as_str() != Some("parse") {
                continue;
            }
            let Some(file) = failure["file"].as_str() else {
                continue;
            };
            if classify_file(file, &gv.generated).role != "test" {
                continue;
            }
            if a.tests.contains_key(file) {
                continue;
            }
            unverified_files.push(json!({
                "file": file,
                "basis": "parse_failed_unverified",
                "reason": "tree_sitter_parse_failed_no_matching_syntax_sites",
                "parseReason": failure["reason"],
                "syntaxOnlySites": 0,
            }));
        }
    }
    let total_pages = if total_files == 0 {
        0
    } else {
        total_files.div_ceil(tests_page_size)
    };
    json!({
        "files": rows,
        "totalTestFiles": total_files,
        "page": tests_page,
        "pageSize": tests_page_size,
        "totalPages": total_pages,
        "nextPage": if has_more_files { json!(tests_page + 1) } else { Value::Null },
        "nextCall": next_call,
        "truncated": has_more_files || any_evidence_more || any_store_truncated || a.transitive_truncated || a.heuristic_truncated,
        "filesTruncated": has_more_files,
        "evidenceTruncated": any_evidence_more || any_store_truncated,
        "unverifiedFiles": unverified_files,
        "transitiveTruncated": a.transitive_truncated,
        "heuristicTruncated": a.heuristic_truncated,
        "transitiveTraversalBudget": {
            "depth": a.test_config.transitive_depth,
            "maxNodes": a.test_config.transitive_max_nodes,
        },
        "heuristicTraversalBudget": {
            "maxEdges": a.test_config.heuristic_max_edges,
        },
        "commands": commands["commands"],
        "commandBasis": commands["basis"],
        "commandNote": commands.get("note").cloned().unwrap_or(Value::Null),
        "commandsExecuted": false,
        "externalConsumers": "unknown: callers outside indexed project are not observable",
    })
}

/// 一页影响报告所需的完整统一证据（含 legacy 字段，供 impact/answer 兼容）。
pub(super) fn impact_evidence(
    gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    params: &Value,
    change: Value,
) -> Value {
    impact_evidence_with_config(gv, node, raw, meta, params, change, None)
}

fn impact_evidence_with_config(
    gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    params: &Value,
    change: Value,
    test_config_override: Option<TestSelectionConfig>,
) -> Value {
    let platform_filter = PlatformFilter::from_params(params);
    let a = analyze(AnalyzeOpts {
        gv,
        node,
        raw,
        meta,
        details: true,
        page: 0,
        page_size: 6,
        collect_legacy_page: true,
        include_tests: true,
        test_config_override,
        platform_filter: platform_filter.clone(),
    });
    let report = analysis_report(raw);
    let platform_label = platform_filter.label().to_string();
    let target_truth = platform_filter.truth(node);
    let id = node["id"].as_str().unwrap_or("");
    let target_file = node_source_path(node);
    let target_name = node_display_name(node);
    let snapshot_fp = snapshot_fingerprint(raw, meta);
    let mut ffi = gv.ffi.evidence_for(gv, node);
    if let Some(fp) = &snapshot_fp {
        ffi["sourceFingerprint"] = json!(fp);
    }
    let mut generated =
        gv.generated
            .evidence_for(Path::new(&gv.root), &target_file, id, &target_name);
    if let Some(fp) = &snapshot_fp {
        generated["sourceFingerprint"] = json!(fp);
    }
    let ffi_blocking = ffi["status"].as_str().is_some_and(|s| {
        matches!(
            s,
            "unverified" | "stale" | "unavailable" | "dependency_unverified"
        )
    });
    let generated_blocking = generated["gaps"]
        .as_array()
        .is_some_and(|gaps| gaps.iter().any(|g| g["blocking"] == true));
    let base_coverage = coverage_from(
        raw,
        meta,
        a.candidate_index_incomplete || a.unbound_limited || a.site_index_limited,
    );
    let uncertain = uncertain_flag(&a, node, raw, meta);

    let mut gaps: Vec<Value> = Vec::new();
    let failed = report["failedFiles"].as_array().map_or(0, Vec::len);
    if failed > 0 || report["complete"] != true {
        let examples: Vec<Value> = report["failedFiles"]
            .as_array()
            .into_iter()
            .flatten()
            .take(3)
            .cloned()
            .collect();
        gaps.push(json!({
            "kind": "failedFiles",
            "count": failed,
            "examples": examples,
            "analysisComplete": report["complete"],
            "blocking": true,
        }));
    }
    let freshness = meta["freshness"].as_str().unwrap_or("unknown");
    if freshness != "fresh_snapshot" {
        gaps.push(json!({
            "kind": "staleSnapshot",
            "freshness": freshness,
            "staleReason": meta["staleReason"],
            "blocking": true,
        }));
    }
    if a.candidate_index_incomplete {
        gaps.push(json!({
            "kind": "candidateIndexIncomplete",
            "reason": "reverse candidate index hit display/budget limits; overloaded sites may be missing",
            "blocking": true,
        }));
    }
    if a.unbound_limited {
        gaps.push(json!({
            "kind": "unattributedIndexLimited",
            "reason": "unattributed site index hit configured limit (262144 default); total is unknown",
            "total": Value::Null,
            "blocking": true,
        }));
    }
    if a.site_index_limited {
        gaps.push(json!({
            "kind": "callSiteIndexLimited",
            "reason": "excluded/candidate site index hit configured limit; excluded total is unknown",
            "indexedSites": gv.call_sites.indexed_sites,
            "totalSites": gv.call_sites.total_sites,
            "blocking": true,
        }));
    }
    if node["properties"]["receiverCoverageUnknown"] == true {
        gaps.push(json!({
            "kind": "receiverCoverageUnknown",
            "reason": "same-package unresolved receiver sites exist for this member/arity",
            "blocking": true,
        }));
    }
    if let Some(reason) = a.dynamic_risk {
        gaps.push(json!({
            "kind": "dynamicDispatch",
            "reason": reason,
            "detail": "open/override/abstract/interface/base-type dispatch cannot be proven static",
            "blocking": true,
        }));
    }
    if a.platform_unknown_sites > 0 {
        gaps.push(json!({
            "kind": "platformConditionUnknown",
            "siteCount": a.platform_unknown_sites,
            "reason": "complex @When expressions or unknown platform conditions cannot be evaluated by the whitelist evaluator",
            "blocking": true,
        }));
    }
    if a.platform_residual_sites > 0 {
        gaps.push(json!({
            "kind": "platformPartitionResidual",
            "siteCount": a.platform_residual_sites,
            "reason": "some platform partitions remain candidate/unresolved; see platformPartitions",
            "blocking": true,
        }));
    }
    if a.target_not_applicable {
        gaps.push(json!({
            "kind": "targetNotApplicableOnPlatform",
            "platform": platform_label,
            "condition": node["properties"]["condition"],
            "reason": "target declaration condition excludes the requested platform",
            "blocking": true,
        }));
    } else if target_truth == PlatformTruth::Unknown {
        gaps.push(json!({
            "kind": "targetPlatformConditionUnknown",
            "condition": node["properties"]["condition"],
            "blocking": true,
        }));
    }
    if a.candidate_total > 0 {
        gaps.push(json!({
            "kind": "pendingCandidateSites",
            "count": a.candidate_total,
            "reason": "candidate caller sites require manual review",
            "blocking": true,
        }));
    }
    if a.unattributed_total.unwrap_or(0) > 0 {
        gaps.push(json!({
            "kind": "unattributedSitesPending",
            "count": a.unattributed_total,
            "reason": "unattributed lexical call sites may target this symbol",
            "blocking": true,
        }));
    }
    if ffi_blocking {
        gaps.push(json!({
            "kind": "ffiBindingIncomplete",
            "status": ffi["status"],
            "reason": "FFI binding is not proven under the same snapshot; keep unverified",
            "blocking": true,
        }));
    }
    for gap in ffi["gaps"].as_array().into_iter().flatten() {
        if gap["blocking"] == true {
            gaps.push(gap.clone());
        }
    }
    for gap in generated["gaps"].as_array().into_iter().flatten() {
        gaps.push(gap.clone());
    }
    if a.transitive_truncated || a.heuristic_truncated {
        gaps.push(json!({
            "kind": "testSelectionTruncated",
            "transitive": a.transitive_truncated,
            "heuristic": a.heuristic_truncated,
            "relation": if a.transitive_truncated && a.heuristic_truncated {
                "transitive_and_heuristic"
            } else if a.transitive_truncated {
                "transitive"
            } else {
                "heuristic"
            },
            "reason": "bounded test-selection traversal hit configured depth/node/edge budget; test suggestions are partial",
            "blocking": false,
        }));
    }
    let contract = target_contract(gv, node);
    if contract["public"] == true {
        gaps.push(json!({
            "kind": "externalConsumers",
            "status": "unknown",
            "reason": "public/exported symbol may be consumed outside the indexed project",
            "blocking": false,
        }));
    }

    let tests = test_selection_json(gv, &a, raw, meta, node, params, &platform_filter);
    let tests_truncated = tests["truncated"] == true;
    let parse_failed_sites = a.syntax_only_sites.clone();
    let display_truncated = a.confirmed_total > a.confirmed_top.len() as u64
        || a.candidate_total > a.candidate_top.len() as u64
        || a.unattributed_total.unwrap_or(0) > a.unattributed_top.len() as u64
        || a.excluded_total.unwrap_or(0) > a.excluded_top.len() as u64
        || tests_truncated;
    let data_truncated = a.candidate_index_incomplete || a.unbound_limited || a.site_index_limited;
    let stale_cursor = freshness != "fresh_snapshot";
    let next_call = if a.candidate_total > 0
        || node["properties"]["receiverCoverageUnknown"] == true
    {
        let mut call = json!({
            "mode": "callers",
            "name": id,
            "root": gv.root,
            "language": gv.language,
            "page": 0,
            "pageSize": 6,
            "detail": "Use codelattice_symbol mode=callers with page/pageSize for candidate/attributed sites."
        });
        if let Some(p) = platform_filter.requested.as_deref() {
            call["platform"] = json!(p);
        }
        call
    } else {
        Value::Null
    };
    let fan_in = a.confirmed_total;
    let schema = SCHEMA_VERSION;
    let mut out = json!({
        "schemaVersion": schema,
        "target": {
            "id": id,
            "name": target_name,
            "kind": node_symbol_kind(node),
            "file": target_file,
            "line": node_line_start(node),
            "column": 1,
            "declaration": target_declaration(node),
        },
        "change": change,
        "contract": contract,
        "snapshot": snapshot_info(gv, raw, meta, params),
        "impact": {
            "confirmed": {"total": a.confirmed_total, "representatives": a.confirmed_top, "shown": a.confirmed_top.len()},
            "candidate": {"total": a.candidate_total, "representatives": a.candidate_top, "shown": a.candidate_top.len()},
            "unattributed": {
                "total": a.unattributed_total,
                "representatives": a.unattributed_top,
                "shown": a.unattributed_top.len(),
                "foldedByDefault": true,
                "basis": "syntax_only_not_callers; counted in coverage and test selection"
            },
            "excluded": {
                "total": a.excluded_total,
                "representatives": a.excluded_top,
                "shown": a.excluded_top.len(),
                "basis": "excluded only with receiver/owner/signature/visibility/platform evidence"
            },
            "groups": groups_combined(&a),
            "byPlatform": {
                "confirmed": a.confirmed.by_platform,
                "candidate": a.candidate.by_platform,
                "unattributed": a.unattributed.by_platform,
                "excluded": a.excluded.by_platform,
                "basis": "platform conditions evaluated by whitelist; '*' means unconditional, 'unknown' means unevaluated"
            },
            "fanInBasis": "confirmed_edges_only",
            "confirmedCallerCount": a.confirmed_total,
            "confirmedCallerSymbolCount": a.confirmed_sources,
            "pendingCallerSiteCount": a.candidate_total,
            "unattributedSiteCount": a.unattributed_total,
            "excludedSiteCount": a.excluded_total,
        },
        "tests": tests,
        "parseFailedSiteCount": a.syntax_only_sites.len(),
        "parseFailedSites": parse_failed_sites,
        "unverifiedCallSites": {
            "basis": "parse_failed_syntax_only",
            "total": a.syntax_only_sites.len(),
            "sites": a.syntax_only_sites,
        },
        "gaps": gaps,
        "ffi": ffi,
        "generated": generated,
        "fanIn": fan_in,
        "fanInBasis": "confirmed_edges_only",
        "confirmedCallerCount": a.confirmed_total,
        "confirmedCallerSymbolCount": a.confirmed_sources,
        "pendingCallerSiteCount": a.candidate_total,
        "unattributedSiteCount": a.unattributed_total,
        "excludedSiteCount": a.excluded_total,
        "coverageStatus": base_coverage,
        "reviewRequired": false,
        "decisionStatus": "no_static_impact_in_indexed_scope",
        "groups": groups_combined(&a),
        "countsByPlatform": {
            "confirmed": a.confirmed.by_platform.clone(),
            "candidate": a.candidate.by_platform.clone(),
            "unattributed": a.unattributed.by_platform.clone(),
            "excluded": a.excluded.by_platform.clone(),
        },
        "platform": platform_label,
        "platformFilteredOut": a.filtered_out.json(platform_filter.label()),
        "targetNotApplicableOnPlatform": a.target_not_applicable,
        "truncated": display_truncated || data_truncated,
        "displayTruncated": display_truncated,
        "indexLimited": data_truncated,
        "staleCursor": stale_cursor,
        "nextCall": next_call,
        "analysisSemantics": {
            "staticOnly": true,
            "compilerVerified": false,
            "runtimeVerified": false,
            "testsExecuted": false,
        },
        // ── legacy compatibility fields ──
        "incomingEdges": a.fan_in_edges,
        "lowConfidenceIncoming": a.low_confidence_incoming,
        "pendingCallerSites": a.candidate_total,
        "outgoingUnresolved": a.outgoing_unresolved,
        "analysisComplete": report["complete"],
        "failedFileCount": failed,
        "conditional": node["properties"]["condition"].is_string(),
        "uncertain": uncertain,
        "outgoingResolved": a.outgoing_resolved,
        "candidateIndexIncomplete": if a.candidate_index_incomplete { json!(true) } else { Value::Null },
        "receiverCoverageUnknown": if node["properties"]["receiverCoverageUnknown"] == true { json!(true) } else { Value::Null },
    });
    if a.fresh_delta_in {
        out["freshDeltaCaller"] = json!(true);
    }
    // 保留 legacy 消费者可能移除 Null 字段；这里也移除以免噪声。
    // 与旧 counts_page(details=true, page=0, size=6) 兼容的平铺续查字段。
    out["pendingCallers"] = json!(a.legacy_page_sites);
    out["pendingCallersTruncated"] = json!(a.candidate_total > 6);
    if a.candidate_total > 6 {
        out["pendingPage"] = json!(0);
        out["pendingPageSize"] = json!(6);
    }
    if node["properties"]["receiverCoverageUnknown"] == true {
        unbound::hint(
            gv,
            node,
            &mut out,
            raw,
            meta,
            platform_filter.requested.as_deref(),
        );
        out["sourceCall"] = json!({
            "mode": "source",
            "root": gv.root,
            "language": gv.language,
            "query": node_display_name(node).rsplit('.').next()
        });
    }
    if node["properties"]["abiMarker"].is_string() {
        let status = ffi["status"].as_str().unwrap_or("unknown").to_string();
        out["ffiStatus"] = json!(status);
        if ffi_blocking {
            out["ffiUnverified"] = json!(true);
            out["uncertain"] = json!(true);
        }
    }
    let _ = generated_blocking;
    if let Some(obj) = out.as_object_mut() {
        obj.retain(|_, v| !v.is_null());
        if obj.get("candidateIndexIncomplete") == Some(&Value::Null) {
            obj.remove("candidateIndexIncomplete");
        }
    }
    finalize_gate(&mut out);
    out
}

/// 兼容紧凑响应：保留 legacy/统一平铺字段与有界代表数组，不重复内嵌完整证据大对象。
/// 完整 impact/representatives/tests/gaps 由 impactReport 与 compact=false 提供。
pub(super) fn compact_evidence(evidence: &Value) -> Value {
    const KEYS: &[&str] = &[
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
        "ffiStatus",
        "ffiUnverified",
        "sourceCall",
        "outgoingResolved",
        "pendingCallersTruncated",
        "nextCall",
        "pendingPage",
        "pendingPageSize",
        "pendingCallers",
        "unattributed",
        "sameFileBaseCount",
        "declaredBaseCandidates",
        "fanIn",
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
        "staleCursor",
        "risk",
        "platform",
        "platformFilteredOut",
        "targetNotApplicableOnPlatform",
        "parseFailedSiteCount",
        "unverifiedCallSites",
    ];
    let mut out = serde_json::Map::new();
    for key in KEYS {
        if let Some(v) = evidence.get(*key).filter(|v| !v.is_null()) {
            // 空平台过滤对象在 compact 中省略，给 <16KB 决策卡片留出空间；
            // 真正发生平台过滤时仍完整保留 total/counts/groups/sites。
            if *key == "platformFilteredOut" && v["total"].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            out.insert((*key).to_string(), v.clone());
        }
    }
    if let Some(ids) = evidence.get("possibleCallerIds").and_then(Value::as_array) {
        let mut paged: Vec<Value> = ids.iter().take(8).cloned().collect();
        let total = ids.len();
        if total > paged.len() {
            let mut o = serde_json::Map::new();
            o.insert("items".into(), Value::Array(std::mem::take(&mut paged)));
            o.insert("total".into(), json!(total));
            o.insert("truncated".into(), json!(true));
            out.insert("possibleCallerIds".into(), Value::Object(o));
        } else {
            out.insert("possibleCallerIds".into(), Value::Array(paged));
        }
    }
    Value::Object(out)
}

/// 供 changed_symbols / symbol 查询使用的轻量统一摘要（不构造整份 report）。
#[allow(dead_code)]
pub(super) fn summary(gv: &GraphView, node: &Value, raw: &Value, meta: &Value) -> Value {
    let a = analyze(AnalyzeOpts {
        gv,
        node,
        raw,
        meta,
        details: false,
        page: 0,
        page_size: 0,
        collect_legacy_page: false,
        include_tests: false,
        test_config_override: None,
        platform_filter: PlatformFilter::default(),
    });
    unified_summary(gv, node, raw, meta, &a)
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

    fn build_gv(nodes: Vec<Value>, edges: Vec<Value>, root: &str) -> GraphView {
        GraphView::build(&json!({
            "language": "cangjie",
            "root": root,
            "graph": {"nodes": nodes, "edges": edges},
            "analysis": {"complete": true, "discoveredFiles": [], "analyzedFiles": [], "failedFiles": [], "reasons": []},
        }))
    }

    fn meta() -> Value {
        json!({
            "freshness": "fresh_snapshot",
            "schedule": {"fingerprint": {"fingerprint": "fp-test-1"}},
        })
    }

    #[test]
    fn unified_categories_are_disjoint_counted_and_carry_evidence() {
        let target = sym(
            "sym:src/types.cj:Function:Sender.push#1",
            "Sender.push",
            "method",
            "src/types.cj",
            4,
            json!({
                "ownerName": "Sender",
                "arity": 1,
                "signature": "(v: Int64): Unit",
                "possibleCallerIds": ["caller-confirmed", "caller-candidate"],
                "unboundGroup": 0,
                "receiverCoverageUnknown": true,
            }),
        );
        let caller_confirmed = sym(
            "caller-confirmed",
            "useParam",
            "function",
            "src/main.cj",
            3,
            json!({"signature": "(): Unit"}),
        );
        let caller_candidate = sym(
            "caller-candidate",
            "useCandidate",
            "function",
            "tests/unit_test.cj",
            10,
            json!({
                "signature": "(): Unit",
                "unresolvedCalls": [{
                    "line": 12, "column": 5, "expression": "s.push(1)",
                    "reason": "binding_not_proven",
                    "argumentCount": 1,
                    "candidateIds": ["sym:src/types.cj:Function:Sender.push#1"],
                    "candidateCount": 1,
                    "receiver": {"kind": "local", "type": "Sender", "member": "push"}
                }]
            }),
        );
        let caller_unbound = sym(
            "caller-unbound",
            "useUnknown",
            "function",
            "src/unknown.cj",
            20,
            json!({
                "signature": "(): Unit",
                "unresolvedCalls": [{
                    "line": 22, "column": 3, "expression": "x.push(1)",
                    "reason": "receiver_unknown",
                    "argumentCount": 1,
                    "candidateIds": [],
                    "candidateCount": 0,
                    "unboundGroup": 0,
                    "receiver": {"kind": "field", "field": "x", "type": null, "member": "push"}
                }]
            }),
        );
        let caller_excluded_owner = sym(
            "caller-excluded-owner",
            "useBackup",
            "function",
            "src/other.cj",
            30,
            json!({
                "unresolvedCalls": [{
                    "line": 30, "column": 5, "expression": "b.push(1)",
                    "reason": "no_unique_binding",
                    "argumentCount": 1,
                    "candidateIds": ["sym:src/types.cj:Function:Backup.push#1"],
                    "candidateCount": 1,
                    "receiver": {
                        "kind": "field", "member": "push", "type": "Backup",
                        "resolvedOwner": "Backup", "resolvedTypeFile": "src/types.cj",
                        "resolvedTypeLine": 10
                    }
                }]
            }),
        );
        let caller_excluded_arity = sym(
            "caller-excluded-arity",
            "wrongArity",
            "function",
            "tests/unit_test.cj",
            40,
            json!({
                "unresolvedCalls": [{
                    "line": 40, "column": 5, "expression": "s.push(1, 2)",
                    "reason": "no_matching_visible_signature",
                    "argumentCount": 2,
                    "candidateIds": [],
                    "candidateCount": 0,
                    "receiver": {
                        "kind": "local", "member": "push", "type": "Sender",
                        "resolvedOwner": "Sender", "resolvedTypeFile": "src/types.cj"
                    }
                }]
            }),
        );
        let edge = json!({
            "type": "CALLS",
            "source": "caller-confirmed",
            "target": "sym:src/types.cj:Function:Sender.push#1",
            "properties": {
                "reason": "cangjie-method-call",
                "confidence": 0.85,
                "line": 4,
                "column": 9,
                "dispatch": "static_unique",
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let gv = build_gv(
            vec![
                target.clone(),
                caller_confirmed.clone(),
                caller_candidate.clone(),
                caller_unbound,
                caller_excluded_owner,
                caller_excluded_arity,
            ],
            vec![edge],
            dir.path().to_str().unwrap(),
        );
        let raw = json!({
            "language": "cangjie",
            "analysis": {"complete": true, "failedFiles": [], "reasons": []}
        });
        let m = meta();
        let evidence = impact_evidence(
            &gv,
            &target,
            &raw,
            &m,
            &json!({}),
            json!({"kind": "unknown", "basis": "test"}),
        );
        assert_eq!(evidence["schemaVersion"], SCHEMA_VERSION);
        assert_eq!(evidence["fanIn"], 1);
        assert_eq!(evidence["fanInBasis"], "confirmed_edges_only");
        assert_eq!(evidence["confirmedCallerCount"], 1);
        assert_eq!(evidence["pendingCallerSiteCount"], 1);
        assert_eq!(evidence["unattributedSiteCount"], 1);
        assert_eq!(evidence["excludedSiteCount"], 2);
        assert_eq!(evidence["coverageStatus"], "partial");
        assert_eq!(evidence["reviewRequired"], true);
        assert_eq!(evidence["decisionStatus"], "needs_review");
        assert_eq!(evidence["impact"]["groups"]["production"], 2);
        assert_eq!(evidence["impact"]["groups"]["test"], 1);
        // test selection: candidate site + arity-excluded are in test file, excluded not selected.
        let test_files = evidence["tests"]["files"].as_array().unwrap();
        assert_eq!(test_files.len(), 1);
        assert_eq!(test_files[0]["file"], "tests/unit_test.cj");
        assert_eq!(test_files[0]["basis"], "candidate-dependent");
        let ev = &test_files[0]["evidence"][0];
        assert_eq!(ev["line"], 12);
        assert_eq!(ev["column"], 5);
        // excluded evidence must be explicit and non-empty.
        let reps = evidence["impact"]["excluded"]["representatives"]
            .as_array()
            .unwrap();
        assert_eq!(reps.len(), 2);
        for rep in reps {
            assert!(rep["evidence"].is_object());
            assert!(!rep["evidence"].as_object().unwrap().is_empty());
        }
        let bases: BTreeSet<&str> = reps.iter().filter_map(|r| r["basis"].as_str()).collect();
        assert!(bases.contains("receiver_owner_mismatch"));
        assert!(bases.contains("signature_arity_mismatch"));
        assert!(evidence["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "externalConsumers" && g["blocking"] == false));
        assert_eq!(evidence["tests"]["commands"].as_array().unwrap().len(), 0);
        assert_eq!(
            evidence["tests"]["commandBasis"],
            "no_explicit_test_configuration"
        );
        // report is bounded, has all required sections, and folds unattributed display only.
        let report = impact_report::render(&evidence, &json!({}));
        for key in [
            "target",
            "change",
            "contract",
            "snapshot",
            "impact",
            "tests",
            "gaps",
            "nextCall",
            "truncated",
            "staleCursor",
        ] {
            assert!(report.get(key).is_some(), "missing report section {key}");
        }
        assert_eq!(report["impact"]["unattributed"]["total"], 1);
        assert_eq!(
            report["impact"]["unattributed"]["representatives"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(report["reportBudget"]["tokenizer"], "not-measured");
        let bytes = serde_json::to_string(&report).unwrap().len();
        assert!(bytes <= 12 * 1024, "report too large: {bytes}");
        assert_eq!(report["reportBudget"]["utf8Bytes"], bytes);
    }

    #[test]
    fn test_selection_merges_confirmed_candidate_unbound_and_heuristic_with_explicit_commands() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("codelattice.test.json"),
            r#"{"testCommands": [{"name": "cj-test", "command": "cjpm test"}]}"#,
        )
        .unwrap();
        let target = sym(
            "api",
            "api",
            "function",
            "src/api.cj",
            3,
            json!({
                "arity": 1,
                "signature": "(v: Int64): Unit",
                "possibleCallerIds": ["test-confirmed", "test-candidate"],
                "unboundGroup": 5,
                "receiverCoverageUnknown": true,
            }),
        );
        let test_confirmed = sym(
            "test-confirmed",
            "testApi",
            "function",
            "tests/api_test.cj",
            10,
            json!({"signature": "(): Unit"}),
        );
        let test_candidate = sym(
            "test-candidate",
            "testCandidate",
            "function",
            "tests/cand_test.cj",
            20,
            json!({
                "unresolvedCalls": [{
                    "line": 21, "column": 3, "expression": "api(1)",
                    "reason": "binding_not_proven", "argumentCount": 1,
                    "candidateIds": ["api"], "candidateCount": 1,
                    "receiver": null
                }]
            }),
        );
        let test_unbound = sym(
            "test-unbound",
            "testUnbound",
            "function",
            "tests/unbound_test.cj",
            30,
            json!({
                "unresolvedCalls": [{
                    "line": 31, "column": 5, "expression": "x.api(1)",
                    "reason": "receiver_unknown", "argumentCount": 1,
                    "candidateIds": [], "candidateCount": 0, "unboundGroup": 5,
                    "receiver": {"kind": "field", "field": "x", "type": null, "member": "api"}
                }]
            }),
        );
        let test_uses = sym(
            "test-uses",
            "helper",
            "function",
            "tests/helper_test.cj",
            40,
            json!({}),
        );
        let prod = sym(
            "prod",
            "prodCaller",
            "function",
            "src/main.cj",
            5,
            json!({"unresolvedCalls": []}),
        );
        let test_indirect = sym(
            "test-indirect",
            "testIndirect",
            "function",
            "tests/transitive_test.cj",
            50,
            json!({}),
        );
        let edges = vec![
            json!({"type":"CALLS","source":"test-confirmed","target":"api",
                   "properties":{"reason":"cangjie-function-call","confidence":0.80,"line":11,"column":2}}),
            json!({"type":"CALLS","source":"prod","target":"api",
                   "properties":{"reason":"cangjie-function-call","confidence":0.80,"line":6,"column":2}}),
            json!({"type":"CALLS","source":"test-indirect","target":"prod",
                   "properties":{"reason":"cangjie-function-call","confidence":0.80,"line":55,"column":4}}),
            json!({"type":"USES","source":"test-uses","target":"api",
                   "properties":{"line":41,"column":1}}),
        ];
        let gv = build_gv(
            vec![
                target.clone(),
                test_confirmed,
                test_candidate,
                test_unbound,
                test_uses,
                prod,
                test_indirect,
            ],
            edges,
            root.to_str().unwrap(),
        );
        let raw = json!({"language":"cangjie","analysis":{"complete":true,"failedFiles":[],"reasons":[]}});
        let evidence = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind":"unknown","basis":"test"}),
        );
        let tests = &evidence["tests"];
        assert_eq!(tests["commands"][0]["command"], "cjpm test");
        assert_eq!(
            tests["commandBasis"],
            "explicit_config:codelattice.test.json"
        );
        let files = tests["files"].as_array().unwrap();
        let by_file = |name: &str| {
            files
                .iter()
                .find(|f| f["file"] == name)
                .unwrap_or_else(|| panic!("missing test file {name}: {files:?}"))
        };
        let direct = by_file("tests/api_test.cj");
        assert_eq!(direct["basis"], "direct-confirmed");
        assert_eq!(direct["evidence"][0]["line"], 11);
        assert_eq!(direct["evidence"][0]["column"], 2);
        let cand = by_file("tests/cand_test.cj");
        assert_eq!(cand["basis"], "candidate-dependent");
        assert_eq!(cand["evidence"][0]["line"], 21);
        let unbound = by_file("tests/unbound_test.cj");
        assert_eq!(unbound["basis"], "candidate-dependent");
        assert_eq!(unbound["evidence"][0]["relation"], "unattributed");
        assert_eq!(unbound["evidence"][0]["line"], 31);
        let heuristic = by_file("tests/helper_test.cj");
        assert_eq!(heuristic["basis"], "path-or-manifest-heuristic");
        assert_eq!(heuristic["evidence"][0]["kind"], "dependency-edge");
        assert_eq!(heuristic["evidence"][0]["line"], 41);
        // 传递关系：tests/transitive_test.cj → prodCaller → api，证据含完整调用路径与位置。
        let transitive = by_file("tests/transitive_test.cj");
        assert_eq!(transitive["basis"], "transitive-dependent");
        let tev = &transitive["evidence"][0];
        assert_eq!(tev["kind"], "call-path");
        assert_eq!(tev["basis"], "transitive-dependent");
        assert_eq!(tev["hops"], 2);
        assert_eq!(tev["line"], 55);
        assert_eq!(tev["column"], 4);
        assert_eq!(tev["path"], json!(["test-indirect", "prod", "api"]));
        assert_eq!(tests["transitiveTruncated"], false);
        // 一页报告同样保留直接/传递/启发式区分与证据位置。
        let report = impact_report::render(&evidence, &json!({}));
        let reported_tests = report["tests"]["files"].as_array().unwrap();
        let reported_transitive = reported_tests
            .iter()
            .find(|f| f["file"] == "tests/transitive_test.cj")
            .unwrap();
        assert_eq!(reported_transitive["basis"], "transitive-dependent");
        assert_eq!(reported_transitive["evidence"][0]["line"], 55);
        assert_eq!(
            reported_transitive["evidence"][0]["path"],
            json!(["test-indirect", "prod", "api"])
        );
        // 生产调用方不进入测试建议。
        assert!(files.iter().all(|f| f["file"] != "src/main.cj"));
    }

    #[test]
    fn platform_disjoint_is_excluded_and_failure_makes_coverage_partial() {
        let target = sym(
            "target-win",
            "Sender.go",
            "method",
            "src/types.cj",
            5,
            json!({
                "ownerName": "Sender",
                "arity": 0,
                "signature": "(): Unit",
                "visibility": "public",
                "condition": "@When[os == \"Windows\"]",
                "platformStatus": "known",
                "platforms": ["Windows"],
                "possibleCallerIds": ["caller-linux"],
            }),
        );
        let caller = sym(
            "caller-linux",
            "driveLinux",
            "function",
            "src/main.cj",
            9,
            json!({
                "condition": "@When[os == \"Linux\"]",
                "platformStatus": "known",
                "platforms": ["Linux"],
                "unresolvedCalls": [{
                    "line": 9, "column": 3, "expression": "p.go()",
                    "reason": "binding_not_proven",
                    "argumentCount": 0,
                    "candidateIds": ["target-win"],
                    "candidateCount": 1,
                    "platformStatus": "known",
                    "platforms": ["Linux"],
                    "receiver": {
                        "kind": "parameter", "member": "go", "type": "Sender",
                        "resolvedOwner": "Sender", "resolvedTypeFile": "src/types.cj"
                    }
                }]
            }),
        );
        let gv = build_gv(vec![target.clone(), caller], vec![], "");
        let raw = json!({
            "language": "cangjie",
            "analysis": {
                "complete": false,
                "failedFiles": [{"file": "src/broken.cj", "stage": "parse", "reason": "ERROR"}],
                "reasons": ["src/broken.cj: parse failed"]
            }
        });
        let evidence = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind": "body", "basis": "explicit_parameter"}),
        );
        assert_eq!(evidence["pendingCallerSiteCount"], 0);
        assert_eq!(evidence["excludedSiteCount"], 1);
        assert_eq!(
            evidence["impact"]["excluded"]["representatives"][0]["basis"],
            "platform_condition_disjoint"
        );
        assert_eq!(evidence["coverageStatus"], "partial");
        assert_eq!(evidence["reviewRequired"], true);
        assert_eq!(evidence["decisionStatus"], "needs_review");
        assert!(evidence["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "failedFiles" && g["blocking"] == true));
        // fake-empty guard: an excluded site proves this is not "no impact" LOW.
        let counts = counts_page(&gv, &target, &raw, &meta(), true, 0, 6);
        assert_eq!(counts["excludedSiteCount"], 1);
        assert_eq!(counts["uncertain"], true);
    }

    #[test]
    fn legacy_counts_page_keeps_page_contract_and_cursor_identity() {
        let target = sym(
            "target",
            "Sender.push",
            "method",
            "src/types.cj",
            4,
            json!({
                "ownerName": "Sender", "arity": 1, "signature": "(v: Int64): Unit",
                "possibleCallerIds": ["c1", "c2", "c3"],
            }),
        );
        let mut nodes = vec![target.clone()];
        for i in 1..=3 {
            nodes.push(sym(
                &format!("c{i}"),
                &format!("use{i}"),
                "function",
                &format!("src/f{i}.cj"),
                i * 10,
                json!({
                    "unresolvedCalls": [{
                        "line": i * 10, "column": 2, "expression": "s.push(1)",
                        "reason": "binding_not_proven",
                        "argumentCount": 1,
                        "candidateIds": ["target"], "candidateCount": 1,
                        "receiver": {"kind": "local", "type": "Sender", "member": "push"}
                    }]
                }),
            ));
        }
        let gv = build_gv(nodes, vec![], "");
        let raw = json!({"language":"cangjie","analysis":{"complete":true,"failedFiles":[],"reasons":[]}});
        let page = counts_page(&gv, &target, &raw, &meta(), true, 0, 2);
        assert_eq!(page["pendingCallerSites"], 3);
        assert_eq!(page["pendingCallers"].as_array().unwrap().len(), 2);
        assert_eq!(page["pendingCallersTruncated"], true);
        let next = &page["nextCall"];
        assert_eq!(next["page"], 1);
        assert!(next["cursor"].as_str().unwrap().starts_with("v1:"));
        assert!(cursor::verify(next, "callers_pending", &gv, &raw, &meta()).is_ok());
        // source fingerprint / platform / query change invalidates cursor.
        let mut changed_meta = meta();
        changed_meta["schedule"]["fingerprint"]["fingerprint"] = json!("fp-other");
        let err = cursor::verify(next, "callers_pending", &gv, &raw, &changed_meta).unwrap_err();
        assert_eq!(err["error"], "stale_cursor");
        assert_eq!(err["restartCall"]["page"], 0);
        let mut changed_params = next.clone();
        changed_params["platform"] = json!("Linux");
        assert!(cursor::verify(&changed_params, "callers_pending", &gv, &raw, &meta()).is_err());
    }
    fn call_edge(source: &str, target: &str, line: u64, column: u64) -> Value {
        json!({
            "type": "CALLS",
            "source": source,
            "target": target,
            "properties": {
                "reason": "cangjie-function-call",
                "confidence": 0.85,
                "line": line,
                "column": column,
            }
        })
    }

    fn chain_graph() -> (GraphView, Value, Value) {
        let target = sym(
            "api",
            "api",
            "function",
            "src/api.cj",
            3,
            json!({"arity": 1, "signature": "(v: Int64): Unit"}),
        );
        let c1 = sym("c1", "c1", "function", "src/c1.cj", 10, json!({}));
        let c2 = sym("c2", "c2", "function", "src/c2.cj", 20, json!({}));
        let c3 = sym(
            "c3",
            "depth3",
            "function",
            "tests/depth3_test.cj",
            30,
            json!({}),
        );
        let c4 = sym(
            "c4",
            "depth4",
            "function",
            "tests/depth4_test.cj",
            40,
            json!({}),
        );
        let edges = vec![
            call_edge("c1", "api", 11, 1),
            call_edge("c2", "c1", 21, 2),
            call_edge("c3", "c2", 31, 3),
            call_edge("c4", "c3", 41, 4),
        ];
        let gv = build_gv(vec![target.clone(), c1, c2, c3, c4], edges, "");
        let raw = json!({"language":"cangjie","analysis":{"complete":true,"failedFiles":[],"reasons":[]}});
        (gv, target, raw)
    }

    fn assert_call_path(gv: &GraphView, evidence: &Value, target_id: &str) {
        let path: Vec<&str> = evidence["path"]
            .as_array()
            .expect("path array")
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let hops = evidence["hops"].as_u64().expect("hops") as usize;
        assert_eq!(
            hops + 1,
            path.len(),
            "hops+1 must equal path.len: {evidence}"
        );
        assert_eq!(path.first().copied(), evidence["sourceId"].as_str());
        assert_eq!(path.last().copied(), Some(target_id));
        assert_eq!(evidence["targetId"], target_id);
        assert_eq!(evidence["intermediateId"], path[1]);
        for pair in path.windows(2) {
            let outgoing = gv.edges_from(pair[0], Some("CALLS"));
            assert!(
                outgoing
                    .iter()
                    .any(|e| e["target"].as_str() == Some(pair[1])),
                "adjacent path nodes must have a CALLS edge: {pair:?}"
            );
        }
    }

    #[test]
    fn transitive_test_paths_backtrack_full_chain_for_depth_3_and_4() {
        let (gv, target, raw) = chain_graph();
        let cfg = TestSelectionConfig {
            transitive_depth: 4,
            transitive_max_nodes: 100,
            heuristic_max_edges: 1000,
        };
        let evidence = impact_evidence_with_config(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind": "unknown", "basis": "test"}),
            Some(cfg),
        );
        let files = evidence["tests"]["files"].as_array().unwrap();
        let depth3 = files
            .iter()
            .find(|f| f["file"] == "tests/depth3_test.cj")
            .expect("depth3 test file");
        assert_eq!(depth3["basis"], "transitive-dependent");
        let e3 = &depth3["evidence"][0];
        assert_eq!(e3["hops"], 3);
        assert_eq!(e3["path"], json!(["c3", "c2", "c1", "api"]));
        assert_eq!(e3["line"], 31);
        assert_eq!(e3["column"], 3);
        assert_call_path(&gv, e3, "api");

        let depth4 = files
            .iter()
            .find(|f| f["file"] == "tests/depth4_test.cj")
            .expect("depth4 test file");
        assert_eq!(depth4["basis"], "transitive-dependent");
        let e4 = &depth4["evidence"][0];
        assert_eq!(e4["hops"], 4);
        assert_eq!(e4["path"], json!(["c4", "c3", "c2", "c1", "api"]));
        assert_eq!(e4["line"], 41);
        assert_eq!(e4["column"], 4);
        assert_call_path(&gv, e4, "api");
        assert_eq!(evidence["tests"]["transitiveTruncated"], false);
        assert_eq!(evidence["tests"]["transitiveTraversalBudget"]["depth"], 4);
    }

    #[test]
    fn transitive_test_budget_truncation_is_explicit_and_nonblocking() {
        let (gv, target, raw) = chain_graph();
        let cfg = TestSelectionConfig {
            transitive_depth: 4,
            transitive_max_nodes: 3,
            heuristic_max_edges: 1000,
        };
        let evidence = impact_evidence_with_config(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind": "unknown", "basis": "test"}),
            Some(cfg),
        );
        assert_eq!(evidence["tests"]["transitiveTruncated"], true);
        assert_eq!(evidence["tests"]["truncated"], true);
        let gap = evidence["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["kind"] == "testSelectionTruncated")
            .expect("testSelectionTruncated gap");
        assert_eq!(gap["transitive"], true);
        assert_eq!(gap["heuristic"], false);
        assert_eq!(gap["blocking"], false);
        // 只有 test-only 非阻塞缺口时，不应把证据升级为 needs_review。
        assert_eq!(evidence["reviewRequired"], false);
        assert_eq!(
            evidence["decisionStatus"],
            "static_impact_confirmed_within_indexed_scope"
        );
        assert_eq!(evidence["coverageStatus"], "complete");
    }

    #[test]
    fn heuristic_edge_scan_truncation_after_1000_edges_is_not_silent() {
        let target = sym(
            "api",
            "api",
            "function",
            "src/api.cj",
            3,
            json!({"arity": 1, "signature": "(v: Int64): Unit"}),
        );
        let prod = sym("prod", "prod", "function", "src/prod.cj", 1, json!({}));
        let late_test = sym(
            "late-test",
            "lateTest",
            "function",
            "tests/late_test.cj",
            2000,
            json!({}),
        );
        let mut edges = Vec::new();
        for i in 0..1000u64 {
            edges.push(json!({
                "type": "USES",
                "source": "prod",
                "target": "api",
                "properties": {"line": i + 1, "column": 1}
            }));
        }
        // 第 1001 条非 CALLS 依赖才来自测试文件，超出默认扫描预算。
        edges.push(json!({
            "type": "USES",
            "source": "late-test",
            "target": "api",
            "properties": {"line": 2001, "column": 2}
        }));
        let gv = build_gv(vec![target.clone(), prod, late_test], edges, "");
        let raw = json!({"language":"cangjie","analysis":{"complete":true,"failedFiles":[],"reasons":[]}});
        let cfg = TestSelectionConfig {
            transitive_depth: 2,
            transitive_max_nodes: 1000,
            heuristic_max_edges: 1000,
        };
        let evidence = impact_evidence_with_config(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind": "unknown", "basis": "test"}),
            Some(cfg),
        );
        // 不能静默丢弃：必须显式暴露 heuristicTruncated、tests.truncated 与 gap。
        assert_eq!(evidence["tests"]["heuristicTruncated"], true);
        assert_eq!(evidence["tests"]["transitiveTruncated"], false);
        assert_eq!(evidence["tests"]["truncated"], true);
        let gap = evidence["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["kind"] == "testSelectionTruncated")
            .expect("testSelectionTruncated gap");
        assert_eq!(gap["heuristic"], true);
        assert_eq!(gap["transitive"], false);
        assert_eq!(gap["relation"], "heuristic");
        assert_eq!(gap["blocking"], false);
        assert_eq!(
            evidence["tests"]["heuristicTraversalBudget"]["maxEdges"],
            1000
        );
    }

    #[test]
    fn finalize_gate_derives_review_decision_and_coverage_from_blocking_gaps() {
        let make = |gap: Value| {
            json!({
                "snapshot": {"freshness": "fresh_snapshot", "complete": true},
                "confirmedCallerCount": 2,
                "reviewRequired": false,
                "decisionStatus": "no_static_impact_in_indexed_scope",
                "coverageStatus": "complete",
                "gaps": [gap],
            })
        };
        let cases = [
            ("targetPlatformConditionUnknown", true, true, "partial"),
            ("receiverCoverageUnknown", true, true, "partial"),
            ("ffiBindingIncomplete", true, true, "partial"),
            ("generatedFileNoSymbolMapping", true, true, "partial"),
            ("traversalTruncated", true, true, "partial"),
            ("testSelectionTruncated", false, false, "complete"),
            ("externalConsumers", false, false, "complete"),
        ];
        for (kind, blocking, expected_review, expected_coverage) in cases {
            let mut e = make(json!({"kind": kind, "blocking": blocking}));
            finalize_gate(&mut e);
            assert_eq!(e["reviewRequired"], expected_review, "kind={kind}");
            assert_eq!(
                e["decisionStatus"],
                if expected_review {
                    "needs_review"
                } else {
                    "static_impact_confirmed_within_indexed_scope"
                },
                "kind={kind}"
            );
            assert_eq!(e["coverageStatus"], expected_coverage, "kind={kind}");
        }
        // stale snapshot 仍优先得到 stale 覆盖状态。
        let mut stale = make(json!({"kind": "staleSnapshot", "blocking": true}));
        stale["snapshot"]["freshness"] = json!("stale_snapshot");
        finalize_gate(&mut stale);
        assert_eq!(stale["reviewRequired"], true);
        assert_eq!(stale["decisionStatus"], "needs_review");
        assert_eq!(stale["coverageStatus"], "stale");
    }

    #[test]
    fn impact_legacy_fields_match_counts_page_and_compact_projection() {
        let target = sym(
            "target",
            "Sender.push",
            "method",
            "src/types.cj",
            4,
            json!({
                "ownerName": "Sender", "arity": 1, "signature": "(v: Int64): Unit",
                "possibleCallerIds": ["c1", "c2"], "unboundGroup": 0,
                "receiverCoverageUnknown": true,
            }),
        );
        let c1 = sym(
            "c1",
            "use1",
            "function",
            "src/f1.cj",
            10,
            json!({"unresolvedCalls": [{
                "line": 10, "column": 2, "expression": "s.push(1)",
                "reason": "binding_not_proven", "argumentCount": 1,
                "candidateIds": ["target"], "candidateCount": 1,
                "unboundGroup": 0,
                "receiver": {"kind": "local", "type": "Sender", "member": "push"}
            }]}),
        );
        let c2 = sym("c2", "use2", "function", "src/f2.cj", 20, json!({}));
        let gv = build_gv(vec![target.clone(), c1, c2], vec![], "");
        let raw = json!({"language":"cangjie","analysis":{"complete":true,"failedFiles":[],"reasons":[]}});
        let mut counts = counts_page(&gv, &target, &raw, &meta(), true, 0, 6);
        daily::decorate_evidence(&gv, &target, &raw, &meta(), &mut counts);
        let mut impact = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind": "body", "basis": "test"}),
        );
        daily::decorate_evidence(&gv, &target, &raw, &meta(), &mut impact);
        for key in [
            "status",
            "resolvedCount",
            "unresolvedCount",
            "outgoingSitesTruncated",
            "possibleCallerIds",
            "incomingEdges",
            "lowConfidenceIncoming",
            "pendingCallerSites",
            "outgoingUnresolved",
            "analysisComplete",
            "failedFileCount",
            "conditional",
            "uncertain",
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
            "outgoingResolved",
            "pendingCallersTruncated",
            "pendingPage",
            "pendingPageSize",
            "pendingCallers",
            "receiverCoverageUnknown",
            "sourceCall",
            "unattributed",
        ] {
            assert_eq!(
                impact.get(key),
                counts.get(key),
                "legacy key mismatch: {key}"
            );
        }
        let compact = compact_evidence(&impact);
        for key in [
            "status",
            "resolvedCount",
            "unresolvedCount",
            "outgoingSitesTruncated",
            "possibleCallerIds",
            "incomingEdges",
            "lowConfidenceIncoming",
            "pendingCallerSites",
            "outgoingUnresolved",
            "analysisComplete",
            "failedFileCount",
            "conditional",
            "uncertain",
            "fanInBasis",
            "confirmedCallerCount",
            "pendingCallerSiteCount",
            "unattributedSiteCount",
            "excludedSiteCount",
            "coverageStatus",
            "reviewRequired",
            "decisionStatus",
            "groups",
            "countsByPlatform",
            "pendingPageSize",
            "pendingCallers",
            "receiverCoverageUnknown",
            "sourceCall",
            "unattributed",
        ] {
            assert_eq!(
                compact.get(key),
                impact.get(key),
                "compact/full mismatch: {key}"
            );
        }
    }

    #[test]
    fn pure_counts_query_never_runs_test_selection_or_transitive_bfs() {
        let (gv, target, raw) = chain_graph();
        TEST_SELECTION_SELECTION_PROBE.with(|c| c.set(0));
        let _ = counts_page(&gv, &target, &raw, &meta(), true, 0, 6);
        let _ = summary(&gv, &target, &raw, &meta());
        let counts_calls = TEST_SELECTION_SELECTION_PROBE.with(|c| c.get());
        assert_eq!(
            counts_calls, 0,
            "counts/summary must not run heuristic scan or transitive BFS"
        );
        let cfg = TestSelectionConfig {
            transitive_depth: 4,
            transitive_max_nodes: 100,
            heuristic_max_edges: 1000,
        };
        let _ = impact_evidence_with_config(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind": "unknown", "basis": "test"}),
            Some(cfg),
        );
        let impact_calls = TEST_SELECTION_SELECTION_PROBE.with(|c| c.get());
        assert!(
            impact_calls >= 2,
            "impact evidence must run both test scans, got {impact_calls}"
        );
    }

    #[test]
    fn named_default_argument_sites_are_not_silently_dropped() {
        let target = sym(
            "target-named",
            "Sender.bind",
            "method",
            "src/types.cj",
            4,
            json!({
                "ownerName": "Sender",
                "arity": 1,
                "hasNamedParameters": true,
                "signature": "(value: Int64, limit!: Int64 = 1): Unit",
                "unboundGroup": 42,
            }),
        );
        let caller_named = sym(
            "caller-named",
            "useNamed",
            "function",
            "tests/named_test.cj",
            10,
            json!({
                "unresolvedCalls": [{
                    "line": 11, "column": 3, "expression": "s.bind",
                    "reason": "receiver_unknown",
                    "argumentCount": 2, "argumentFormUnknown": true,
                    "candidateIds": [], "candidateCount": 0, "unboundGroup": 42,
                    "receiver": {"kind": "local", "type": null, "member": "bind"}
                }]
            }),
        );
        let caller_fixed_extra = sym(
            "caller-fixed-extra",
            "useNamedFixed",
            "function",
            "tests/named_test.cj",
            20,
            json!({
                "unresolvedCalls": [{
                    "line": 21, "column": 3, "expression": "s.bind",
                    "reason": "receiver_unknown",
                    "argumentCount": 2, "argumentFormUnknown": false,
                    "candidateIds": [], "candidateCount": 0, "unboundGroup": 42,
                    "receiver": {"kind": "local", "type": null, "member": "bind"}
                }]
            }),
        );
        let gv = build_gv(
            vec![target.clone(), caller_named, caller_fixed_extra],
            vec![],
            "",
        );
        let raw = json!({"language":"cangjie","analysis":{"complete":true,"failedFiles":[],"reasons":[]}});
        let evidence = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind":"signature","basis":"test"}),
        );
        assert_eq!(evidence["unattributedSiteCount"], 2, "{evidence}");
        assert_eq!(evidence["impact"]["unattributed"]["total"], 2, "{evidence}");
        let tests = evidence["tests"]["files"].as_array().unwrap();
        assert_eq!(tests.len(), 1);
        assert!(
            tests[0]["evidenceCount"].as_u64().unwrap() >= 2,
            "{}",
            tests[0]
        );
        // pending/unbound page must carry explicit matching basis.
        let page = unbound::page(&gv, &target, 0, 10, &raw, &meta(), None);
        let rows = page.get("sites").and_then(Value::as_array).unwrap();
        assert_eq!(rows.len(), 2, "{page}");
        for row in rows {
            assert_eq!(row["argumentMatching"], "unknown_named_or_default", "{row}");
        }
        // Regression: truly fixed arity mismatch remains excluded with audit evidence.
        let target_fixed = sym(
            "target-fixed",
            "Sender.bindFixed",
            "method",
            "src/types.cj",
            30,
            json!({
                "ownerName": "Sender", "arity": 2,
                "signature": "(a: Int64, b: Int64): Unit",
                "unboundGroup": 43,
            }),
        );
        let caller_arity = sym(
            "caller-arity",
            "useTooFew",
            "function",
            "src/main.cj",
            40,
            json!({"unresolvedCalls": [{
                "line": 41, "column": 3, "expression": "s.bindFixed",
                "reason": "receiver_unknown",
                "argumentCount": 1, "argumentFormUnknown": false,
                "candidateIds": [], "candidateCount": 0, "unboundGroup": 43,
                "receiver": {"kind": "local", "type": "Sender", "member": "bindFixed",
                    "resolvedOwner": "Sender", "resolvedTypeFile": "src/types.cj", "resolvedTypeLine": 30}
            }]}),
        );
        let gv2 = build_gv(vec![target_fixed.clone(), caller_arity], vec![], "");
        let ev2 = impact_evidence(
            &gv2,
            &target_fixed,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind":"body"}),
        );
        assert_eq!(ev2["excludedSiteCount"], 1, "{ev2}");
        assert_eq!(
            ev2["impact"]["excluded"]["representatives"][0]["basis"],
            "signature_arity_mismatch"
        );
    }

    #[test]
    fn platform_view_filters_active_evidence_tests_and_not_applicable_targets() {
        let target = sym(
            "api",
            "api",
            "function",
            "src/api.cj",
            3,
            json!({"arity": 1, "signature": "(x: Int64): Unit", "unboundGroup": 77}),
        );
        let caller = |id: &str, file: &str, line: u64, plat: Value| {
            sym(
                id,
                id,
                "function",
                file,
                line,
                json!({"unresolvedCalls": [{
                    "line": line + 1, "column": 2, "expression": "x.api",
                    "reason": "receiver_unknown", "argumentCount": 1,
                    "argumentFormUnknown": false,
                    "candidateIds": [], "candidateCount": 0, "unboundGroup": 77,
                    "receiver": {"kind": "local", "type": null, "member": "api"},
                    "platformStatus": plat["status"],
                    "platforms": plat["platforms"],
                }]}),
            )
        };
        let gv = build_gv(
            vec![
                target.clone(),
                caller("c-all", "tests/all_test.cj", 10, json!({"status":"all"})),
                caller(
                    "c-win",
                    "tests/win_test.cj",
                    20,
                    json!({"status":"known","platforms":["Windows"]}),
                ),
                caller(
                    "c-mac",
                    "tests/mac_test.cj",
                    30,
                    json!({"status":"known","platforms":["macOS"]}),
                ),
            ],
            vec![],
            "",
        );
        let raw = json!({"language":"cangjie","analysis":{"complete":true,"failedFiles":[],"reasons":[]}});
        let all = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({}),
            json!({"kind":"body"}),
        );
        assert_eq!(all["unattributedSiteCount"], 3, "{all}");
        assert_eq!(all["platformFilteredOut"]["total"], 0);
        assert_eq!(all["tests"]["totalTestFiles"], 3);

        let linux = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({"platform":"Linux"}),
            json!({"kind":"body"}),
        );
        assert_eq!(linux["unattributedSiteCount"], 1, "{linux}");
        assert_eq!(linux["platformFilteredOut"]["total"], 2, "{linux}");
        assert_eq!(linux["platformFilteredOut"]["counts"]["unattributed"], 2);
        assert_eq!(linux["tests"]["totalTestFiles"], 1, "{linux}");
        assert_eq!(linux["groups"]["test"], 1);
        assert_eq!(linux["snapshot"]["platform"], "Linux");

        let windows = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({"platform":"Windows"}),
            json!({"kind":"body"}),
        );
        assert_eq!(windows["unattributedSiteCount"], 2);
        assert_eq!(windows["platformFilteredOut"]["total"], 1);
        assert_eq!(windows["tests"]["totalTestFiles"], 2);

        let macos = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({"platform":"macOS"}),
            json!({"kind":"body"}),
        );
        assert_eq!(macos["unattributedSiteCount"], 2);
        assert_eq!(macos["platformFilteredOut"]["total"], 1);
        assert_eq!(macos["tests"]["totalTestFiles"], 2);

        // Target condition os != Windows applies on Linux/macOS and is not applicable on Windows.
        let target_nonwin = sym(
            "api-nonwin",
            "apiNonWin",
            "function",
            "src/api.cj",
            50,
            json!({
                "arity": 1, "signature": "(x: Int64): Unit", "unboundGroup": 78,
                "condition": "@When[os != \"Windows\"]", "platformStatus": "unknown"
            }),
        );
        assert_eq!(
            eval_platform_condition("@When[os != \"Windows\"]", "Windows"),
            PlatformTruth::False,
            "eval raw"
        );
        assert_eq!(
            PlatformFilter::from_params(&json!({"platform":"Windows"})).truth(&target_nonwin),
            PlatformTruth::False,
            "{}",
            target_nonwin
        );
        assert_eq!(
            PlatformFilter::from_params(&json!({"platform":"Linux"})).truth(&target_nonwin),
            PlatformTruth::True
        );
        let gv2 = build_gv(vec![target_nonwin.clone()], vec![], "");
        let linux2 = impact_evidence(
            &gv2,
            &target_nonwin,
            &raw,
            &meta(),
            &json!({"platform":"Linux"}),
            json!({"kind":"body"}),
        );
        assert_eq!(linux2["targetNotApplicableOnPlatform"], false);
        assert!(linux2["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["kind"] != "targetNotApplicableOnPlatform"));
        assert!(linux2["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["kind"] != "targetPlatformConditionUnknown"));
        let win2 = impact_evidence(
            &gv2,
            &target_nonwin,
            &raw,
            &meta(),
            &json!({"platform":"Windows"}),
            json!({"kind":"body"}),
        );
        assert_eq!(win2["targetNotApplicableOnPlatform"], true);
        assert!(win2["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "targetNotApplicableOnPlatform" && g["blocking"] == true));
        assert_eq!(win2["reviewRequired"], true);

        // Non-os condition stays active+unknown on specific platform, with gap.
        let target_unknown = sym(
            "api-unknown",
            "apiUnknown",
            "function",
            "src/api.cj",
            70,
            json!({
                "arity": 1, "signature": "(x: Int64): Unit", "unboundGroup": 79,
                "condition": "@When[cjgui_ohos_slider_capture == \"on\"]", "platformStatus": "unknown"
            }),
        );
        let caller_unknown = sym(
            "c-unknown",
            "cUnknown",
            "function",
            "src/unknown.cj",
            80,
            json!({"unresolvedCalls": [{
                "line": 81, "column": 2, "expression": "x.api",
                "reason": "receiver_unknown", "argumentCount": 1,
                "argumentFormUnknown": false,
                "candidateIds": [], "candidateCount": 0, "unboundGroup": 79,
                "receiver": {"kind": "local", "type": null, "member": "apiUnknown"},
                "platformStatus": "unknown",
                "conditionRaw": "@When[cjgui_ohos_slider_capture == \"on\"]"
            }]}),
        );
        let gv3 = build_gv(vec![target_unknown.clone(), caller_unknown], vec![], "");
        let linux3 = impact_evidence(
            &gv3,
            &target_unknown,
            &raw,
            &meta(),
            &json!({"platform":"Linux"}),
            json!({"kind":"body"}),
        );
        assert_eq!(linux3["unattributedSiteCount"], 1);
        assert!(linux3["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "platformConditionUnknown"));

        // Platform-specific unbound pagination keeps platform in nextCall/cursor; cross-platform reuse is stale.
        let target_page = sym(
            "api-page",
            "apiPage",
            "function",
            "src/api.cj",
            90,
            json!({"arity": 1, "signature": "(x: Int64): Unit", "unboundGroup": 80}),
        );
        let page_caller = |id: &str, file: &str, line: u64, plat: &str| {
            sym(
                id,
                id,
                "function",
                file,
                line,
                json!({"unresolvedCalls": [{
                    "line": line + 1, "column": 2, "expression": "x.apiPage",
                    "reason": "receiver_unknown", "argumentCount": 1,
                    "argumentFormUnknown": false,
                    "candidateIds": [], "candidateCount": 0, "unboundGroup": 80,
                    "receiver": {"kind": "local", "type": null, "member": "apiPage"},
                    "platformStatus": "known", "platforms": [plat],
                }]}),
            )
        };
        let gv4 = build_gv(
            vec![
                target_page.clone(),
                page_caller("p1", "tests/p1_test.cj", 100, "Linux"),
                page_caller("p2", "tests/p2_test.cj", 110, "Linux"),
                page_caller("p3", "tests/p3_test.cj", 120, "macOS"),
            ],
            vec![],
            "",
        );
        let page = unbound::page(&gv4, &target_page, 0, 1, &raw, &meta(), Some("Linux"));
        assert_eq!(page["total"], 2, "{page}");
        assert_eq!(page["platformFilteredOut"], 1);
        assert_eq!(page["nextCall"]["platform"], "Linux");
        assert!(cursor::verify(&page["nextCall"], "callers_unbound", &gv4, &raw, &meta()).is_ok());
        let mut changed = page["nextCall"].clone();
        changed["platform"] = json!("Windows");
        assert!(cursor::verify(&changed, "callers_unbound", &gv4, &raw, &meta()).is_err());
    }

    #[test]
    fn parse_failed_syntax_sites_and_tests_pagination_are_complete_and_cursor_bound() {
        let target = sym(
            "api",
            "api",
            "function",
            "src/api.cj",
            3,
            json!({"arity": 1, "signature": "(x: Int64): Unit", "unboundGroup": 90}),
        );
        let mut nodes = vec![target.clone()];
        let mut add_sites = |file: &str, lines: &[u64]| {
            let calls: Vec<Value> = lines
                .iter()
                .map(|line| {
                    json!({
                        "line": line, "column": 3, "expression": "x.api",
                        "reason": "receiver_unknown", "argumentCount": 1,
                        "argumentFormUnknown": false,
                        "candidateIds": [], "candidateCount": 0, "unboundGroup": 90,
                        "receiver": {"kind": "local", "type": null, "member": "api"},
                        "platformStatus": "all",
                    })
                })
                .collect();
            let id = format!("caller-{}", file.replace(['/', '.'], "_"));
            nodes.push(sym(
                &id,
                &id,
                "function",
                file,
                lines[0],
                json!({"unresolvedCalls": calls}),
            ));
        };
        for i in 0..9u64 {
            add_sites(&format!("tests/file{i}_test.cj"), &[10 + i]);
        }
        add_sites("tests/big_test.cj", &[10, 11, 12, 13, 14, 15, 16, 17]);
        let gv = build_gv(nodes, vec![], "");
        let raw = json!({
            "language": "cangjie",
            "analysis": {
                "complete": false,
                "failedFiles": [
                    {"file": "tests/modal_return_test.cj", "stage": "parse", "reason": "ERROR at 173:54"},
                    {"file": "tests/ui_document_test.cj", "stage": "parse", "reason": "ERROR at 91:57"}
                ],
                "reasons": ["parse failed"]
            },
            "graph": {
                "nodes": [],
                "edges": [],
                "syntaxOnlyCallSites": [
                    {"file": "tests/modal_return_test.cj", "line": 173, "column": 19, "expression": "window.api", "member": "api", "basis": "parse_failed_syntax_only"},
                    {"file": "tests/modal_return_test.cj", "line": 196, "column": 19, "expression": "window.api", "member": "api", "basis": "parse_failed_syntax_only"},
                    {"file": "tests/modal_return_test.cj", "line": 200, "column": 5, "expression": "other", "member": "other", "basis": "parse_failed_syntax_only"}
                ]
            }
        });
        let first = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &json!({"testsPageSize": 8, "testEvidencePageSize": 5}),
            json!({"kind": "body"}),
        );
        assert_eq!(first["unattributedSiteCount"], 17, "{first}");
        assert_eq!(first["parseFailedSiteCount"], 2, "{first}");
        assert_eq!(first["unverifiedCallSites"]["total"], 2);
        assert_eq!(first["unverifiedCallSites"]["sites"][0]["line"], 173);
        assert_eq!(
            first["unverifiedCallSites"]["sites"][0]["basis"],
            "parse_failed_syntax_only"
        );
        assert_eq!(first["tests"]["totalTestFiles"], 11, "{}", first["tests"]);
        assert_eq!(first["tests"]["files"].as_array().unwrap().len(), 8);
        assert!(first["tests"]["nextCall"].is_object());
        assert!(first["tests"]["unverifiedFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["file"] == "tests/ui_document_test.cj"
                && f["basis"] == "parse_failed_unverified"));
        // failedFiles gap must stay even though syntax-only sites are visible
        assert!(first["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "failedFiles" && g["blocking"] == true));

        // page 2 of test files; all 11 files retrievable, syntax-only file has basis.
        let next = first["tests"]["nextCall"].clone();
        assert!(verify_tests_cursors(&gv, &raw, &meta(), &next, "api").is_none());
        let mut cross_platform = next.clone();
        cross_platform["platform"] = json!("Windows");
        assert_eq!(
            verify_tests_cursors(&gv, &raw, &meta(), &cross_platform, "api").unwrap()["error"],
            "stale_cursor"
        );
        let mut changed_size = next.clone();
        changed_size["testsPageSize"] = json!(4);
        assert_eq!(
            verify_tests_cursors(&gv, &raw, &meta(), &changed_size, "api").unwrap()["error"],
            "stale_cursor"
        );
        let second = impact_evidence(&gv, &target, &raw, &meta(), &next, json!({"kind": "body"}));
        assert_eq!(second["tests"]["files"].as_array().unwrap().len(), 3);
        assert!(second["tests"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["file"] == "tests/modal_return_test.cj"
                && f["basis"] == "parse_failed_syntax_only"
                && f["evidenceCount"] == 2));
        assert!(second["tests"]["nextCall"].is_null());

        // per-file evidence continuation: big_test has 8 sites, all retrievable across pages.
        let big = first["tests"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["file"] == "tests/big_test.cj")
            .expect("big test on first page");
        assert_eq!(big["evidenceCount"], 8);
        assert_eq!(big["evidenceShown"], 5);
        let ev_next = big["evidenceNextCall"].clone();
        assert!(verify_tests_cursors(&gv, &raw, &meta(), &ev_next, "api").is_none());
        let ev_page = impact_evidence(
            &gv,
            &target,
            &raw,
            &meta(),
            &ev_next,
            json!({"kind": "body"}),
        );
        let big2 = ev_page["tests"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["file"] == "tests/big_test.cj")
            .expect("big test on evidence continuation");
        assert_eq!(big2["evidenceShown"], 3);
        assert!(big2["evidenceNextCall"].is_null());
        let lines: BTreeSet<u64> = big["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .chain(big2["evidence"].as_array().unwrap().iter())
            .filter_map(|e| e["line"].as_u64())
            .collect();
        assert_eq!(lines.len(), 8);
    }

    fn nodes_with_sites(
        counts: &[usize],
        make_site: impl Fn(usize) -> Value,
    ) -> HashMap<String, Arc<Value>> {
        let mut nodes = HashMap::new();
        let mut offset = 0usize;
        for (i, &count) in counts.iter().enumerate() {
            let sites: Vec<Value> = (0..count).map(|j| make_site(offset + j)).collect();
            offset += count;
            let caller = Arc::new(sym(
                &format!("caller-{i:04}"),
                &format!("caller{i}"),
                "function",
                "src/main.cj",
                1,
                json!({"unresolvedCalls": sites}),
            ));
            nodes.insert(format!("caller-{i:04}"), caller);
        }
        nodes
    }

    #[test]
    fn site_member_borrows_receiver_or_expression_without_alloc() {
        assert_eq!(
            site_member(&json!({"receiver": {"member": "push"}, "expression": "other.foo()"})),
            Some("push")
        );
        assert_eq!(
            site_member(&json!({"receiver": {"member": ""}, "expression": " a.b.run (1) "})),
            Some("run")
        );
        assert_eq!(
            site_member(&json!({"expression": "foo(1, bar(2))"})),
            Some("foo")
        );
        assert_eq!(site_member(&json!({"expression": "  "})), None);
        assert_eq!(site_member(&json!({})), None);
    }

    #[test]
    fn call_site_index_default_cap_is_262144_and_dedups_member_allocations() {
        assert_eq!(DEFAULT_SITE_LIMIT, 262_144);

        // 70,000 个站点：远超旧默认 65,536，但低于新默认 262,144，不应再 limited。
        // 只含 8 个不同成员名，验证 get_mut 命中桶后重复追加逻辑与排序。
        let nodes = nodes_with_sites(
            &[10_000; 7],
            |i| json!({"receiver": {"member": format!("m{}", i % 8)}, "expression": "ignored()"}),
        );
        if std::env::var_os("CODELATTICE_CALL_SITE_LIMIT").is_none() {
            let default_idx = CallSiteIndex::build(&nodes);
            assert!(!default_idx.limited);
            assert_eq!(default_idx.indexed_sites, 70_000);
            assert_eq!(default_idx.total_sites, 70_000);
            assert_eq!(default_idx.by_member.len(), 8);
            for m in 0..8 {
                assert_eq!(
                    default_idx.sites_for_member(&format!("m{m}")).len(),
                    70_000 / 8
                );
            }
        }

        // 精确默认上限边界：262,144 整不触发 limited，第 262,145 个触发 limited。
        let exact_nodes = nodes_with_sites(&[131_072, 131_072], |_| json!({"expression": "run()"}));
        let exact = CallSiteIndex::build_with_limit(&exact_nodes, DEFAULT_SITE_LIMIT);
        assert!(!exact.limited);
        assert_eq!(exact.indexed_sites, 262_144);
        assert_eq!(exact.total_sites, 262_144);

        let over_nodes = nodes_with_sites(&[131_072, 131_073], |_| json!({"expression": "run()"}));
        let over = CallSiteIndex::build_with_limit(&over_nodes, DEFAULT_SITE_LIMIT);
        assert!(over.limited);
        assert_eq!(over.indexed_sites, 262_144);
        assert_eq!(over.total_sites, 262_145);
    }

    #[test]
    fn call_site_limit_triggers_call_site_index_limited_gap() {
        let nodes = nodes_with_sites(
            &[5],
            |i| json!({"line": i + 1, "column": 1, "receiver": {"member": "foo"}, "expression": "x.foo()"}),
        );
        let limited_index = CallSiteIndex::build_with_limit(&nodes, 3);
        assert!(limited_index.limited);
        assert_eq!(limited_index.indexed_sites, 3);
        assert_eq!(limited_index.total_sites, 5);

        // 用显式小上限构造的 limited 索引接入 GraphView，验证报告出现 callSiteIndexLimited gap。
        let target = sym(
            "target-foo",
            "foo",
            "function",
            "src/main.cj",
            1,
            json!({"arity": 0, "signature": "(): Unit"}),
        );
        let mut gv = build_gv(vec![target.clone()], vec![], "");
        gv.call_sites = Arc::new(limited_index);
        let raw = json!({
            "language": "cangjie",
            "root": "",
            "graph": {"nodes": [target], "edges": []},
            "analysis": {"complete": true, "discoveredFiles": [], "analyzedFiles": [], "failedFiles": [], "reasons": []},
        });
        let evidence = impact_evidence(&gv, &target, &raw, &meta(), &json!({}), json!({}));
        assert!(
            evidence["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["kind"] == "callSiteIndexLimited" && g["blocking"] == true),
            "expected callSiteIndexLimited gap: {evidence}"
        );
    }

    #[test]
    fn unbound_limit_triggers_unattributed_gap_with_262144_reason() {
        let target = sym(
            "target-foo",
            "foo",
            "function",
            "src/main.cj",
            1,
            json!({"arity": 1, "signature": "(x: Int64): Unit", "unboundGroup": 1}),
        );
        let mut gv = build_gv(vec![target.clone()], vec![], "");
        let mut unbound_idx = super::super::unbound::Index::default();
        unbound_idx.limited = true;
        gv.unbound = Arc::new(unbound_idx);

        let raw = json!({
            "language": "cangjie",
            "root": "",
            "graph": {"nodes": [target], "edges": []},
            "analysis": {"complete": true, "discoveredFiles": [], "analyzedFiles": [], "failedFiles": [], "reasons": []},
        });
        let evidence = impact_evidence(&gv, &target, &raw, &meta(), &json!({}), json!({}));
        let gap = evidence["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["kind"] == "unattributedIndexLimited")
            .expect("expected unattributedIndexLimited gap");
        assert_eq!(gap["blocking"], true);
        assert_eq!(
            gap["reason"],
            "unattributed site index hit configured limit (262144 default); total is unknown"
        );
    }
}
