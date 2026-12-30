use gitnexus_cangjie::graph::{inspect_cangjie_project, EdgeKind};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn one<T>(v: &[T]) -> Option<&T> {
    if let [x] = v {
        Some(x)
    } else {
        None
    }
}
fn relative(root: &Path, v: &Value) -> Result<std::path::PathBuf> {
    let file = root
        .join(v.as_str().ok_or("missing path")?)
        .canonicalize()?;
    if !file.starts_with(root) {
        return Err("path outside manifest directory".into());
    }
    Ok(file)
}

// 只接受可逐项核对的定宽标量签名。指针只支持单层且仅指向标量或 void/Unit；
// C 的 int/long/size_t、结构体、typedef 别名、双指针、函数指针与变参均不猜。
pub(crate) fn scalar(t: &str, cj: bool) -> Option<&'static str> {
    match (t.trim(), cj) {
        ("Int8", true) | ("int8_t", false) => Some("i8"),
        ("UInt8", true) | ("uint8_t", false) => Some("u8"),
        ("Int16", true) | ("int16_t", false) => Some("i16"),
        ("UInt16", true) | ("uint16_t", false) => Some("u16"),
        ("Int32", true) | ("int32_t", false) => Some("i32"),
        ("UInt32", true) | ("uint32_t", false) => Some("u32"),
        ("Int64", true) | ("int64_t", false) => Some("i64"),
        ("UInt64", true) | ("uint64_t", false) => Some("u64"),
        ("Float32", true) | ("float", false) => Some("f32"),
        ("Float64", true) | ("double", false) => Some("f64"),
        ("Bool", true) | ("bool", false) => Some("bool"),
        // void/Unit 仅在返回类型或单层指针内合法；值参数位置由签名解析拒绝。
        ("Unit", true) | ("void", false) => Some("void"),
        _ => None,
    }
}

/// 解析仓颉类型 token：定宽标量或单层 `CPointer<标量|Unit>`。
/// 嵌套 `CPointer<CPointer<T>>`、结构体与别名一律 None。
fn cangjie_type(t: &str, allow_void_value: bool) -> Option<String> {
    let t = t.trim();
    if let Some(inner) = t
        .strip_prefix("CPointer<")
        .and_then(|rest| rest.strip_suffix('>'))
    {
        let inner = inner.trim();
        if inner.is_empty() || inner.contains(['<', '>']) {
            return None;
        }
        let mapped = scalar(inner, true)?;
        // 仓颉 CPointer<T> 不接受 const 限定；canonical 明确为 ptr(T)，
        // 与 C 的 const T*（cptr(T)）区分，避免把只读指针与可写指针误判为同构。
        return Some(format!("ptr({mapped})"));
    }
    if t.contains(['<', '>']) {
        return None;
    }
    let mapped = scalar(t, true)?;
    if mapped == "void" && !allow_void_value {
        return None;
    }
    Some(mapped.to_string())
}

enum CTypeToken {
    Word(String),
    Star,
}

/// 解析 C/ObjC 参数或返回类型文本。
/// 只接受单个定宽标量/void、显式 const 限定、至多一层 `*` 与可选参数名；
/// 多词基础类型、typedef 别名、双指针、括号/数组/函数指针与变参全部 None。
fn c_type(t: &str, allow_void_value: bool) -> Option<String> {
    let mut tokens: Vec<CTypeToken> = Vec::new();
    let mut chars = t.trim().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '*' {
            chars.next();
            tokens.push(CTypeToken::Star);
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut word = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_alphanumeric() || c == '_' {
                    word.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(CTypeToken::Word(word));
            continue;
        }
        // 括号、数组下标、逗号、省略号等复杂声明直接拒绝。
        return None;
    }
    if tokens.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    let mut saw_const = false;
    while matches!(tokens.get(idx), Some(CTypeToken::Word(w)) if w == "const") {
        saw_const = true;
        idx += 1;
    }
    let base = match tokens.get(idx)? {
        CTypeToken::Word(w) => w.clone(),
        CTypeToken::Star => return None,
    };
    idx += 1;
    // 支持 `uint32_t const *p` 形式的后置 const；其它限定词（volatile 等）不猜。
    if matches!(tokens.get(idx), Some(CTypeToken::Word(w)) if w == "const") {
        saw_const = true;
        idx += 1;
    }
    let mut stars = 0usize;
    while matches!(tokens.get(idx), Some(CTypeToken::Star)) {
        stars += 1;
        idx += 1;
    }
    if stars > 1 {
        return None;
    }
    if let Some(tok) = tokens.get(idx) {
        match tok {
            // 单层指针后可跟参数名；`T * const p` 等指针本身限定保守拒绝。
            CTypeToken::Word(w) if !w.is_empty() && w != "const" => idx += 1,
            _ => return None,
        }
    }
    if idx != tokens.len() {
        return None;
    }
    let mapped = scalar(&base, false)?;
    if stars == 1 {
        // 指针 pointee 的 const 限定必须保留：const T* 与 T* 在签名核对时
        // 视为不同（仓颉 CPointer<T> 只匹配 T*），避免把 const 声明伪装成匹配。
        return Some(if saw_const {
            format!("cptr({mapped})")
        } else {
            format!("ptr({mapped})")
        });
    }
    if mapped == "void" && !allow_void_value {
        return None;
    }
    Some(mapped.to_string())
}

pub(crate) fn signature(ret: &str, list: &str, cj: bool) -> Option<String> {
    let inner = list.trim().strip_prefix('(')?.strip_suffix(')')?.trim();
    let ret_ty = if cj {
        cangjie_type(ret, true)?
    } else {
        c_type(ret, true)?
    };
    let mut args = Vec::new();
    if inner.is_empty() {
        // 仓颉空参数列表 `()` 合法；C/ObjC 裸 `()` 不视为已证明 `(void)`。
        if !cj {
            return None;
        }
    } else if !cj && inner == "void" {
        // C/ObjC 显式 `(void)` 才是零参数兼容证明。
    } else {
        for arg in inner.split(',') {
            let parsed = if cj {
                cangjie_type(arg.split_once(':')?.1, false)?
            } else {
                c_type(arg, false)?
            };
            args.push(parsed);
        }
    }
    Some(format!("{}({})", ret_ty, args.join(",")))
}

/// 词法收集宏定义名（跳过注释与字符串、处理反斜杠续行），不展开宏。
/// 用于在扫描范围内共享“哪些标识符是宏”的证据：跨头文件宏（DROP/PTR 等）
/// 会让声明/调用/参数的真实形状不可证明，必须保守降级。
pub(crate) fn collect_macro_names(source: &str) -> Vec<String> {
    directive_text(source)
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            // 同时识别预处理指令的替代拼写，避免把宏当作普通参数名。
            let rest = line
                .strip_prefix('#')
                .or_else(|| line.strip_prefix("%:"))
                .or_else(|| line.strip_prefix("??="))?
                .trim_start()
                .strip_prefix("define")?;
            if !rest.starts_with(char::is_whitespace) {
                return None;
            }
            let name = rest
                .trim_start()
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .next()?;
            (!name.is_empty()).then(|| name.to_owned())
        })
        .collect()
}

// 先拼接物理行（标识符也可能被拆开），再把注释替换成空白，保留字面量边界。
fn directive_text(source: &str) -> String {
    // 保留普通引号供 include/import 提取路径，raw 字符串始终屏蔽。
    scan_preprocessor(source, true).0
}

// pragma 可独立于声明出现，函数体内的局部 extern 也会受链接名重写影响。
fn renamed_targets(source: &str, names: &HashSet<String>) -> HashSet<String> {
    let mut renamed = HashSet::new();
    for line in directive_text(source).lines() {
        let line = line.trim_start();
        let Some(rest) = line
            .strip_prefix('#')
            .or_else(|| line.strip_prefix("%:"))
            .or_else(|| line.strip_prefix("??="))
        else {
            continue;
        };
        let mut tokens = rest.split_whitespace();
        if tokens.next() == Some("pragma") && tokens.next() == Some("redefine_extname") {
            renamed.extend(
                tokens
                    .take(2)
                    .filter(|name| names.contains(*name))
                    .map(str::to_owned),
            );
        }
    }
    renamed
}

fn symbol_renamed(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|t| matches!(t, "asm" | "__asm" | "__asm__" | "alias"))
}

/// 判断 declarator 是否真的是函数声明（至多一层指针返回值），返回
/// (function_declarator, return_ptr, 标识符节点)。局部函数指针变量
/// `int32_t (*cj_push)(int32_t)` 的 declarator 是 parenthesized_declarator，
/// 不满足该形状，必须按间接/变量处理而不是直接调用证据。
macro_rules! genuine_function_declarator {
    ($decl:expr) => {{
        let mut func_decl = $decl;
        let mut return_ptr = 0usize;
        let mut valid = true;
        while func_decl.kind() == "pointer_declarator" {
            return_ptr += 1;
            if return_ptr > 1 {
                valid = false;
                break;
            }
            match func_decl.child_by_field_name("declarator") {
                Some(inner) => func_decl = inner,
                None => {
                    valid = false;
                    break;
                }
            }
        }
        if valid && func_decl.kind() == "function_declarator" {
            match func_decl.child_by_field_name("declarator") {
                Some(ident) if ident.kind() == "identifier" => Some((func_decl, return_ptr, ident)),
                _ => None,
            }
        } else {
            None
        }
    }};
}

/// 单文件 partial parse 诊断与按名称隔离的结果。
/// 文件级语法错误只记录位置；只有目标声明自身受影响、目标名称落入 ERROR/MISSING
/// 区域、或目标在坏文件中没有干净声明可核验时才阻断该名称。
pub(crate) struct NativeIndexOutcome {
    pub(crate) facts: HashMap<String, Vec<Value>>,
    /// @C 导出目标的原生调用点 / extern 声明 / 宏包装证据；与声明事实隔离。
    pub(crate) references: HashMap<String, Vec<Value>>,
    pub(crate) name_errors: HashMap<String, String>,
    pub(crate) parse_errors: Vec<Value>,
    pub(crate) parse_error_count: usize,
}

/// 跳过注释与字符串/字符字面量后收集目标 token 出现位置（行号）。
/// 只用于坏文件中目标可能被吞掉的保守检测，不承担完整 C 词法分析。
fn code_token_occurrences(source: &str, names: &HashSet<String>) -> HashMap<String, Vec<usize>> {
    let bytes = source.as_bytes();
    let mut out: HashMap<String, Vec<usize>> = HashMap::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut state = 0u8; // 0 代码，1 行注释，2 块注释，3 字符串，4 字符
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            if state == 1 || state == 4 || state == 3 {
                state = 0;
            }
            i += 1;
            continue;
        }
        match state {
            0 => {
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    state = 1;
                    i += 2;
                    continue;
                }
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    state = 2;
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = 3;
                    i += 1;
                    continue;
                }
                if b == b'\'' {
                    state = 4;
                    i += 1;
                    continue;
                }
                if b.is_ascii_alphabetic() || b == b'_' {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                    if let Ok(tok) = std::str::from_utf8(&bytes[start..i]) {
                        if names.contains(tok) {
                            out.entry(tok.to_string()).or_default().push(line);
                        }
                    }
                    continue;
                }
            }
            1 => {
                if b == b'\n' {
                    state = 0;
                }
            }
            2 => {
                if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    state = 0;
                    i += 2;
                    continue;
                }
            }
            3 => {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = 0;
                }
            }
            4 => {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'\'' {
                    state = 0;
                }
            }
            _ => {}
        }
        i += 1;
        let _ = b;
    }
    out
}

fn identifier_tokens_in(source: &str, names: &HashSet<String>) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if let Ok(tok) = std::str::from_utf8(&bytes[start..i]) {
                if names.contains(tok) && !out.iter().any(|v| v == tok) {
                    out.push(tok.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

fn overlaps_parse_error(
    start: usize,
    end: usize,
    errors: &[(usize, usize, usize, usize, String)],
) -> Option<(usize, usize)> {
    errors.iter().find_map(|(es, ee, line, col, _)| {
        let missing = es == ee;
        let hit = if missing {
            start <= *es && *es <= end
        } else {
            start < *ee && *es < end
        };
        hit.then_some((*line, *col))
    })
}

/// 跳过注释与字符串/字符字面量后收集代码区中的目标 token（不去重顺序）。
fn code_identifiers(text: &str, names: &HashSet<String>) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut state = 0u8; // 0 代码，1 行注释，2 块注释，3 字符串，4 字符
    while i < bytes.len() {
        let b = bytes[i];
        match state {
            0 => {
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    state = 1;
                    i += 2;
                    continue;
                }
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    state = 2;
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = 3;
                    i += 1;
                    continue;
                }
                if b == b'\'' {
                    state = 4;
                    i += 1;
                    continue;
                }
                if b.is_ascii_alphabetic() || b == b'_' {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                    if let Ok(tok) = std::str::from_utf8(&bytes[start..i]) {
                        if names.contains(tok) && !out.iter().any(|v| v == tok) {
                            out.push(tok.to_string());
                        }
                    }
                    continue;
                }
                i += 1;
            }
            1 => {
                i += 1;
                if b == b'\n' {
                    state = 0;
                }
            }
            2 => {
                if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    state = 0;
                    i += 2;
                    continue;
                }
                i += 1;
            }
            3 => {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                i += 1;
                if b == b'"' || b == b'\n' {
                    state = 0;
                }
            }
            4 => {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                i += 1;
                if b == b'\'' || b == b'\n' {
                    state = 0;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn contains_code_identifier(text: &str, names: &HashSet<String>) -> bool {
    !code_identifiers(text, names).is_empty()
}

fn is_header_file_for_binding(path: &str) -> bool {
    path.rsplit('.').next().is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "h" | "hpp" | "hh" | "hxx"
        )
    })
}

fn is_cpp_source_file(path: &str) -> bool {
    path.rsplit('.').next().is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx"
        )
    })
}

fn platform_for_macro(name: &str) -> Option<&'static str> {
    match name {
        "_WIN32" | "_WIN64" | "WIN32" | "__WINDOWS__" => Some("Windows"),
        "__linux__" | "__linux" | "linux" => Some("Linux"),
        "__APPLE__" | "__MACH__" | "TARGET_OS_OSX" | "__MACOSX__" => Some("macOS"),
        "__OHOS__" | "__HARMONYOS__" => Some("OHOS"),
        _ => None,
    }
}

const KNOWN_PLATFORMS: [&str; 4] = ["Windows", "Linux", "macOS", "OHOS"];

#[derive(Clone, Debug)]
enum CondVal {
    All,
    Set(BTreeSet<&'static str>),
    Unknown,
}

fn macro_cond(name: &str, is_cpp: bool) -> CondVal {
    if let Some(platform) = platform_for_macro(name) {
        return CondVal::Set(std::iter::once(platform).collect());
    }
    if name == "__cplusplus" {
        // 纯 __cplusplus 包装在透明判断中跳过；组合表达式里仅按文件语言求值，
        // C 文件无法证明该分支是否参与编译，保守返回 Unknown。
        return if is_cpp {
            CondVal::All
        } else {
            CondVal::Unknown
        };
    }
    CondVal::Unknown
}

fn cond_not(value: CondVal) -> CondVal {
    match value {
        CondVal::Set(set) => {
            let out: BTreeSet<&'static str> = KNOWN_PLATFORMS
                .iter()
                .copied()
                .filter(|p| !set.contains(p))
                .collect();
            if out.is_empty() {
                CondVal::Unknown
            } else {
                CondVal::Set(out)
            }
        }
        _ => CondVal::Unknown,
    }
}

fn cond_and(a: CondVal, b: CondVal) -> CondVal {
    match (a, b) {
        (CondVal::All, other) | (other, CondVal::All) => other,
        (CondVal::Set(a), CondVal::Set(b)) => {
            let out: BTreeSet<&'static str> = a.intersection(&b).copied().collect();
            if out.is_empty() {
                // 条件自相矛盾，不能冒充已知平台集合。
                CondVal::Unknown
            } else {
                CondVal::Set(out)
            }
        }
        _ => CondVal::Unknown,
    }
}

fn cond_or(a: CondVal, b: CondVal) -> CondVal {
    match (a, b) {
        (CondVal::All, _) | (_, CondVal::All) => CondVal::All,
        (CondVal::Set(a), CondVal::Set(b)) => CondVal::Set(a.union(&b).copied().collect()),
        _ => CondVal::Unknown,
    }
}

#[derive(Clone, Debug)]
enum CondTok {
    Ident(String),
    And,
    Or,
    Not,
    LParen,
    RParen,
    Other,
}

fn tokenize_cond(expr: &str) -> Vec<CondTok> {
    let chars: Vec<char> = expr.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(CondTok::Ident(chars[start..i].iter().collect()));
            continue;
        }
        if c == '&' && i + 1 < chars.len() && chars[i + 1] == '&' {
            out.push(CondTok::And);
            i += 2;
            continue;
        }
        if c == '|' && i + 1 < chars.len() && chars[i + 1] == '|' {
            out.push(CondTok::Or);
            i += 2;
            continue;
        }
        out.push(match c {
            '!' => CondTok::Not,
            '(' => CondTok::LParen,
            ')' => CondTok::RParen,
            _ => CondTok::Other,
        });
        i += 1;
    }
    out
}

struct CondParser {
    tokens: Vec<CondTok>,
    pos: usize,
    is_cpp: bool,
}

impl CondParser {
    fn peek(&self) -> Option<&CondTok> {
        self.tokens.get(self.pos)
    }
    fn parse_or(&mut self) -> CondVal {
        let mut left = self.parse_and();
        while matches!(self.peek(), Some(CondTok::Or)) {
            self.pos += 1;
            let right = self.parse_and();
            left = cond_or(left, right);
        }
        left
    }
    fn parse_and(&mut self) -> CondVal {
        let mut left = self.parse_unary();
        while matches!(self.peek(), Some(CondTok::And)) {
            self.pos += 1;
            let right = self.parse_unary();
            left = cond_and(left, right);
        }
        left
    }
    fn parse_unary(&mut self) -> CondVal {
        if matches!(self.peek(), Some(CondTok::Not)) {
            self.pos += 1;
            return cond_not(self.parse_unary());
        }
        self.parse_primary()
    }
    fn parse_primary(&mut self) -> CondVal {
        match self.peek().cloned() {
            Some(CondTok::LParen) => {
                self.pos += 1;
                let inner = self.parse_or();
                if matches!(self.peek(), Some(CondTok::RParen)) {
                    self.pos += 1;
                } else {
                    return CondVal::Unknown;
                }
                inner
            }
            Some(CondTok::Ident(ident)) => {
                self.pos += 1;
                if ident == "defined" {
                    let paren = matches!(self.peek(), Some(CondTok::LParen));
                    if paren {
                        self.pos += 1;
                    }
                    let name = match self.peek().cloned() {
                        Some(CondTok::Ident(name)) => {
                            self.pos += 1;
                            name
                        }
                        _ => return CondVal::Unknown,
                    };
                    if paren {
                        if matches!(self.peek(), Some(CondTok::RParen)) {
                            self.pos += 1;
                        } else {
                            return CondVal::Unknown;
                        }
                    }
                    macro_cond(&name, self.is_cpp)
                } else {
                    macro_cond(&ident, self.is_cpp)
                }
            }
            Some(CondTok::Other) => {
                self.pos += 1;
                CondVal::Unknown
            }
            _ => CondVal::Unknown,
        }
    }
}

fn eval_cond_expr(expr: &str, is_cpp: bool) -> CondVal {
    let tokens = tokenize_cond(expr);
    if tokens.is_empty() {
        return CondVal::Unknown;
    }
    let mut parser = CondParser {
        tokens,
        pos: 0,
        is_cpp,
    };
    let value = parser.parse_or();
    if parser.pos != parser.tokens.len() {
        CondVal::Unknown
    } else {
        value
    }
}

fn eval_preproc_directive(line: &str, is_cpp: bool) -> CondVal {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("#ifdef") {
        return macro_cond(rest.trim(), is_cpp);
    }
    if let Some(rest) = trimmed.strip_prefix("#ifndef") {
        return cond_not(macro_cond(rest.trim(), is_cpp));
    }
    if trimmed.starts_with("#elif") || trimmed.starts_with("#else") {
        // #elif/#else 依赖前序分支取反，不做完整 cfg 求值，保守保持 unknown。
        return CondVal::Unknown;
    }
    if let Some(rest) = trimmed.strip_prefix("#if") {
        return eval_cond_expr(rest.trim(), is_cpp);
    }
    CondVal::Unknown
}

/// 合并以反斜杠续行的指令，返回完整逻辑预处理行（仅第一条指令，不吞掉分支体）。
fn logical_preproc_lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        let current = pending.take().unwrap_or_default();
        let piece = if current.is_empty() {
            line.trim_start()
        } else {
            line.trim()
        };
        let trimmed_end = piece.trim_end();
        if let Some(prefix) = trimmed_end.strip_suffix('\\') {
            let mut joined = current;
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(prefix.trim_end());
            pending = Some(joined);
        } else {
            let mut joined = current;
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(trimmed_end);
            let joined = joined.trim().to_string();
            if !joined.is_empty() {
                out.push(joined);
            }
        }
    }
    if let Some(rest) = pending {
        let rest = rest.trim().to_string();
        if !rest.is_empty() {
            out.push(rest);
        }
    }
    out
}

/// 仅把标准 include guard、纯 __cplusplus linkage 包装视为透明外层。
/// 复合表达式、反斜杠续行组合、`#ifndef __cplusplus` 与 C 文件中的
/// `__cplusplus` 分支一律不透明，必须保留条件并保守求值。
fn is_transparent_preproc(
    kind: &str,
    text: &str,
    is_cpp: bool,
    outer_header: bool,
    definitions: &HashMap<String, usize>,
) -> bool {
    if !matches!(kind, "preproc_ifdef" | "preproc_if" | "preproc_elif") {
        return false;
    }
    let lines = logical_preproc_lines(text);
    let Some(first) = lines.first() else {
        return false;
    };
    if let Some(rest) = first.strip_prefix("#ifndef") {
        let guard = rest.trim();
        // guard 自己占用一次定义。其他文件也定义它时无法证明声明可见。
        if outer_header
            && definitions.get(guard).copied().unwrap_or(0) <= 1
            && ["_H", "_HH", "_HPP", "_HXX"].iter().any(|suffix| {
                guard
                    .trim_end_matches('_')
                    .to_ascii_uppercase()
                    .ends_with(suffix)
            })
            && platform_for_macro(guard).is_none()
            && guard.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
            && lines
                .get(1)
                .is_some_and(|l| l.strip_prefix("#define").map(str::trim) == Some(guard))
        {
            return true;
        }
    }
    is_cpp && cplusplus_only_condition(first)
}

/// 只接受纯正 `#ifdef __cplusplus` / `#if defined(__cplusplus)` 包装；
/// 任何组合表达式、续行拼接或否定义都不透明。
fn cplusplus_only_condition(line: &str) -> bool {
    let trimmed = line.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let directive = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    if directive == "#ifdef" {
        return rest == "__cplusplus";
    }
    if directive != "#if" {
        return false;
    }
    match tokenize_cond(rest).as_slice() {
        [CondTok::Ident(a), CondTok::LParen, CondTok::Ident(b), CondTok::RParen] => {
            a == "defined" && b == "__cplusplus"
        }
        [CondTok::Ident(a), CondTok::Ident(b)] => a == "defined" && b == "__cplusplus",
        _ => false,
    }
}

fn preproc_directive_line(text: &str) -> String {
    logical_preproc_lines(text)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// 组合祖先预处理条件：逐个求交；unknown、矛盾交集或 #else/#elif 都保持 unknown。
fn preproc_context(
    directives: &[String],
    is_cpp: bool,
) -> (Option<String>, &'static str, Option<Vec<String>>) {
    if directives.is_empty() {
        return (None, "all", None);
    }
    let condition = Some(directives.join(" && "));
    let mut combined: Option<BTreeSet<&'static str>> = None;
    let mut unknown = false;
    for line in directives {
        match eval_preproc_directive(line, is_cpp) {
            CondVal::All => {}
            CondVal::Set(set) => {
                combined = Some(match combined {
                    None => set,
                    Some(cur) => cur.intersection(&set).copied().collect(),
                });
                if combined.as_ref().is_some_and(|set| set.is_empty()) {
                    unknown = true;
                    break;
                }
            }
            CondVal::Unknown => {
                unknown = true;
                break;
            }
        }
    }
    if unknown {
        return (condition, "unknown", None);
    }
    match combined {
        Some(set) if !set.is_empty() => {
            let platforms = set.into_iter().map(str::to_string).collect();
            (condition, "known", Some(platforms))
        }
        Some(_) => (condition, "unknown", None),
        None => (condition, "all", None),
    }
}

macro_rules! outer_guard {
    ($node:expr,$file:expr,$source:expr)=>{{
        // 允许文件开头的 include 和注释，拒绝已有定义、嵌套条件和互斥分支。
        is_header_file_for_binding($file) && $node.parent().is_some_and(|p|p.kind()=="translation_unit")
        && $node.child_by_field_name("alternative").is_none()
        && directive_text(&$source[..$node.start_byte()]).lines().all(|l|l.trim().is_empty() || l.trim_start().starts_with("#include "))
        && directive_text(&$source[$node.end_byte()..]).trim().is_empty()
    }};
}
macro_rules! ancestor_preproc_context {
    ($node:expr, $source:expr, $is_cpp:expr,$file:expr,$definitions:expr) => {{
        let mut directives: Vec<String> = Vec::new();
        let mut cur = $node.parent();
        while let Some(anc) = cur {
            let kind = anc.kind();
            if matches!(
                kind,
                "preproc_ifdef" | "preproc_if" | "preproc_elif" | "preproc_else"
            ) {
                let text = anc.utf8_text($source.as_bytes()).unwrap_or("");
                if !is_transparent_preproc(
                    kind,
                    text,
                    $is_cpp,
                    outer_guard!(anc, $file, $source),
                    $definitions,
                ) {
                    let line = preproc_directive_line(text);
                    if !line.is_empty() {
                        directives.push(line);
                    }
                }
            }
            cur = anc.parent();
        }
        directives.reverse();
        preproc_context(&directives, $is_cpp)
    }};
}

/// 从声明/函数定义子节点拼接返回类型文本（含 const 等 type_qualifier），跳过存储类修饰。
macro_rules! return_type_text {
    ($node:expr, $decl_start:expr, $source:expr) => {{
        let mut parts: Vec<String> = Vec::new();
        let mut cursor = $node.walk();
        for child in $node.children(&mut cursor) {
            if child.start_byte() >= $decl_start {
                break;
            }
            let kind = child.kind();
            if matches!(
                kind,
                "storage_class_specifier"
                    | "comment"
                    | "attribute_specifier"
                    | "function_specifier"
                    | "ms_declspec_modifier"
            ) {
                continue;
            }
            if let Ok(text) = child.utf8_text($source.as_bytes()) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }};
}

/// 沿 declarator 字段/括号节点找到最内层标识符名称。
macro_rules! declarator_name {
    ($decl:expr, $source:expr) => {{
        let mut cur = $decl;
        let mut found: Option<String> = None;
        let mut guard = 0usize;
        while guard < 16 {
            guard += 1;
            if matches!(cur.kind(), "identifier" | "field_identifier") {
                found = cur
                    .utf8_text($source.as_bytes())
                    .ok()
                    .map(|s| s.to_string());
                break;
            }
            if let Some(child) = cur.child_by_field_name("declarator") {
                cur = child;
                continue;
            }
            if cur.kind() == "parenthesized_declarator" {
                if let Some(child) = cur.named_child(0) {
                    cur = child;
                    continue;
                }
            }
            if matches!(
                cur.kind(),
                "pointer_declarator"
                    | "function_declarator"
                    | "array_declarator"
                    | "reference_declarator"
            ) {
                if let Some(child) = cur.named_child(0) {
                    cur = child;
                    continue;
                }
            }
            break;
        }
        found
    }};
}

/// 收集子树中的目标标识符（仅 AST identifier 节点，自动忽略注释与字符串内容）。
macro_rules! subtree_target_identifiers {
    ($node:expr, $source:expr, $names:expr) => {{
        let mut found: Vec<(String, usize, usize)> = Vec::new();
        let mut stack = vec![$node];
        while let Some(cur) = stack.pop() {
            if matches!(cur.kind(), "identifier" | "field_identifier") {
                if let Ok(text) = cur.utf8_text($source.as_bytes()) {
                    if $names.contains(text) {
                        let item = (
                            text.to_string(),
                            cur.start_position().row + 1,
                            cur.start_position().column + 1,
                        );
                        if !found
                            .iter()
                            .any(|(n, l, c)| n == &item.0 && *l == item.1 && *c == item.2)
                        {
                            found.push(item);
                        }
                    }
                }
                continue;
            }
            stack.extend(cur.named_children(&mut cur.walk()));
        }
        found
    }};
}

// ── 有界 typedef 别名提取与 ABI 展开 ───────────────────────────────────────
// 只展开同文件与项目内本地双引号 include 闭包中的显式、非宏、非条件 typedef：
// - 条件编译（非透明 include guard / __cplusplus 以外的 preproc_if*）、宏展开/宏生成、
//   不同定义冲突一律中毒（Rejected），绝不展开；
// - 非定宽底层类型的普通 C enum 底层 signedness/宽度依实现而定，标记 UnscopedEnum，
//   保持 unverified 并给出 c_enum_underlying_type_abi_unknown，绝不猜成 i32；
// - 双指针（含指针 typedef 再叠 *）、结构体/联合体/函数指针/ObjC Block 一律拒绝。
const MAX_TYPEDEF_INCLUDE_DEPTH: usize = 4;
const MAX_TYPEDEF_CHAIN_HOPS: usize = 8;
const MAX_TYPEDEF_INCLUDE_FILES: usize = 128;
const MAX_TYPEDEF_INCLUDE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TYPEDEF_SINGLE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const C_ENUM_ABI_UNKNOWN_REASON: &str = "c_enum_underlying_type_abi_unknown";

#[derive(Clone, Debug, PartialEq, Eq)]
enum RawTypedefKind {
    Base {
        base_name: String,
        is_const: bool,
        stars: usize,
        /// enum 定义保留 canonical tag / 匿名定义位置身份，防止不同 enum 定义在去重时被合并。
        identity: Option<String>,
    },
    UnscopedEnum,
    Unsupported,
    ConditionalOrMacro,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TypedefValue {
    /// 标量 typedef（ptr_depth=0）或单层指针 typedef（ptr_depth=1）。
    Ty {
        scalar: &'static str,
        base_const: bool,
        ptr_depth: u8,
    },
    UnscopedEnum,
    Rejected,
}

fn fixed_enum_scalar(t: &str) -> Option<&'static str> {
    match scalar(t.trim(), false) {
        Some(s @ ("i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64")) => Some(s),
        _ => None,
    }
}

fn is_native_header_path(path: &str) -> bool {
    path.rsplit('.').next().is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "h" | "hpp" | "hh" | "hxx"
        )
    })
}

/// 词法收集文件内字面量双引号 `#include "..."` / `#import "..."` 路径。
/// 允许 `#include"types.h"`（`include`/`import` 与 `"` 之间零空白）；
/// 复用 `directive_text` 跳过注释并拼接续行；忽略 `<...>` 系统头与宏路径 include。
fn local_quoted_includes(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in directive_text(source).lines() {
        let mut rest = line.trim_start();
        for prefix in ["#", "%:", "??="] {
            if let Some(r) = rest.strip_prefix(prefix) {
                rest = r.trim_start();
                break;
            }
        }
        let after = rest
            .strip_prefix("include")
            .or_else(|| rest.strip_prefix("import"));
        let Some(after) = after else {
            continue;
        };
        // 不强制空白：`"` 本身即非标识符字符，可区分 `include` 与 `include_next`/`includefoo`。
        let after = after.trim_start();
        let Some(quoted) = after.strip_prefix('"') else {
            continue;
        };
        if let Some(end) = quoted.find('"') {
            let inner = &quoted[..end];
            if !inner.is_empty() && !inner.contains(['\0', '\n', '\\']) && inner.len() <= 1024 {
                out.push(inner.to_string());
            }
        }
    }
    out
}

/// 保留逻辑父目录，尤其不能折叠 link/..：系统必须先跟随符号链接再回到上级。
/// 词法深度仅过滤明显的越界，实际读取前仍须 canonicalize 并检查根目录。
fn normalize_logical_rel(parent_logical_dir: &Path, inc: &Path) -> Option<String> {
    let joined = parent_logical_dir.join(inc);
    let mut depth = 0usize;
    let mut logical = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Normal(_) => depth += 1,
            Component::CurDir => continue,
            Component::ParentDir => depth = depth.checked_sub(1)?,
            Component::RootDir | Component::Prefix(_) => return None,
        }
        logical.push(comp);
    }
    (!logical.as_os_str().is_empty()).then(|| logical.to_string_lossy().replace('\\', "/"))
}

/// 在项目 root 内按词法收集本地双引号 include 闭包（含传递闭包）的新鲜度跟踪相对路径。
/// 严格限制读取 canonical root 内的文件，但会把“尚未存在”的候选头相对路径也记录进返回列表，
/// 保证后续创建/删除/修改任一 include 依赖都会改变 `native_snapshot_stamp`。
/// 返回 `(路径列表, 是否触及预算上限)`：一旦触及文件数/字节数/深度/路径数预算，第二个值为 `true`，
/// 由调用方阻止确认，绝不静默丢弃依赖后继续确认。
pub(crate) fn collect_local_typedef_headers(root: &Path, files: &[String]) -> (Vec<String>, bool) {
    let Ok(canonical_root) = root.canonicalize() else {
        return (Vec::new(), true);
    };
    const FRESH_MAX_FILES: usize = 256;
    const FRESH_MAX_BYTES: u64 = 12 * 1024 * 1024;
    const FRESH_MAX_DEPTH: usize = 32;
    const FRESH_MAX_PATHS: usize = 4096;

    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut seen_logical: HashSet<String> = HashSet::new();
    for f in files {
        let norm = normalize_logical_rel(Path::new(""), Path::new(f));
        if let Some(rel) = norm {
            if seen_logical.insert(rel.clone()) {
                queue.push_back((rel, 0));
            }
        }
    }
    let mut found = BTreeSet::new();
    let mut remaining_bytes = FRESH_MAX_BYTES;
    let mut loaded_count = 0usize;
    let mut limited = false;

    while let Some((rel, depth)) = queue.pop_front() {
        let abs_logical = canonical_root.join(&rel);
        let Ok(meta) = fs::metadata(&abs_logical) else {
            // 文件不存在（可能后续被创建）：路径保留在 found 中由 stamp_for 记录 missing 标记。
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(canon) = abs_logical.canonicalize() else {
            continue;
        };
        if !canon.starts_with(&canonical_root) {
            continue;
        }
        if meta.len() > MAX_TYPEDEF_SINGLE_FILE_BYTES
            || loaded_count >= FRESH_MAX_FILES
            || meta.len() > remaining_bytes
        {
            // 预算耗尽：不能静默漏掉后续依赖，标记 limited 阻止确认。
            limited = true;
            continue;
        }
        let Ok(text) = fs::read_to_string(&canon) else {
            continue;
        };
        remaining_bytes = remaining_bytes.saturating_sub(meta.len());
        loaded_count += 1;

        let parent_logical = Path::new(&rel)
            .parent()
            .unwrap_or(Path::new(""))
            .to_path_buf();
        for inc in local_quoted_includes(&text) {
            let Some(inc_rel) = normalize_logical_rel(&parent_logical, Path::new(&inc)) else {
                continue;
            };
            // 先把依赖路径本身（即使文件当前不存在或超出文件数预算）放入 found 供 stamp 哈希。
            if found.len() < FRESH_MAX_PATHS || found.contains(&inc_rel) {
                found.insert(inc_rel.clone());
            } else {
                limited = true;
            }
            if seen_logical.insert(inc_rel.clone()) {
                if depth + 1 > FRESH_MAX_DEPTH {
                    limited = true;
                } else {
                    queue.push_back((inc_rel, depth + 1));
                }
            }
        }
    }
    (found.into_iter().collect(), limited)
}

fn resolve_typedef_values(
    raw_map: &HashMap<String, Vec<RawTypedefKind>>,
) -> HashMap<String, TypedefValue> {
    let mut effective: HashMap<String, RawTypedefKind> = HashMap::new();
    for (name, list) in raw_map {
        if list
            .iter()
            .any(|k| matches!(k, RawTypedefKind::ConditionalOrMacro))
        {
            effective.insert(name.clone(), RawTypedefKind::ConditionalOrMacro);
            continue;
        }
        let first = list.first().cloned().unwrap_or(RawTypedefKind::Unsupported);
        if list.iter().any(|k| k != &first) {
            effective.insert(name.clone(), RawTypedefKind::Unsupported);
        } else {
            effective.insert(name.clone(), first);
        }
    }
    effective
        .keys()
        .map(|name| {
            let value = resolve_typedef_chain(name, &effective);
            (name.clone(), value)
        })
        .collect()
}

/// 迭代式有界别名链解析：每条根别名独立走最多 `MAX_TYPEDEF_CHAIN_HOPS` 步并维护本地 visited 环集，
/// 不使用跨根深度缓存（避免剩余跳数被缓存掩盖导致长链绕过跳数上限）。
fn resolve_typedef_chain(
    start_name: &str,
    effective: &HashMap<String, RawTypedefKind>,
) -> TypedefValue {
    let mut current = start_name;
    let mut visited: HashSet<&str> = HashSet::new();
    let mut is_const = false;
    let mut ptr_depth = 0usize;
    for _hop in 0..MAX_TYPEDEF_CHAIN_HOPS {
        if !visited.insert(current) {
            return TypedefValue::Rejected;
        }
        match effective.get(current) {
            Some(RawTypedefKind::Base {
                base_name,
                is_const: c,
                stars,
                ..
            }) => {
                is_const |= *c;
                ptr_depth += *stars;
                if ptr_depth > 1 {
                    return TypedefValue::Rejected;
                }
                // 若底层名字本身也在本地 typedef 表中被定义/重定义（含遮蔽 int32_t 等内建名），
                // 绝不走内建 scalar() 捷径，继续沿本地 typedef 表解析（环由 visited 捕获）。
                if !effective.contains_key(base_name.as_str()) {
                    if let Some(s) = scalar(base_name, false) {
                        return TypedefValue::Ty {
                            scalar: s,
                            base_const: is_const,
                            ptr_depth: ptr_depth as u8,
                        };
                    }
                }
                current = base_name.as_str();
            }
            Some(RawTypedefKind::UnscopedEnum) => return TypedefValue::UnscopedEnum,
            Some(RawTypedefKind::Unsupported | RawTypedefKind::ConditionalOrMacro) | None => {
                return TypedefValue::Rejected;
            }
        }
    }
    TypedefValue::Rejected
}

/// 展开 C/ObjC 类型文本（复用 `c_type` 的词法白名单与星号/const 位置规则），
/// 对非内建定宽标量的 base 查有界 typedef 表。失败返回带具体诊断 code 的 Err。
fn c_type_with_typedefs(
    t: &str,
    allow_void_value: bool,
    table: &HashMap<String, TypedefValue>,
) -> std::result::Result<String, String> {
    let generic_err = || "unsupported native signature".to_string();
    let mut tokens: Vec<CTypeToken> = Vec::new();
    let mut chars = t.trim().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '*' {
            chars.next();
            tokens.push(CTypeToken::Star);
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut word = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_alphanumeric() || c == '_' {
                    word.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(CTypeToken::Word(word));
            continue;
        }
        return Err(generic_err());
    }
    if tokens.is_empty() {
        return Err(generic_err());
    }
    let mut idx = 0usize;
    let mut saw_const = false;
    while matches!(tokens.get(idx), Some(CTypeToken::Word(w)) if w == "const") {
        saw_const = true;
        idx += 1;
    }
    let mut is_enum_tag = false;
    if matches!(tokens.get(idx), Some(CTypeToken::Word(w)) if w == "enum") {
        is_enum_tag = true;
        idx += 1;
    }
    let raw_base = match tokens.get(idx) {
        Some(CTypeToken::Word(w)) => w.clone(),
        _ => return Err(generic_err()),
    };
    idx += 1;
    if matches!(tokens.get(idx), Some(CTypeToken::Word(w)) if w == "const") {
        saw_const = true;
        idx += 1;
    }
    let mut stars = 0usize;
    while matches!(tokens.get(idx), Some(CTypeToken::Star)) {
        stars += 1;
        idx += 1;
    }
    if stars > 1 {
        return Err(format!(
            "unsupported native signature (double pointer {raw_base})"
        ));
    }
    if let Some(tok) = tokens.get(idx) {
        match tok {
            CTypeToken::Word(w) if !w.is_empty() && w != "const" => idx += 1,
            _ => return Err(generic_err()),
        }
    }
    if idx != tokens.len() {
        return Err(generic_err());
    }
    // 内建定宽标量直接沿用原 `c_type` 语义，零行为漂移；
    // 但若该名字被本地 typedef 表遮蔽/重定义（含中毒定义），绝不走内建捷径。
    if !is_enum_tag && !table.contains_key(&raw_base) {
        if let Some(mapped) = scalar(&raw_base, false) {
            if stars == 1 {
                return Ok(if saw_const {
                    format!("cptr({mapped})")
                } else {
                    format!("ptr({mapped})")
                });
            }
            if mapped == "void" && !allow_void_value {
                return Err(generic_err());
            }
            return Ok(mapped.to_string());
        }
    }
    let lookup = if is_enum_tag {
        format!("enum {raw_base}")
    } else {
        raw_base
    };
    match table.get(&lookup).cloned() {
        Some(TypedefValue::Ty {
            scalar: s,
            base_const,
            ptr_depth,
        }) => {
            let total_depth = ptr_depth as usize + stars;
            if total_depth > 1 {
                return Err(
                    "unsupported native signature (c_typedef_double_pointer via typedef)".into(),
                );
            }
            if total_depth == 1 {
                // 指针 typedef 上的 `const T` 修饰的是指针自身而非 pointee（顶层 const 不改变 C 函数类型兼容）；
                // 标量 typedef 叠加 `*` 时，`const Handle *` 与 typedef 自带的 const 共同决定 pointee const。
                let pointee_const = if ptr_depth == 1 {
                    base_const
                } else {
                    base_const || saw_const
                };
                return Ok(if pointee_const {
                    format!("cptr({s})")
                } else {
                    format!("ptr({s})")
                });
            }
            if s == "void" && !allow_void_value {
                return Err(generic_err());
            }
            Ok(s.to_string())
        }
        Some(TypedefValue::UnscopedEnum) => Err(format!(
            "{C_ENUM_ABI_UNKNOWN_REASON}: unscoped C enum underlying width/signedness is implementation-defined"
        )),
        _ => Err(generic_err()),
    }
}

/// C/ObjC 签名的 typedef 展开版本：任一位置命中非定宽 enum 时优先返回
/// `c_enum_underlying_type_abi_unknown`，避免被同函数其他不支持类型（如 NSFont* / size_t）淹没。
fn signature_with_typedefs(
    ret: &str,
    list: &str,
    table: &HashMap<String, TypedefValue>,
) -> std::result::Result<String, String> {
    // 先剥离参数/返回类型中的内联注释（如 `T /*value*/ x`、`/* a, b */`），
    // 再做 token 解析与逗号拆分，避免注释字符或注释内逗号导致误判不支持。
    let ret_clean = strip_c_comments(ret);
    let list_clean = strip_c_comments(list);
    let inner = list_clean
        .trim()
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| "unsupported native signature".to_string())?
        .trim();
    let ret_res = c_type_with_typedefs(&ret_clean, true, table);
    let mut arg_results: Vec<std::result::Result<String, String>> = Vec::new();
    if inner.is_empty() {
        arg_results.push(Err("unsupported native signature".to_string()));
    } else if inner == "void" && !table.contains_key("void") {
        // C `(void)` 零参数；若 `void` 被异常本地定义遮蔽则不按内建 void 处理。
    } else {
        for arg in inner.split(',') {
            arg_results.push(c_type_with_typedefs(arg, false, table));
        }
    }
    let has_enum_unknown = ret_res
        .as_ref()
        .err()
        .is_some_and(|e| e.contains(C_ENUM_ABI_UNKNOWN_REASON))
        || arg_results.iter().any(|r| {
            r.as_ref()
                .err()
                .is_some_and(|e| e.contains(C_ENUM_ABI_UNKNOWN_REASON))
        });
    if has_enum_unknown {
        return Err(format!(
            "{C_ENUM_ABI_UNKNOWN_REASON}: unscoped C enum underlying width/signedness is implementation-defined"
        ));
    }
    let ret_ty = ret_res?;
    let mut args = Vec::new();
    for r in arg_results {
        args.push(r?);
    }
    Ok(format!("{ret_ty}({})", args.join(",")))
}

/// 剥离 C/ObjC 类型文本中的 `/* ... */` 与 `// ...` 注释（保留字符串/字符字面量），
/// 用空格替换注释内容以避免相邻标识符粘连。
fn strip_c_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(b' ');
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            out.push(b' ');
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    i += 2;
                    out.push(b' ');
                    break;
                }
                out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
        } else if b == b'"' || b == b'\'' {
            let q = b;
            out.push(b);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                out.push(c);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    out.push(bytes[i]);
                    i += 1;
                } else if c == q || c == b'\n' {
                    break;
                }
            }
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// 计算被本地 typedef 表定义/重定义的内建标量名集合（如 `int32_t`、`uint64_t` 被本地 typedef 遮蔽）。
fn shadowed_scalar_names(table: &HashMap<String, TypedefValue>) -> HashSet<String> {
    table
        .keys()
        .filter(|k| scalar(k, false).is_some())
        .cloned()
        .collect()
}

/// 统一 C/ObjC 签名核对入口：当签名文本中出现被本地 typedef 遮蔽的内建标量名时，
/// 禁止先走 `signature()` 内建捷径，必须走 typedef 表展开（含拒绝项中毒）。
fn resolve_c_signature(
    ret: &str,
    args: &str,
    table: &HashMap<String, TypedefValue>,
    shadowed_scalars: &HashSet<String>,
) -> std::result::Result<String, String> {
    if !shadowed_scalars.is_empty()
        && (!code_identifiers(ret, shadowed_scalars).is_empty()
            || !code_identifiers(args, shadowed_scalars).is_empty())
    {
        return signature_with_typedefs(ret, args, table);
    }
    match signature(ret, args, false) {
        Some(s) => Ok(s),
        None => signature_with_typedefs(ret, args, table),
    }
}

macro_rules! make_native_parser {
    ($label:expr) => {{
        let ext = $label.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "c" | "h" | "inc" => gitnexus_c::extractors::try_init_c_parser(),
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => {
                gitnexus_cpp::extractors::try_init_cpp_parser()
            }
            "m" | "mm" => gitnexus_objc::extractors::try_init_objc_parser(),
            _ => None,
        }
    }};
}

/// 预处理区域分类（由顺序指令模拟产生）：
/// - Active：不处于任何不确定条件分支内（可位于透明外层 include guard 或已证明为真的条件内）；
/// - Unknown：处于至少一个无法证明真假的条件分支内（直接 typedef 中毒、include 仅按脏上下文收集宏名）；
/// - Inactive：处于已证明为假的分支内（如 `#if 0`、已定义宏的 `#ifndef`），Clang 不会处理，完全跳过。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreprocZone {
    Active,
    Unknown,
    Inactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tri {
    True,
    False,
    Unknown,
}

fn effective_zone(parent: PreprocZone, tri: Tri) -> PreprocZone {
    if parent == PreprocZone::Inactive || tri == Tri::False {
        PreprocZone::Inactive
    } else if parent == PreprocZone::Unknown || tri == Tri::Unknown {
        PreprocZone::Unknown
    } else {
        PreprocZone::Active
    }
}

struct UnitPreproc {
    /// 覆盖 `[0, source.len())` 的连续不重叠区间 `(start, end, zone)`。
    segments: Vec<(usize, usize, PreprocZone)>,
    /// 对 typedef 透明的预处理指令起始字节偏移（严格外层 include guard 与纯 `__cplusplus` 包装）。
    transparent_starts: HashSet<usize>,
}

impl UnitPreproc {
    fn zone_at(&self, pos: usize) -> PreprocZone {
        if self.segments.is_empty() {
            return PreprocZone::Active;
        }
        let idx = self
            .segments
            .partition_point(|s| s.0 <= pos)
            .saturating_sub(1);
        self.segments[idx].2
    }

    /// 返回 `[start, end)` 是否（a）部分重叠不活跃区间、（b）完全落在不活跃区间内。
    fn inactive_overlap(&self, start: usize, end: usize) -> (bool, bool) {
        if start >= end || self.segments.is_empty() {
            return (false, false);
        }
        let mut idx = self.segments.partition_point(|s| s.1 <= start);
        let mut any = false;
        let mut all = true;
        while idx < self.segments.len() && self.segments[idx].0 < end {
            let (s, e, z) = self.segments[idx];
            if e > start && s < end {
                if z == PreprocZone::Inactive {
                    any = true;
                } else {
                    all = false;
                }
            }
            idx += 1;
        }
        (any, all)
    }
}

/// 判断 typedef / enum 节点的祖先链是否含非透明预处理条件、非 C linkage 或非顶层作用域。
/// 只有文件严格外层 include guard 与纯 `__cplusplus` 包装在 `transparent_starts` 中视为透明。
macro_rules! node_is_conditional_for_typedef {
    ($node:expr, $source:expr, $pp:expr) => {{
        let src: &str = $source;
        let mut cur = $node.parent();
        let mut bad = false;
        let mut steps = 0usize;
        while let Some(p) = cur {
            steps += 1;
            if steps > 256 {
                bad = true;
                break;
            }
            match p.kind() {
                "translation_unit" => break,
                "declaration_list" | "declaration" => {}
                "linkage_specification" => {
                    let val = p
                        .child_by_field_name("value")
                        .and_then(|x| x.utf8_text(src.as_bytes()).ok());
                    if val != Some("\"C\"") {
                        bad = true;
                        break;
                    }
                }
                "preproc_ifdef" | "preproc_if" | "preproc_elif" | "preproc_else"
                | "preproc_elifdef" => {
                    if !$pp.transparent_starts.contains(&p.start_byte()) {
                        bad = true;
                        break;
                    }
                }
                _ => {
                    bad = true;
                    break;
                }
            }
            cur = p.parent();
        }
        bad
    }};
}

/// include 节点的 AST 祖先是否允许按干净上下文跟随（外层 guard / 已证明活跃的条件 / 顶层）。
macro_rules! is_include_ancestors_followable {
    ($node:expr, $transparent_starts:expr, $active_starts:expr) => {{
        let mut child = Some($node);
        let mut cur = $node.parent();
        let mut ok = true;
        let mut steps = 0usize;
        while let Some(p) = cur {
            steps += 1;
            if steps > 256 {
                ok = false;
                break;
            }
            match p.kind() {
                "translation_unit" => break,
                "declaration_list" => {}
                "preproc_ifdef" | "preproc_if" => {
                    // 若子节点位于该 preproc_if 的 alternative（#else/#elif 子树）内，
                    // 分支真假已由 #else/#elif 节点自身决定（下一步/上一步已检查其 start_byte），
                    // 外层 #if 条件本身不活跃并不阻断已选中的 #else 分支。
                    let from_alternative = child.is_some_and(|c| {
                        p.child_by_field_name("alternative").is_some_and(|alt| {
                            alt.start_byte() <= c.start_byte() && c.end_byte() <= alt.end_byte()
                        })
                    });
                    if !from_alternative
                        && !$transparent_starts.contains(&p.start_byte())
                        && !$active_starts.contains(&p.start_byte())
                    {
                        ok = false;
                        break;
                    }
                }
                "preproc_elif" | "preproc_else" | "preproc_elifdef" => {
                    if !$transparent_starts.contains(&p.start_byte())
                        && !$active_starts.contains(&p.start_byte())
                    {
                        ok = false;
                        break;
                    }
                }
                _ => {
                    ok = false;
                    break;
                }
            }
            child = Some(p);
            cur = p.parent();
        }
        ok
    }};
}

/// 从 `preproc_include` / `#import` 的 `preproc_call` 节点提取双引号路径（不含 `<...>`）。
macro_rules! include_node_quoted_path {
    ($n:expr, $src:expr) => {{
        let n = $n;
        let src: &str = $src;
        let candidate: Option<String> = if n.kind() == "preproc_include" {
            n.child_by_field_name("path")
                .and_then(|p| p.utf8_text(src.as_bytes()).ok())
                .and_then(|t| {
                    t.strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .map(str::to_string)
                })
        } else if n.kind() == "preproc_call" {
            let directive = n
                .child_by_field_name("directive")
                .and_then(|d| d.utf8_text(src.as_bytes()).ok())
                .unwrap_or("");
            let d_clean = directive.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
            if d_clean == "import" {
                n.child_by_field_name("argument")
                    .and_then(|a| a.utf8_text(src.as_bytes()).ok())
                    .map(|t| t.trim().to_string())
                    .and_then(|t| {
                        t.strip_prefix('"')
                            .and_then(|s| s.strip_suffix('"'))
                            .map(str::to_string)
                    })
            } else {
                None
            }
        } else {
            None
        };
        candidate.filter(|path| {
            !path.is_empty()
                && path.len() <= 1024
                && !path.contains(['"', '\n', '\0', '\\'])
                && !Path::new(path).is_absolute()
        })
    }};
}

/// 提取 typedef 声明符的 `(name, stars, simple)`。
/// 除 `type_identifier`/`identifier` 外，也把 `primitive_type`/`sized_type_specifier` 识别为名称终点，
/// 使 `typedef ... int32_t` 这类对内建标量名的本地 typedef 遮蔽不会漏登记。
macro_rules! typedef_declarator_shape {
    ($decl:expr, $source:expr) => {{
        let src: &str = $source;
        let mut cur = $decl;
        let mut stars = 0usize;
        let mut simple = !src[cur.start_byte()..cur.end_byte()].contains('^');
        let mut name: Option<String> = None;
        let mut guard = 0usize;
        // 只沿 declarator 结构链向下走，绝不进入 parameter_list / type 子树，
        // 避免函数指针 typedef 把参数类型误当别名（如 `typedef void (*int32_t)(int)` 误取 `int`）。
        while guard < 32 {
            guard += 1;
            match cur.kind() {
                "type_identifier" | "identifier" | "primitive_type" | "field_identifier" => {
                    if let Ok(t) = cur.utf8_text(src.as_bytes()) {
                        if !t.is_empty() {
                            name = Some(t.to_string());
                        }
                    }
                    break;
                }
                "sized_type_specifier" => {
                    if let Some(next) = cur.child_by_field_name("declarator") {
                        cur = next;
                        continue;
                    }
                    break;
                }
                "pointer_declarator" => {
                    stars += 1;
                    if stars > 1 {
                        simple = false;
                    }
                    for ch in cur.children(&mut cur.walk()) {
                        if ch.kind() == "type_qualifier" || ch.kind() == "^" {
                            simple = false;
                        }
                    }
                    let Some(next) = cur.child_by_field_name("declarator") else {
                        simple = false;
                        break;
                    };
                    cur = next;
                }
                "parenthesized_declarator" => {
                    simple = false;
                    let Some(next) = cur.named_child(0) else {
                        break;
                    };
                    cur = next;
                }
                "block_pointer_declarator" => {
                    simple = false;
                    let Some(next) = cur.child_by_field_name("declarator") else {
                        break;
                    };
                    cur = next;
                }
                "function_declarator" | "array_declarator" | "reference_declarator" => {
                    simple = false;
                    let next = cur
                        .child_by_field_name("declarator")
                        .or_else(|| cur.named_child(0));
                    let Some(next) = next else {
                        break;
                    };
                    cur = next;
                }
                _ => {
                    simple = false;
                    break;
                }
            }
        }
        name.map(|n| (n, stars, simple))
    }};
}

fn find_raw_open_paren(spliced: &[u8], start: usize) -> Option<usize> {
    let n = spliced.len();
    let mut p = start;
    while p < n && p - start <= 16 {
        let c = spliced[p];
        if c == b'(' {
            return Some(p);
        }
        if c == b')' || c == b'\\' || c == b' ' || c <= 0x1f || c == 0x7f {
            return None;
        }
        p += 1;
    }
    None
}

fn find_subslice(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() || needle.len() > haystack.len() - from {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|off| from + off)
}

/// 构造用于预处理指令与 token 兜底的代码文本：先做阶段 2 行拼接（`\\\n`），再把注释与
/// 字符串/字符/C++ raw 字符串字面量替换为空白（保留块注释外的 `\n`），并返回每个 clean 字节对应的原文字节偏移。
/// 这样注释中的 `#if 0`、raw 字符串中的 `{`/`typedef`、续行注释里的指令都不会污染跟踪。
fn clean_for_preprocessor(source: &str) -> (String, Vec<usize>) {
    scan_preprocessor(source, false)
}

// 两种视图使用同一套续行、注释与字面量边界。仅 AST 对齐需要原文偏移表。
fn scan_preprocessor(source: &str, keep_quotes: bool) -> (String, Vec<usize>) {
    let bytes = source.as_bytes();
    let mut spliced = Vec::with_capacity(bytes.len());
    let mut orig = Vec::new();
    let mut i = source.len() - source.trim_start_matches('\u{feff}').len();
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            // 兼容编译器允许的续行符尾随空白。
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | 11 | 12) {
                j += 1;
            }
            if matches!(bytes.get(j), Some(b'\r' | b'\n')) {
                i = j + 1 + usize::from(bytes[j..].starts_with(b"\r\n"));
                continue;
            }
        }
        if !keep_quotes {
            orig.push(i);
        }
        if bytes[i] == b'\r' {
            spliced.push(b'\n');
            i += usize::from(bytes[i..].starts_with(b"\r\n"));
        } else {
            spliced.push(bytes[i]);
        }
        i += 1;
    }

    let n = spliced.len();
    let blank = |byte: &mut u8| {
        if *byte != b'\n' {
            *byte = b' ';
        }
    };
    let mut k = 0usize;
    while k < n {
        let b = spliced[k];
        if b == b'/' && k + 1 < n && spliced[k + 1] == b'/' {
            while k < n && spliced[k] != b'\n' {
                blank(&mut spliced[k]);
                k += 1;
            }
            continue;
        }
        if b == b'/' && k + 1 < n && spliced[k + 1] == b'*' {
            // 块注释整体相当于空白，内部换行不能切断 #include 或 #define。
            let end = find_subslice(&spliced, k + 2, b"*/").map_or(n, |pos| pos + 2);
            spliced[k..end].fill(b' ');
            k = end;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let ws = k;
            let mut we = k + 1;
            while we < n && (spliced[we].is_ascii_alphanumeric() || spliced[we] == b'_') {
                we += 1;
            }
            let word = std::str::from_utf8(&spliced[ws..we]).unwrap_or("");
            if matches!(word, "R" | "u8R" | "uR" | "UR" | "LR") && we < n && spliced[we] == b'"' {
                if let Some(open_paren) = find_raw_open_paren(&spliced, we + 1) {
                    let delim = &spliced[we + 1..open_paren];
                    let mut closing = Vec::with_capacity(delim.len() + 2);
                    closing.push(b')');
                    closing.extend_from_slice(delim);
                    closing.push(b'"');
                    let end_lit = find_subslice(&spliced, open_paren + 1, &closing)
                        .map(|pos| pos + closing.len())
                        .unwrap_or(n);
                    while k < end_lit {
                        blank(&mut spliced[k]);
                        k += 1;
                    }
                    continue;
                }
            }
            k = we;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let start = k;
            k += 1;
            while k < n {
                let c = spliced[k];
                k += 1;
                if c == b'\\' && k < n {
                    k += 1;
                } else if c == b || c == b'\n' {
                    break;
                }
            }
            if !keep_quotes {
                spliced[start..k].iter_mut().for_each(blank);
            }
            continue;
        }
        k += 1;
    }
    (String::from_utf8(spliced).unwrap_or_default(), orig)
}

#[derive(Clone, Debug)]
enum PpDirKind {
    If(String),
    Ifdef(String),
    Ifndef(String),
    Elif(String),
    Else,
    Endif,
    Define { name: String, bare: bool },
    Undef(String),
    Include,
    Import,
    Other,
}

#[derive(Clone, Debug)]
struct PpDirective {
    start_clean: usize,
    end_clean: usize,
    start_orig: usize,
    end_orig: usize,
    kind: PpDirKind,
}

fn first_ident_prefix(s: &str) -> &str {
    let s = s.trim_start();
    let end = s
        .char_indices()
        .take_while(|(i, c)| {
            if *i == 0 {
                c.is_ascii_alphabetic() || *c == '_'
            } else {
                c.is_ascii_alphanumeric() || *c == '_'
            }
        })
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    &s[..end]
}

fn parse_pp_directives(clean_text: &str, orig: &[usize]) -> Vec<PpDirective> {
    let bytes = clean_text.as_bytes();
    let mut out = Vec::new();
    let mut line_start = 0usize;
    while line_start <= bytes.len() {
        let line_end = clean_text[line_start..]
            .find('\n')
            .map(|off| line_start + off)
            .unwrap_or(bytes.len());
        let line = &clean_text[line_start..line_end];
        let trimmed = line.trim_start();
        let hash_info = if let Some(r) = trimmed.strip_prefix('#') {
            Some((1usize, r))
        } else {
            trimmed.strip_prefix("%:").map(|r| (2usize, r))
        };
        if let Some((hash_len, after_hash)) = hash_info {
            let lead_ws = line.len() - trimmed.len();
            let start_clean = line_start + lead_ws;
            let trimmed_end_len = line.trim_end().len();
            let end_clean = line_start + trimmed_end_len.max(lead_ws + hash_len);
            let after_lead = after_hash.trim_start();
            let kw_end = after_lead
                .bytes()
                .take_while(|b| b.is_ascii_alphabetic())
                .count();
            let kw = &after_lead[..kw_end];
            let arg = after_lead[kw_end..].trim();
            let ident_arg = || first_ident_prefix(arg).to_string();
            let kind = match kw {
                "if" => PpDirKind::If(arg.to_string()),
                "ifdef" => {
                    let name = ident_arg();
                    if name.is_empty() {
                        PpDirKind::Other
                    } else {
                        PpDirKind::Ifdef(name)
                    }
                }
                "ifndef" => {
                    let name = ident_arg();
                    if name.is_empty() {
                        PpDirKind::Other
                    } else {
                        PpDirKind::Ifndef(name)
                    }
                }
                "elif" => PpDirKind::Elif(arg.to_string()),
                "else" => PpDirKind::Else,
                "endif" => PpDirKind::Endif,
                "define" => {
                    let name = first_ident_prefix(arg).to_string();
                    if name.is_empty() {
                        PpDirKind::Other
                    } else {
                        let after_name = &arg[name.len()..];
                        let bare = !after_name.starts_with('(') && after_name.trim().is_empty();
                        PpDirKind::Define { name, bare }
                    }
                }
                "undef" => {
                    let name = ident_arg();
                    if name.is_empty() {
                        PpDirKind::Other
                    } else {
                        PpDirKind::Undef(name)
                    }
                }
                "include" => PpDirKind::Include,
                "import" => PpDirKind::Import,
                _ => PpDirKind::Other,
            };
            let start_clean = start_clean.min(orig.len().saturating_sub(1));
            let end_clean = end_clean.min(orig.len());
            if start_clean < orig.len() && end_clean > start_clean {
                let start_orig = orig[start_clean];
                let end_orig = orig[end_clean - 1] + 1;
                out.push(PpDirective {
                    start_clean,
                    end_clean,
                    start_orig,
                    end_orig,
                    kind,
                });
            }
        }
        if line_end >= bytes.len() {
            break;
        }
        line_start = line_end + 1;
    }
    out
}

fn valid_guard_macro_name(g: &str) -> bool {
    !g.is_empty()
        && g.chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && g.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        && !g.starts_with("__")
        && platform_for_macro(g).is_none()
        && ["_H", "_HH", "_HPP", "_HXX"].iter().any(|suffix| {
            g.trim_end_matches('_')
                .to_ascii_uppercase()
                .ends_with(suffix)
        })
}

struct StrictGuard {
    name: String,
    start_orig: usize,
}

/// 严格校验文件外层 include guard：
/// - 文件内第一个非注释内容就是 `#ifndef GUARD`（之前没有任何非注释 token，含 `#include` 也不行）；
/// - 紧接着下一条指令是对象式 `#define GUARD`（无函数参数、无替换体）；
/// - guard 深度上不存在 `#else`/`#elif`，且唯一闭合 `#endif` 在文件末尾（之后无任何非注释内容）；
/// - AST 顶层对应 `preproc_ifdef` 无 `alternative` 分支。
macro_rules! strict_outer_guard {
    ($source:expr, $clean_text:expr, $directives:expr, $root:expr, $label:expr) => {{
        let source: &str = $source;
        let clean_text: &str = $clean_text;
        let directives: &Vec<PpDirective> = &$directives;
        let root = $root;
        let label: &str = $label;
        let mut found: Option<StrictGuard> = None;
        if is_header_file_for_binding(label) {
            if let Some(d0) = directives.first() {
                if let PpDirKind::Ifndef(guard_name) = &d0.kind {
                    if valid_guard_macro_name(guard_name)
                        && clean_text[..d0.start_clean].trim().is_empty()
                    {
                        if let Some(d1) = directives.get(1) {
                            let d1_ok = matches!(
                                &d1.kind,
                                PpDirKind::Define { name, bare } if name == guard_name && *bare
                            ) && clean_text[d0.end_clean..d1.start_clean].trim().is_empty();
                            if d1_ok {
                                let mut depth = 1usize;
                                let mut matching_endif: Option<&PpDirective> = None;
                                for d in &directives[2..] {
                                    match &d.kind {
                                        PpDirKind::If(_)
                                        | PpDirKind::Ifdef(_)
                                        | PpDirKind::Ifndef(_) => depth += 1,
                                        PpDirKind::Elif(_) | PpDirKind::Else => {
                                            if depth == 1 {
                                                matching_endif = None;
                                                break;
                                            }
                                        }
                                        PpDirKind::Endif => {
                                            depth = depth.saturating_sub(1);
                                            if depth == 0 {
                                                matching_endif = Some(d);
                                                break;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if let Some(endif_d) = matching_endif {
                                    if clean_text[endif_d.end_clean..].trim().is_empty() {
                                        let mut cursor = root.walk();
                                        let ast_ok = root
                                            .named_children(&mut cursor)
                                            .any(|n| {
                                                n.kind() == "preproc_ifdef"
                                                    && !n.has_error()
                                                    && n.start_byte() >= d0.start_orig
                                                    && n.start_byte() < d0.end_orig
                                                    && n.end_byte() >= endif_d.start_orig
                                                    && n.end_byte() <= endif_d.end_orig
                                                    && n.child_by_field_name("alternative").is_none()
                                                    && n.child_by_field_name("name").and_then(|x| {
                                                        x.utf8_text(source.as_bytes()).ok()
                                                    }) == Some(guard_name.as_str())
                                            });
                                        if ast_ok {
                                            found = Some(StrictGuard {
                                                name: guard_name.clone(),
                                                start_orig: d0.start_orig,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        found
    }};
}

macro_rules! collect_error_ranges {
    ($root:expr) => {{
        let mut err_ranges: Vec<(usize, usize, usize, usize, String)> = Vec::new();
        let mut est = vec![$root];
        while let Some(n) = est.pop() {
            if n.is_error() || n.is_missing() {
                err_ranges.push((
                    n.start_byte(),
                    n.end_byte(),
                    n.start_position().row + 1,
                    n.start_position().column + 1,
                    n.kind().to_string(),
                ));
            }
            est.extend(n.named_children(&mut n.walk()));
        }
        err_ranges
    }};
}

macro_rules! enum_typedef_kind {
    ($ty:expr, $src:expr, $poison:expr, $base_const:expr, $stars:expr, $macro_names:expr, $label:expr) => {{
        let ty = $ty;
        let src: &str = $src;
        let label: &str = $label;
        if $poison {
            RawTypedefKind::ConditionalOrMacro
        } else if let Some(u) = ty
            .child_by_field_name("underlying_type")
            .or_else(|| ty.child_by_field_name("base"))
        {
            let utext = u.utf8_text(src.as_bytes()).unwrap_or("").trim().to_string();
            if fixed_enum_scalar(&utext).is_some()
                && !contains_code_identifier(&utext, $macro_names)
            {
                let tag = ty
                    .child_by_field_name("name")
                    .and_then(|t| t.utf8_text(src.as_bytes()).ok());
                let identity = match tag {
                    Some(t) => format!("enum-tag:{t}"),
                    None => format!("enum-anon:{label}:{}..{}", ty.start_byte(), ty.end_byte()),
                };
                RawTypedefKind::Base {
                    base_name: utext,
                    is_const: $base_const,
                    stars: $stars,
                    identity: Some(identity),
                }
            } else {
                RawTypedefKind::Unsupported
            }
        } else {
            RawTypedefKind::UnscopedEnum
        }
    }};
}

macro_rules! push_enum_tag_entries {
    ($ty:expr, $src:expr, $raw:expr, $is_cpp:expr, $raw_map:expr) => {{
        let ty = $ty;
        let src: &str = $src;
        let tag = ty
            .child_by_field_name("name")
            .and_then(|t| t.utf8_text(src.as_bytes()).ok())
            .unwrap_or("")
            .to_string();
        if !tag.is_empty() {
            $raw_map
                .entry(format!("enum {tag}"))
                .or_default()
                .push($raw.clone());
            if $is_cpp {
                $raw_map.entry(tag).or_default().push($raw.clone());
            }
        }
    }};
}

/// 收集干净上下文单元内的 `type_definition` 与固定底层/普通 `enum_specifier`。
/// 完全处于 `#if 0` 等确定不活跃区间内的声明直接跳过；未知条件内的声明一律 `ConditionalOrMacro` 中毒。
macro_rules! collect_clean_unit_typedefs {
    ($label:expr, $src:expr, $root:expr, $pp:expr, $all_macro_names:expr, $raw_map:expr, $macro_def_texts:expr) => {{
        let label: &str = $label;
        let src: &str = $src;
        let pp: &UnitPreproc = $pp;
        let all_macro_names: &HashSet<String> = $all_macro_names;
        let is_cpp = is_cpp_source_file(label);
        let err_ranges = collect_error_ranges!($root);
        let mut stack = vec![$root];
        while let Some(n) = stack.pop() {
            let nk = n.kind();
            if matches!(nk, "preproc_def" | "preproc_function_def") {
                let (_, all_inactive) = pp.inactive_overlap(n.start_byte(), n.end_byte());
                if !(all_inactive && pp.zone_at(n.start_byte()) == PreprocZone::Inactive) {
                    if let Ok(t) = n.utf8_text(src.as_bytes()) {
                        $macro_def_texts.push(t.to_string());
                    }
                }
            }
            if nk == "type_definition" {
                let (any_inactive, all_inactive) =
                    pp.inactive_overlap(n.start_byte(), n.end_byte());
                if all_inactive && pp.zone_at(n.start_byte()) == PreprocZone::Inactive {
                    continue;
                }
                // tree-sitter 匿名固定底层 `enum : T { ... }` 语法缺口会在 enum_specifier 内产生
                // 零宽 MISSING `type_identifier`（缺失的 tag 名）；仅豁免这类零宽缺失节点，
                // 真实 ERROR 节点、非匿名/非定宽底层与条件/局部作用域仍按原规则中毒。
                let ty_node_pre = n.child_by_field_name("type");
                let anon_fixed_enum_gap_ok = ty_node_pre.is_some_and(|ty| {
                    let has_u = ty.child_by_field_name("underlying_type").is_some()
                        || ty.child_by_field_name("base").is_some();
                    let name_missing_or_absent = ty
                        .child_by_field_name("name")
                        .map(|nm| nm.is_missing())
                        .unwrap_or(true);
                    ty.kind() == "enum_specifier"
                        && has_u
                        && ty.child_by_field_name("body").is_some()
                        && name_missing_or_absent
                });
                let has_overlapping_error = err_ranges.iter().any(|(es, ee, _, _, _)| {
                    let overlap = if es == ee {
                        n.start_byte() <= *es && *es <= n.end_byte()
                    } else {
                        n.start_byte() < *ee && *es < n.end_byte()
                    };
                    if !overlap {
                        return false;
                    }
                    if anon_fixed_enum_gap_ok && es == ee {
                        return false;
                    }
                    true
                });
                let base_cond = any_inactive
                    || pp.zone_at(n.start_byte()) == PreprocZone::Unknown
                    || node_is_conditional_for_typedef!(n, src, pp)
                    || (!anon_fixed_enum_gap_ok && (n.has_error() || n.is_missing()))
                    || has_overlapping_error;
                let td_text = n.utf8_text(src.as_bytes()).unwrap_or("");
                let macro_hit = contains_code_identifier(td_text, all_macro_names);
                let mut base_const = false;
                let mut quals_simple = true;
                let mut has_attr = false;
                for ch in n.children(&mut n.walk()) {
                    if ch.kind() == "type_qualifier" {
                        if ch.utf8_text(src.as_bytes()).ok() == Some("const") {
                            base_const = true;
                        } else {
                            quals_simple = false;
                        }
                    } else if matches!(
                        ch.kind(),
                        "attribute_specifier"
                            | "attribute_declaration"
                            | "ms_declspec_modifier"
                            | "storage_class_specifier"
                            | "function_specifier"
                    ) {
                        has_attr = true;
                    }
                }
                let ty_node = n.child_by_field_name("type");
                let decls: Vec<_> = n
                    .children_by_field_name("declarator", &mut n.walk())
                    .collect();
                for decl in decls {
                    if let Some((name, stars, simple)) = typedef_declarator_shape!(decl, src) {
                        let cond = base_cond || all_macro_names.contains(&name);
                        let raw = if cond || macro_hit {
                            RawTypedefKind::ConditionalOrMacro
                        } else if !simple || !quals_simple || has_attr || stars > 1 {
                            RawTypedefKind::Unsupported
                        } else {
                            match ty_node {
                                Some(ty) => match ty.kind() {
                                    "primitive_type"
                                    | "sized_type_specifier"
                                    | "type_identifier" => match ty.utf8_text(src.as_bytes()) {
                                        Ok(t) if !t.trim().is_empty() => RawTypedefKind::Base {
                                            base_name: t.trim().to_string(),
                                            is_const: base_const,
                                            stars,
                                            identity: None,
                                        },
                                        _ => RawTypedefKind::Unsupported,
                                    },
                                    "enum_specifier" => enum_typedef_kind!(
                                        ty,
                                        src,
                                        false,
                                        base_const,
                                        stars,
                                        all_macro_names,
                                        label
                                    ),
                                    "macro_type_specifier" => RawTypedefKind::ConditionalOrMacro,
                                    _ => RawTypedefKind::Unsupported,
                                },
                                None => RawTypedefKind::Unsupported,
                            }
                        };
                        $raw_map.entry(name).or_default().push(raw);
                    }
                }
                if let Some(ty) = ty_node.filter(|t| t.kind() == "enum_specifier") {
                    let tag_raw = enum_typedef_kind!(
                        ty,
                        src,
                        base_cond || macro_hit,
                        base_const,
                        0,
                        all_macro_names,
                        label
                    );
                    push_enum_tag_entries!(ty, src, tag_raw, is_cpp, $raw_map);
                }
                continue;
            }
            let is_enum_decl_site = nk == "enum_specifier"
                && (n.child_by_field_name("body").is_some()
                    || (is_cpp
                        && (n.child_by_field_name("underlying_type").is_some()
                            || n.child_by_field_name("base").is_some())));
            if is_enum_decl_site {
                let (any_inactive, all_inactive) =
                    pp.inactive_overlap(n.start_byte(), n.end_byte());
                if !(all_inactive && pp.zone_at(n.start_byte()) == PreprocZone::Inactive) {
                    let cond = any_inactive
                        || pp.zone_at(n.start_byte()) == PreprocZone::Unknown
                        || node_is_conditional_for_typedef!(n, src, pp)
                        || n.has_error()
                        || n.is_missing()
                        || overlaps_parse_error(n.start_byte(), n.end_byte(), &err_ranges)
                            .is_some();
                    let en_text = n.utf8_text(src.as_bytes()).unwrap_or("");
                    let macro_hit = contains_code_identifier(en_text, all_macro_names);
                    let raw = enum_typedef_kind!(
                        n,
                        src,
                        cond || macro_hit,
                        false,
                        0,
                        all_macro_names,
                        label
                    );
                    push_enum_tag_entries!(n, src, raw, is_cpp, $raw_map);
                }
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
    }};
}

/// 脏上下文（仅在未知条件分支中包含的头）：其 typedef 可能不存在于真实翻译单元，
/// 因此所有 typedef 名与 enum tag 一律登记 `ConditionalOrMacro` 中毒，绝不作为干净定义展开。
macro_rules! collect_dirty_unit_typedef_poisons {
    ($label:expr, $src:expr, $root:expr, $raw_map:expr) => {{
        let src: &str = $src;
        let is_cpp = is_cpp_source_file($label);
        let mut stack = vec![$root];
        while let Some(n) = stack.pop() {
            if n.kind() == "type_definition" {
                for decl in n.children_by_field_name("declarator", &mut n.walk()) {
                    if let Some((name, _, _)) = typedef_declarator_shape!(decl, src) {
                        $raw_map
                            .entry(name)
                            .or_default()
                            .push(RawTypedefKind::ConditionalOrMacro);
                    }
                }
                if let Some(ty) = n
                    .child_by_field_name("type")
                    .filter(|t| t.kind() == "enum_specifier")
                {
                    push_enum_tag_entries!(
                        ty,
                        src,
                        RawTypedefKind::ConditionalOrMacro,
                        is_cpp,
                        $raw_map
                    );
                }
                continue;
            }
            if n.kind() == "enum_specifier" && n.child_by_field_name("body").is_some() {
                push_enum_tag_entries!(
                    n,
                    src,
                    RawTypedefKind::ConditionalOrMacro,
                    is_cpp,
                    $raw_map
                );
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
    }};
}

/// tree-sitter-c 0.23 尚不支持匿名 `typedef enum : int32_t { ... } Name;`（会产生孤立 ERROR 节点），
/// 在剥离注释/字面量并拼接续行后的代码 token 层补认严格形状的匿名固定底层 enum：
/// - 必须在文件作用域（`brace_depth == 0`），且完全不在任何 `#if/#ifdef/#ifndef/#else` 块内或预处理行上；
/// - 全文件花括号必须良好配对，枚举体内部大括号深度平衡；
/// - 类型基础与别名均不命中宏名。
fn extract_anonymous_fixed_enum_typedefs(
    source: &str,
    macro_names: &HashSet<String>,
    label: &str,
) -> Vec<(String, String, String)> {
    struct Tok {
        start: usize,
        end: usize,
        line: usize,
        brace_depth: usize,
        word: Option<String>,
        punct: char,
    }
    let (clean, orig) = clean_for_preprocessor(source);
    let cb = clean.as_bytes();
    let mut line_starts = vec![0usize];
    for (i, &b) in cb.iter().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    let mut is_preproc_line = vec![false; line_starts.len()];
    let mut in_cond_line = vec![false; line_starts.len()];
    let mut cond_depth = 0usize;
    let mut cond_bad = false;
    for (li, &ls) in line_starts.iter().enumerate() {
        let le = clean[ls..]
            .find('\n')
            .map(|off| ls + off)
            .unwrap_or(clean.len());
        let trimmed = clean[ls..le].trim_start();
        let after_hash = trimmed
            .strip_prefix('#')
            .or_else(|| trimmed.strip_prefix("%:"));
        let directive = after_hash.is_some();
        let mut is_if_open = false;
        let mut is_endif = false;
        if let Some(rest) = after_hash {
            let rest = rest.trim_start();
            let kw_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
            let kw = &rest[..kw_len];
            is_if_open = matches!(kw, "if" | "ifdef" | "ifndef");
            is_endif = kw == "endif";
        }
        in_cond_line[li] = cond_depth > 0 || is_if_open || is_endif || directive;
        is_preproc_line[li] = directive;
        if is_if_open {
            cond_depth += 1;
        } else if is_endif {
            if cond_depth == 0 {
                cond_bad = true;
            } else {
                cond_depth -= 1;
            }
        }
    }
    if cond_bad || cond_depth != 0 {
        return Vec::new();
    }

    let mut toks: Vec<Tok> = Vec::new();
    let mut i = 0usize;
    let mut li = 0usize;
    let mut brace_depth = 0usize;
    let mut brace_bad = false;
    while i < cb.len() {
        while li + 1 < line_starts.len() && i >= line_starts[li + 1] {
            li += 1;
        }
        let b = cb[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let s = i;
            i += 1;
            while i < cb.len() && (cb[i].is_ascii_alphanumeric() || cb[i] == b'_') {
                i += 1;
            }
            if let Ok(w) = std::str::from_utf8(&cb[s..i]) {
                toks.push(Tok {
                    start: s,
                    end: i,
                    line: li,
                    brace_depth,
                    word: Some(w.to_string()),
                    punct: '\0',
                });
            }
            continue;
        }
        let cur_depth = brace_depth;
        if !is_preproc_line[li] {
            if b == b'{' {
                brace_depth += 1;
            } else if b == b'}' {
                if brace_depth == 0 {
                    brace_bad = true;
                } else {
                    brace_depth -= 1;
                }
            }
        }
        toks.push(Tok {
            start: i,
            end: i + 1,
            line: li,
            brace_depth: cur_depth,
            word: None,
            punct: b as char,
        });
        i += 1;
    }
    if brace_bad || brace_depth != 0 {
        return Vec::new();
    }

    let clean_pos = |t: &Tok| !is_preproc_line[t.line] && !in_cond_line[t.line];
    let is_word = |t: &Tok, w: &str| t.word.as_deref() == Some(w);
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx + 4 < toks.len() {
        if !is_word(&toks[idx], "typedef")
            || !is_word(&toks[idx + 1], "enum")
            || toks[idx + 2].punct != ':'
            || toks[idx + 4].punct != '{'
        {
            idx += 1;
            continue;
        }
        let Some(base) = toks[idx + 3].word.clone() else {
            idx += 1;
            continue;
        };
        let head_clean = toks[idx..=idx + 4]
            .iter()
            .all(|t| clean_pos(t) && t.brace_depth == 0);
        if fixed_enum_scalar(&base).is_none() || !head_clean {
            idx += 1;
            continue;
        }
        let mut depth = 1usize;
        let mut j = idx + 5;
        let mut matched_end = None;
        while j < toks.len() && j - idx <= 4096 {
            if toks[j].punct == '{' && clean_pos(&toks[j]) {
                depth += 1;
            } else if toks[j].punct == '}' && clean_pos(&toks[j]) {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                if depth == 0 {
                    if j + 2 < toks.len()
                        && toks[j + 2].punct == ';'
                        && toks[j].brace_depth == 1
                        && toks[j + 1].brace_depth == 0
                        && toks[j + 2].brace_depth == 0
                        && toks[idx..=j + 2].iter().all(|t| clean_pos(t))
                    {
                        if let Some(name) = &toks[j + 1].word {
                            if name != "const" {
                                matched_end = Some((j + 2, name.clone()));
                            }
                        }
                    }
                    break;
                }
            }
            j += 1;
        }
        if let Some((end_idx, name)) = matched_end {
            // 枚举体内表达式括号/下标也必须配对（拒绝 `{ A = (1 }` 之类畸形声明）。
            let mut pd = 0i32;
            let mut bd = 0i32;
            let mut delim_ok = true;
            for t in &toks[idx..=end_idx] {
                match t.punct {
                    '(' => pd += 1,
                    ')' => {
                        pd -= 1;
                        if pd < 0 {
                            delim_ok = false;
                            break;
                        }
                    }
                    '[' => bd += 1,
                    ']' => {
                        bd -= 1;
                        if bd < 0 {
                            delim_ok = false;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if pd != 0 || bd != 0 {
                delim_ok = false;
            }
            if !delim_ok {
                idx = end_idx + 1;
                continue;
            }
            let span = &clean[toks[idx].start..toks[end_idx].end];
            if !macro_names.contains(&name) && !contains_code_identifier(span, macro_names) {
                let start_orig = orig
                    .get(toks[idx].start)
                    .copied()
                    .unwrap_or(toks[idx].start);
                let end_orig = orig
                    .get(toks[end_idx].end.saturating_sub(1))
                    .copied()
                    .map(|v| v + 1)
                    .unwrap_or(toks[end_idx].end);
                let identity = format!("enum-anon:{label}:{start_orig}..{end_orig}");
                out.push((name, base, identity));
            }
            idx = end_idx + 1;
        } else {
            idx += 1;
        }
    }
    out
}

struct TypedefBuildResult {
    table: HashMap<String, TypedefValue>,
    closure_macros: HashSet<String>,
}

struct TypedefWalkCtx {
    canonical_root: PathBuf,
    allow_disk_includes: bool,
    clean_visited_canon: HashMap<PathBuf, Option<String>>,
    dirty_visited_canon: HashSet<PathBuf>,
    env_defined: HashSet<String>,
    env_maybe_defined: HashSet<String>,
    loaded_files: usize,
    remaining_bytes: u64,
    closure_macro_names: HashSet<String>,
    raw_map: HashMap<String, Vec<RawTypedefKind>>,
    macro_def_texts: Vec<String>,
}

struct CondFrame {
    parent_zone: PreprocZone,
    branch_taken: bool,
    any_unknown: bool,
    frame_zone: PreprocZone,
}

fn read_header_text(canon: &Path, ctx: &mut TypedefWalkCtx) -> Option<String> {
    if ctx.loaded_files >= MAX_TYPEDEF_INCLUDE_FILES {
        return None;
    }
    let meta = canon.metadata().ok()?;
    if !meta.is_file()
        || meta.len() > MAX_TYPEDEF_SINGLE_FILE_BYTES
        || meta.len() > ctx.remaining_bytes
    {
        return None;
    }
    let text = fs::read_to_string(canon).ok()?;
    ctx.loaded_files += 1;
    ctx.remaining_bytes = ctx.remaining_bytes.saturating_sub(meta.len());
    Some(text)
}

fn build_typedef_context(
    typedef_root: Option<&Path>,
    file: &str,
    source: &str,
    shared_macros: &HashMap<String, usize>,
) -> TypedefBuildResult {
    if !source.contains("typedef")
        && !source.contains("enum")
        && local_quoted_includes(source).is_empty()
    {
        return TypedefBuildResult {
            table: HashMap::new(),
            closure_macros: HashSet::new(),
        };
    }
    if make_native_parser!(file).is_none() {
        return TypedefBuildResult {
            table: HashMap::new(),
            closure_macros: HashSet::new(),
        };
    }

    let canonical_root = typedef_root.and_then(|r| r.canonicalize().ok());
    let main_label = if let Some(cr) = &canonical_root {
        Path::new(file)
            .strip_prefix(cr)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .or_else(|| normalize_logical_rel(Path::new(""), Path::new(file)))
            .unwrap_or_else(|| file.to_string())
    } else {
        normalize_logical_rel(Path::new(""), Path::new(file)).unwrap_or_else(|| file.to_string())
    };

    let mut clean_visited_canon = HashMap::new();
    if let Some(cr) = &canonical_root {
        if let Ok(mc) = cr.join(&main_label).canonicalize() {
            clean_visited_canon.insert(mc, None);
        }
    }
    let mut ctx = TypedefWalkCtx {
        canonical_root: canonical_root.clone().unwrap_or_default(),
        allow_disk_includes: canonical_root.is_some(),
        clean_visited_canon,
        dirty_visited_canon: HashSet::new(),
        env_defined: HashSet::new(),
        env_maybe_defined: HashSet::new(),
        loaded_files: 1,
        remaining_bytes: MAX_TYPEDEF_INCLUDE_BYTES,
        closure_macro_names: HashSet::new(),
        raw_map: HashMap::new(),
        macro_def_texts: Vec::new(),
    };
    process_typedef_unit(&main_label, source, 0, true, None, shared_macros, &mut ctx);

    let closure_macros = ctx.closure_macro_names.clone();

    // 宏生成中毒：别名出现在任何活跃宏定义体内（如 `#define GEN typedef uint64_t H;`），
    // 或别名本身/typedef 基础类型是宏名，统一标记为 ConditionalOrMacro 拒绝展开。
    let typedef_names: HashSet<String> = ctx.raw_map.keys().cloned().collect();
    let mut tainted: HashSet<String> = HashSet::new();
    for mtext in &ctx.macro_def_texts {
        for hit in code_identifiers(mtext, &typedef_names) {
            tainted.insert(hit);
        }
    }
    for name in tainted {
        ctx.raw_map
            .entry(name)
            .or_default()
            .push(RawTypedefKind::ConditionalOrMacro);
    }

    TypedefBuildResult {
        table: resolve_typedef_values(&ctx.raw_map),
        closure_macros,
    }
}

/// 递归处理一个翻译单元内联视图（宏形式以避免直接命名传递依赖 tree_sitter 类型）：
/// 按源码顺序线性扫描预处理指令、维护确定/可能已定义宏集，遇到可跟随的本地 `#include` 时立即
/// 递归进入被包含文件（与 Clang 文本包含顺序一致），之后再收集本单元 typedef。
fn process_typedef_unit(
    label: &str,
    text: &str,
    depth: usize,
    clean_ctx: bool,
    included_path: Option<PathBuf>,
    shared_macros: &HashMap<String, usize>,
    ctx: &mut TypedefWalkCtx,
) {
    let Some(mut parser) = make_native_parser!(label) else {
        return;
    };
    let Some(tree) = parser.parse(text, None) else {
        return;
    };
    let root = tree.root_node();
    let is_cpp = is_cpp_source_file(label);

    if !clean_ctx {
        let dirty_macros = collect_macro_names(text);
        for m in &dirty_macros {
            ctx.env_maybe_defined.insert(m.clone());
        }
        ctx.closure_macro_names.extend(dirty_macros.into_iter());
        collect_dirty_unit_typedef_poisons!(label, text, root, ctx.raw_map);
        for (name, _, _) in
            extract_anonymous_fixed_enum_typedefs(text, &ctx.closure_macro_names, label)
        {
            ctx.raw_map
                .entry(name)
                .or_default()
                .push(RawTypedefKind::ConditionalOrMacro);
        }
        if ctx.allow_disk_includes && depth < MAX_TYPEDEF_INCLUDE_DEPTH {
            let mut quoted = Vec::new();
            let mut st = vec![root];
            while let Some(n) = st.pop() {
                if let Some(p) = include_node_quoted_path!(n, text) {
                    quoted.push(p);
                }
                st.extend(n.named_children(&mut n.walk()));
            }
            let parent_logical = Path::new(label)
                .parent()
                .unwrap_or(Path::new(""))
                .to_path_buf();
            for inc in quoted {
                let Some(inc_rel) = normalize_logical_rel(&parent_logical, Path::new(&inc)) else {
                    continue;
                };
                if !is_native_header_path(&inc_rel) {
                    continue;
                }
                let cand_abs = ctx.canonical_root.join(&inc_rel);
                let Ok(canon) = cand_abs.canonicalize() else {
                    continue;
                };
                if !canon.starts_with(&ctx.canonical_root)
                    || ctx.clean_visited_canon.contains_key(&canon)
                    || ctx.dirty_visited_canon.contains(&canon)
                {
                    continue;
                }
                let Some(htext) = read_header_text(&canon, ctx) else {
                    continue;
                };
                ctx.dirty_visited_canon.insert(canon);
                process_typedef_unit(&inc_rel, &htext, depth + 1, false, None, shared_macros, ctx);
            }
        }
        return;
    }

    let (clean_text, orig_map) = clean_for_preprocessor(text);
    let directives = parse_pp_directives(&clean_text, &orig_map);
    let guard = strict_outer_guard!(text, &clean_text, directives, root, label);
    if let Some(g) = &guard {
        if ctx.env_defined.contains(&g.name) {
            // 外层 include guard 此前已定义：主体完全不活跃，整文件跳过。
            return;
        }
    }
    // 只有真正进入主体才记录访问；跳过的 guard 在后续 undef 后仍可进入。
    if let Some(path) = included_path {
        ctx.clean_visited_canon
            .insert(path, guard.as_ref().map(|g| g.name.clone()));
    }
    ctx.closure_macro_names
        .extend(collect_macro_names(text).into_iter());
    let guard_transparent = guard
        .as_ref()
        .is_some_and(|g| !ctx.env_maybe_defined.contains(&g.name));

    let err_ranges = collect_error_ranges!(root);
    let mut include_nodes = HashMap::new();
    {
        let mut st = vec![root];
        while let Some(n) = st.pop() {
            if matches!(n.kind(), "preproc_include" | "preproc_call") {
                include_nodes.entry(n.start_byte()).or_insert(n);
            }
            st.extend(n.named_children(&mut n.walk()));
        }
    }

    let mut transparent_starts: HashSet<usize> = HashSet::new();
    let mut active_starts: HashSet<usize> = HashSet::new();
    let mut after_zones: Vec<(usize, usize, PreprocZone)> = Vec::new();
    let mut cond_stack: Vec<CondFrame> = Vec::new();
    let mut cur_zone = PreprocZone::Active;

    for d in &directives {
        match &d.kind {
            PpDirKind::If(_) | PpDirKind::Ifdef(_) | PpDirKind::Ifndef(_) => {
                let (tri, transparent) = if guard_transparent
                    && guard.as_ref().is_some_and(|g| g.start_orig == d.start_orig)
                {
                    (Tri::True, true)
                } else if is_cpp
                    && cplusplus_only_condition(&clean_text[d.start_clean..d.end_clean])
                {
                    (Tri::True, true)
                } else {
                    match &d.kind {
                        PpDirKind::Ifdef(name) => {
                            if ctx.env_defined.contains(name) {
                                (Tri::True, false)
                            } else {
                                (Tri::Unknown, false)
                            }
                        }
                        PpDirKind::Ifndef(name) => {
                            if ctx.env_defined.contains(name) {
                                (Tri::False, false)
                            } else {
                                (Tri::Unknown, false)
                            }
                        }
                        PpDirKind::If(expr) => match expr.trim() {
                            "0" => (Tri::False, false),
                            "1" => (Tri::True, false),
                            _ => (Tri::Unknown, false),
                        },
                        _ => (Tri::Unknown, false),
                    }
                };
                let parent_zone = cur_zone;
                let frame_zone = effective_zone(parent_zone, tri);
                cond_stack.push(CondFrame {
                    parent_zone,
                    branch_taken: tri == Tri::True,
                    any_unknown: tri == Tri::Unknown,
                    frame_zone,
                });
                cur_zone = frame_zone;
                if transparent {
                    transparent_starts.insert(d.start_orig);
                    active_starts.insert(d.start_orig);
                } else if cur_zone == PreprocZone::Active {
                    active_starts.insert(d.start_orig);
                }
            }
            PpDirKind::Elif(expr) => {
                if let Some(top) = cond_stack.last_mut() {
                    let tri = if top.branch_taken {
                        Tri::False
                    } else if top.any_unknown {
                        Tri::Unknown
                    } else {
                        match expr.trim() {
                            "0" => Tri::False,
                            "1" => Tri::True,
                            _ => Tri::Unknown,
                        }
                    };
                    if tri == Tri::True {
                        top.branch_taken = true;
                    }
                    if tri == Tri::Unknown {
                        top.any_unknown = true;
                    }
                    top.frame_zone = effective_zone(top.parent_zone, tri);
                    cur_zone = top.frame_zone;
                    if cur_zone == PreprocZone::Active {
                        active_starts.insert(d.start_orig);
                    }
                } else {
                    cur_zone = PreprocZone::Unknown;
                }
            }
            PpDirKind::Else => {
                if let Some(top) = cond_stack.last_mut() {
                    let tri = if top.branch_taken {
                        Tri::False
                    } else if top.any_unknown {
                        Tri::Unknown
                    } else {
                        Tri::True
                    };
                    top.branch_taken = true;
                    top.frame_zone = effective_zone(top.parent_zone, tri);
                    cur_zone = top.frame_zone;
                    if cur_zone == PreprocZone::Active {
                        active_starts.insert(d.start_orig);
                    }
                } else {
                    cur_zone = PreprocZone::Unknown;
                }
            }
            PpDirKind::Endif => {
                cond_stack.pop();
                cur_zone = cond_stack
                    .last()
                    .map(|f| f.frame_zone)
                    .unwrap_or(PreprocZone::Active);
            }
            PpDirKind::Define { name, .. } => match cur_zone {
                PreprocZone::Active => {
                    ctx.env_defined.insert(name.clone());
                    ctx.env_maybe_defined.insert(name.clone());
                }
                PreprocZone::Unknown => {
                    ctx.env_defined.remove(name);
                    ctx.env_maybe_defined.insert(name.clone());
                }
                PreprocZone::Inactive => {}
            },
            PpDirKind::Undef(name) => match cur_zone {
                PreprocZone::Active => {
                    ctx.env_defined.remove(name);
                    ctx.env_maybe_defined.remove(name);
                    // 已处理过的受保护头也可再次激活，未受保护的环路仍由访问表截断。
                    ctx.clean_visited_canon
                        .retain(|_, guard| guard.as_ref() != Some(name));
                }
                PreprocZone::Unknown => {
                    ctx.env_defined.remove(name);
                }
                PreprocZone::Inactive => {}
            },
            PpDirKind::Include | PpDirKind::Import => {
                let zone_now = cur_zone;
                if ctx.allow_disk_includes
                    && zone_now != PreprocZone::Inactive
                    && depth < MAX_TYPEDEF_INCLUDE_DEPTH
                {
                    if let Some(node) = include_nodes.get(&d.start_orig).copied() {
                        let ast_ok = !node.has_error()
                            && !node.is_missing()
                            && overlaps_parse_error(
                                node.start_byte(),
                                node.end_byte(),
                                &err_ranges,
                            )
                            .is_none();
                        let follow_clean = zone_now == PreprocZone::Active
                            && ast_ok
                            && is_include_ancestors_followable!(
                                node,
                                transparent_starts,
                                active_starts
                            );
                        let follow_dirty =
                            !follow_clean && zone_now == PreprocZone::Unknown && ast_ok;
                        if follow_clean || follow_dirty {
                            if let Some(inc) = include_node_quoted_path!(node, text) {
                                let parent_logical =
                                    Path::new(label).parent().unwrap_or(Path::new(""));
                                if let Some(inc_rel) =
                                    normalize_logical_rel(parent_logical, Path::new(&inc))
                                {
                                    if is_native_header_path(&inc_rel) {
                                        let cand_abs = ctx.canonical_root.join(&inc_rel);
                                        if let Ok(canon) = cand_abs.canonicalize() {
                                            if canon.starts_with(&ctx.canonical_root) {
                                                let already = if follow_clean {
                                                    ctx.clean_visited_canon.contains_key(&canon)
                                                } else {
                                                    ctx.clean_visited_canon.contains_key(&canon)
                                                        || ctx.dirty_visited_canon.contains(&canon)
                                                };
                                                if !already {
                                                    if let Some(htext) =
                                                        read_header_text(&canon, ctx)
                                                    {
                                                        let included_path = if follow_clean {
                                                            Some(canon)
                                                        } else {
                                                            ctx.dirty_visited_canon.insert(canon);
                                                            None
                                                        };
                                                        process_typedef_unit(
                                                            &inc_rel,
                                                            &htext,
                                                            depth + 1,
                                                            follow_clean,
                                                            included_path,
                                                            shared_macros,
                                                            ctx,
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            PpDirKind::Other => {}
        }
        after_zones.push((d.start_orig, d.end_orig, cur_zone));
    }

    let mut segments: Vec<(usize, usize, PreprocZone)> = Vec::new();
    let mut cursor = 0usize;
    let mut prev_zone = PreprocZone::Active;
    for &(ds, de, z_after) in &after_zones {
        let ds = ds.min(text.len());
        let de = de.min(text.len()).max(ds);
        if ds > cursor {
            segments.push((cursor, ds, prev_zone));
        }
        segments.push((ds, de, z_after));
        cursor = de;
        prev_zone = z_after;
    }
    if cursor < text.len() {
        segments.push((cursor, text.len(), prev_zone));
    }
    let pp = UnitPreproc {
        segments,
        transparent_starts,
    };

    let mut unit_macro_all: HashSet<String> = shared_macros.keys().cloned().collect();
    unit_macro_all.extend(ctx.closure_macro_names.iter().cloned());
    collect_clean_unit_typedefs!(
        label,
        text,
        root,
        &pp,
        &unit_macro_all,
        ctx.raw_map,
        ctx.macro_def_texts
    );
    for (name, base, identity) in
        extract_anonymous_fixed_enum_typedefs(text, &unit_macro_all, label)
    {
        if !ctx.raw_map.contains_key(&name) {
            ctx.raw_map
                .entry(name)
                .or_default()
                .push(RawTypedefKind::Base {
                    base_name: base,
                    is_const: false,
                    stars: 0,
                    identity: Some(identity),
                });
        }
    }
}

#[cfg(test)]
fn build_typedef_table(
    typedef_root: Option<&Path>,
    file: &str,
    source: &str,
    shared_macros: &HashMap<String, usize>,
) -> HashMap<String, TypedefValue> {
    build_typedef_context(typedef_root, file, source, shared_macros).table
}

fn return_text_with_pointer(ret: &str, return_ptr: usize) -> String {
    if return_ptr == 1 {
        format!("{} *", ret.trim())
    } else {
        ret.to_string()
    }
}

#[allow(dead_code)]
pub(crate) fn native_index(
    file: &str,
    source: &str,
    names: &HashSet<String>,
    reference_names: &HashSet<String>,
) -> std::result::Result<NativeIndexOutcome, String> {
    native_index_with_macros(file, source, names, reference_names, &HashMap::new(), None)
}

/// 带扫描范围共享宏名集合的入口：跨头文件宏定义（如被包含头中的 DROP/PTR）
/// 也参与声明/调用/参数检查，规则与 `native()` 证据入口一致，不展开宏。
pub(crate) fn native_index_with_macros(
    file: &str,
    source: &str,
    names: &HashSet<String>,
    reference_names: &HashSet<String>,
    shared_macros: &HashMap<String, usize>,
    typedef_root: Option<&Path>,
) -> std::result::Result<NativeIndexOutcome, String> {
    use gitnexus_typescript::extractors::{try_init_ts_parser, TsLanguage};
    let ext = file.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let mut parser = match ext.as_str() {
        "c" | "h" => gitnexus_c::extractors::try_init_c_parser(),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => {
            gitnexus_cpp::extractors::try_init_cpp_parser()
        }
        "m" | "mm" => gitnexus_objc::extractors::try_init_objc_parser(),
        "ets" => try_init_ts_parser(TsLanguage::TypeScript),
        _ => None,
    }
    .ok_or("unsupported native file")?;
    let tree = parser.parse(source, None).ok_or("parse failed")?;
    let root = tree.root_node();
    let mut error_ranges: Vec<(usize, usize, usize, usize, String)> = Vec::new();
    if root.is_error() || root.is_missing() {
        error_ranges.push((
            root.start_byte(),
            root.end_byte(),
            root.start_position().row + 1,
            root.start_position().column + 1,
            root.kind().to_string(),
        ));
    }
    let mut errors: HashMap<String, String> = HashMap::new();
    for name in renamed_targets(source, names) {
        errors.insert(name, "unsupported symbol rename".into());
    }
    let mut scan_stack = vec![root];
    while let Some(node) = scan_stack.pop() {
        // 主声明遍历跳过函数体，完整遍历时同步检查局部 extern 的链接名。
        if node.kind() == "declaration" {
            let text = node.utf8_text(source.as_bytes()).unwrap_or("");
            if symbol_renamed(text) {
                for name in code_identifiers(text, names) {
                    errors.insert(name, "unsupported symbol rename".into());
                }
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.is_error() || child.is_missing() {
                error_ranges.push((
                    child.start_byte(),
                    child.end_byte(),
                    child.start_position().row + 1,
                    child.start_position().column + 1,
                    child.kind().to_string(),
                ));
            }
            scan_stack.push(child);
        }
    }
    error_ranges.sort_by_key(|(s, e, _, _, _)| (*s, *e));
    error_ranges.dedup_by_key(|(s, e, _, _, _)| (*s, *e));
    let parse_errors: Vec<Value> = error_ranges
        .iter()
        .take(16)
        .map(|(_, _, line, col, kind)| json!({"line": line, "column": col, "kind": kind}))
        .collect();
    let parse_error_count = error_ranges.len();
    let mut facts: HashMap<String, Vec<Value>> = HashMap::new();
    let mut references: HashMap<String, Vec<Value>> = HashMap::new();
    let mut clean_names: HashSet<String> = HashSet::new();
    // ERROR/MISSING 节点内出现的目标名称直接视为目标相关解析错误。
    for (s, e, line, col, _) in &error_ranges {
        if let Ok(text) = std::str::from_utf8(&source.as_bytes()[*s..*e]) {
            for name in identifier_tokens_in(text, names) {
                errors.entry(name.clone()).or_insert_with(|| {
                    format!("target token in partial parse error at {file}:{line}:{col}")
                });
            }
        }
    }
    let is_cpp = is_cpp_source_file(file);
    let is_header = is_header_file_for_binding(file);
    // 宏定义预扫描：收集本文件与扫描范围共享的宏名，并把宏定义代码区中的
    // 目标名称记录为 macroWrapped 证据（跳过注释与字符串，不展开宏；双向绑定
    // 都据此保守降级）。
    let mut macro_names: HashSet<String> = collect_macro_names(source).into_iter().collect();
    macro_names.extend(shared_macros.keys().cloned());
    {
        let mut macro_stack = vec![root];
        while let Some(n) = macro_stack.pop() {
            if matches!(n.kind(), "preproc_def" | "preproc_function_def") {
                let name_node = n.child_by_field_name("name").or_else(|| {
                    let mut cursor = n.walk();
                    let mut found = None;
                    for child in n.named_children(&mut cursor) {
                        if child.kind() == "identifier" {
                            found = Some(child);
                            break;
                        }
                    }
                    found
                });
                if let Some(name_node) = name_node {
                    if let Ok(name) = name_node.utf8_text(source.as_bytes()) {
                        macro_names.insert(name.to_string());
                    }
                }
                let text = n.utf8_text(source.as_bytes()).unwrap_or("");
                let hits = code_identifiers(text, names);
                if !hits.is_empty() {
                    let (condition, platform_status, platforms) =
                        ancestor_preproc_context!(n, source, is_cpp, file, shared_macros);
                    let line = n.start_position().row + 1;
                    let column = n.start_position().column + 1;
                    for target in hits {
                        let mut fact = json!({
                            "file": file,
                            "line": line,
                            "column": column,
                            "role": "macro",
                            "condition": condition,
                            "platformStatus": platform_status,
                            "macroWrapped": true,
                        });
                        if let Some(ref platforms) = platforms {
                            fact["platforms"] = json!(platforms);
                        }
                        references.entry(target).or_default().push(fact);
                    }
                }
            }
            macro_stack.extend(n.named_children(&mut n.walk()));
        }
    }
    // 有界 typedef 别名表：同文件 + 项目内非条件本地双引号 include（有界深度/预算），
    // 同时把遍历到的本地头文件中的宏名并入声明校验宏集合（如 types.h 内 `#define PP *x`）。
    let typedef_build = build_typedef_context(typedef_root, file, source, shared_macros);
    macro_names.extend(typedef_build.closure_macros.iter().cloned());
    let typedef_table = typedef_build.table;
    let shadowed_scalars = shadowed_scalar_names(&typedef_table);
    // 目标名称的原生调用点 / 局部声明证据：token 预过滤（跳过注释/字符串）后独立
    // 整树遍历（主遍历会跳过函数体），不推断宏展开后的调用关系。
    let reference_candidates: HashSet<String> = if reference_names.is_empty()
        || !matches!(
            ext.as_str(),
            "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "m" | "mm"
        ) {
        HashSet::new()
    } else {
        code_identifiers(source, reference_names)
            .into_iter()
            .collect()
    };
    if !reference_candidates.is_empty() {
        // C++ extern "C" 声明覆盖的目标：仅凭同一翻译单元内的显式 C linkage
        // 声明才能证明调用不是 C++ mangled 调用。
        let mut c_linkage_targets: HashSet<String> = HashSet::new();
        if is_cpp {
            let mut st = vec![root];
            while let Some(n) = st.pop() {
                if n.kind() == "linkage_specification"
                    && n.child_by_field_name("value")
                        .and_then(|x| x.utf8_text(source.as_bytes()).ok())
                        == Some("\"C\"")
                {
                    let mut sub = vec![n];
                    while let Some(x) = sub.pop() {
                        // 仅检查链接块的直接声明，不能把函数体中的局部声明当成 C 链接证明。
                        if matches!(x.kind(), "declaration" | "function_definition") {
                            for d in x.children_by_field_name("declarator", &mut x.walk()) {
                                if let Some((_, _, ident)) = genuine_function_declarator!(d) {
                                    if let Ok(name) = ident.utf8_text(source.as_bytes()) {
                                        if reference_candidates.contains(name) {
                                            c_linkage_targets.insert(name.to_owned());
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        if !matches!(x.kind(), "linkage_specification" | "declaration_list") {
                            continue;
                        }
                        sub.extend(x.named_children(&mut x.walk()));
                    }
                    continue;
                }
                st.extend(n.named_children(&mut n.walk()));
            }
        }
        // 类外方法需要回查类体。只认可唯一且无继承的类定义，不猜测基类成员。
        let mut classes: HashMap<String, Option<usize>> = HashMap::new();
        let mut method_owners = HashMap::new();
        let mut shadow_cache: HashMap<usize, HashSet<String>> = HashMap::new();
        // 先按词法作用域计算局部遮蔽集合：函数与 C++ lambda 各自持有参数/局部声明
        // 作用域；调用点只会检查其真正的祖先作用域（含 lambda 参数中的同名函数指针）。
        {
            let mut scope_stack = vec![root];
            while let Some(scope) = scope_stack.pop() {
                let sk = scope.kind();
                if matches!(
                    sk,
                    "class_specifier" | "struct_specifier" | "union_specifier" | "for_range_loop"
                ) {
                    let mut shadows = HashSet::new();
                    if sk == "for_range_loop" {
                        if let Some(d) = scope.child_by_field_name("declarator") {
                            shadows.extend(identifier_tokens_in(
                                d.utf8_text(source.as_bytes()).unwrap_or(""),
                                &reference_candidates,
                            ));
                        }
                    } else if let Some(body) = scope.child_by_field_name("body") {
                        if is_cpp {
                            if scope
                                .named_children(&mut scope.walk())
                                .any(|c| c.kind() == "base_class_clause")
                            {
                                shadows.extend(reference_candidates.iter().cloned());
                            }
                            if let Some(name) = scope
                                .child_by_field_name("name")
                                .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                            {
                                classes
                                    .entry(name.to_owned())
                                    .and_modify(|id| *id = None)
                                    .or_insert(Some(scope.id()));
                            }
                        }
                        // 条件分支和匿名聚合中的成员也可能直接遮蔽目标，不能进入方法体。
                        let mut members: Vec<_> = body.named_children(&mut body.walk()).collect();
                        while let Some(member) = members.pop() {
                            if member.kind().starts_with("preproc_")
                                || member.kind() == "field_declaration_list"
                            {
                                members.extend(member.named_children(&mut member.walk()));
                            }
                            if member.kind() == "field_declaration"
                                && member.child_by_field_name("declarator").is_none()
                            {
                                if let Some(ty) = member
                                    .child_by_field_name("type")
                                    .filter(|ty| ty.child_by_field_name("name").is_none())
                                {
                                    members.extend(ty.child_by_field_name("body"));
                                }
                            }
                            for d in member.children_by_field_name("declarator", &mut member.walk())
                            {
                                shadows.extend(declarator_name!(d, source));
                            }
                        }
                    }
                    shadow_cache.insert(scope.id(), shadows);
                }
                if sk == "template_declaration" {
                    // 非类型模板参数可以是同名函数指针，无法证明其实际绑定。
                    if let Some(params) = scope.child_by_field_name("parameters") {
                        shadow_cache.insert(
                            scope.id(),
                            code_identifiers(
                                params.utf8_text(source.as_bytes()).unwrap_or(""),
                                &reference_candidates,
                            )
                            .into_iter()
                            .collect(),
                        );
                    }
                }
                if sk == "function_definition" || sk == "lambda_expression" {
                    let mut shadows: HashSet<String> = HashSet::new();
                    if let Some(captures) = scope.child_by_field_name("captures") {
                        shadows.extend(identifier_tokens_in(
                            captures.utf8_text(source.as_bytes()).unwrap_or(""),
                            &reference_candidates,
                        ));
                    }
                    let params_node = if sk == "function_definition" {
                        scope.child_by_field_name("declarator").and_then(|decl| {
                            let mut func_decl = decl;
                            let mut guard = 0usize;
                            while func_decl.kind() == "pointer_declarator" && guard < 8 {
                                guard += 1;
                                func_decl = func_decl.child_by_field_name("declarator")?;
                            }
                            if is_cpp {
                                // 引用返回等不支持的声明形状不能按自由函数确认类外调用。
                                if func_decl.kind() != "function_declarator" {
                                    shadows.extend(reference_candidates.iter().cloned());
                                }
                                if let Some(qualified) = func_decl
                                    .child_by_field_name("declarator")
                                    .filter(|d| d.kind() == "qualified_identifier")
                                {
                                    let owner = qualified
                                        .child_by_field_name("scope")
                                        .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                                        .unwrap_or("");
                                    method_owners.insert(scope.id(), owner);
                                }
                            }
                            (func_decl.kind() == "function_declarator")
                                .then(|| func_decl.child_by_field_name("parameters"))
                                .flatten()
                        })
                    } else {
                        scope
                            .child_by_field_name("declarator")
                            .and_then(|d| d.child_by_field_name("parameters"))
                    };
                    if let Some(params) = params_node {
                        let mut st = vec![params];
                        while let Some(p) = st.pop() {
                            if p.kind() == "identifier" {
                                if let Ok(text) = p.utf8_text(source.as_bytes()) {
                                    if reference_candidates.contains(text) {
                                        shadows.insert(text.to_string());
                                    }
                                }
                            }
                            st.extend(p.named_children(&mut p.walk()));
                        }
                    }
                    if let Some(body) = scope.child_by_field_name("body") {
                        let mut st = vec![body];
                        while let Some(p) = st.pop() {
                            let pk = p.kind();
                            if pk == "function_definition" || pk == "lambda_expression" {
                                continue;
                            }
                            if pk == "declaration" {
                                let mut has_extern = false;
                                let mut cursor = p.walk();
                                for ch in p.children(&mut cursor) {
                                    if ch.kind() == "storage_class_specifier"
                                        && ch.utf8_text(source.as_bytes()) == Ok("extern")
                                    {
                                        has_extern = true;
                                    }
                                }
                                for decl in p.children_by_field_name("declarator", &mut p.walk()) {
                                    let genuine = genuine_function_declarator!(decl);
                                    // 非 extern 局部变量一律遮蔽；extern 只有在
                                    // 不是真正函数声明（如 `extern T (*f)(...)` 函数指针变量）
                                    // 时才作为局部遮蔽，真正的 extern 函数声明交由签名核对。
                                    if !has_extern || genuine.is_none() {
                                        if let Some(name) = declarator_name!(decl, source) {
                                            if reference_candidates.contains(&name) {
                                                shadows.insert(name);
                                            }
                                        }
                                    }
                                }
                                continue;
                            }
                            st.extend(p.named_children(&mut p.walk()));
                        }
                    }
                    shadow_cache.insert(scope.id(), shadows);
                }
                scope_stack.extend(scope.named_children(&mut scope.walk()));
            }
        }
        let mut ref_stack = vec![root];
        while let Some(n) = ref_stack.pop() {
            let kind = n.kind();
            // 语法库可能把未求值运算符解析成普通调用。typeid 不推断多态类型。
            if kind == "call_expression"
                && n.child_by_field_name("function").is_some_and(|f| {
                    match f.utf8_text(source.as_bytes()) {
                        Ok("noexcept" | "typeid") => is_cpp,
                        Ok("__builtin_constant_p") => true,
                        _ => false,
                    }
                })
            {
                continue;
            }
            // 未求值操作数不产生运行时调用。
            if matches!(
                kind,
                "sizeof_expression"
                    | "decltype"
                    | "typeid_expression"
                    | "noexcept_expression"
                    | "noexcept"
                    | "alignof_expression"
            ) {
                continue;
            }
            if kind == "declaration" {
                // 函数体内局部 extern 声明：核对签名，不抢占 header 声明。
                let mut parent = n.parent();
                let mut inside_function = false;
                while let Some(anc) = parent {
                    if matches!(anc.kind(), "function_definition" | "lambda_expression") {
                        inside_function = true;
                        break;
                    }
                    if anc.kind() == "translation_unit" {
                        break;
                    }
                    parent = anc.parent();
                }
                if inside_function {
                    let mut has_extern = false;
                    let mut cursor = n.walk();
                    for ch in n.children(&mut cursor) {
                        if ch.kind() == "storage_class_specifier"
                            && ch.utf8_text(source.as_bytes()) == Ok("extern")
                        {
                            has_extern = true;
                        }
                    }
                    if has_extern {
                        let (condition, platform_status, platforms) =
                            ancestor_preproc_context!(n, source, is_cpp, file, shared_macros);
                        let first_decl_start = n
                            .child_by_field_name("declarator")
                            .map(|d| d.start_byte())
                            .unwrap_or_else(|| n.start_byte());
                        let line = n.start_position().row + 1;
                        for decl in n.children_by_field_name("declarator", &mut n.walk()) {
                            // 只有真正的函数声明才是 externDeclaration；
                            // `extern int32_t (*cj_push)(int32_t);` 是函数指针变量，不能当直接绑定。
                            let Some((func_decl, return_ptr, ident)) =
                                genuine_function_declarator!(decl)
                            else {
                                continue;
                            };
                            let Ok(name) = ident.utf8_text(source.as_bytes()) else {
                                continue;
                            };
                            if !reference_candidates.contains(name) {
                                continue;
                            }
                            let name = name.to_string();
                            let args_text = func_decl
                                .child_by_field_name("parameters")
                                .and_then(|p| p.utf8_text(source.as_bytes()).ok());
                            let ret_text = return_type_text!(n, first_decl_start, source);
                            let decl_text = decl.utf8_text(source.as_bytes()).unwrap_or("");
                            let macro_masked = ret_text
                                .as_deref()
                                .is_some_and(|t| contains_code_identifier(t, &macro_names))
                                || args_text
                                    .map(|t| contains_code_identifier(t, &macro_names))
                                    .unwrap_or(false)
                                || contains_code_identifier(decl_text, &macro_names);
                            let sig = if macro_masked {
                                None
                            } else {
                                match (ret_text, args_text) {
                                    (Some(ret), Some(args)) => {
                                        let ret_sig = return_text_with_pointer(&ret, return_ptr);
                                        resolve_c_signature(
                                            &ret_sig,
                                            args,
                                            &typedef_table,
                                            &shadowed_scalars,
                                        )
                                        .ok()
                                    }
                                    _ => None,
                                }
                            };
                            let mut fact = json!({
                                "file": file,
                                "line": line,
                                "column": decl.start_position().column + 1,
                                "role": "externDeclaration",
                                "signature": sig,
                                "externC": false,
                                "condition": condition,
                                "platformStatus": platform_status,
                                "macroWrapped": macro_masked,
                            });
                            if macro_masked {
                                fact["reason"] = json!("macro identifier in extern declaration");
                            }
                            if let Some(ref platforms) = platforms {
                                fact["platforms"] = json!(platforms);
                            }
                            references.entry(name).or_default().push(fact);
                        }
                    }
                }
            } else if kind == "call_expression" {
                if let Some(func) = n.child_by_field_name("function") {
                    let line = func.start_position().row + 1;
                    let column = func.start_position().column + 1;
                    let argc = n.child_by_field_name("arguments").map(|args| {
                        let mut count = 0usize;
                        let mut cursor = args.walk();
                        for child in args.named_children(&mut cursor) {
                            if child.kind() != "comment" {
                                count += 1;
                            }
                        }
                        count
                    });
                    let mut direct_name: Option<String> = None;
                    if func.kind() == "identifier" {
                        if let Ok(text) = func.utf8_text(source.as_bytes()) {
                            if reference_candidates.contains(text) {
                                direct_name = Some(text.to_string());
                            }
                        }
                    }
                    if let Some(name) = direct_name {
                        let mut macro_wrapped = macro_names.contains(&name);
                        if !macro_wrapped {
                            let mut p = n.parent();
                            while let Some(anc) = p {
                                let ak = anc.kind();
                                if matches!(
                                    ak,
                                    "preproc_def" | "preproc_function_def" | "preproc_call"
                                ) {
                                    macro_wrapped = true;
                                    break;
                                }
                                if ak == "call_expression" {
                                    if let Some(f) = anc.child_by_field_name("function") {
                                        if f.kind() == "identifier" {
                                            if let Ok(t) = f.utf8_text(source.as_bytes()) {
                                                if macro_names.contains(t) {
                                                    macro_wrapped = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                                p = anc.parent();
                            }
                        }
                        if !macro_wrapped {
                            // 宏参数可能改变实际参数量（如 `#define ARGS 1, 2`），
                            // 或把目标名作为宏实参传递；不展开宏，直接降级。
                            if let Some(args) = n.child_by_field_name("arguments") {
                                if let Ok(text) = args.utf8_text(source.as_bytes()) {
                                    if contains_code_identifier(text, &macro_names) {
                                        macro_wrapped = true;
                                    }
                                }
                            }
                        }
                        let shadowed = {
                            let mut p = n.parent();
                            let mut hit = false;
                            while let Some(anc) = p {
                                if let Some(owner) = method_owners.get(&anc.id()) {
                                    if classes
                                        .get(*owner)
                                        .copied()
                                        .flatten()
                                        .and_then(|id| shadow_cache.get(&id))
                                        .is_none_or(|members| members.contains(&name))
                                    {
                                        hit = true;
                                        break;
                                    }
                                }
                                if shadow_cache
                                    .get(&anc.id())
                                    .is_some_and(|s| s.contains(&name))
                                {
                                    hit = true;
                                    break;
                                }
                                p = anc.parent();
                            }
                            hit
                        };
                        // 调用者自身的语言链接不能证明被调用目标的链接。
                        let cpp_linkage_ok = !is_cpp || c_linkage_targets.contains(&name);
                        let (condition, platform_status, platforms) =
                            ancestor_preproc_context!(n, source, is_cpp, file, shared_macros);
                        let role = if shadowed || !cpp_linkage_ok {
                            "indirect"
                        } else {
                            "call"
                        };
                        let reason = if shadowed {
                            Some("shadowed_by_local_declaration")
                        } else if !cpp_linkage_ok {
                            Some("cpp_linkage_unproven")
                        } else {
                            None
                        };
                        let mut fact = json!({
                            "file": file,
                            "line": line,
                            "column": column,
                            "role": role,
                            "condition": condition,
                            "platformStatus": platform_status,
                            "macroWrapped": macro_wrapped,
                            "argumentCount": argc,
                        });
                        if let Some(reason) = reason {
                            fact["reason"] = json!(reason);
                            if reason == "cpp_linkage_unproven" {
                                let mut headers = Vec::new();
                                for include in root.named_children(&mut root.walk()) {
                                    if include.kind() == "preproc_include"
                                        && include.end_byte() <= n.start_byte()
                                    {
                                        if let Some(path) = include
                                            .child_by_field_name("path")
                                            .and_then(|v| v.utf8_text(source.as_bytes()).ok())
                                            .and_then(|v| v.strip_prefix('"'))
                                            .and_then(|v| v.strip_suffix('"'))
                                        {
                                            headers.push(
                                                Path::new(file)
                                                    .parent()
                                                    .unwrap_or(Path::new(""))
                                                    .join(path),
                                            );
                                        }
                                    }
                                }
                                fact["includedHeaders"] = json!(headers);
                            }
                        }
                        if let Some(ref platforms) = platforms {
                            fact["platforms"] = json!(platforms);
                        }
                        references.entry(name).or_default().push(fact);
                    } else if func.kind() != "identifier" {
                        for (name, _l, _c) in
                            subtree_target_identifiers!(func, source, reference_candidates)
                        {
                            let (condition, platform_status, platforms) =
                                ancestor_preproc_context!(n, source, is_cpp, file, shared_macros);
                            let mut fact = json!({
                                "file": file,
                                "line": line,
                                "column": column,
                                "role": "indirect",
                                "condition": condition,
                                "platformStatus": platform_status,
                                "macroWrapped": false,
                                "argumentCount": argc,
                                "reason": "indirect_call_expression",
                            });
                            if let Some(ref platforms) = platforms {
                                fact["platforms"] = json!(platforms);
                            }
                            references.entry(name).or_default().push(fact);
                        }
                    }
                    // 宏调用参数中的目标名称：不展开宏，记录 macroWrapped。
                    if func.kind() == "identifier" {
                        if let Ok(fname) = func.utf8_text(source.as_bytes()) {
                            if macro_names.contains(fname) {
                                if let Some(args) = n.child_by_field_name("arguments") {
                                    for (name, tline, tcol) in subtree_target_identifiers!(
                                        args,
                                        source,
                                        reference_candidates
                                    ) {
                                        let (condition, platform_status, platforms) = ancestor_preproc_context!(
                                            n,
                                            source,
                                            is_cpp,
                                            file,
                                            shared_macros
                                        );
                                        let mut fact = json!({
                                            "file": file,
                                            "line": tline,
                                            "column": tcol,
                                            "role": "macro",
                                            "condition": condition,
                                            "platformStatus": platform_status,
                                            "macroWrapped": true,
                                        });
                                        if let Some(ref platforms) = platforms {
                                            fact["platforms"] = json!(platforms);
                                        }
                                        references.entry(name).or_default().push(fact);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            ref_stack.extend(n.named_children(&mut n.walk()));
        }
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let line = n.start_position().row + 1;
        if n.kind() == "import_statement" {
            if n.children(&mut n.walk()).any(|part| part.kind() == "type") {
                continue;
            }
            let module = n
                .child_by_field_name("source")
                .and_then(|s| s.utf8_text(source.as_bytes()).ok())
                .unwrap_or("")
                .trim_matches(['\'', '"']);
            let mut todo = vec![n];
            while let Some(part) = todo.pop() {
                if part.kind() == "import_specifier" {
                    if let Ok(name) = part.utf8_text(source.as_bytes()) {
                        if names.contains(name) {
                            facts.entry(name.to_string()).or_default().push(
                                json!({"file":file,"line":line,"role":"namedImport","module":module}),
                            );
                        }
                    }
                }
                todo.extend(part.named_children(&mut part.walk()));
            }
            continue;
        }
        if matches!(n.kind(), "function_definition" | "declaration") {
            let first_decl_start = n
                .child_by_field_name("declarator")
                .map(|d| d.start_byte())
                .unwrap_or_else(|| n.start_byte());
            for decl in n.children_by_field_name("declarator", &mut n.walk()) {
                let mut ident = decl;
                while let Some(child) = ident.child_by_field_name("declarator").or_else(|| {
                    (ident.kind() == "parenthesized_declarator")
                        .then(|| ident.named_child(0))
                        .flatten()
                }) {
                    ident = child;
                }
                let Ok(name) = ident.utf8_text(source.as_bytes()) else {
                    continue;
                };
                if !names.contains(name) {
                    continue;
                }
                let name = name.to_string();
                let set_err = |reason: String, errors: &mut HashMap<String, String>| {
                    errors.entry(name.clone()).or_insert(reason);
                };
                // 目标声明节点自身含 ERROR/MISSING，或声明范围与文件内解析错误重叠，
                // 或祖先节点本身处于错误恢复区域：按目标相关解析错误阻断。
                let node_start = n.start_byte();
                let node_end = n.end_byte();
                let mut ancestor_bad = false;
                let mut p = n.parent();
                while let Some(parent) = p {
                    if parent.is_error() || parent.is_missing() {
                        ancestor_bad = true;
                        break;
                    }
                    p = parent.parent();
                }
                let overlapping = overlaps_parse_error(node_start, node_end, &error_ranges);
                if ancestor_bad || n.has_error() || overlapping.is_some() {
                    let where_pos = overlapping
                        .map(|(l, c)| format!("{file}:{l}:{c}"))
                        .unwrap_or_else(|| format!("{file}:{line}"));
                    set_err(
                        format!("target declaration affected by partial parse at {where_pos}"),
                        &mut errors,
                    );
                    continue;
                }
                let ident_line = ident.start_position().row + 1;
                if macro_names.contains(&name) {
                    set_err(
                        format!("macro-renamed target declaration: {file}:{ident_line}"),
                        &mut errors,
                    );
                    continue;
                }
                // 允许至多一层 pointer_declarator 包裹 function_declarator（如 `void *f()`），
                // 双指针/函数指针/数组/括号声明符仍按 unsupported 拒绝。
                let mut func_decl = decl;
                let mut return_ptr = 0usize;
                while func_decl.kind() == "pointer_declarator" {
                    return_ptr += 1;
                    let Some(inner) = func_decl.child_by_field_name("declarator") else {
                        break;
                    };
                    func_decl = inner;
                }
                if return_ptr > 1
                    || func_decl.kind() != "function_declarator"
                    || func_decl.child_by_field_name("declarator") != Some(ident)
                {
                    set_err(
                        format!(
                            "unsupported declarator: {file}:{}",
                            ident.start_position().row + 1
                        ),
                        &mut errors,
                    );
                    continue;
                }
                let mut parent = n.parent();
                let mut linkage = false;
                let mut nested_bad = false;
                while let Some(p) = parent {
                    match p.kind() {
                        "translation_unit" | "declaration_list" => {}
                        "linkage_specification"
                            if p.child_by_field_name("value")
                                .and_then(|x| x.utf8_text(source.as_bytes()).ok())
                                == Some("\"C\"") =>
                        {
                            linkage = true
                        }
                        kind if is_transparent_preproc(
                            kind,
                            p.utf8_text(source.as_bytes()).unwrap_or(""),
                            is_cpp,
                            outer_guard!(p, file, source),
                            shared_macros,
                        ) => {}
                        _ => {
                            set_err(
                                format!("conditional or nested symbol: {file}:{ident_line}"),
                                &mut errors,
                            );
                            nested_bad = true;
                            break;
                        }
                    }
                    parent = p.parent();
                }
                if nested_bad {
                    continue;
                }
                if symbol_renamed(
                    &source[n.start_byte()
                        ..n.child_by_field_name("body")
                            .map_or(n.end_byte(), |b| b.start_byte())],
                ) {
                    set_err("unsupported symbol rename".into(), &mut errors);
                    continue;
                }
                if is_cpp && !linkage {
                    set_err("C++ linkage unproven".into(), &mut errors);
                    continue;
                }
                if n.named_children(&mut n.walk()).any(|k| {
                    k.kind() == "storage_class_specifier"
                        && k.utf8_text(source.as_bytes()) == Ok("static")
                }) {
                    set_err("internal linkage".into(), &mut errors);
                    continue;
                }
                let is_extern = n.named_children(&mut n.walk()).any(|k| {
                    k.kind() == "storage_class_specifier"
                        && k.utf8_text(source.as_bytes()) == Ok("extern")
                });
                let Some(ret_text) = return_type_text!(n, first_decl_start, source) else {
                    set_err("return type".into(), &mut errors);
                    continue;
                };
                let Some(args) = func_decl.child_by_field_name("parameters") else {
                    set_err("parameters".into(), &mut errors);
                    continue;
                };
                let Ok(args_text) = args.utf8_text(source.as_bytes()) else {
                    set_err("parameters".into(), &mut errors);
                    continue;
                };
                // 宏出现在返回类型/参数/声明符中（如 `#define PTR *` 的 `uint8_t *PTR`）
                // 会隐藏真实声明形状；不展开宏，直接拒绝目标确认。
                let decl_text = decl.utf8_text(source.as_bytes()).unwrap_or("");
                if contains_code_identifier(&ret_text, &macro_names)
                    || contains_code_identifier(args_text, &macro_names)
                    || contains_code_identifier(decl_text, &macro_names)
                {
                    set_err(
                        format!("macro identifier in native declaration: {file}:{ident_line}"),
                        &mut errors,
                    );
                    continue;
                }
                let ret_sig_text = return_text_with_pointer(&ret_text, return_ptr);
                let sig_res = resolve_c_signature(
                    &ret_sig_text,
                    args_text,
                    &typedef_table,
                    &shadowed_scalars,
                );
                let sig = match sig_res {
                    Ok(sig) => sig,
                    Err(reason) => {
                        set_err(reason, &mut errors);
                        continue;
                    }
                };
                let extern_c_source = linkage && !is_header;
                if n.kind() == "declaration" && (is_extern || extern_c_source) {
                    references.entry(name.clone()).or_default().push(json!({
                        "file": file,
                        "line": line,
                        "role": "externDeclaration",
                        "signature": sig.clone(),
                        "externC": linkage,
                        "condition": Value::Null,
                        "platformStatus": "all",
                        "macroWrapped": false,
                    }));
                }
                clean_names.insert(name.clone());
                facts.entry(name).or_default().push(json!({
                    "file": file,
                    "line": line,
                    "role": if n.kind() == "function_definition" { "definition" } else { "declaration" },
                    "signature": sig,
                    "externC": linkage,
                    "externSpecified": is_extern,
                    "externCSourceDeclaration": extern_c_source,
                }));
            }
            continue;
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    // 坏文件中目标名称出现在代码区但没有取得任何干净声明/定义：无法排除目标
    // 声明被解析错误吞掉，按名称记录可定位错误，避免静默缺声明。
    if parse_error_count > 0 {
        let occurrences = code_token_occurrences(source, names);
        for (name, lines) in occurrences {
            if !clean_names.contains(&name) && !errors.contains_key(&name) {
                if let Some(line) = lines.first() {
                    errors.insert(
                        name.clone(),
                        format!(
                            "partial parse may hide target occurrence at {file}:{line} ({} error nodes)",
                            parse_error_count
                        ),
                    );
                }
            }
        }
    }
    Ok(NativeIndexOutcome {
        facts,
        references,
        name_errors: errors,
        parse_errors,
        parse_error_count,
    })
}

#[allow(dead_code)]
pub(crate) fn native(file: &str, source: &str, name: &str) -> Result<Vec<Value>> {
    native_with_macros(file, source, name, &HashMap::new(), None)
}

/// 清单证据入口：与 `native_index_with_macros` 采用相同的宏降级规则，
/// 覆盖声明、调用祖先、宏参数与宏定义中的目标名称，不展开宏。
pub(crate) fn native_with_macros(
    file: &str,
    source: &str,
    name: &str,
    shared_macros: &HashMap<String, usize>,
    typedef_root: Option<&Path>,
) -> Result<Vec<Value>> {
    use gitnexus_typescript::extractors::{try_init_ts_parser, TsLanguage};
    let ext = file.rsplit('.').next().unwrap_or("");
    let mut parser = match ext {
        "c" | "h" => gitnexus_c::extractors::try_init_c_parser(),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => {
            gitnexus_cpp::extractors::try_init_cpp_parser()
        }
        "m" | "mm" => gitnexus_objc::extractors::try_init_objc_parser(),
        "ets" => try_init_ts_parser(TsLanguage::TypeScript),
        _ => None,
    }
    .ok_or("unsupported native file")?;
    let tree = parser.parse(source, None).ok_or("parse failed")?;
    if tree.root_node().has_error() {
        return Err(format!("partial parse: {file}").into());
    }
    let is_cpp = is_cpp_source_file(file);
    let mut macro_names: HashSet<String> = collect_macro_names(source).into_iter().collect();
    macro_names.extend(shared_macros.keys().cloned());
    let typedef_build = build_typedef_context(typedef_root, file, source, shared_macros);
    macro_names.extend(typedef_build.closure_macros.iter().cloned());
    let typedef_table = typedef_build.table;
    let shadowed_scalars = shadowed_scalar_names(&typedef_table);
    let target_names: HashSet<String> = std::iter::once(name.to_string()).collect();
    if !renamed_targets(source, &target_names).is_empty() {
        return Err("unsupported symbol rename".into());
    }
    // 宏安全预检：不展开宏，但宏定义/调用祖先/宏参数牵连目标时保守拒绝。
    {
        let mut check_stack = vec![tree.root_node()];
        while let Some(n) = check_stack.pop() {
            if n.kind() == "declaration" {
                let text = n.utf8_text(source.as_bytes())?;
                if symbol_renamed(text) && contains_code_identifier(text, &target_names) {
                    return Err("unsupported symbol rename".into());
                }
            }
            let kind = n.kind();
            if matches!(kind, "preproc_def" | "preproc_function_def") {
                let text = n.utf8_text(source.as_bytes()).unwrap_or("");
                if contains_code_identifier(text, &target_names) {
                    return Err(format!(
                        "macro references target declaration: {file}:{}",
                        n.start_position().row + 1
                    )
                    .into());
                }
            } else if kind == "call_expression" {
                if let Some(func) = n.child_by_field_name("function") {
                    if func.kind() == "identifier" {
                        if let Ok(fname) = func.utf8_text(source.as_bytes()) {
                            if fname == name {
                                let mut p = n.parent();
                                while let Some(anc) = p {
                                    let ak = anc.kind();
                                    if matches!(
                                        ak,
                                        "preproc_def" | "preproc_function_def" | "preproc_call"
                                    ) {
                                        return Err(format!(
                                            "native reference is macro-wrapped: {file}:{}",
                                            n.start_position().row + 1
                                        )
                                        .into());
                                    }
                                    if ak == "call_expression" {
                                        if let Some(f) = anc.child_by_field_name("function") {
                                            if f.kind() == "identifier" {
                                                if let Ok(t) = f.utf8_text(source.as_bytes()) {
                                                    if macro_names.contains(t) {
                                                        return Err(format!(
                                                            "native reference is macro-wrapped: {file}:{}",
                                                            n.start_position().row + 1
                                                        )
                                                        .into());
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    p = anc.parent();
                                }
                                if let Some(args) = n.child_by_field_name("arguments") {
                                    if let Ok(text) = args.utf8_text(source.as_bytes()) {
                                        if contains_code_identifier(text, &macro_names) {
                                            return Err(format!(
                                                "macro argument in call to target: {file}:{}",
                                                n.start_position().row + 1
                                            )
                                            .into());
                                        }
                                    }
                                }
                            } else if macro_names.contains(fname) {
                                if let Some(args) = n.child_by_field_name("arguments") {
                                    if !subtree_target_identifiers!(args, source, &target_names)
                                        .is_empty()
                                    {
                                        return Err(format!(
                                            "target passed through macro invocation: {file}:{}",
                                            n.start_position().row + 1
                                        )
                                        .into());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            check_stack.extend(n.named_children(&mut n.walk()));
        }
    }
    let mut found = vec![];
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        let line = n.start_position().row + 1;
        if n.kind() == "import_statement" {
            // 类型导入不会提供运行时值，按 AST 关键字排除。
            if n.children(&mut n.walk()).any(|part| part.kind() == "type") {
                continue;
            }
            // 仅证明命名导入，未取得运行时注册表，不能声称已动态绑定。
            let module = n
                .child_by_field_name("source")
                .and_then(|s| s.utf8_text(source.as_bytes()).ok())
                .unwrap_or("")
                .trim_matches(['\'', '"']);
            let mut todo = vec![n];
            while let Some(part) = todo.pop() {
                if part.kind() == "import_specifier" && part.utf8_text(source.as_bytes())? == name {
                    found.push(
                        json!({"file":file,"line":line,"role":"namedImport","module":module}),
                    );
                }
                todo.extend(part.named_children(&mut part.walk()));
            }
            continue;
        }
        if matches!(n.kind(), "function_definition" | "declaration") {
            let first_decl_start = n
                .child_by_field_name("declarator")
                .map(|d| d.start_byte())
                .unwrap_or_else(|| n.start_byte());
            // 同一条声明可有多个声明符，共享返回类型与存储修饰符。不能只看首项。
            for decl in n.children_by_field_name("declarator", &mut n.walk()) {
                let mut ident = decl;
                while let Some(child) = ident.child_by_field_name("declarator").or_else(|| {
                    (ident.kind() == "parenthesized_declarator")
                        .then(|| ident.named_child(0))
                        .flatten()
                }) {
                    ident = child;
                }
                if ident.utf8_text(source.as_bytes())? != name {
                    continue;
                }
                // 单层指针返回值可窄化核对；双指针、变量及复杂嵌套声明符仍拒绝。
                let mut func_decl = decl;
                let mut return_ptr = 0usize;
                while func_decl.kind() == "pointer_declarator" {
                    return_ptr += 1;
                    let Some(inner) = func_decl.child_by_field_name("declarator") else {
                        break;
                    };
                    func_decl = inner;
                }
                if return_ptr > 1
                    || func_decl.kind() != "function_declarator"
                    || func_decl.child_by_field_name("declarator") != Some(ident)
                {
                    return Err(format!(
                        "unsupported declarator: {file}:{}",
                        ident.start_position().row + 1
                    )
                    .into());
                }
                let line = ident.start_position().row + 1;
                if macro_names.contains(name) {
                    return Err(format!("macro-renamed target declaration: {file}:{line}").into());
                }
                let mut parent = n.parent();
                let mut linkage = false;
                while let Some(p) = parent {
                    match p.kind() {
                        "translation_unit" | "declaration_list" => {}
                        "linkage_specification"
                            if p.child_by_field_name("value")
                                .and_then(|x| x.utf8_text(source.as_bytes()).ok())
                                == Some("\"C\"") =>
                        {
                            linkage = true
                        }
                        kind if is_transparent_preproc(
                            kind,
                            p.utf8_text(source.as_bytes()).unwrap_or(""),
                            is_cpp,
                            outer_guard!(p, file, source),
                            shared_macros,
                        ) => {}
                        _ => {
                            return Err(
                                format!("conditional or nested symbol: {file}:{line}").into()
                            )
                        }
                    }
                    parent = p.parent();
                }
                if symbol_renamed(
                    &source[n.start_byte()
                        ..n.child_by_field_name("body")
                            .map_or(n.end_byte(), |b| b.start_byte())],
                ) {
                    return Err("unsupported symbol rename".into());
                }
                if is_cpp && !linkage {
                    return Err("C++ linkage unproven".into());
                }
                if n.named_children(&mut n.walk()).any(|k| {
                    k.kind() == "storage_class_specifier"
                        && k.utf8_text(source.as_bytes()) == Ok("static")
                }) {
                    return Err("internal linkage".into());
                }
                let ret_text =
                    return_type_text!(n, first_decl_start, source).ok_or("return type")?;
                let args = func_decl
                    .child_by_field_name("parameters")
                    .ok_or("parameters")?
                    .utf8_text(source.as_bytes())?;
                let decl_text = decl.utf8_text(source.as_bytes()).unwrap_or("");
                if contains_code_identifier(&ret_text, &macro_names)
                    || contains_code_identifier(args, &macro_names)
                    || contains_code_identifier(decl_text, &macro_names)
                {
                    return Err(
                        format!("macro identifier in native declaration: {file}:{line}").into(),
                    );
                }
                let ret_sig_text = return_text_with_pointer(&ret_text, return_ptr);
                let sig =
                    resolve_c_signature(&ret_sig_text, args, &typedef_table, &shadowed_scalars)
                        .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
                found.push(json!({"file":file,"line":line,"role":if n.kind()=="function_definition"{"definition"}else{"declaration"},"signature":sig,"externC":linkage}));
            }
            continue;
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    Ok(found)
}

pub fn run(path: &Path, name: &str) -> Result<Value> {
    let manifest: Value = serde_json::from_slice(&fs::read(path)?)?;
    let root = path
        .canonicalize()?
        .parent()
        .ok_or("manifest directory")?
        .to_owned();
    let graph = inspect_cangjie_project(&relative(&root, &manifest["project"])?)?;
    if !graph.analysis.complete {
        return Err("incomplete Cangjie project".into());
    }
    let candidates: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.label == name && n.properties["symbolKind"] == "function")
        .collect();
    let node = one(&candidates).ok_or("missing or ambiguous Cangjie function")?;
    let callers: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.target_id == node.id)
        .map(|e| &e.source_id)
        .collect();
    let locations: Vec<_> = graph.nodes.iter().filter(|n| callers.contains(&&n.id))
        .map(|n|json!({"id":n.id,"file":n.properties["sourcePath"],"line":n.properties["startLine"]})).collect();
    let mut answer = resolve(&root, &manifest, name, &node.properties)?;
    answer["callers"] = json!(locations);
    answer["callerIds"] = json!(callers);
    Ok(answer)
}

/// 只核实清单范围内的外部符号和签名。清单映射不等于真实链接成功。
pub(crate) fn resolve(root: &Path, manifest: &Value, name: &str, props: &Value) -> Result<Value> {
    let entries = manifest["bindings"].as_array().ok_or("missing bindings")?;
    // 非目标条目也参与所有权校验，不能忽略无法识别的名称。
    if entries
        .iter()
        .any(|b| b["name"].as_str().is_none_or(|n| n.trim().is_empty()))
    {
        return Err("invalid binding name".into());
    }
    let links: Vec<_> = entries.iter().filter(|b| b["name"] == name).collect();
    let binding = one(&links).ok_or("missing or ambiguous explicit binding")?;
    let external = match binding.get("externalName") {
        None => name,
        Some(v) => v
            .as_str()
            .filter(|n| !n.is_empty() && n.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()))
            .ok_or("invalid external name")?,
    };
    if entries
        .iter()
        .filter(|b| b.get("externalName").unwrap_or(&b["name"]) == external)
        .count()
        != 1
    {
        return Err("ambiguous external name".into());
    }
    let marker = props["abiMarker"].as_str().ok_or("missing foreign/@C")?;
    if !props["condition"].is_null()
        || marker != binding["marker"]
        || (marker == "foreign") != (props["declarationOnly"] == true)
    {
        return Err("conditional or mismatched ABI marker/body".into());
    }
    let (params, ret) = props["signature"]
        .as_str()
        .and_then(|s| s.split_once(")"))
        .ok_or("signature")?;
    let sig = signature(
        ret.trim().strip_prefix(':').ok_or("result")?,
        &format!("{params})"),
        true,
    )
    .ok_or("unsupported Cangjie signature")?;
    let mut facts = Vec::new();
    let files = manifest["files"].as_array().ok_or("missing files")?;
    if files.len() > 64 {
        return Err("binding scope exceeds 64 files".into());
    }
    let mut remaining = 8 * 1024 * 1024u64;
    let mut sources: Vec<(String, String)> = Vec::new();
    let mut scope_macros = HashMap::new();
    for f in files {
        let path = relative(root, f)?;
        let meta = path.metadata()?;
        if !meta.is_file() {
            return Err("expected native file".into());
        }
        remaining = remaining
            .checked_sub(meta.len())
            .ok_or("native scope exceeds 8 MiB")?;
        let file_name = f.as_str().ok_or("path")?.to_string();
        let source = fs::read_to_string(path)?;
        for name in collect_macro_names(&source) {
            *scope_macros.entry(name).or_insert(0) += 1;
        }
        sources.push((file_name, source));
    }
    // 清单内所有文件共享宏标识符证据（有界 64 文件 / 8 MiB）。
    for (file_name, source) in &sources {
        facts.extend(native_with_macros(
            file_name,
            source,
            external,
            &scope_macros,
            Some(root),
        )?);
    }
    let by_role = |r: &str| facts.iter().filter(|f| f["role"] == r).collect::<Vec<_>>();
    let decl = by_role("declaration");
    let defs = by_role("definition");
    let definition = if marker == "foreign" {
        one(&defs).map(|d| &d["file"])
    } else if defs.is_empty() {
        Some(&props["sourcePath"])
    } else {
        None
    };
    if declaration_mismatch(&decl, binding)
        || definition != Some(&binding["definition"])
        || binding["signature"] != sig
        || decl.iter().chain(&defs).any(|f| f["signature"] != sig)
    {
        return Ok(
            json!({"status":"unknown","name":name,"missing":"unique matching declaration, definition and signature","native":facts,"cangjie":props}),
        );
    }
    let imports = by_role("namedImport");
    if let Some(mapping) = binding.get("arkts") {
        if !one(&imports)
            .is_some_and(|i| i["module"] == mapping["module"] && i["file"] == mapping["file"])
        {
            return Err("ArkTS named import not proven".into());
        }
    }
    Ok(
        json!({"status":"static_binding","externalName":external,"name":name,"binding":binding,"cangjie":props,"native":facts,
        "scope":"manifest files only","runtimeVerified":false,"unverified":["actual linker inputs","ArkTS runtime registration and conversion"]}),
    )
}
pub(crate) fn declaration_mismatch(decl: &[&Value], binding: &Value) -> bool {
    !one(decl).is_some_and(|d| d["file"] == binding["header"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_supports_empty_single_multi_and_whitespace() {
        assert_eq!(signature("Int32", "()", true), Some("i32()".into()));
        assert_eq!(signature("Int32", "(   )", true), Some("i32()".into()));
        assert_eq!(
            signature("Int32", "(x: Int64)", true),
            Some("i32(i64)".into())
        );
        assert_eq!(
            signature("UInt32", "(a: Int32, b: Int64)", true),
            Some("u32(i32,i64)".into())
        );
        assert_eq!(
            signature("Int32", "(x: CPointer<UInt64>)", true),
            Some("i32(ptr(u64))".into())
        );
        assert_eq!(
            signature("Int32", "(x: UInt64)", true),
            Some("i32(u64)".into())
        );
        // C/ObjC: explicit (void) is zero args; bare () is not proven.
        assert_eq!(signature("int32_t", "(void)", false), Some("i32()".into()));
        assert_eq!(
            signature("int32_t", "( void )", false),
            Some("i32()".into())
        );
        assert_eq!(signature("int32_t", "()", false), None);
        assert_eq!(signature("int32_t", "(   )", false), None);
        assert_eq!(
            signature("int32_t", "(int64_t window_number)", false),
            Some("i32(i64)".into())
        );
        assert_eq!(
            signature("int32_t", "(uint64_t x)", false),
            Some("i32(u64)".into())
        );
        assert_eq!(
            signature("int32_t", "(int64_t  window_number )", false),
            Some("i32(i64)".into())
        );
        // 单层定宽标量出指针已纳入窄支持。
        assert_eq!(
            signature("int32_t", "(int32_t *p)", false),
            Some("i32(ptr(i32))".into())
        );
        // 别名、结构体和未知返回类型继续保持 unsupported。
        assert_eq!(signature("int32_t", "(MyAlias x)", false), None);
        assert_eq!(signature("int32_t", "(struct Widget x)", false), None);
        assert_eq!(signature("void", "(void)", false), Some("void()".into()));
    }

    #[test]
    fn signature_fixed_width_scalars_and_unit_void_are_bounded() {
        let cases = [
            ("Int8", "int8_t", "i8"),
            ("UInt8", "uint8_t", "u8"),
            ("Int16", "int16_t", "i16"),
            ("UInt16", "uint16_t", "u16"),
            ("Int32", "int32_t", "i32"),
            ("UInt32", "uint32_t", "u32"),
            ("Int64", "int64_t", "i64"),
            ("UInt64", "uint64_t", "u64"),
            ("Float32", "float", "f32"),
            ("Float64", "double", "f64"),
            ("Bool", "bool", "bool"),
            ("Unit", "void", "void"),
        ];
        for (cj_ty, c_ty, canon) in cases {
            assert_eq!(scalar(cj_ty, true), Some(canon), "{cj_ty}");
            assert_eq!(scalar(c_ty, false), Some(canon), "{c_ty}");
            assert_eq!(
                signature(cj_ty, "()", true),
                Some(format!("{canon}()")),
                "{cj_ty}"
            );
            assert_eq!(
                signature(c_ty, "(void)", false),
                Some(format!("{canon}()")),
                "{c_ty}"
            );
        }
        // 方向不能混用（仓颉不写 int32_t，C 不写 Int32）。
        assert_eq!(scalar("Int32", false), None);
        assert_eq!(scalar("int32_t", true), None);
        // Unit/void 只允许返回类型或指针 pointee，不允许独立值参数。
        assert_eq!(signature("Unit", "()", true), Some("void()".into()));
        assert_eq!(signature("Int32", "(x: Unit)", true), None);
        assert_eq!(signature("int32_t", "(void x)", false), None);
        assert_eq!(signature("int32_t", "(int32_t x, void)", false), None);
        assert_eq!(
            signature("void", "(int32_t x)", false),
            Some("void(i32)".into())
        );
    }

    #[test]
    fn signature_single_level_pointer_matches_abi_not_polymorphically() {
        let cj_ptr = |t: &str| signature("Int32", &format!("(p: CPointer<{t}>)"), true);
        let c = |t: &str| signature("int32_t", &format!("({t})"), false);
        assert_eq!(cj_ptr("UInt32"), Some("i32(ptr(u32))".into()));
        for spelling in ["uint32_t *p", "uint32_t* p", "uint32_t *"] {
            assert_eq!(c(spelling), cj_ptr("UInt32"), "{spelling}");
        }
        // const 限定必须保留为 cptr(T)，不能与 CPointer<T>（非 const 指针）误判同构。
        assert_eq!(
            signature("Int32", "(p: CPointer<UInt32>)", true),
            Some("i32(ptr(u32))".into())
        );
        for spelling in ["const uint32_t *p", "uint32_t const *p"] {
            assert_eq!(
                signature("int32_t", &format!("({spelling})"), false),
                Some("i32(cptr(u32))".into()),
                "{spelling}"
            );
            assert_ne!(c(spelling), cj_ptr("UInt32"), "{spelling}");
        }
        assert_eq!(
            signature("CPointer<UInt8>", "()", true),
            Some("ptr(u8)()".into())
        );
        assert_eq!(
            signature("uint8_t *", "(void)", false),
            Some("ptr(u8)()".into())
        );
        // 返回值 const 指针同样保留限定。
        assert_eq!(
            signature("CPointer<UInt8>", "()", true),
            Some("ptr(u8)()".into())
        );
        assert_eq!(
            signature("const uint8_t *", "(void)", false),
            Some("cptr(u8)()".into())
        );
        assert_ne!(
            signature("const uint8_t *", "(void)", false),
            signature("CPointer<UInt8>", "()", true)
        );
        // 不透明指针：CPointer<Unit> 仅匹配非 const void*；const void* 是 cptr(void)。
        assert_eq!(cj_ptr("Unit"), Some("i32(ptr(void))".into()));
        for spelling in ["void *ctx", "void* ctx", "void *"] {
            assert_eq!(c(spelling), cj_ptr("Unit"), "{spelling}");
        }
        for spelling in ["const void *ctx", "void const *ctx"] {
            assert_eq!(c(spelling), Some("i32(cptr(void))".into()), "{spelling}");
            assert_ne!(c(spelling), cj_ptr("Unit"), "{spelling}");
        }
        assert_eq!(
            signature("CPointer<Unit>", "()", true),
            Some("ptr(void)()".into())
        );
        assert_eq!(
            signature("const void *", "(void)", false),
            Some("cptr(void)()".into())
        );
        // 顶层 const 标量值参数不改变 ABI，但需显式解析。
        assert_eq!(
            signature("int32_t", "(const int32_t x)", false),
            Some("i32(i32)".into())
        );
    }

    #[test]
    fn native_return_const_pointer_and_macro_declarator_are_parsed_safely() {
        let facts = native(
            "api.h",
            "const uint8_t *buffer_get(int32_t n);\n",
            "buffer_get",
        )
        .unwrap();
        assert_eq!(facts[0]["signature"], "cptr(u8)(i32)");
        assert_ne!(facts[0]["signature"], "ptr(u8)(i32)");
        let facts = native("api.h", "void *buffer_get(int32_t n);\n", "buffer_get").unwrap();
        assert_eq!(facts[0]["signature"], "ptr(void)(i32)");
        // #define PTR * 会让 uint8_t *PTR 在未展开时为单指针外观，必须拒绝声明事实。
        let names = ["cj_push"].into_iter().map(str::to_string).collect();
        let outcome = native_index(
            "api.h",
            "#define PTR *\nint32_t cj_push(uint8_t *PTR);\n",
            &names,
            &names,
        )
        .unwrap();
        assert!(outcome.name_errors.contains_key("cj_push"));
        assert!(!outcome.facts.contains_key("cj_push"));
        // #define 重命名目标：双向绑定都必须保守拒绝。
        let renamed = native_index(
            "use.c",
            "#define cj_push another_symbol\nint32_t cj_push(int32_t v) { return v; }\n",
            &names,
            &names,
        )
        .unwrap();
        assert!(renamed.name_errors.contains_key("cj_push"));
        assert!(renamed.references["cj_push"]
            .iter()
            .any(|r| r["role"] == "macro" && r["macroWrapped"] == true));
        // 宏字符串中的目标名称不是引用；注释同样忽略。
        let string_only = native_index(
            "use.c",
            "#define NAME \"cj_push\"\n// cj_push\nint32_t host(void) { return 0; }\n",
            &names,
            &names,
        )
        .unwrap();
        assert!(!string_only.references.contains_key("cj_push"));
        // 宏参数传递目标名称、宏丢弃调用都必须保留 macroWrapped 证据。
        let passed = native_index(
            "use.c",
            "#define INVOKE(f,v) f(v)\nint32_t host(void) { return INVOKE(cj_push,7); }\n",
            &names,
            &names,
        )
        .unwrap();
        assert!(passed.references["cj_push"]
            .iter()
            .any(|r| r["macroWrapped"] == true));
        let dropped = native_index(
            "use.c",
            "#define DROP(x) 0\nint32_t host(void) { return DROP(cj_push(7)); }\n",
            &names,
            &names,
        )
        .unwrap();
        assert!(dropped.references["cj_push"]
            .iter()
            .any(|r| r["macroWrapped"] == true && r["role"] == "call"));
    }

    #[test]
    fn native_call_site_arity_shadow_and_platform_context_are_bounded() {
        let names = ["cj_push"].into_iter().map(str::to_string).collect();
        // 参数个数证据被记录，交由 FFI binding 与 Cangjie signature 核对。
        let arity = native_index(
            "use.c",
            "int32_t host(void) { return cj_push(7, 8); }\n",
            &names,
            &names,
        )
        .unwrap();
        let call = arity.references["cj_push"]
            .iter()
            .find(|r| r["role"] == "call")
            .unwrap();
        assert_eq!(call["argumentCount"], 2);
        // 同名参数（函数指针）遮蔽目标：不得记录为直接 call。
        let shadow = native_index(
            "use.c",
            "int32_t host(int32_t (*cj_push)(int32_t)) { return cj_push(1); }\n",
            &names,
            &names,
        )
        .unwrap();
        assert!(shadow.references["cj_push"]
            .iter()
            .all(|r| r["role"] != "call"));
        assert!(shadow.references["cj_push"]
            .iter()
            .any(|r| r["role"] == "indirect" && r["reason"] == "shadowed_by_local_declaration"));
        // 局部 extern 声明被记录且签名可核对。
        let local_extern = native_index(
            "use.c",
            "int32_t host(void) { extern int32_t cj_push(int64_t x); return cj_push(1); }\n",
            &names,
            &names,
        )
        .unwrap();
        let ext = local_extern.references["cj_push"]
            .iter()
            .find(|r| r["role"] == "externDeclaration")
            .unwrap();
        assert_eq!(ext["signature"], "i32(i64)");
        // 复合 __cplusplus && _WIN32 不是透明包装，必须保留 Windows 平台。
        let cpp_cond = native_index(
            "use.cpp",
            "#if defined(__cplusplus) && defined(_WIN32)\nint32_t host(void) { return cj_push(1); }\n#endif\n",
            &names,
            &names,
        )
        .unwrap();
        let call = cpp_cond.references["cj_push"]
            .iter()
            .find(|r| r["condition"].is_string())
            .unwrap();
        assert_eq!(call["platformStatus"], "known");
        assert_eq!(call["platforms"], json!(["Windows"]));
        // C++ 缺少 extern "C" 声明时调用不能确认直接 C linkage。
        let cpp_local = native_index(
            "use.cpp",
            "namespace demo { int32_t host(void) { return cj_push(1); } }\n",
            &names,
            &names,
        )
        .unwrap();
        assert!(cpp_local.references["cj_push"]
            .iter()
            .any(|r| r["role"] == "indirect" && r["reason"] == "cpp_linkage_unproven"));
    }

    #[test]
    fn signature_rejects_unsound_abi_counterexamples() {
        // 宽度错配 Int64 vs uint64_t。
        assert_ne!(
            signature("Int64", "(x: Int64)", true),
            signature("int64_t", "(uint64_t x)", false)
        );
        // 有符号/无符号指针错配 CPointer<UInt32> vs int32_t*。
        assert_ne!(
            signature("Int32", "(p: CPointer<UInt32>)", true),
            signature("int32_t", "(int32_t *p)", false)
        );
        // 指针 vs 标量错配 CPointer<UInt32> vs uint32_t。
        assert_ne!(
            signature("Int32", "(p: CPointer<UInt32>)", true),
            signature("int32_t", "(uint32_t p)", false)
        );
        // 双指针与嵌套 CPointer 一律 None。
        assert_eq!(
            signature("Int32", "(p: CPointer<CPointer<UInt32>>)", true),
            None
        );
        assert_eq!(signature("int32_t", "(uint32_t **p)", false), None);
        // 结构体、typedef 别名、函数指针、变参、歧义 C 类型均 None。
        assert_eq!(signature("Int32", "(p: CPointer<Widget>)", true), None);
        assert_eq!(signature("Int32", "(x: Widget)", true), None);
        assert_eq!(signature("int32_t", "(struct Widget *p)", false), None);
        assert_eq!(signature("int32_t", "(struct Widget w)", false), None);
        assert_eq!(signature("int32_t", "(MyAlias x)", false), None);
        assert_eq!(signature("int32_t", "(MyAlias *p)", false), None);
        assert_eq!(
            signature("int32_t", "(int32_t (*cb)(int32_t))", false),
            None
        );
        assert_eq!(signature("int32_t", "(int32_t x, ...)", false), None);
        for ambiguous in ["int", "long", "size_t", "unsigned int", "uintptr_t"] {
            assert_eq!(
                signature("int32_t", &format!("({ambiguous} x)"), false),
                None,
                "{ambiguous}"
            );
        }
        assert_eq!(signature("Int32", "(x: CString)", true), None);
        // 指针自身限定/多限定词不猜。
        assert_eq!(
            signature("int32_t", "(const volatile int32_t *p)", false),
            None
        );
        assert_eq!(signature("int32_t", "(int32_t * const p)", false), None);
    }

    #[test]
    fn native_index_pointer_return_and_reference_evidence() {
        let names = |items: &[&str]| {
            items
                .iter()
                .map(|s| s.to_string())
                .collect::<std::collections::HashSet<_>>()
        };
        let facts = native("api.h", "uint8_t *buffer_get(int32_t n);\n", "buffer_get").unwrap();
        assert_eq!(facts[0]["signature"], "ptr(u8)(i32)");
        assert!(native("api.h", "uint8_t **buffer_get(int32_t n);\n", "buffer_get").is_err());
        assert!(native(
            "api.h",
            "struct Widget *buffer_get(int32_t n);\n",
            "buffer_get"
        )
        .is_err());
        let push_names = names(&["cj_push"]);
        let outcome = native_index(
            "use.c",
            "extern int32_t cj_push(int32_t value);\nint32_t host(int32_t v) { return cj_push(v); }\n",
            &push_names,
            &push_names,
        )
        .unwrap();
        let refs = &outcome.references["cj_push"];
        assert!(refs
            .iter()
            .any(|r| r["role"] == "call" && r["file"] == "use.c" && r["line"] == 2));
        assert!(refs
            .iter()
            .any(|r| { r["role"] == "externDeclaration" && r["signature"] == "i32(i32)" }));

        // 宏包装与条件编译平台随调用点证据附加，不展开宏。
        let macro_outcome = native_index(
            "macro.c",
            "#define CALL_PUSH(x) cj_push(x)\n",
            &push_names,
            &push_names,
        )
        .unwrap();
        assert!(macro_outcome.references["cj_push"]
            .iter()
            .any(|r| r["macroWrapped"] == true));
        let cond_outcome = native_index(
            "win.c",
            "#ifdef _WIN32\nint32_t host(void) { return cj_push(1); }\n#endif\n",
            &push_names,
            &push_names,
        )
        .unwrap();
        let call = cond_outcome.references["cj_push"]
            .iter()
            .find(|r| r["role"] == "call")
            .unwrap();
        assert_eq!(call["platformStatus"], "known");
        assert_eq!(call["platforms"], json!(["Windows"]));
        assert_eq!(call["condition"], "#ifdef _WIN32");
        // 复合条件不猜平台集合。
        let complex = native_index(
            "mix.c",
            "#if defined(_WIN32) && !defined(_WIN64)\nint32_t host(void) { return cj_push(1); }\n#endif\n",
            &push_names,
            &push_names,
        )
        .unwrap();
        let call = complex.references["cj_push"]
            .iter()
            .find(|r| r["role"] == "call")
            .unwrap();
        assert_eq!(call["platformStatus"], "unknown");
        assert!(call.get("platforms").is_none());
    }

    fn set_of(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn typedef_scalar_pointer_const_and_chain_expansion() {
        let src = "\
typedef uint64_t Handle;
typedef uint64_t CjguiAsyncMultilineMeasureHandle;
typedef int32_t StatusCode;
typedef double ScalarF64;
typedef bool Flag;
typedef void VoidAlias;
typedef void *Opaque;
typedef const void *ConstOpaque;
typedef uint32_t *OutU32;
typedef const uint8_t *ConstBytes;
typedef const uint32_t CUInt32;
typedef uint32_t StepA;
typedef StepA StepB;
typedef StepB StepC;
typedef uint32_t *U32Ptr;
typedef U32Ptr U32PtrAlias;
";
        let table = build_typedef_table(None, "api.h", src, &HashMap::new());
        let ok = |ret: &str, args: &str, expected: &str| {
            let got = signature_with_typedefs(ret, args, &table);
            assert_eq!(
                got.as_deref(),
                Ok(expected),
                "ret={ret} args={args} got={got:?}"
            );
        };
        ok("Handle", "(Handle h)", "u64(u64)");
        ok(
            "CjguiAsyncMultilineMeasureHandle",
            "(CjguiAsyncMultilineMeasureHandle *outHandle)",
            "u64(ptr(u64))",
        );
        ok(
            "uint64_t",
            "(CjguiAsyncMultilineMeasureHandle *outHandle)",
            "u64(ptr(u64))",
        );
        ok("Handle", "(const Handle *inHandle)", "u64(cptr(u64))");
        ok("Handle", "(Handle const *inHandle)", "u64(cptr(u64))");
        ok("const Handle", "(void)", "u64()");
        ok(
            "StatusCode",
            "(StatusCode a, ScalarF64 b, Flag c)",
            "i32(i32,f64,bool)",
        );
        ok("VoidAlias", "(void)", "void()");
        // 指针 typedef 直接用于参数（无额外 *）。
        ok("void", "(Opaque h)", "void(ptr(void))");
        ok(
            "Opaque",
            "(uint32_t id, OutU32 out)",
            "ptr(void)(u32,ptr(u32))",
        );
        ok(
            "void",
            "(ConstBytes b, OutU32 o)",
            "void(cptr(u8),ptr(u32))",
        );
        ok("void", "(CUInt32 v)", "void(u32)");
        ok("void", "(CUInt32 *p)", "void(cptr(u32))");
        // 多跳链式别名。
        ok("StepC", "(StepC x)", "u32(u32)");
        ok("StepC", "(StepC *p)", "u32(ptr(u32))");
        ok("U32PtrAlias", "(U32PtrAlias p)", "ptr(u32)(ptr(u32))");

        // 反例：void 值参数、指针 typedef 再叠 *（双指针）、const 指针与可变指针不等价。
        assert!(signature_with_typedefs("Handle", "(VoidAlias v)", &table).is_err());
        assert!(signature_with_typedefs("Handle", "(OutU32 *pp)", &table).is_err());
        assert!(signature_with_typedefs("Handle", "(U32PtrAlias *pp)", &table).is_err());
        assert!(signature_with_typedefs("Handle", "(ConstOpaque *pp)", &table).is_err());
        assert!(signature_with_typedefs("Handle", "(ConstOpaque o)", &table)
            .map(|s| s != "u64(ptr(void))")
            .unwrap_or(true));
        assert_eq!(
            signature_with_typedefs("Handle", "(const void *p)", &table).as_deref(),
            Ok("u64(cptr(void))")
        );
        // cptr(void) != ptr(void)：const void* 不可伪装成可写 CPointer<Unit>。
        assert_eq!(
            signature_with_typedefs("void", "(ConstOpaque o)", &table).as_deref(),
            Ok("void(cptr(void))")
        );
        assert_ne!(
            signature_with_typedefs("void", "(ConstOpaque o)", &table).unwrap(),
            signature("void", "(void *p)", false).unwrap()
        );
    }

    #[test]
    fn typedef_chain_hop_limit_and_cycles_are_bounded() {
        // 20 跳链超过 8 跳上限：拒绝（不展开），无死循环。
        let mut src = String::new();
        src.push_str("typedef uint32_t L0;\n");
        for i in 1..=20 {
            src.push_str(&format!("typedef L{} L{i};\n", i - 1));
        }
        src.push_str("void f(L20 x);\n");
        let out = native_index("api.h", &src, &set_of(&["f"]), &HashSet::new()).unwrap();
        assert!(!out.facts.contains_key("f"));
        assert!(out.name_errors.contains_key("f"));

        // 短链（3 跳）正常展开。
        let short =
            "typedef uint32_t S0;\ntypedef S0 S1;\ntypedef S1 S2;\ntypedef S2 S3;\nvoid f(S3 x);\n";
        let out2 = native_index("api.h", short, &set_of(&["f"]), &HashSet::new()).unwrap();
        assert_eq!(out2.facts["f"][0]["signature"], "void(u32)");

        // 自环 / 互环 / 链入环全部拒绝且无死循环。
        for cyc in [
            "typedef A A;\nvoid f(A x);\n",
            "typedef B A;\ntypedef A B;\nvoid f(A x);\n",
            "typedef A A;\ntypedef A B;\nvoid f(B x);\n",
        ] {
            let out = native_index("api.h", cyc, &set_of(&["f"]), &HashSet::new()).unwrap();
            assert!(!out.facts.contains_key("f"), "{cyc}");
            assert!(out.name_errors.contains_key("f"), "{cyc}");
            assert!(native("api.h", cyc, "f").is_err(), "{cyc}");
        }
    }

    #[test]
    fn typedef_unscoped_enum_abi_unknown_and_fixed_underlying_expansion() {
        // 普通未标定宽底层的 C enum：绝不猜 i32，给出 c_enum_underlying_type_abi_unknown。
        for src in [
            "typedef enum { A = 0, B = 1 } Status;\nStatus f(Status s);\n",
            "typedef enum NamedTag { A = 0, B = 1 } Status;\nStatus f(int32_t s);\n",
            "enum E { A = 0, B = 1 };\nvoid f(enum E e);\n",
        ] {
            let out = native_index("api.h", src, &set_of(&["f"]), &HashSet::new()).unwrap();
            assert!(!out.facts.contains_key("f"), "{src}");
            let err = out.name_errors.get("f").cloned().unwrap_or_default();
            assert!(
                err.contains("c_enum_underlying_type_abi_unknown"),
                "src={src} err={err} table={:?}",
                build_typedef_table(None, "api.h", src, &HashMap::new())
            );
            let direct = native("api.h", src, "f").unwrap_err().to_string();
            assert!(
                direct.contains("c_enum_underlying_type_abi_unknown"),
                "src={src} {direct}"
            );
        }

        // 非 enum 不支持参数与 enum 返回并存时，优先给出 enum ABI 诊断而非其它泛化错误。
        let cjgui_like = "\
typedef uint64_t CjguiAsyncMultilineMeasureHandle;
typedef struct { uint32_t width; } CjguiAsyncTextMetrics;
typedef enum { S_STARTED = 0, S_READY = 3 } CjguiAsyncMultilineMeasureStatus;
CjguiAsyncMultilineMeasureStatus MeasureBegin(const uint8_t *bytes, size_t len, NSFont *font, double width, CjguiAsyncMultilineMeasureHandle *outHandle);
";
        let out = native_index(
            "measure.h",
            cjgui_like,
            &set_of(&["MeasureBegin"]),
            &HashSet::new(),
        )
        .unwrap();
        assert!(!out.facts.contains_key("MeasureBegin"));
        assert!(out.name_errors["MeasureBegin"].contains("c_enum_underlying_type_abi_unknown"));

        // 显式固定底层类型 enum（命名 tag 干净 AST）-> 精确标量展开。
        let named_fixed =
            "typedef enum Tag : int32_t { A = 0 } FixedStatus;\nFixedStatus f(FixedStatus s);\n";
        assert_eq!(
            native("api.h", named_fixed, "f").unwrap()[0]["signature"],
            "i32(i32)"
        );
        // 匿名固定底层 enum（C23 写法，tree-sitter-c 0.23 会产孤立 ERROR）：token 兜底精确展开且不阻断干净目标。
        let anon_fixed =
            "typedef enum : int32_t { A = 0 } FixedStatus;\nFixedStatus f(FixedStatus s);\n";
        let anon_out = native_index("api.h", anon_fixed, &set_of(&["f"]), &HashSet::new()).unwrap();
        assert_eq!(anon_out.facts["f"][0]["signature"], "i32(i32)");
        assert!(!anon_out.name_errors.contains_key("f"));
        // uint32_t / uint64_t 固定底层同样支持。
        for (base, cj) in [("uint32_t", "u32"), ("int64_t", "i64"), ("uint8_t", "u8")] {
            let s = format!("typedef enum ETag : {base} {{ A = 0 }} EA;\nEA f(EA x);\n");
            assert_eq!(
                native("api.h", &s, "f").unwrap()[0]["signature"],
                format!("{cj}({cj})")
            );
        }
        // 非定宽底层（: int）不猜 i32。
        let non_fixed_underlying =
            "typedef enum UTag : int { A = 0 } UStatus;\nUStatus f(UStatus s);\n";
        assert!(native("api.h", non_fixed_underlying, "f").is_err());
        let non_fixed_idx = native_index(
            "api.h",
            non_fixed_underlying,
            &set_of(&["f"]),
            &HashSet::new(),
        )
        .unwrap();
        assert!(!non_fixed_idx.facts.contains_key("f"));
    }

    #[test]
    fn typedef_poisoned_conflicts_conditionals_macros_aggregates_and_double_pointers() {
        let cases = [
            // 双指针经 typedef 或声明符叠加
            "typedef uint32_t *U32Ptr;\nvoid f(U32Ptr *pp);\n",
            "typedef uint32_t *U32Ptr;\ntypedef U32Ptr *U32Ptr2;\nvoid f(U32Ptr2 pp);\n",
            "typedef uint32_t **PP;\nvoid f(PP pp);\n",
            // 预处理条件内 typedef（目标函数本身在条件外，隔离变量）
            "#ifdef FOO\ntypedef uint64_t H;\n#endif\nvoid f(H h);\n",
            "#ifndef FEATURE_BAR\ntypedef uint64_t H;\n#endif\nvoid f(H h);\n",
            "#if 1\ntypedef uint64_t H;\n#endif\nvoid f(H h);\n",
            "#ifdef FOO\ntypedef uint32_t H;\n#else\ntypedef uint64_t H;\n#endif\nvoid f(H h);\n",
            // 无条件与条件内同名 typedef 混用也中毒
            "typedef uint64_t H;\n#ifdef FOO\ntypedef uint32_t H;\n#endif\nvoid f(H h);\n",
            // 冲突/不同定义
            "typedef uint32_t H;\ntypedef uint64_t H;\nvoid f(H h);\n",
            "typedef uint64_t H;\ntypedef H H2;\ntypedef uint32_t H2;\nvoid f(H2 h);\n",
            // 非定宽基础 C 类型 typedef 不猜
            "typedef int H;\nvoid f(H h);\n",
            "typedef long H;\nvoid f(H h);\n",
            "typedef unsigned int H;\nvoid f(H h);\n",
            "typedef size_t H;\nvoid f(H h);\n",
            // 宏展开 typedef 类型 / 宏名重命名别名 / 宏体内生成 typedef
            "#define U64_MACRO uint64_t\ntypedef U64_MACRO H;\nvoid f(H h);\n",
            "#define H uint64_t\ntypedef uint64_t H;\nvoid f(H h);\n",
            "#define GEN_TYPEDEF_H typedef uint64_t H;\ntypedef uint32_t H;\nvoid f(H h);\n",
            "#define GEN_ONLY_TYPEDEF typedef uint64_t GOnly;\nGEN_ONLY_TYPEDEF\nvoid f(GOnly x);\n",
            // 宏类型说明符（ObjC NS_ENUM 等）不展开
            "typedef NS_ENUM(uint32_t, MyEnum) { A = 0 };\nvoid f(MyEnum x);\n",
            // struct / union / 函数指针 / 结构体指针 typedef
            "typedef struct { uint32_t x; } S;\nvoid f(S s);\n",
            "struct Named { int x; };\ntypedef struct Named SAlias;\nvoid f(SAlias s);\n",
            "struct Named { int x; };\ntypedef struct Named *SPtr;\nvoid f(SPtr p);\n",
            "typedef union { uint32_t u; float f; } U;\nvoid f(U u);\n",
            "typedef int (*Fn)(int);\nvoid f(Fn cb);\n",
            "typedef uint32_t Arr[4];\nvoid f(Arr a);\n",
            "typedef void (*VoidFn)(void);\nvoid f(VoidFn cb);\n",
        ];
        for src in cases {
            let out = native_index("api.h", src, &set_of(&["f"]), &HashSet::new()).unwrap();
            assert!(!out.facts.contains_key("f"), "must not verify: {src}");
            assert!(out.name_errors.contains_key("f"), "missing error: {src}");
            assert!(
                native("api.h", src, "f").is_err(),
                "native() must err: {src}"
            );
        }

        // ObjC Block typedef（.m ObjC 解析器）：拒绝展开。
        let block_src = "typedef int (^Block)(int x);\nvoid f(Block b);\n";
        let out = native_index("impl.m", block_src, &set_of(&["f"]), &HashSet::new()).unwrap();
        assert!(!out.facts.contains_key("f"));
        assert!(out.name_errors.contains_key("f"));

        // C 文件共享宏名（shared_macros 来自其它扫描文件）隐藏 typedef 底层：同样中毒。
        let mut shared = HashMap::new();
        shared.insert("REMOTE_U64".to_string(), 1usize);
        let remote = "typedef REMOTE_U64 H;\nvoid f(H x);\n";
        let out = native_index_with_macros(
            "api.h",
            remote,
            &set_of(&["f"]),
            &HashSet::new(),
            &shared,
            None,
        )
        .unwrap();
        assert!(!out.facts.contains_key("f"));

        // 指针指向非定宽 enum（CJGUI Failure *outFailure 形态）同样不猜 ptr(i32)。
        let enum_ptr =
            "typedef enum { A = 0, B = 1 } Failure;\nuint64_t poll(Failure *outFailure);\n";
        let ep_out =
            native_index("measure.h", enum_ptr, &set_of(&["poll"]), &HashSet::new()).unwrap();
        assert!(!ep_out.facts.contains_key("poll"));
        assert!(
            ep_out.name_errors["poll"].contains("c_enum_underlying_type_abi_unknown"),
            "{:?}",
            ep_out.name_errors
        );

        // 同一 typedef 声明多个声明符：`typedef uint32_t A, *B;` 分别得到标量与单层指针。
        let multi_decl = "typedef uint32_t A, *B;\nB pick(A a, B b);\n";
        assert_eq!(
            native("api.h", multi_decl, "pick").unwrap()[0]["signature"],
            "ptr(u32)(u32,ptr(u32))"
        );

        // 标准 include guard 与 C11 允许的完全相同重复 typedef：透明、可展开。
        let guarded = "#ifndef API_TYPEDEFS_H\n#define API_TYPEDEFS_H\ntypedef uint64_t H;\nvoid f(H h);\n#endif\n";
        assert_eq!(
            native("guarded.h", guarded, "f").unwrap()[0]["signature"],
            "void(u64)"
        );
        let same_dup = "typedef uint32_t H;\ntypedef uint32_t H;\nvoid f(H h);\n";
        assert_eq!(
            native("api.h", same_dup, "f").unwrap()[0]["signature"],
            "void(u32)"
        );
    }

    #[test]
    fn typedef_local_include_expansion_confinement_and_objc_import() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("include/sub")).unwrap();
        fs::write(
            root.join("include/types.h"),
            "#ifndef LOCAL_TYPES_H\n#define LOCAL_TYPES_H\ntypedef uint64_t BaseHandle;\ntypedef BaseHandle MeasureHandle;\ntypedef void *Opaque;\n#include \"sub/leaf.h\"\n#endif\n",
        )
        .unwrap();
        fs::write(
            root.join("include/sub/leaf.h"),
            "#ifndef LOCAL_LEAF_H\n#define LOCAL_LEAF_H\n#include \"../types.h\"\ntypedef MeasureHandle LeafHandle;\n#endif\n",
        )
        .unwrap();
        fs::write(
            root.join("include/mid.h"),
            "#include \"types.h\"\ntypedef MeasureHandle MidHandle;\n",
        )
        .unwrap();
        fs::write(root.join("fake_sys.h"), "typedef uint64_t SysOnlyHandle;\n").unwrap();
        fs::write(root.join("esc_types.h"), "typedef uint64_t EscHandle;\n").unwrap();

        // 主文件在 include/api.h，包含 ../include/mid.h（多级 hop 且跨目录回指），同时验证 <...> 系统头不读。
        fs::create_dir_all(root.join("src")).unwrap();
        let api_src = "\
#include \"../include/mid.h\"
#include <fake_sys.h>
MidHandle get_handle(void);
LeafHandle get_leaf(void);
void use_sys(SysOnlyHandle s);
";
        fs::write(root.join("src/api.h"), api_src).unwrap();
        let names = set_of(&["get_handle", "get_leaf", "use_sys"]);
        let out = native_index_with_macros(
            "src/api.h",
            api_src,
            &names,
            &HashSet::new(),
            &HashMap::new(),
            Some(root),
        )
        .unwrap();
        assert_eq!(out.facts["get_handle"][0]["signature"], "u64()");
        assert_eq!(out.facts["get_leaf"][0]["signature"], "u64()");
        assert!(
            !out.facts.contains_key("use_sys"),
            "<...> system header must never be read for typedefs: facts={:?}",
            out.facts
        );

        // 深度上限：第 4 跳头内的 typedef 可读，第 5 跳头不跟随（不可达）。
        fs::write(root.join("chain1.h"), "#include \"chain2.h\"\n").unwrap();
        fs::write(root.join("chain2.h"), "#include \"chain3.h\"\n").unwrap();
        fs::write(root.join("chain3.h"), "#include \"chain4.h\"\n").unwrap();
        fs::write(
            root.join("chain4.h"),
            "#include \"chain5.h\"\ntypedef uint64_t AtHop4;\n",
        )
        .unwrap();
        fs::write(root.join("chain5.h"), "typedef uint64_t DeepHandle;\n").unwrap();
        let depth_out = native_index_with_macros(
            "chain0.h",
            "#include \"chain1.h\"\nvoid at4(AtHop4 a);\nvoid deep(DeepHandle d);\n",
            &set_of(&["at4", "deep"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(root),
        )
        .unwrap();
        assert_eq!(depth_out.facts["at4"][0]["signature"], "void(u64)");
        assert!(
            !depth_out.facts.contains_key("deep"),
            "hop 5 typedef must not be expanded"
        );

        // #import "types.h"：ObjC `.m` 与 C 解析器下 `#import` 都能展开本地 typedef。
        fs::write(root.join("imp_types.h"), "typedef uint64_t ObjHandle;\n").unwrap();
        for (label, imp) in [
            ("impl.m", "#import \"imp_types.h\""),
            ("imp_c.c", "#import \"imp_types.h\""),
        ] {
            let src = format!("{imp}\nObjHandle make_handle(ObjHandle seed);\n");
            let out = native_index_with_macros(
                label,
                &src,
                &set_of(&["make_handle"]),
                &HashSet::new(),
                &HashMap::new(),
                Some(root),
            )
            .unwrap();
            assert_eq!(
                out.facts["make_handle"][0]["signature"], "u64(u64)",
                "{label}"
            );
        }

        // 路径逃逸：`#include "../outside.h"` 解析到 canonical root 之外 -> 绝不读取。
        let outer = tempfile::tempdir().unwrap();
        fs::write(
            outer.path().join("outside.h"),
            "typedef uint64_t EscapeH;\n",
        )
        .unwrap();
        let proj_root = outer.path().join("proj");
        fs::create_dir_all(proj_root.join("native")).unwrap();
        let esc_src = "#include \"../../outside.h\"\nEscapeH f(EscapeH x);\n";
        fs::write(proj_root.join("native/api.h"), esc_src).unwrap();
        let esc_out = native_index_with_macros(
            "native/api.h",
            esc_src,
            &set_of(&["f"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&proj_root),
        )
        .unwrap();
        assert!(
            !esc_out.facts.contains_key("f"),
            "path traversal include must not be read"
        );
        assert!(esc_out.name_errors.contains_key("f"));
    }

    #[test]
    fn manifest_resolve_supports_bounded_typedef_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("native")).unwrap();
        fs::write(
            root.join("native/types.h"),
            "typedef uint64_t CjguiHandle;\n",
        )
        .unwrap();
        fs::write(
            root.join("native/api.h"),
            "#include \"types.h\"\nCjguiHandle measure_handle(CjguiHandle h);\n",
        )
        .unwrap();
        fs::write(
            root.join("native/display.c"),
            "#include \"types.h\"\nCjguiHandle measure_handle(CjguiHandle h) { return h; }\n",
        )
        .unwrap();
        let manifest = json!({
            "project": ".",
            "files": ["native/types.h", "native/api.h", "native/display.c"],
            "bindings": [{
                "name": "measure", "externalName": "measure_handle", "marker": "foreign",
                "signature": "u64(u64)", "header": "native/api.h", "definition": "native/display.c"
            }]
        });
        let props = json!({
            "abiMarker": "foreign", "declarationOnly": true, "condition": null,
            "signature": "(h: UInt64): UInt64", "sourcePath": "src/main.cj"
        });
        let out = resolve(&root, &manifest, "measure", &props).unwrap();
        assert_eq!(out["status"], "static_binding", "{out:#}");

        // 非定宽 enum typedef 在 manifest 路径同样拒绝并给出具体诊断。
        fs::write(
            root.join("native/api.h"),
            "typedef enum { A = 0 } EStatus;\nEStatus measure_handle(CjguiHandle h);\n",
        )
        .unwrap();
        let props2 = json!({
            "abiMarker": "foreign", "declarationOnly": true, "condition": null,
            "signature": "(h: UInt64): Int32", "sourcePath": "src/main.cj"
        });
        let err = resolve(&root, &manifest, "measure", &props2)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("c_enum_underlying_type_abi_unknown"),
            "err={err}"
        );
    }

    fn names_set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reentry_and_raw_literals_do_not_hide_parameter_macros() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let raw = r##"const char *s=R"( " /* )";
const char *v=R"tag(
#define FAKE 1
#include "fake.h"
)tag";
#define PP *x
"##;
        fs::write(root.join("mid.hpp"), raw).unwrap();
        fs::write(
            root.join("wrap.h"),
            "#ifndef FOO_H\n#define FOO_H\n#define PP *x\n#endif\n",
        )
        .unwrap();
        for prelude in [
            "#include \"mid.hpp\"\n",
            "#define FOO_H\n#include \"wrap.h\"\n#undef FOO_H\n#include \"wrap.h\"\n",
        ] {
            let api = format!("{prelude}void cj_op(int32_t PP);\n");
            fs::write(root.join("api.h"), &api).unwrap();
            let out = native_index_with_macros(
                "api.h",
                &api,
                &names_set(&["cj_op"]),
                &HashSet::new(),
                &HashMap::new(),
                Some(root),
            )
            .unwrap();
            assert!(
                out.name_errors.contains_key("cj_op"),
                "{prelude} {:?}",
                out.facts
            );
            assert!(
                native_with_macros("api.h", &api, "cj_op", &HashMap::new(), Some(root)).is_err()
            );
        }
        assert_eq!(collect_macro_names(raw), ["PP"]);
        assert_eq!(
            local_quoted_includes("#include /* a\nb */ \"types.h\"\n"),
            ["types.h"]
        );
        for directive in ["include", "import"] {
            let text = format!("{raw}#{directive}\"types.h\"\n");
            assert_eq!(local_quoted_includes(&text), ["types.h"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_parent_uses_filesystem_target_for_resolution_and_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("actual/sub")).unwrap();
        std::os::unix::fs::symlink("actual/sub", root.join("link")).unwrap();
        fs::write(root.join("types.h"), "typedef int32_t T;\n").unwrap();
        fs::write(root.join("actual/types.h"), "typedef uint64_t T;\n").unwrap();
        let api = "#include \"link/../types.h\"\nvoid cj_op(T x);\n";
        fs::write(root.join("api.h"), api).unwrap();
        let out = native_index_with_macros(
            "api.h",
            api,
            &names_set(&["cj_op"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(root),
        )
        .unwrap();
        assert_eq!(out.facts["cj_op"][0]["signature"], "void(u64)");
        assert_eq!(
            native_with_macros("api.h", api, "cj_op", &HashMap::new(), Some(root)).unwrap()[0]
                ["signature"],
            "void(u64)"
        );
        let (deps, limited) = collect_local_typedef_headers(root, &["api.h".into()]);
        assert!(!limited);
        assert_eq!(deps, ["link/../types.h"]);
        fs::remove_file(root.join("actual/types.h")).unwrap();
        // 目标缺失时绝不能回退到根目录同名头。
        assert!(native_with_macros("api.h", api, "cj_op", &HashMap::new(), Some(root)).is_err());
    }

    #[test]
    fn rework_m1_macros_from_included_headers_reject_declarations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("native")).unwrap();
        // unlisted types.h：#define PP *x 使 Clang 看到 int32_t **，绝不能按单层指针 typedef 确认。
        fs::write(
            root.join("native/types.h"),
            "typedef int32_t *P;\n#define PP *x\n",
        )
        .unwrap();
        fs::write(root.join("native/mid.h"), "#include\"types.h\"\n").unwrap();
        let api = "#include \"mid.h\"\nvoid cj_op(P PP);\nvoid cj_good(P p);\n";
        fs::write(root.join("native/api.h"), api).unwrap();
        fs::write(
            root.join("native/host.c"),
            "#include \"api.h\"\nvoid cj_good(P p) { (void)p; }\n",
        )
        .unwrap();

        let names = names_set(&["cj_op", "cj_good"]);
        let out = native_index_with_macros(
            "native/api.h",
            api,
            &names,
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert!(!out.facts.contains_key("cj_op"), "{:?}", out.facts);
        assert!(
            out.name_errors.contains_key("cj_op"),
            "{:?}",
            out.name_errors
        );
        // 对照：无宏别名参数正常展开为单层指针 ptr(i32)，证明拒绝确实由 PP 宏引起。
        assert_eq!(out.facts["cj_good"][0]["signature"], "void(ptr(i32))");
        assert!(
            native_with_macros("native/api.h", api, "cj_op", &HashMap::new(), Some(&root)).is_err()
        );

        // manifest resolve 路径同样拒绝，不会给出 void(ptr(i32)) 的 static_binding。
        let manifest = json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "op", "externalName": "cj_op", "marker": "foreign",
                "signature": "void(ptr(i32))", "header": "native/api.h", "definition": "native/host.c"
            }]
        });
        let props = json!({
            "abiMarker": "foreign", "declarationOnly": true, "condition": null,
            "signature": "(x: CPointer<Int32>): Unit", "sourcePath": "src/main.cj"
        });
        match resolve(&root, &manifest, "op", &props) {
            Ok(v) => assert_ne!(v["status"], "static_binding", "{v:#}"),
            Err(_) => {}
        }
    }

    #[test]
    fn rework_m2_local_definitions_precede_scalar_shortcuts() {
        // 1) int32_t 被本地 enum 遮蔽：typedef 链与直接签名均不得走内建 i32 捷径。
        let s1 = "typedef enum {A} int32_t; typedef int32_t T; void cj_op(T x);\nvoid cj_direct(int32_t y);\n";
        let out = native_index(
            "api.h",
            s1,
            &names_set(&["cj_op", "cj_direct"]),
            &HashSet::new(),
        )
        .unwrap();
        assert!(!out.facts.contains_key("cj_op"));
        assert!(!out.facts.contains_key("cj_direct"));
        assert!(
            out.name_errors["cj_op"].contains(C_ENUM_ABI_UNKNOWN_REASON),
            "{:?}",
            out.name_errors
        );
        assert!(out.name_errors["cj_direct"].contains(C_ENUM_ABI_UNKNOWN_REASON));
        assert!(native("api.h", s1, "cj_op").is_err());

        // 2) 聚合、函数指针、数组、双指针、指针等遮蔽内建名时全部拒绝内建标量捷径。
        for bad in [
            "typedef struct { int a; } int32_t;\nvoid cj_op(int32_t v);\n",
            "typedef uint32_t *int32_t;\nvoid cj_op(int32_t *pp);\n",
            "typedef void (*int32_t)(int);\nvoid cj_op(int32_t cb);\n",
            "typedef uint32_t int32_t[4];\nvoid cj_op(int32_t a);\n",
            "typedef uint64_t int32_t;\ntypedef int32_t int32_t2;\ntypedef struct { int x; } int32_t2;\nvoid cj_op(int32_t2 v);\n",
        ] {
            let out = native_index("api.h", bad, &names_set(&["cj_op"]), &HashSet::new()).unwrap();
            assert!(!out.facts.contains_key("cj_op"), "must not use builtin scalar shortcut: {bad}");
            assert!(out.name_errors.contains_key("cj_op"), "{bad}");
            assert!(native("api.h", bad, "cj_op").is_err(), "{bad}");
        }

        // 3) 重定义为其它标量时按本地 typedef 展开，绝不按内建类型名展开。
        let u32_to_u64 = "typedef uint64_t uint32_t;\nvoid cj_op(uint32_t v);\n";
        let out =
            native_index("api.h", u32_to_u64, &names_set(&["cj_op"]), &HashSet::new()).unwrap();
        assert_eq!(out.facts["cj_op"][0]["signature"], "void(u64)");
        assert_eq!(
            native("api.h", u32_to_u64, "cj_op").unwrap()[0]["signature"],
            "void(u64)"
        );

        // 指针 typedef 遮蔽 int32_t（非叠加星号）应按 ptr(u32) 而非 i32；const 也不被剥离。
        let ptr_shadow =
            "typedef uint32_t *int32_t;\nvoid cj_op(int32_t p);\nvoid cj_const(const int32_t p);\n";
        let out = native_index(
            "api.h",
            ptr_shadow,
            &names_set(&["cj_op", "cj_const"]),
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(out.facts["cj_op"][0]["signature"], "void(ptr(u32))");
        assert_eq!(out.facts["cj_const"][0]["signature"], "void(ptr(u32))");
        let c_pointee = "typedef const uint32_t uint64_t;\nvoid cj_cp(const uint64_t *p);\n";
        let out2 =
            native_index("api.h", c_pointee, &names_set(&["cj_cp"]), &HashSet::new()).unwrap();
        assert_eq!(out2.facts["cj_cp"][0]["signature"], "void(cptr(u32))");

        // const pointee 遮蔽：typedef const uint64_t *uint32_t; 用 uint32_t 时必须保留 const 和 u64，不得退回 u32。
        let const_pointee = "typedef const uint64_t *uint32_t;\nvoid cj_cptr(uint32_t p);\n";
        let out_cp = native_index(
            "api.h",
            const_pointee,
            &names_set(&["cj_cptr"]),
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(out_cp.facts["cj_cptr"][0]["signature"], "void(cptr(u64))");

        // ObjC Block 遮蔽内建标量名：拒绝展开。
        let block_shadow = "typedef void (^int32_t)(int);\nvoid cj_block(int32_t b);\n";
        let out_b = native_index(
            "impl.m",
            block_shadow,
            &names_set(&["cj_block"]),
            &HashSet::new(),
        )
        .unwrap();
        assert!(
            !out_b.facts.contains_key("cj_block"),
            "Block typedef must not use int32_t shortcut: {:?}",
            out_b.facts
        );
    }

    #[test]
    fn rework_m3_fixed_enum_recovery_clean_file_scope_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("native")).unwrap();
        fs::write(root.join("native/plain.h"), "typedef enum { A=0 } T;\n").unwrap();
        fs::write(
            root.join("native/fixed_off.h"),
            "typedef enum : int32_t {A=0} T;\n",
        )
        .unwrap();

        // a) `/* feature */ #if 0` 内 inactive 匿名固定底层 enum 不得覆盖 `#else` 中的普通 enum T。
        let src_a = "/* feature */ #if 0\ntypedef enum : int32_t {A=0} T;\n#else\n#include \"plain.h\"\n#endif\nvoid cj_op(T x);\n";
        let out_a = native_index_with_macros(
            "native/api.h",
            src_a,
            &names_set(&["cj_op"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert!(!out_a.facts.contains_key("cj_op"), "{:?}", out_a.facts);
        assert!(
            out_a.name_errors["cj_op"].contains(C_ENUM_ABI_UNKNOWN_REASON),
            "{:?}",
            out_a.name_errors
        );

        // b) `#if 0` 内 include 固定底层 enum 头，active `#else` include 普通 enum 头。
        let src_b = "/* feature */ #if 0\n#include \"fixed_off.h\"\n#else\n#include \"plain.h\"\n#endif\nvoid cj_op(T x);\n";
        let out_b = native_index_with_macros(
            "native/api.h",
            src_b,
            &names_set(&["cj_op"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert!(!out_b.facts.contains_key("cj_op"), "{:?}", out_b.facts);
        assert!(out_b.name_errors["cj_op"].contains(C_ENUM_ABI_UNKNOWN_REASON));
        assert!(native("native/api.h", src_b, "cj_op").is_err());
        // manifest resolve（源码无 partial parse）也必须给出 enum ABI 错误而不是 i32 确认。
        fs::write(root.join("native/api.h"), src_b).unwrap();
        fs::write(
            root.join("native/host.c"),
            "#include \"api.h\"\nvoid cj_op(T x) {}\n",
        )
        .unwrap();
        let m_b = json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "op", "externalName": "cj_op", "marker": "foreign",
                "signature": "void(i32)", "header": "native/api.h", "definition": "native/host.c"
            }]
        });
        let p_b = json!({
            "abiMarker": "foreign", "declarationOnly": true, "condition": null,
            "signature": "(x: Int32): Unit", "sourcePath": "src/main.cj"
        });
        let e_b = resolve(&root, &m_b, "op", &p_b).unwrap_err().to_string();
        assert!(
            e_b.contains(C_ENUM_ABI_UNKNOWN_REASON),
            "manifest resolve must preserve enum ABI reason: {e_b}"
        );

        // c) 拼接的 `//` 注释吞掉下一行：被注释掉的匿名固定底层 enum 不得被 token 兜底提取。
        let spliced =
            "// hidden comment \\\ntypedef enum : int32_t {A=0} Ghost;\nvoid cj_ghost(Ghost x);\n";
        let out_c =
            native_index("api.h", spliced, &names_set(&["cj_ghost"]), &HashSet::new()).unwrap();
        assert!(
            !out_c.facts.contains_key("cj_ghost"),
            "spliced comment typedef must not expand"
        );
        assert!(native("api.h", spliced, "cj_ghost").is_err());

        // d) C++ raw 字符串中的 `typedef enum : int32_t` / `#if 0` / 花括号均不是代码。
        let cpp_src = "const char *raw = R\"tag( typedef enum : int32_t { A=0 } Fake; #if 0 { )tag\";\nconst char *s = \"} #if 0\";\ntypedef enum : int32_t { R_OK = 0 } RealFixed;\nextern \"C\" void cj_real(RealFixed r);\nextern \"C\" void cj_fake(Fake f);\n";
        let out_d = native_index(
            "api.cpp",
            cpp_src,
            &names_set(&["cj_real", "cj_fake"]),
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(
            out_d.facts["cj_real"][0]["signature"], "void(i32)",
            "{:?}",
            out_d.facts
        );
        assert!(
            !out_d.facts.contains_key("cj_fake"),
            "raw string must not produce typedefs"
        );

        // e) 函数体内局部 typedef（brace_depth > 0）不参与文件级匿名 enum 兜底。
        let local_src = "void helper(void) {\ntypedef enum : int32_t { A=0 } LocalT;\n}\nvoid cj_local(LocalT x);\n";
        let out_e = native_index(
            "api.h",
            local_src,
            &names_set(&["cj_local"]),
            &HashSet::new(),
        )
        .unwrap();
        assert!(!out_e.facts.contains_key("cj_local"), "{:?}", out_e.facts);

        // f) 畸形不平衡花括号或文件级 #if/#else 包裹的匿名 enum 一律拒绝兜底恢复。
        for bad in [
            "void unbalanced(void) {\n#if 1\n#endif\ntypedef enum : int32_t { A=0 } T;\nvoid cj_op(T x);\n",
            "typedef enum : int32_t { A=0 } T;\nvoid extra( {\nvoid cj_op(T x);\n",
            "#if 1\ntypedef enum : int32_t { A=0 } T;\n#endif\nvoid cj_op(T x);\n",
            "typedef enum : int32_t { A = (1 } B;\nvoid cj_op(B x);\n",
        ] {
            let out = native_index("api.h", bad, &names_set(&["cj_op"]), &HashSet::new()).unwrap();
            assert!(!out.facts.contains_key("cj_op"), "must reject malformed/guarded enum: {bad} -> {:?}", out.facts);
        }
    }

    #[test]
    fn rework_m4_include_guard_strict_transparency_and_prior_macro_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("native")).unwrap();
        fs::write(root.join("native/u64_defs.h"), "typedef uint64_t T;\n").unwrap();
        fs::write(root.join("native/leaf.h"), "typedef int32_t T;\n").unwrap();
        fs::write(
            root.join("native/wrap.h"),
            "#ifndef FOO_H\n#define FOO_H\n#include \"leaf.h\"\n#endif\n",
        )
        .unwrap();

        // FOO_H 先被定义；#ifdef FOO_H 下包含 u64 定义；随后 wrap.h 的 #ifndef FOO_H 主体在 Clang 中跳过。
        let api = "#define FOO_H\n#ifdef FOO_H\n#include \"u64_defs.h\"\n#endif\n#include \"wrap.h\"\nvoid cj_op(T t);\n";
        fs::write(root.join("native/api.h"), api).unwrap();
        let out = native_index_with_macros(
            "native/api.h",
            api,
            &names_set(&["cj_op"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert_eq!(
            out.facts["cj_op"][0]["signature"], "void(u64)",
            "{:?}",
            out.name_errors
        );
        assert!(
            native_with_macros("native/api.h", api, "cj_op", &HashMap::new(), Some(&root)).is_ok()
        );

        // FOO_H 定义在先前包含的另一个头里，wrap.h 同样必须被跳过。
        fs::write(root.join("native/define_foo.h"), "#define FOO_H\n").unwrap();
        let api2 = "#include \"define_foo.h\"\n#include \"wrap.h\"\ntypedef uint64_t T;\nvoid cj_op2(T t);\n";
        // 注意此处 wrap.h 若误读会与后面 typedef uint64_t T 冲突（leaf.h 为 int32_t）或中毒 T。
        let out2 = native_index_with_macros(
            "native/api.h",
            api2,
            &names_set(&["cj_op2"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert_eq!(
            out2.facts["cj_op2"][0]["signature"], "void(u64)",
            "{:?}",
            out2.name_errors
        );

        // 结构不严格的外层 guard（前面有 #include / 有 #else / #endif 后还有代码）不透明。
        fs::write(root.join("native/dep.h"), "typedef uint16_t Dep;\n").unwrap();
        for (label, guard_src) in [
            ("leading include", "#include \"dep.h\"\n#ifndef STRICT_GUARD_H\n#define STRICT_GUARD_H\ntypedef uint64_t G;\n#endif\nvoid cj_g(G g);\n"),
            ("has else", "#ifndef STRICT_GUARD_H\n#define STRICT_GUARD_H\ntypedef uint64_t G;\n#else\ntypedef uint32_t G;\n#endif\nvoid cj_g(G g);\n"),
            ("trailing code", "#ifndef STRICT_GUARD_H\n#define STRICT_GUARD_H\ntypedef uint64_t G;\n#endif\ntypedef uint16_t AfterT;\nvoid cj_g(G g);\n"),
        ] {
            let out = native_index_with_macros(
                "native/g.h",
                guard_src,
                &names_set(&["cj_g"]),
                &HashSet::new(),
                &HashMap::new(),
                Some(&root),
            )
            .unwrap();
            assert!(!out.facts.contains_key("cj_g"), "{label} must not be transparent: {:?}", out.facts);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rework_m6_symlinked_include_uses_logical_parent_dir() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("actual")).unwrap();
        fs::write(root.join("actual/entry.h"), "#include \"types.h\"\n").unwrap();
        fs::write(root.join("actual/types.h"), "typedef int32_t T;\n").unwrap();
        fs::write(root.join("types.h"), "typedef uint64_t T;\n").unwrap();
        symlink("actual/entry.h", root.join("via.h")).unwrap();

        let api = "#include \"via.h\"\nT cj_op(T x);\n";
        fs::write(root.join("api.h"), api).unwrap();
        fs::write(
            root.join("host.c"),
            "#include \"via.h\"\nT cj_op(T x) { return x; }\n",
        )
        .unwrap();

        let out = native_index_with_macros(
            "api.h",
            api,
            &names_set(&["cj_op"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert_eq!(
            out.facts["cj_op"][0]["signature"], "u64(u64)",
            "Clang uses sibling types.h of via.h: {:?}",
            out.name_errors
        );
        // via.h 本身直接作为当前解析文件时同样按其逻辑目录解析同级 types.h。
        fs::write(
            root.join("api_via.h"),
            "#include \"types.h\"\nT cj_op(T x);\n",
        )
        .unwrap();
        let entry_src =
            fs::read_to_string(root.join("actual/entry.h")).unwrap() + "T cj_op(T x);\n";
        fs::write(root.join("actual/entry.h"), &entry_src).unwrap();
        let out_via = native_index_with_macros(
            "via.h",
            &entry_src,
            &names_set(&["cj_op"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert_eq!(
            out_via.facts["cj_op"][0]["signature"], "u64(u64)",
            "{:?}",
            out_via.name_errors
        );
        assert_eq!(
            native_with_macros("api.h", api, "cj_op", &HashMap::new(), Some(&root)).unwrap()[0]
                ["signature"],
            "u64(u64)"
        );

        // manifest resolve 同样按逻辑目录确认 u64。
        let manifest = json!({
            "project": ".",
            "files": ["api.h", "host.c"],
            "bindings": [{
                "name": "op", "externalName": "cj_op", "marker": "foreign",
                "signature": "u64(u64)", "header": "api.h", "definition": "host.c"
            }]
        });
        let props = json!({
            "abiMarker": "foreign", "declarationOnly": true, "condition": null,
            "signature": "(x: UInt64): UInt64", "sourcePath": "src/main.cj"
        });
        let r = resolve(&root, &manifest, "op", &props).unwrap();
        assert_eq!(r["status"], "static_binding", "{r:#}");

        // 新鲜度闭包同样按逻辑路径记录 `types.h`（root 下）而非仅 `actual/types.h`。
        let (deps, limited) = collect_local_typedef_headers(&root, &["api.h".to_string()]);
        assert!(!limited);
        assert!(deps.contains(&"types.h".to_string()), "{deps:?}");
    }

    #[test]
    fn rework_m7_enum_identity_kept_distinct_in_dedup() {
        let src =
            "typedef enum A : int32_t {X} T;\ntypedef enum B : int32_t {Y} T;\nvoid cj_op(T x);\n";
        let out = native_index("api.h", src, &names_set(&["cj_op"]), &HashSet::new()).unwrap();
        assert!(!out.facts.contains_key("cj_op"), "{:?}", out.facts);
        assert!(out.name_errors.contains_key("cj_op"));
        assert!(native("api.h", src, "cj_op").is_err());

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("ea.h"), "typedef enum A : int32_t {X} T;\n").unwrap();
        fs::write(root.join("eb.h"), "typedef enum B : int32_t {Y} T;\n").unwrap();
        let multi = "#include \"ea.h\"\n#include \"eb.h\"\nvoid cj_op(T x);\n";
        let out2 = native_index_with_macros(
            "api.h",
            multi,
            &names_set(&["cj_op"]),
            &HashSet::new(),
            &HashMap::new(),
            Some(&root),
        )
        .unwrap();
        assert!(!out2.facts.contains_key("cj_op"), "{:?}", out2.facts);

        // 同名 tag 的相同 typedef 与普通 uint32_t 重复 typedef 仍正常去重。
        let same_tag =
            "typedef enum A : int32_t {X} T;\ntypedef enum A : int32_t T;\nvoid cj_op(T x);\n";
        assert_eq!(
            native("api.h", same_tag, "cj_op").unwrap()[0]["signature"],
            "void(i32)"
        );
    }

    #[test]
    fn rework_m8_enum_tag_and_inline_comment_preserve_abi_unknown_reason() {
        for src in [
            "typedef enum Tag {A} T;\nvoid cj_op(enum Tag x);\n",
            "typedef enum Tag {A} T;\nvoid cj_op(T /*value*/ x);\n",
            "typedef enum Tag {A} T;\nT /*ret*/ cj_op(T /*a, b*/ x, enum Tag /*e*/ y);\n",
            "enum Tag { A = 0 };\nvoid cj_op(enum Tag /*e*/ x);\n",
        ] {
            let out = native_index("api.h", src, &names_set(&["cj_op"]), &HashSet::new()).unwrap();
            assert!(!out.facts.contains_key("cj_op"), "{src}");
            let err = out.name_errors.get("cj_op").cloned().unwrap_or_default();
            assert!(
                err.contains(C_ENUM_ABI_UNKNOWN_REASON),
                "src={src} err={err}"
            );
            let native_err = native("api.h", src, "cj_op").unwrap_err().to_string();
            assert!(
                native_err.contains(C_ENUM_ABI_UNKNOWN_REASON),
                "src={src} native_err={native_err}"
            );
        }

        // tag 本身若是固定底层类型 `typedef enum Tag : int32_t { A } T;`，enum Tag 仍按 u32/i32 展开。
        let fixed = "typedef enum Tag : int32_t {A} T;\nvoid cj_op(enum Tag x);\n";
        assert_eq!(
            native("api.h", fixed, "cj_op").unwrap()[0]["signature"],
            "void(i32)"
        );
    }

    #[test]
    fn rework_m5_zero_space_includes_and_missing_candidates_in_freshness_closure() {
        assert_eq!(
            local_quoted_includes("#include\"types.h\"\n"),
            vec!["types.h"]
        );
        assert_eq!(
            local_quoted_includes("#import\"types.h\"\n"),
            vec!["types.h"]
        );
        assert_eq!(
            local_quoted_includes("#include_next \"types.h\"\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            local_quoted_includes("#includefoo \"types.h\"\n"),
            Vec::<String>::new()
        );

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("native")).unwrap();
        fs::write(root.join("native/api.h"), "#include \"mid.h\"\n").unwrap();
        fs::write(root.join("native/mid.h"), "#include\"types.h\"\n").unwrap();
        // types.h 尚不存在：候选路径也必须进入新鲜度跟踪列表，供创建时改变 stamp。
        let (deps_missing, limited_missing) =
            collect_local_typedef_headers(&root, &["native/api.h".to_string()]);
        assert!(!limited_missing);
        assert!(
            deps_missing.contains(&"native/types.h".to_string()),
            "{deps_missing:?}"
        );

        fs::write(root.join("native/types.h"), "typedef uint64_t T;\n").unwrap();
        let (deps_present, _) = collect_local_typedef_headers(&root, &["native/api.h".to_string()]);
        assert!(deps_present.contains(&"native/types.h".to_string()));

        // 超过 256 个头文件依赖时必须返回 limited=true（绝不静默截断后声称完整）。
        for i in 0..260 {
            fs::write(
                root.join(format!("native/h{i}.h")),
                format!("typedef uint8_t H{i};\n"),
            )
            .unwrap();
        }
        let mut chain_src = String::new();
        for i in 0..260 {
            chain_src.push_str(&format!("#include \"h{i}.h\"\n"));
        }
        fs::write(root.join("native/many.h"), chain_src).unwrap();
        let (_deps, limited_many) =
            collect_local_typedef_headers(&root, &["native/many.h".to_string()]);
        assert!(
            limited_many,
            "over 256 dependency files must report limited=true"
        );
    }
}
