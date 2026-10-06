# Ambiguous 消歧第一刀 preflight：same-module 内 same-file 优先

日期：2026-10-06
类型：preflight（语义增强，非纯重构）
状态：已冻结，进入 execution card

## 1. 背景

- 自测基线（2026-10-06）：total 32,167 calls，ambiguous（`call-target-ambiguous`）2,946（9.2%）。
- `resolve_free_function`（`calls_resolve.rs:222`）step-1：same-module lookup 返回 multiples
  即判 ambiguous 并直接 return（`calls_resolve.rs:241-255`），后面的 import / same-crate /
  same-file fallback 全被短路。
- 同 `(module_path, name)` 出现 multiples 的主因是 flat modulePath：两个文件映射到同一
  module（如 lib+bin 双 target 根同为 `crate`），或同模块内同名不同 kind 符号。
- Rust 语义支撑：同模块内存在局部定义时，`helper()` 优先解析到局部作用域；
  同文件候选即词法最近的局部定义，是最强的静态可解信号。

## 2. 规则（Slice A1）

在 step-1 multiples 分支内加一道优先过滤，不改变任何优先级顺序：

- 在 multiples 中取 `symbol_kind == "function"` 且 `source_path == call.source_path` 的候选；
- 恰好 1 个 → resolve，confidence **0.85**，新 reason
  `call-same-file-preferred-resolved`（低于 same-module exact 0.90，高于 same-crate 0.80）；
- 0 个或 ≥2 个 → 走原 ambiguous 路径，一字不改。

刻意不做的事（留给后续 slice，需独立 preflight）：

- 不放宽 kind 过滤（struct/enum 候选存在时不猜，防 tuple-struct 构造函数误判）。
- 不动 step-2 import multiples 分支。
- 不做 fall-through（same-module 命中但歧义时，不降级去试 import binding；
  同模块局部定义在 Rust 语义里本来就赢过 import）。

## 3. 影响面预判

- 新增 1 个 reason 字符串 + 1 个 enum variant；CLI output / graph schema 不变
  （reason 本来就是开放字符串字段）。
- 可能漂移的 golden：现有 call fixtures 中若有 step-1 multiples 且恰好同文件唯一，
  其 expected-calls.json 需要同步（只接受“ambiguous → 新 reason”单向漂移，
  其他任何漂移即停工复查）。
- `graph_emit.rs:309` 引用 reason 字符串处需确认是否为开放集合（经查为断言列表，
  实现时核对，必要时同步）。

## 4. 验证要求

1. `cargo fmt --check`、`git diff --check`。
2. 新 fixture `c19-same-module-same-file`：lib+bin 双 target 根各定义同名 `helper`，
   调用在 lib 侧 → 新 reason；反向调用（如有）对称。
3. `call_expected_compare` / `graph_emit` / `graph_contract` 全过；全量 `cargo test` 零失败。
4. 自测对照：`project-model inspect --root . --include calls`，只允许
   `call-target-ambiguous` 减少 + `call-same-file-preferred-resolved` 增加，
   其他 reason 计数零漂移；c1 smoke（7/6/1/0）不变。
5. confidence 矩阵文档加第 20 行。
