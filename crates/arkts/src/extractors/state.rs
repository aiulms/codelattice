//! ArkTS state property extraction.
//!
//! ArkTS uses decorators like @State, @Prop, @Link, @Local, etc. to
//! declare reactive state properties on struct components.

/// An ArkTS state-decorated property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArkTsStateProperty {
    /// The property name.
    pub name: String,
    /// The decorator applied (e.g., "@State", "@Local", "@Prop").
    pub decorator: String,
    /// 1-based line number.
    pub line: usize,
    /// Type annotation (if present).
    pub type_name: Option<String>,
}

/// Known ArkTS state decorators.
pub const STATE_DECORATORS: &[&str] = &[
    "@State",
    "@Prop",
    "@Link",
    "@ObjectLink",
    "@BuilderParam",
    "@Local",
    "@StorageLink",
    "@StorageProp",
    "@LocalStorageLink",
    "@LocalStorageProp",
    "@Provide",
    "@Consume",
    "@Watch",
    "@ObservedV2",
    "@Trace",
    "@Param",
    "@Event",
    "@Monitor",
];

/// 归一化装饰器名称：去掉参数列表（如 `@Watch('onChange')` → `@Watch`）及首尾空白。
pub fn normalize_decorator_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .split_once('(')
        .map(|(head, _)| head.trim())
        .unwrap_or(trimmed)
}

/// Check if a decorator name (with or without arguments) is a known state decorator.
pub fn is_state_decorator(decorator: &str) -> bool {
    let normalized = normalize_decorator_name(decorator);
    STATE_DECORATORS.contains(&normalized)
}
