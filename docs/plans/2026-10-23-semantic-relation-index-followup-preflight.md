# Semantic Relation Index — Follow-up Preflight

日期：2026-10-23
状态：preflight only（本包不实现）
上游：`2026-10-23-project-boundary-query-correctness-preflight.md`

## 1. 为什么另列一包

本次“项目边界与查询输出正确性”修复包只处理已有图上的投影、根语义、可见性、
扫描完整性和查询契约。字面量索引、kind 注册关系、仓颉 → C ABI → Python
跨语言关系不属于同一证据层：它们需要新的采集器与证据模型，如果在查询修复中
顺手用字符串/同名匹配补边，会把“命中字符串”包装成“语义关系”，制造假边。

本 preflight 先冻结真实用例、证据类型和验收 fixture；实现另开 execution card。

## 2. 非目标 / stop-lines

- **字符串命中 ≠ 注册关系**：`register("foo")` 出现在字符串里，不自动产生
  `REGISTERS(foo)` 边。
- **同名 ≠ 跨语言调用边**：Cangjie `foo` 与 Python `foo` 同名，不自动产生
  `CALLS`/`BINDS` 边；必须有 ABI/注册/调用点证据。
- 不做动态执行、不做 import 运行时解析、不做符号链接猜测。
- 不修改 live repo，不新增外部服务依赖。
- 新边默认 `confidence` 不高于证据允许的等级，未知保持 `unknown`。

## 3. 用例（先有真实问题，再有索引）

| ID | 真实用例 | 期望回答 | 当前缺口 |
|----|----------|----------|----------|
| U1 | “这个字符串常量注册了哪个 handler？” | 字符串 → 注册调用 → handler 符号，附文件/行/证据 | 只有字符串引用，没有注册语义 |
| U2 | “改这个 kind 字符串会影响哪些分发点？” | kind 值 → 注册/查找点 → 受影响处理函数 | 无 kind 值索引 |
| U3 | “仓颉导出的 C ABI 函数被哪个 Python 模块消费？” | Cangjie 导出声明 → ABI 符号 → Python 调用点 | 无跨语言 ABI 边 |
| U4 | “同名 `foo` 是同一个能力还是历史副本？” | 明确“同名但无绑定证据”，列出两处声明与文件身份 | 同名易被误并 |

## 4. 证据类型（必须可回放、可反驳）

1. **Literal evidence**：字符串字面量节点 + 所在文件/行 + 原始文本。
2. **Registration evidence**：被调用函数名/签名 + 注册参数位置 + 目标符号解析结果
   （resolved / ambiguous / unresolved）。
3. **Kind registry evidence**：kind 常量/字符串值 + 注册表写入点 + 查找点。
4. **ABI evidence**：显式导出修饰符（如 `@C`/`export`/C ABI 声明）+ ABI 名称 +
   头文件/绑定声明；只有声明能被当作导出证据。
5. **Cross-language binding evidence**：Python `ctypes`/`cffi` 加载的库名 +
   符号名字符串 + 调用点；缺一不可。
6. **Negative evidence**：同名但无绑定证据时必须输出 `same-name-only`，
   禁止升级为边。

每条边必须带：
`evidenceKind`、`confidence`、`reason`、`sourceFile/sourceLine`、
`targetFile/targetLine`（能定位时）、`unresolvedReason`（不能定位时）。

## 5. 建议的契约字段（实现时冻结）

- `REGISTERS`：`{keyLiteral, keyKind, handlerSymbolId, registrationSite, confidence, reason}`
- `KIND_REGISTRY`：`{kindValue, registrySymbolId, lookupSites[], confidence}`
- `EXPORTS_ABI`：`{sourceSymbolId, abiName, abiKind, confidence, reason}`
- `BINDS_ABI`：`{abiName, consumerSymbolId, bindingSite, libraryRef, confidence}`
- 所有新边：source/target 必须指向已存在节点；dangling = 0。

## 6. 验收 fixture 计划

| Fixture | 内容 | 必须证明 |
|---------|------|----------|
| `fixtures/semantic-relations/literal-registry` | 字符串 key + 注册函数 + handler | U1/U2；字符串命中但无注册调用 → 无边 |
| `fixtures/semantic-relations/cangjie-c-abi` | Cangjie `@C`/导出函数 + C 头声明 | U3 前半；无 ABI 声明不产边 |
| `fixtures/semantic-relations/python-ctypes` | `ctypes.CDLL` + 符号名 + 调用点 | U3 后半；缺绑定证据不产边 |
| `fixtures/semantic-relations/same-name-negative` | 两个语言同名 `foo`，无绑定 | U4；输出 `same-name-only` 而非边 |

验收必须包含：
- 正例边集精确相等（不是“非空”）；
- 负例边集为空且带 negative reason；
- unresolved/ambiguous 不伪装成 resolved；
- `danglingEdges=0`；
- 新索引不影响现有 Rust CALLS 基线与 `symbols/modules` 投影契约。

## 7. 实施顺序（建议）

1. Literal index（纯同语言，证据最薄）→ 只产 `literal` 节点/引用，不产语义边。
2. Registration evidence（同语言调用解析已有基础）→ `REGISTERS`，先 unresolved 可回放。
3. Kind registry（从字符串值到注册/查找点）→ `KIND_REGISTRY`。
4. ABI export（显式声明优先）→ `EXPORTS_ABI`。
5. Cross-language binding（Python ctypes/cffi 单点）→ `BINDS_ABI`，缺证据保持 negative。

## 8. 退出条件

- 四个 fixture 全部落地并通过正/负例断言；
- 新边的 schema/confidence/reason 写入 architecture 文档；
- 不影响本包已冻结的投影、根语义、可见性、扫描完整性契约；
- closure review 记录新增 CALLS/边统计与 dangling 校验。
