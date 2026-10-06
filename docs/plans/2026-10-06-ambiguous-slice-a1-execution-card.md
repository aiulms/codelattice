# Ambiguous 消歧第一刀 execution card（Slice A1）

日期：2026-10-06
类型：execution-card（语义增强）
状态：已冻结，可实施

## 1. Write set

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/project-model/src/calls_resolve.rs` | 修改 | step-1 multiples 分支加 same-file 优先过滤（约 15 行），其余不动 |
| `crates/project-model/src/model.rs` | 修改 | 新增 `CallSameFilePreferredResolved` + `as_str()` 映射 `"call-same-file-preferred-resolved"` + 中文 doc 注释（含 confidence 0.85 选值理由） |
| `fixtures/call-resolution/c19-same-module-same-file/` | 新增 | Cargo.toml + src/lib.rs + src/main.rs + expected-calls.json |
| `crates/cli/tests/project_model_call_expected_compare.rs` | 修改 | CALL_FIXTURES 加 `"c19-same-module-same-file"` |
| `fixtures/.../expected-calls.json`（如有漂移） | 修改 | 仅接受 ambiguous → 新 reason 单向漂移 |
| `docs/architecture/rust-calls-confidence-matrix.md` | 修改 | 加第 20 行，版本 1.0.0 → 1.1.0 |

## 2. Forbidden set

- `calls_index.rs` / `stdlib_tables.rs` / `calls_text_fallback.rs` / `graph.rs` /
  `output.rs` / `imports.rs` / `item.rs` / `diagnostic.rs` / `Cargo.toml`：不改。
- 不动 step-2 import multiples、不做 fall-through、不放宽 kind 过滤。
- 不改现有 fixture 源码；不新增 `pub` 导出。

## 3. Fixture 构造要求（c19）

- lib target（src/lib.rs）与 bin target（src/main.rs）在各自 crate 根各定义
  `fn helper`，先用 `inspect` 实测确认两者 `module_path` 同为 `crate`；
  若不是，换能复现“同 (module,name) 多文件 multiples”的最小构造，但必须先在
  execution 記錄里写明原因。
- 调用点在 lib 侧：`helper()` → 期望新 reason + 指向 lib 侧 symbol。
- expected-calls.json 先跑 actual 生成，再逐字段人工复核后落盘（不许盲拷）。

## 4. Stop-line

1. 只有“恰好 1 个同文件 function 候选”才 resolve；其他一律原 ambiguous 路径。
2. confidence 0.85 精确值；reason 字符串精确值。
3. 自测对照出现任何非预期漂移即停工，不许“顺手修”其他分支。

## 5. 验证门（按顺序，全过才算完）

1. `cargo fmt --check` + `git diff --check`。
2. `cargo test --test project_model_call_expected_compare --test project_model_graph_emit --test project_model_graph_contract`。
3. `cargo test` 全量零失败。
4. 自测 `inspect --include calls` reason 计数 diff：只允许两项变化。
5. c1 smoke：nodes=7、edges=6、CALLS=1、dangling=0。
