use gitnexus_cangjie::graph::{inspect_cangjie_project, EdgeKind};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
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
    // 物理行先统一换行，再处理续行和行注释，宏与头文件保护共用同一口径。
    let source = source.replace("\r\n", "\n").replace('\r', "\n");
    let mut joined = String::with_capacity(source.len());
    for line in source.trim_start_matches('\u{feff}').split_inclusive('\n') {
        // 部分编译器允许续行符与换行之间夹空白，保守地收集这类宏。
        if let Some(prefix) = line
            .strip_suffix('\n')
            .and_then(|l| l.trim_end().strip_suffix('\\'))
        {
            joined.push_str(prefix);
        } else {
            joined.push_str(line);
        }
    }
    let mut chars = joined.chars().peekable();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for ch in chars.by_ref() {
                    if ch == '\n' {
                        out.push(ch);
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                out.push(' ');
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '*' && chars.next_if_eq(&'/').is_some() {
                        break;
                    }
                }
            }
            '"' | '\'' => {
                out.push(c);
                while let Some(ch) = chars.next() {
                    out.push(ch);
                    if ch == c || ch == '\n' {
                        break;
                    }
                    if ch == '\\' {
                        out.extend(chars.next());
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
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

fn return_text_with_pointer(ret: &str, return_ptr: usize) -> String {
    if return_ptr == 1 {
        format!("{} *", ret.trim())
    } else {
        ret.to_string()
    }
}

pub(crate) fn native_index(
    file: &str,
    source: &str,
    names: &HashSet<String>,
    reference_names: &HashSet<String>,
) -> std::result::Result<NativeIndexOutcome, String> {
    native_index_with_macros(file, source, names, reference_names, &HashMap::new())
}

/// 带扫描范围共享宏名集合的入口：跨头文件宏定义（如被包含头中的 DROP/PTR）
/// 也参与声明/调用/参数检查，规则与 `native()` 证据入口一致，不展开宏。
pub(crate) fn native_index_with_macros(
    file: &str,
    source: &str,
    names: &HashSet<String>,
    reference_names: &HashSet<String>,
    shared_macros: &HashMap<String, usize>,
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
                                    (Some(ret), Some(args)) => signature(
                                        &return_text_with_pointer(&ret, return_ptr),
                                        args,
                                        false,
                                    ),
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
                let Some(sig) = signature(&ret_sig_text, args_text, false) else {
                    set_err("unsupported native signature".into(), &mut errors);
                    continue;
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

pub(crate) fn native(file: &str, source: &str, name: &str) -> Result<Vec<Value>> {
    native_with_macros(file, source, name, &HashMap::new())
}

/// 清单证据入口：与 `native_index_with_macros` 采用相同的宏降级规则，
/// 覆盖声明、调用祖先、宏参数与宏定义中的目标名称，不展开宏。
pub(crate) fn native_with_macros(
    file: &str,
    source: &str,
    name: &str,
    shared_macros: &HashMap<String, usize>,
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
                    signature(&ret_sig_text, args, false).ok_or("unsupported native signature")?;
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
}
