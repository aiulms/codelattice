# CALLS 第4刀拆分 closure review：resolution 子系统提取

日期：2026-10-06
类型：closure-review（维护性拆分，行为等价）
状态：完成

## 1. 执行摘要

- 按 `2026-10-06-calls-fourth-extraction-execution-card.md` 实施，将 `calls.rs` 856–1730 行
  resolution 子系统（7 函数约 875 行）整体迁入新建 `crates/project-model/src/calls_resolve.rs`。
- calls.rs：1730 → 850 行（-50.9%）；calls_resolve.rs：897 行（含约 22 行 doc + imports 头部开销）。
- 纯移动，零语义变更：函数体逐行一致，仅可见性 `fn` → `pub(crate) fn`（5 个）与 use 路径调整。

## 2. Write set 实际

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/project-model/src/calls_resolve.rs` | 新增 897 行 | 中文 module doc + 7 函数原顺序迁移 |
| `crates/project-model/src/calls.rs` | 修改 | 删除迁移函数，imports 精简 + `resolve_call_site` 精确导入（cfg 门控附注释） |
| `crates/project-model/src/calls_text_fallback.rs` | 修改 | 仅引用路径 `crate::calls::` → `crate::calls_resolve::`（2 处），module doc 来源同步 |
| `crates/project-model/src/lib.rs` | 修改 | 新增 `pub mod calls_resolve;` |
| 本 closure + execution card | 新增 | docs/plans 记录 |

- Forbidden set 零触碰：model / graph / output / imports / item / manifest / module_path /
  root_resolution / source / stdlib_index / stdlib_tables / calls_index / diagnostic / Cargo.toml /
  fixtures 均未改动；无 `pub` 导出；无新依赖。

## 3. 等价性证据

| 验证项 | 改前基线 | 改后 | 结论 |
|--------|----------|------|------|
| `cargo fmt --check` | clean | clean | ✅ |
| `git diff --check` | clean | clean | ✅ |
| call_expected_compare | 11 pass | 11 pass | ✅ 零 regression |
| project_model_graph_emit | 10 pass | 10 pass | ✅ |
| project_model_graph_contract | 58 pass | 58 pass | ✅ |
| `cargo test -p gitnexus-project-model` | 4+2 pass | 4+2 pass | ✅ |
| c1 smoke（rebuild 后二进制） | nodes=7 edges=6 CALLS=1 dangling=0 | 相同 | ✅ |
| `cargo build -p gitnexus-project-model` warnings | 无 | 无 | ✅ |

- cli crate 构建 warnings（mcp_server.rs 死代码类约 45 条）为改前已存在，与本轮无关。

## 4. 行数台账（本轮后）

- calls.rs 850 / calls_resolve.rs 897 / calls_index.rs 427 /
  calls_text_fallback.rs 444 / stdlib_tables.rs 520，总计 3138 行。
- calls.rs 自 2026-05-04 的 2161 行经四刀降至 850 行（-60.7%）。

## 5. 残留与下一步

- calls.rs 剩余最大块为 extraction + process + classify（~460 行）与三个小入口，
  内聚良好，暂无第5刀刚需；下一次新增 CALLS 策略前仍需按 quality watch 先评估。
- no-default-features 构建 9 条 dead-code/unused warning 为改前同构 pre-existing，
  不在本轮门内，已记录。
