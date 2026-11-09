//! 调用解析：C 直接调用与 Objective-C 消息。
//!
//! stop-line：**没有静态依据就不产 CALLS 边**，且不产生悬空边（target 必须是
//! 已建符号节点）。本模块的全部启发式都写明理由，禁止无依据的"看起来像"。
//!
//! 解析依据（只有这些）：
//! 1. `self` / `super` -> 外层容器（类 / category 扩展的类 / protocol）的方法；
//! 2. `[ClassName ...]` -> 项目内唯一类的类方法（父类链仅在父类是唯一项目类时延伸）；
//! 3. 变量 -> 同一文件内**显式类型声明**（`Foo *x` / 参数 / `@property Foo *p` /
//!    ivar `Foo *_f`）且类型唯一时，解析实例方法；
//! 4. 其余：不产边，保留 selector / receiver / reason。

use std::collections::{BTreeMap, BTreeSet};

use crate::extractors::{
    ObjcCCallRaw, ObjcDeclarationKind, ObjcMessageRaw, ObjcSymbol, ObjcSymbolKind, ReceiverProbe,
    TypeHints,
};

// ---------------------------------------------------------------------------
// Confidence tiers（沿用 C 适配分层；方法派发保持 low-confidence 启发式）
// ---------------------------------------------------------------------------

/// 同一文件内直接 C 函数调用。
pub const CONFIDENCE_C_SAME_FILE: f64 = 0.90;
/// 调用项目头文件声明的 C 函数。
pub const CONFIDENCE_C_HEADER_DECLARED: f64 = 0.80;
/// 仅按名字唯一匹配项目 C 函数。
pub const CONFIDENCE_C_NAME_ONLY: f64 = 0.65;
/// `self` 消息命中容器方法。
pub const CONFIDENCE_MESSAGE_SELF: f64 = 0.90;
/// `[ClassName ...]` 命中项目类类方法。
pub const CONFIDENCE_MESSAGE_CLASS: f64 = 0.85;
/// 显式类型变量命中实例方法。
pub const CONFIDENCE_MESSAGE_TYPED_VARIABLE: f64 = 0.80;
/// 经父类链命中（每层递减后的固定档）。
pub const CONFIDENCE_MESSAGE_SUPERCLASS_CHAIN: f64 = 0.70;

// ---------------------------------------------------------------------------
// Resolution output
// ---------------------------------------------------------------------------

/// 解析结果状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallResolution {
    Resolved,
    Unresolved,
    Ambiguous,
}

impl CallResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::Unresolved => "unresolved",
            Self::Ambiguous => "ambiguous",
        }
    }
}

/// 最终 receiver 种类。命名与 preflight 契约一致：
/// `self|super|class|variable|expression|unknown`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverKind {
    SelfReceiver,
    SuperReceiver,
    Class,
    Variable,
    Expression,
    Unknown,
}

impl ReceiverKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfReceiver => "self",
            Self::SuperReceiver => "super",
            Self::Class => "class",
            Self::Variable => "variable",
            Self::Expression => "expression",
            Self::Unknown => "unknown",
        }
    }
}

/// 解析后的 Objective-C 消息记录。
#[derive(Debug, Clone, PartialEq)]
pub struct ObjcMessage {
    pub file: String,
    pub selector: String,
    pub selector_parts: Vec<String>,
    pub receiver_text: String,
    pub receiver_kind: ReceiverKind,
    pub container_owner: Option<String>,
    pub argument_count: usize,
    pub line: usize,
    pub column: usize,
    pub resolution: CallResolution,
    /// 未解析 / 歧义原因（`unresolved-receiver` / `unknown-class` /
    /// `ambiguous-selector` / `selector-not-found` / `no-enclosing-symbol`）。
    pub reason: Option<String>,
    /// 命中目标符号 ID（有边才有值）。
    pub target_symbol_id: Option<String>,
    pub confidence: Option<f64>,
    /// 命中的解析依据（`self-message` / `class-message` / `typed-variable` / `superclass-chain`）。
    pub resolution_rule: Option<String>,
    /// 外层符号（CALLS source 端点）。
    pub enclosing_symbol_id: Option<String>,
}

/// 解析后的 C 直接调用记录。
#[derive(Debug, Clone, PartialEq)]
pub struct ObjcCCall {
    pub file: String,
    pub callee_name: String,
    /// 实参个数（调用点语法证据，不参与解析决策）。
    pub argument_count: usize,
    pub line: usize,
    pub column: usize,
    pub resolution: CallResolution,
    /// `call-target-unresolved` / `ambiguous` / `function-pointer` / `no-enclosing-symbol`。
    pub reason: Option<String>,
    pub target_symbol_id: Option<String>,
    pub confidence: Option<f64>,
    /// 命中的解析依据（`same-file` / `header-declared` / `name-only-unique`）。
    pub resolution_rule: Option<String>,
    pub enclosing_symbol_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Project index
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct MethodCandidates {
    declarations: Vec<String>,
    definitions: Vec<String>,
    /// 同一 owner+selector 存在重复声明（symbol 层标记 ambiguous）：
    /// 解析阶段同样视为歧义，不产边（与 preflight 6.2 一致）。
    ambiguous: bool,
}

#[derive(Debug, Clone)]
struct FunctionCandidate {
    id: String,
    file: String,
    is_definition: bool,
    /// C 链接性（Review5 R4）：`static` 定义是内部链接，只在定义文件内可见，
    /// 不得跨文件连接。索引必须保留该事实，不能只按名字聚合。
    is_static: bool,
}

/// 项目级符号索引（解析所需的最小信息）。
#[derive(Debug, Clone, Default)]
pub struct ProjectIndex {
    /// 项目内类名（含 `@class` 前向声明）。
    class_names: BTreeSet<String>,
    /// 项目内 protocol 名。
    protocol_names: BTreeSet<String>,
    /// 类名 -> 父类文本候选（来自 `@interface Foo : NSObject`）。
    superclasses: BTreeMap<String, Vec<String>>,
    /// (owner, isClassMethod) -> selector -> 候选方法 ID。
    methods: BTreeMap<(String, bool), BTreeMap<String, MethodCandidates>>,
    /// C 函数名 -> 候选。
    functions: BTreeMap<String, Vec<FunctionCandidate>>,
    /// 文件 -> 该文件的显式类型提示（变量类型只认同文件声明）。
    hints_by_file: BTreeMap<String, TypeHints>,
    /// 符号 ID -> 文件。
    symbol_file: BTreeMap<String, String>,
    /// 方法符号 ID -> 是否类方法（`+`）。`self` / `super` 在类方法里查类方法。
    method_is_class_method: BTreeMap<String, bool>,
}

impl ProjectIndex {
    /// 构建项目索引。
    pub fn build(symbols: &[ObjcSymbol], hints_by_file: &BTreeMap<String, TypeHints>) -> Self {
        let mut index = ProjectIndex {
            hints_by_file: hints_by_file.clone(),
            ..Default::default()
        };

        for symbol in symbols {
            index
                .symbol_file
                .insert(symbol.id.clone(), symbol.file.clone());
            match symbol.kind {
                ObjcSymbolKind::Class => {
                    if let Some(owner) = &symbol.owner {
                        index.class_names.insert(owner.clone());
                    }
                }
                ObjcSymbolKind::Protocol => {
                    if let Some(owner) = &symbol.owner {
                        index.protocol_names.insert(owner.clone());
                    }
                }
                ObjcSymbolKind::Method => {
                    let Some(owner) = symbol.owner.clone() else {
                        continue;
                    };
                    let selector = symbol
                        .selector
                        .clone()
                        .unwrap_or_else(|| symbol.name.clone());
                    let entry = index
                        .methods
                        .entry((owner, symbol.is_class_method))
                        .or_default()
                        .entry(selector)
                        .or_default();
                    match symbol.declaration_kind {
                        ObjcDeclarationKind::Declaration => {
                            entry.declarations.push(symbol.id.clone())
                        }
                        ObjcDeclarationKind::Definition => {
                            entry.definitions.push(symbol.id.clone())
                        }
                        ObjcDeclarationKind::Forward => {}
                    }
                    if symbol.ambiguous {
                        entry.ambiguous = true;
                    }
                    index
                        .method_is_class_method
                        .insert(symbol.id.clone(), symbol.is_class_method);
                }
                ObjcSymbolKind::Function => {
                    index
                        .functions
                        .entry(symbol.name.clone())
                        .or_default()
                        .push(FunctionCandidate {
                            id: symbol.id.clone(),
                            file: symbol.file.clone(),
                            is_definition: symbol.declaration_kind
                                == ObjcDeclarationKind::Definition,
                            is_static: symbol.is_static,
                        });
                }
                ObjcSymbolKind::Category | ObjcSymbolKind::Property => {}
            }
        }

        // 合并父类信息（同一类在多个文件/多个 @interface 中出现时保留全部候选，
        // 冲突时解析阶段视为不唯一并放弃延伸父类链）。
        for hints in hints_by_file.values() {
            for (class, supers) in &hints.superclasses {
                let entry = index.superclasses.entry(class.clone()).or_default();
                for superclass in supers {
                    if !entry.contains(superclass) {
                        entry.push(superclass.clone());
                    }
                }
                entry.sort();
            }
        }

        index
    }

    /// 项目类名集合。
    pub fn class_names(&self) -> &BTreeSet<String> {
        &self.class_names
    }

    /// protocol 名集合。
    pub fn protocol_names(&self) -> &BTreeSet<String> {
        &self.protocol_names
    }

    fn is_project_class(&self, name: &str) -> bool {
        self.class_names.contains(name) || self.protocol_names.contains(name)
    }

    /// 唯一父类名（多个不同候选 -> None）。
    fn unique_superclass(&self, class: &str) -> Option<&str> {
        match self.superclasses.get(class).map(|v| v.as_slice()) {
            Some([only]) => Some(only.as_str()),
            _ => None,
        }
    }

    fn unique_file_type(&self, file: &str, name: &str) -> Option<String> {
        let hints = self.hints_by_file.get(file)?;
        hints.unique_type(name).map(simplify_type)
    }

    /// 当前作用域的词法绑定（Review5 R4）：名字在 `byte` 处被哪个显式声明遮蔽。
    ///
    /// 只有作用域区间覆盖 `byte` 的绑定才算证据；文件级同名类型提示不能
    /// 冒充当前作用域证据。多个不同类型命中 -> None（不唯一，放弃）。
    /// 三态词法查找（Review6 S1）。
    ///
    /// - `NoBinding`：当前位置没有遮蔽该名字的作用域绑定（可以继续类名判定）；
    /// - `Unique`：最近有效声明类型唯一（词法精确证据）；
    /// - `BoundAmbiguous`：**绑定存在但类型不确定**——名字已被局部声明遮蔽，
    ///   绝不允许回退成类消息；保守 unresolved，不产边。
    ///
    /// "最近有效声明"：作用域区间覆盖使用位置、声明点先于使用位置，取最深
    /// 作用域（内层块遮蔽外层/参数）。这是词法判定，不是类型推断。
    fn scoped_lookup(&self, file: &str, name: &str, byte: usize) -> ScopedLookup {
        let Some(hints) = self.hints_by_file.get(file) else {
            return ScopedLookup::NoBinding;
        };
        let mut effective: Vec<&crate::extractors::ScopedBinding> = hints
            .scoped_bindings
            .get(name)
            .into_iter()
            .flatten()
            .filter(|binding| {
                byte >= binding.start_byte
                    && byte < binding.end_byte
                    && binding.decl_start_byte <= byte
            })
            .collect();
        if effective.is_empty() {
            return ScopedLookup::NoBinding;
        }
        // 最深作用域优先（start_byte 最大 = 最内层块/最近进入的作用域）。
        let deepest = effective
            .iter()
            .map(|binding| binding.start_byte)
            .max()
            .unwrap();
        effective.retain(|binding| binding.start_byte == deepest);
        let mut types: BTreeSet<String> = effective
            .iter()
            .map(|binding| simplify_type(&binding.type_text))
            .filter(|type_name| !type_name.is_empty())
            .collect();
        match types.iter().next() {
            Some(type_name) if types.len() == 1 => ScopedLookup::Unique(type_name.clone()),
            _ => ScopedLookup::BoundAmbiguous,
        }
    }

    /// 名字在本文件是否有任何作用域绑定（用于排除跨作用域的文件级回退证据）。
    fn has_scoped_binding(&self, file: &str, name: &str) -> bool {
        self.hints_by_file
            .get(file)
            .is_some_and(|hints| hints.has_scoped_binding(name))
    }

    /// 外层符号是否类方法（`+`）：决定 `self` / `super` 查类方法还是实例方法。
    fn enclosing_is_class_method(&self, enclosing_symbol_id: Option<&str>) -> bool {
        enclosing_symbol_id
            .and_then(|id| self.method_is_class_method.get(id))
            .copied()
            .unwrap_or(false)
    }

    fn is_function_pointer(&self, file: &str, name: &str) -> bool {
        self.hints_by_file
            .get(file)
            .map(|hints| hints.function_pointers.contains(name))
            .unwrap_or(false)
    }

    // -----------------------------------------------------------------------
    // C direct calls
    // -----------------------------------------------------------------------

    /// 解析 C 直接调用（Review5 R4 规则）。
    ///
    /// 顺序与依据（每一步都写明理由，不确定就停在 unresolved/ambiguous）：
    /// 1. **同文件精确目标优先于全局同名歧义**：同文件存在定义（static 与否，
    ///    同文件内 static 可见）→ 0.90 same-file；同文件多份定义 → ambiguous。
    /// 2. C 链接性：其它文件的 `static` 定义是内部链接，**不可跨文件连接**，
    ///    从候选中剔除；剩余非 static 定义唯一 → 头声明 0.80 / 名称唯一 0.65；
    ///    多份 → ambiguous。
    /// 3. 无可见定义时，同文件声明（`extern`）是词法精确目标 → 0.80
    ///    same-file-declaration（典型场景：本文件 extern 声明 + 他文件 static
    ///    定义，绝不能连过去）。
    /// 4. 头文件声明唯一 → 0.80；多声明/多候选 → ambiguous；唯一声明 → 0.65。
    pub fn resolve_c_call(&self, raw: &ObjcCCallRaw) -> ObjcCCall {
        let mut call = ObjcCCall {
            file: raw.file.clone(),
            callee_name: raw.callee_name.clone(),
            argument_count: raw.argument_count,
            line: raw.line,
            column: raw.column,
            resolution: CallResolution::Unresolved,
            reason: None,
            target_symbol_id: None,
            confidence: None,
            resolution_rule: None,
            enclosing_symbol_id: raw.enclosing_symbol_id.clone(),
        };

        if raw.enclosing_symbol_id.is_none() {
            call.reason = Some("no-enclosing-symbol".to_string());
            return call;
        }
        // 间接调用（函数指针 / 成员函数指针表达式）不解析，不产边。
        if raw.callee_node_kind != "identifier"
            || self.is_function_pointer(&raw.file, &raw.callee_name)
        {
            call.reason = Some("function-pointer".to_string());
            return call;
        }

        let Some(candidates) = self.functions.get(&raw.callee_name) else {
            call.reason = Some("call-target-unresolved".to_string());
            return call;
        };

        // 1. 同文件定义优先（在全局同名歧义判定之前）。
        let same_file_definitions: Vec<&FunctionCandidate> = candidates
            .iter()
            .filter(|candidate| candidate.is_definition && candidate.file == raw.file)
            .collect();
        if same_file_definitions.len() > 1 {
            return ambiguous_c(&mut call, "ambiguous-callee");
        }
        if let Some(definition) = same_file_definitions.first() {
            return resolved_c(
                &mut call,
                definition.id.clone(),
                CONFIDENCE_C_SAME_FILE,
                "same-file",
            );
        }

        // 2. C 链接性过滤：他文件 static 定义不可达（内部链接）。
        let linkable_definitions: Vec<&FunctionCandidate> = candidates
            .iter()
            .filter(|candidate| candidate.is_definition && !candidate.is_static)
            .collect();
        match linkable_definitions.len() {
            0 => {}
            1 => {
                let definition = linkable_definitions[0];
                let has_header_declaration = candidates
                    .iter()
                    .any(|candidate| !candidate.is_definition && is_header_path(&candidate.file));
                return if has_header_declaration {
                    resolved_c(
                        &mut call,
                        definition.id.clone(),
                        CONFIDENCE_C_HEADER_DECLARED,
                        "header-declared",
                    )
                } else {
                    resolved_c(
                        &mut call,
                        definition.id.clone(),
                        CONFIDENCE_C_NAME_ONLY,
                        "name-only-unique",
                    )
                };
            }
            _ => return ambiguous_c(&mut call, "ambiguous-callee"),
        }

        // 3. 同文件声明是词法精确目标（如 `extern` 声明 + 实现在项目外，或
        //    他文件只剩 static 定义——后者绝不能连过去）。
        let same_file_declaration = candidates
            .iter()
            .find(|candidate| !candidate.is_definition && candidate.file == raw.file);
        if let Some(declaration) = same_file_declaration {
            return resolved_c(
                &mut call,
                declaration.id.clone(),
                CONFIDENCE_C_HEADER_DECLARED,
                "same-file-declaration",
            );
        }

        // 4. 仅剩他文件 static 定义：内部链接不可跨文件连接，如实记录后停。
        let only_static_elsewhere = candidates
            .iter()
            .any(|candidate| candidate.is_definition && candidate.is_static);
        if only_static_elsewhere {
            call.reason = Some("static-internal-linkage".to_string());
            return call;
        }

        // 5. 无定义路径：唯一头文件声明 -> 0.80；多声明 -> ambiguous；唯一声明 -> 0.65。
        let declarations: Vec<&FunctionCandidate> = candidates.iter().collect();
        let header_declarations: Vec<&FunctionCandidate> = declarations
            .iter()
            .filter(|candidate| is_header_path(&candidate.file))
            .copied()
            .collect();
        if header_declarations.len() == 1 {
            return resolved_c(
                &mut call,
                header_declarations[0].id.clone(),
                CONFIDENCE_C_HEADER_DECLARED,
                "header-declared",
            );
        }
        if header_declarations.len() > 1 || declarations.len() > 1 {
            return ambiguous_c(&mut call, "ambiguous-callee");
        }
        if let Some(declaration) = declarations.first() {
            return resolved_c(
                &mut call,
                declaration.id.clone(),
                CONFIDENCE_C_NAME_ONLY,
                "name-only-unique",
            );
        }

        call.reason = Some("call-target-unresolved".to_string());
        call
    }

    // -----------------------------------------------------------------------
    // Objective-C messages
    // -----------------------------------------------------------------------

    /// 解析 Objective-C 消息。
    pub fn resolve_message(&self, raw: &ObjcMessageRaw) -> ObjcMessage {
        let mut message = ObjcMessage {
            file: raw.file.clone(),
            selector: raw.selector.clone(),
            selector_parts: raw.selector_parts.clone(),
            receiver_text: raw.receiver_text.clone(),
            receiver_kind: ReceiverKind::Unknown,
            container_owner: raw.container_owner.clone(),
            argument_count: raw.argument_count,
            line: raw.line,
            column: raw.column,
            resolution: CallResolution::Unresolved,
            reason: None,
            target_symbol_id: None,
            confidence: None,
            resolution_rule: None,
            enclosing_symbol_id: raw.enclosing_symbol_id.clone(),
        };

        let receiver_kind = self.classify_receiver(raw);
        message.receiver_kind = receiver_kind;

        if raw.enclosing_symbol_id.is_none() {
            message.reason = Some("no-enclosing-symbol".to_string());
            return message;
        }

        match receiver_kind {
            ReceiverKind::SelfReceiver => {
                // self 只查容器自身方法（不延伸父类链）：父类方法是否被覆盖需要
                // 运行时信息，preflight 只允许 super 走父类链。
                let Some(owner) = raw.container_owner.clone() else {
                    message.reason = Some("unresolved-receiver".to_string());
                    return message;
                };
                let is_class_method =
                    self.enclosing_is_class_method(raw.enclosing_symbol_id.as_deref());
                match self.lookup_method(&owner, is_class_method, &raw.selector) {
                    MethodLookup::Hit(id) => {
                        message.resolution = CallResolution::Resolved;
                        message.target_symbol_id = Some(id);
                        message.confidence = Some(CONFIDENCE_MESSAGE_SELF);
                        message.resolution_rule = Some("self-message".to_string());
                    }
                    MethodLookup::Ambiguous => {
                        message.resolution = CallResolution::Ambiguous;
                        message.reason = Some("ambiguous-selector".to_string());
                    }
                    MethodLookup::Miss => {
                        message.reason = Some("selector-not-found".to_string());
                    }
                }
            }
            ReceiverKind::SuperReceiver => {
                // super 从唯一项目父类开始查找（父类不在项目内 -> unknown-class，不猜）。
                let Some(owner) = raw.container_owner.clone() else {
                    message.reason = Some("unresolved-receiver".to_string());
                    return message;
                };
                let Some(superclass) = self.project_superclass(&owner) else {
                    message.reason = Some("unknown-class".to_string());
                    return message;
                };
                let is_class_method =
                    self.enclosing_is_class_method(raw.enclosing_symbol_id.as_deref());
                self.apply_chain_lookup(
                    &mut message,
                    self.lookup_chain(
                        &superclass,
                        &raw.selector,
                        is_class_method,
                        CONFIDENCE_MESSAGE_SELF,
                    ),
                    "super-message",
                );
            }
            ReceiverKind::Class => {
                let receiver = raw.receiver_text.as_str();
                if !self.is_project_class(receiver) {
                    // 语法上像类名，但项目内不存在该类（系统/框架类）：不猜。
                    message.reason = Some("unknown-class".to_string());
                    return message;
                }
                self.apply_chain_lookup(
                    &mut message,
                    self.lookup_chain(receiver, &raw.selector, true, CONFIDENCE_MESSAGE_CLASS),
                    "class-message",
                );
            }
            ReceiverKind::Variable => {
                // Review6 S1：三态区分——绑定存在但不确定时保留 unresolved 证据，
                // 绝不降级成类消息或用跨作用域文件级提示补边。
                let type_name = match self.scoped_lookup(
                    &raw.file,
                    &raw.receiver_text,
                    raw.receiver_start_byte,
                ) {
                    ScopedLookup::Unique(type_name) => Some(type_name),
                    ScopedLookup::BoundAmbiguous => {
                        message.reason = Some("ambiguous-receiver-binding".to_string());
                        return message;
                    }
                    ScopedLookup::NoBinding => {
                        if self.has_scoped_binding(&raw.file, &raw.receiver_text) {
                            // 名字只在其它作用域有绑定：文件级提示是跨作用域证据。
                            message.reason = Some("unresolved-receiver".to_string());
                            return message;
                        }
                        // property/ivar/文件级显式声明仍是合法回退证据。
                        self.unique_file_type(&raw.file, &raw.receiver_text)
                    }
                };
                let Some(type_name) = type_name else {
                    message.reason = Some("unresolved-receiver".to_string());
                    return message;
                };
                if !self.is_project_class(&type_name) {
                    // `id` / `instancetype` 是动态类型：明确不做派发建模。
                    message.reason = Some(if is_dynamic_type(&type_name) {
                        "unresolved-receiver".to_string()
                    } else {
                        "unknown-class".to_string()
                    });
                    return message;
                }
                self.apply_chain_lookup(
                    &mut message,
                    self.lookup_chain(
                        &type_name,
                        &raw.selector,
                        false,
                        CONFIDENCE_MESSAGE_TYPED_VARIABLE,
                    ),
                    "typed-variable",
                );
            }
            ReceiverKind::Expression | ReceiverKind::Unknown => {
                // 表达式 receiver 需要类型推断：明确不做，保留证据不产边。
                message.reason = Some("unresolved-receiver".to_string());
            }
        }

        message
    }

    /// 把父类链查找结果写入消息记录。
    fn apply_chain_lookup(&self, message: &mut ObjcMessage, lookup: ChainLookup, rule: &str) {
        match lookup {
            ChainLookup::Hit { id, confidence } => {
                message.resolution = CallResolution::Resolved;
                message.target_symbol_id = Some(id);
                message.confidence = Some(confidence);
                message.resolution_rule = Some(rule.to_string());
            }
            ChainLookup::Ambiguous => {
                message.resolution = CallResolution::Ambiguous;
                message.reason = Some("ambiguous-selector".to_string());
            }
            ChainLookup::UnknownClass => {
                message.reason = Some("unknown-class".to_string());
            }
            ChainLookup::Miss => {
                message.reason = Some("selector-not-found".to_string());
            }
        }
    }

    /// 唯一的项目内父类（父类缺失 / 多候选 / 项目外 -> None）。
    fn project_superclass(&self, owner: &str) -> Option<String> {
        let superclass = self.unique_superclass(owner)?;
        self.is_project_class(superclass)
            .then(|| superclass.to_string())
    }

    /// receiver 分类（只在有语法依据时用 `class`；大小写仅作为"非项目变量"的
    /// 命名约定信号，且永远不因此产边——项目外类仍记 `unknown-class`）。
    fn classify_receiver(&self, raw: &ObjcMessageRaw) -> ReceiverKind {
        match raw.receiver_probe {
            ReceiverProbe::SelfReceiver => ReceiverKind::SelfReceiver,
            ReceiverProbe::SuperReceiver => ReceiverKind::SuperReceiver,
            ReceiverProbe::Expression => ReceiverKind::Expression,
            ReceiverProbe::Unknown => ReceiverKind::Unknown,
            ReceiverProbe::Identifier => {
                let name = raw.receiver_text.as_str();
                // Review6 S1：词法遮蔽优先——**绑定存在（含不确定）**即禁止回退
                // 成类消息；只有当前文件确无该名字的作用域绑定时才做类名判定。
                // `void invoke(Foo *Foo) { { id Foo = 0; [Foo ping]; } }` 中 Foo
                // 是被遮蔽的变量名，不是类接收者。
                match self.scoped_lookup(&raw.file, name, raw.receiver_start_byte) {
                    ScopedLookup::Unique(_) | ScopedLookup::BoundAmbiguous => {
                        return ReceiverKind::Variable;
                    }
                    ScopedLookup::NoBinding => {}
                }
                if self.is_project_class(name) {
                    return ReceiverKind::Class;
                }
                // Review6 S1：名字在其它作用域有局部绑定时，文件级同名提示只是
                // 跨作用域证据，不作为本位置"确定类型"的回退依据。
                let cross_scope_hint = self.has_scoped_binding(&raw.file, name);
                if !cross_scope_hint && self.unique_file_type(&raw.file, name).is_some() {
                    return ReceiverKind::Variable;
                }
                if name.chars().next().is_some_and(|c| c.is_uppercase()) {
                    // ObjC 命名约定：大写开头且不是已声明变量 -> 按类名处理，
                    // 但因为不在项目内，最终会落到 `unknown-class` 且不产边。
                    ReceiverKind::Class
                } else {
                    ReceiverKind::Variable
                }
            }
        }
    }

    /// 实例/类方法查找 + 父类链（仅当每层父类都是唯一项目类）。
    fn lookup_chain(
        &self,
        owner: &str,
        selector: &str,
        is_class_method: bool,
        base_confidence: f64,
    ) -> ChainLookup {
        let mut current = owner.to_string();
        let mut depth = 0usize;
        let mut visited: BTreeSet<String> = BTreeSet::new();

        loop {
            if !visited.insert(current.clone()) || !self.is_project_class(&current) {
                return ChainLookup::UnknownClass;
            }
            match self.lookup_method(&current, is_class_method, selector) {
                MethodLookup::Hit(id) => {
                    return ChainLookup::Hit {
                        id,
                        confidence: if depth == 0 {
                            base_confidence
                        } else {
                            CONFIDENCE_MESSAGE_SUPERCLASS_CHAIN
                        },
                    }
                }
                MethodLookup::Ambiguous => return ChainLookup::Ambiguous,
                MethodLookup::Miss => {
                    let Some(superclass) = self.unique_superclass(&current) else {
                        // 没有父类信息 / 父类候选不唯一：不再延伸，按未找到处理。
                        return ChainLookup::Miss;
                    };
                    if !self.is_project_class(superclass) {
                        // 父类不在项目内：不能确认实现，不产边。
                        return ChainLookup::Miss;
                    }
                    current = superclass.to_string();
                    depth += 1;
                    if depth > 64 {
                        return ChainLookup::Miss;
                    }
                }
            }
        }
    }

    fn lookup_method(&self, owner: &str, is_class_method: bool, selector: &str) -> MethodLookup {
        let Some(candidates) = self
            .methods
            .get(&(owner.to_string(), is_class_method))
            .and_then(|selectors| selectors.get(selector))
        else {
            return MethodLookup::Miss;
        };
        // 重复声明已标记 ambiguous -> 不产边（不猜"哪个才是真的"）。
        if candidates.ambiguous {
            return MethodLookup::Ambiguous;
        }
        // 优先定义节点（同一声明/定义的唯一实现）。
        if candidates.definitions.len() == 1 {
            return MethodLookup::Hit(candidates.definitions[0].clone());
        }
        if candidates.definitions.is_empty() && candidates.declarations.len() == 1 {
            return MethodLookup::Hit(candidates.declarations[0].clone());
        }
        MethodLookup::Ambiguous
    }
}

enum MethodLookup {
    Hit(String),
    Ambiguous,
    Miss,
}

/// 词法绑定三态（Review6 S1）。
enum ScopedLookup {
    /// 当前位置没有作用域绑定（可继续类名/文件级判定）。
    NoBinding,
    /// 最近有效声明类型唯一。
    Unique(String),
    /// 绑定存在但类型不唯一：绝不回退类消息，保守 unresolved。
    BoundAmbiguous,
}

enum ChainLookup {
    Hit { id: String, confidence: f64 },
    Ambiguous,
    UnknownClass,
    Miss,
}

fn resolved_c(call: &mut ObjcCCall, id: String, confidence: f64, rule: &str) -> ObjcCCall {
    call.resolution = CallResolution::Resolved;
    call.target_symbol_id = Some(id);
    call.confidence = Some(confidence);
    call.reason = None;
    call.resolution_rule = Some(rule.to_string());
    call.clone()
}

fn ambiguous_c(call: &mut ObjcCCall, reason: &str) -> ObjcCCall {
    call.resolution = CallResolution::Ambiguous;
    call.reason = Some(reason.to_string());
    call.clone()
}

fn is_header_path(file: &str) -> bool {
    file.rsplit_once('.')
        .map(|(_, extension)| extension == "h")
        .unwrap_or(false)
}

/// 类型文本简化：取最后一个 token 并去掉 `*`，仅用于"是否项目类"的匹配。
///
/// 这不是类型推断：源码里写了什么就取什么（例如 `const Foo *` -> `Foo`），
/// 匹配不上项目类就放弃解析。
pub fn simplify_type(type_text: &str) -> String {
    let mut tokens: Vec<&str> = type_text.split_whitespace().collect();
    while let Some(token) = tokens.pop() {
        let cleaned = token.trim_matches(|c: char| c == '*' || c == '(' || c == ')');
        if !cleaned.is_empty() && !is_type_qualifier(cleaned) {
            return cleaned.to_string();
        }
    }
    String::new()
}

fn is_type_qualifier(token: &str) -> bool {
    matches!(
        token,
        "const"
            | "volatile"
            | "static"
            | "extern"
            | "inline"
            | "__weak"
            | "__strong"
            | "__unsafe_unretained"
            | "__autoreleasing"
            | "__block"
            | "_Nullable"
            | "_Nonnull"
            | "nullable"
            | "nonnull"
    )
}

/// 动态/无类型语义的类型文本（`id` / `instancetype` / `Class`）：不做派发建模。
fn is_dynamic_type(type_name: &str) -> bool {
    matches!(type_name, "id" | "instancetype" | "Class" | "SEL")
}
