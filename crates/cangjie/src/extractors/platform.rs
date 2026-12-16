//! 白名单 `@When[...]` 平台条件求值。
//!
//! 只接受 `os == "Platform"` 原子与 `&&` / `||` / 括号组合。其余表达式（其他变量、
//! 比较运算、转义、函数调用等）一律 Unknown 并保留原文，不猜测平台集合。
use std::collections::BTreeSet;

/// 解析后的平台条件。`All` 表示无条件（或无注解），`Known` 是白名单求值结果，
/// `Unknown` 保留原始表达式，调用方必须按“未知”处理，不能当作全部平台。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformCondition {
    All,
    Known(BTreeSet<String>),
    Unknown(String),
}

impl PlatformCondition {
    /// 从声明上收集到的原始条件文本求值。
    ///
    /// `conditions()` 会把多个 `@When[...]` 标签用空格连接；多个标签按合取处理。
    pub fn evaluate(raw: Option<&str>) -> Self {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::All;
        };
        let bodies = match split_tags(raw) {
            Some(v) => v,
            None => return Self::Unknown(raw.to_string()),
        };
        let mut result = Self::Known(BTreeSet::new());
        let mut first = true;
        for body in bodies {
            let Ok(expr) = parse_ast(body) else {
                return Self::Unknown(raw.to_string());
            };
            let Some(set) = eval_set_ast(&expr) else {
                return Self::Unknown(raw.to_string());
            };
            let parsed = Self::Known(set);
            result = if first {
                parsed
            } else {
                result.intersect(&parsed)
            };
            first = false;
            if matches!(&result, Self::Unknown(_)) {
                return Self::Unknown(raw.to_string());
            }
        }
        if first {
            Self::Unknown(raw.to_string())
        } else {
            result
        }
    }

    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    pub fn is_empty_known(&self) -> bool {
        matches!(self, Self::Known(set) if set.is_empty())
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown(_))
    }

    pub fn status(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Known(_) => "known",
            Self::Unknown(_) => "unknown",
        }
    }

    pub fn platforms(&self) -> Option<&BTreeSet<String>> {
        match self {
            Self::Known(set) => Some(set),
            _ => None,
        }
    }

    pub fn raw_unknown(&self) -> Option<&str> {
        match self {
            Self::Unknown(raw) => Some(raw),
            _ => None,
        }
    }

    /// 条件交集：`All` 为单位元；任一 Unknown 结果为 Unknown；Known 求交。
    pub fn intersect(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Unknown(a), Self::Unknown(b)) if a != b => Self::Unknown(format!("{a} && {b}")),
            (Self::Unknown(a), _) => Self::Unknown(a.clone()),
            (_, Self::Unknown(b)) => Self::Unknown(b.clone()),
            (Self::All, x) | (x, Self::All) => x.clone(),
            (Self::Known(a), Self::Known(b)) => Self::Known(a.intersection(b).cloned().collect()),
        }
    }

    /// 两个 Known 条件的并集；只在两边都已知时可用。
    pub fn union_known(&self, other: &Self) -> Option<BTreeSet<String>> {
        match (self, other) {
            (Self::Known(a), Self::Known(b)) => Some(a.union(b).cloned().collect()),
            (Self::All, _) | (_, Self::All) => None,
            _ => None,
        }
    }
}

/// 三值平台求值结果：仅对显式平台条件求值，不实现通用 cfg evaluator。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformTruth {
    True,
    False,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CondExpr {
    OsEq(String),
    OsNe(String),
    Unknown,
    And(Box<CondExpr>, Box<CondExpr>),
    Or(Box<CondExpr>, Box<CondExpr>),
}

impl PlatformCondition {
    /// 在指定平台上对原始 `@When[...]` 条件做三值求值。
    /// 支持 `os ==` / `os !=`、`&&`、`||` 与括号；非 os 条件与复杂表达式返回 Unknown。
    pub fn evaluate_on_platform(raw: Option<&str>, platform: &str) -> PlatformTruth {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return PlatformTruth::True;
        };
        let bodies = match split_tags(raw) {
            Some(v) => v,
            None => return PlatformTruth::Unknown,
        };
        let mut result = PlatformTruth::True;
        for body in bodies {
            let Ok(expr) = parse_ast(body) else {
                return PlatformTruth::Unknown;
            };
            result = truth_and(result, eval_ast(&expr, platform));
        }
        result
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

fn eval_ast(expr: &CondExpr, platform: &str) -> PlatformTruth {
    match expr {
        CondExpr::OsEq(v) => {
            if v == platform {
                PlatformTruth::True
            } else {
                PlatformTruth::False
            }
        }
        CondExpr::OsNe(v) => {
            if v != platform {
                PlatformTruth::True
            } else {
                PlatformTruth::False
            }
        }
        CondExpr::Unknown => PlatformTruth::Unknown,
        CondExpr::And(a, b) => truth_and(eval_ast(a, platform), eval_ast(b, platform)),
        CondExpr::Or(a, b) => truth_or(eval_ast(a, platform), eval_ast(b, platform)),
    }
}

fn split_tags(raw: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(after) = rest.strip_prefix("@When[") {
            let (body, remainder) = split_tag_body(after)?;
            out.push(body);
            rest = remainder;
        } else {
            // 条件必须是 @When[...] 标签；裸表达式保持 Unknown。
            return None;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

struct AstParser<'a> {
    src: &'a str,
    pos: usize,
}
impl<'a> AstParser<'a> {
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
    fn parse_expr(&mut self) -> Option<CondExpr> {
        let mut left = self.parse_term()?;
        while self.peek("||") {
            self.eat("||");
            let right = self.parse_term()?;
            left = CondExpr::Or(Box::new(left), Box::new(right));
        }
        Some(left)
    }
    fn parse_term(&mut self) -> Option<CondExpr> {
        let mut left = self.parse_factor()?;
        while self.peek("&&") {
            self.eat("&&");
            let right = self.parse_factor()?;
            left = CondExpr::And(Box::new(left), Box::new(right));
        }
        Some(left)
    }
    fn parse_factor(&mut self) -> Option<CondExpr> {
        self.skip_ws();
        if self.eat("(") {
            let inner = self.parse_expr()?;
            if !self.eat(")") {
                return None;
            }
            return Some(inner);
        }
        self.skip_ws();
        let start = self.pos;
        let ident = self.parse_ident()?;
        let atom;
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
            atom = if is_ne {
                CondExpr::OsNe(value)
            } else {
                CondExpr::OsEq(value)
            };
        } else {
            // 非 os 条件：只识别简单 `ident ==/!= "string"` 形态，结果固定 Unknown。
            if self.peek("==") {
                self.eat("==");
            } else if self.peek("!=") {
                self.eat("!=");
            } else {
                self.pos = start;
                return None;
            }
            let _ = self.parse_string()?;
            atom = CondExpr::Unknown;
        }
        Some(atom)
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
        // 避免把 `osx` 误当 os。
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

fn parse_ast(src: &str) -> Result<CondExpr, ()> {
    let mut p = AstParser::new(src);
    let expr = p.parse_expr().ok_or(())?;
    p.skip_ws();
    if p.pos != src.len() {
        return Err(());
    }
    // 保留纯 os == 组合用于 all 视图的集合求值；!= 与未知条件在 all 视图保持 Unknown。
    Ok(expr)
}

/// all 视图的集合求值：含 != 或非 os 条件的表达式不强行枚举补集，返回 None。
fn eval_set_ast(expr: &CondExpr) -> Option<BTreeSet<String>> {
    match expr {
        CondExpr::OsEq(v) => Some(BTreeSet::from([v.clone()])),
        CondExpr::OsNe(_) | CondExpr::Unknown => None,
        CondExpr::And(a, b) => {
            let av = eval_set_ast(a)?;
            let bv = eval_set_ast(b)?;
            Some(av.intersection(&bv).cloned().collect())
        }
        CondExpr::Or(a, b) => {
            let av = eval_set_ast(a)?;
            let bv = eval_set_ast(b)?;
            Some(av.union(&bv).cloned().collect())
        }
    }
}

/// 去掉 `@When[` 前缀后的内容，返回标签体与余下文本。
fn split_tag_body(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_string = !in_string,
            b'\\' if in_string => return None, // 不解释转义，直接判定未知
            b']' if !in_string => return Some((&input[..i], &input[i + 1..])),
            b'\n' | b'\r' if in_string => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(items: &[&str]) -> PlatformCondition {
        PlatformCondition::Known(items.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn unconditional_and_simple_platforms() {
        assert_eq!(PlatformCondition::evaluate(None), PlatformCondition::All);
        assert_eq!(
            PlatformCondition::evaluate(Some("  ")),
            PlatformCondition::All
        );
        assert_eq!(
            PlatformCondition::evaluate(Some("@When[os == \"Linux\"]")),
            known(&["Linux"])
        );
        assert_eq!(
            PlatformCondition::evaluate(Some("@When[ os == \"Windows\" ]")),
            known(&["Windows"])
        );
    }

    #[test]
    fn boolean_combinations_are_whitelisted() {
        assert_eq!(
            PlatformCondition::evaluate(Some("@When[os == \"Linux\" || os == \"Windows\"]")),
            known(&["Linux", "Windows"])
        );
        assert_eq!(
            PlatformCondition::evaluate(Some(
                "@When[(os == \"Linux\" || os == \"Windows\") && os == \"Linux\"]"
            )),
            known(&["Linux"])
        );
        assert_eq!(
            PlatformCondition::evaluate(Some("@When[os == \"Linux\" && os == \"Windows\"]")),
            PlatformCondition::Known(BTreeSet::new())
        );
        // 多个标签按合取处理
        assert_eq!(
            PlatformCondition::evaluate(Some(
                "@When[os == \"Linux\" || os == \"Windows\"] @When[os == \"Windows\"]"
            )),
            known(&["Windows"])
        );
    }

    #[test]
    fn complex_or_invalid_expressions_stay_unknown_with_raw() {
        for raw in [
            "@When[arch == \"arm64\"]",
            "@When[os != \"Linux\"]",
            "@When[os == \"Linux\" && arch == \"x86_64\"]",
            "@When[os == \"Linux\" ||]",
            "@When[os = \"Linux\"]",
            "@When[os == \"Li\\\"nux\"]",
            "os == \"Linux\"",
            "@When[os == \"Linux\"",
        ] {
            let got = PlatformCondition::evaluate(Some(raw));
            assert!(
                got.is_unknown(),
                "expected unknown for {raw:?}, got {got:?}"
            );
            assert_eq!(got.raw_unknown(), Some(raw));
        }
    }

    #[test]
    fn intersections_respect_all_empty_and_unknown() {
        let linux = known(&["Linux"]);
        let windows = known(&["Windows"]);
        assert_eq!(linux.intersect(&PlatformCondition::All), linux);
        assert!(linux.intersect(&windows).is_empty_known());
        assert_eq!(
            linux.intersect(&PlatformCondition::evaluate(Some("@When[arch == \"x\"]"))),
            PlatformCondition::Unknown("@When[arch == \"x\"]".into())
        );
    }

    #[test]
    fn three_value_platform_evaluation_supports_not_and_laws() {
        use super::PlatformTruth::*;
        assert_eq!(
            PlatformCondition::evaluate_on_platform(Some("@When[os != \"Windows\"]"), "Windows"),
            False
        );
        assert_eq!(
            PlatformCondition::evaluate_on_platform(Some("@When[os != \"Windows\"]"), "Linux"),
            True
        );
        assert_eq!(
            PlatformCondition::evaluate_on_platform(Some("@When[os != \"Windows\"]"), "macOS"),
            True
        );
        // false && unknown = false; true && unknown = unknown
        assert_eq!(
            PlatformCondition::evaluate_on_platform(
                Some("@When[os == \"Linux\" && arch == \"arm64\"]"),
                "Windows"
            ),
            False
        );
        assert_eq!(
            PlatformCondition::evaluate_on_platform(
                Some("@When[os == \"Linux\" && arch == \"arm64\"]"),
                "Linux"
            ),
            Unknown
        );
        // true || unknown = true; false || unknown = unknown
        assert_eq!(
            PlatformCondition::evaluate_on_platform(
                Some("@When[os == \"Linux\" || arch == \"arm64\"]"),
                "Linux"
            ),
            True
        );
        assert_eq!(
            PlatformCondition::evaluate_on_platform(
                Some("@When[os == \"Linux\" || arch == \"arm64\"]"),
                "Windows"
            ),
            Unknown
        );
        assert_eq!(
            PlatformCondition::evaluate_on_platform(
                Some("@When[cjgui_ohos_slider_capture == \"on\"]"),
                "Linux"
            ),
            Unknown
        );
        // all 视图不能强行枚举 != 的补集
        assert!(PlatformCondition::evaluate(Some("@When[os != \"Windows\"]")).is_unknown());
        assert_eq!(
            PlatformCondition::evaluate_on_platform(
                Some("@When[os != \"Windows\"] @When[os == \"Linux\"]"),
                "Linux"
            ),
            True
        );
        assert_eq!(
            PlatformCondition::evaluate_on_platform(
                Some("@When[os != \"Windows\"] @When[os == \"Linux\"]"),
                "Windows"
            ),
            False
        );
    }
}
