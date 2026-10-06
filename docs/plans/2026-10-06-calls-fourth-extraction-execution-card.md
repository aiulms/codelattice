# CALLS 第4刀拆分执行卡：resolution 子系统提取

日期：2026-10-06
类型：execution-card（维护性拆分，行为等价）
状态：已冻结，进入实施

## 1. 背景

- `crates/project-model/src/calls.rs` 当前 1730 行（实测），前三刀已提取：
  - `stdlib_tables.rs`（520 行，纯函数+静态数据）
  - `calls_index.rs`（427 行，CalleeIndex / ImportBindingTable / CallerIndex）
  - `calls_text_fallback.rs`（444 行，text fallback 子系统）
- 按 AGENTS.md quality watch：继续新增 CALLS 策略前必须先评估拆分；暂不拆需在 closure 说明。
- 本轮只做第4刀，不混入任何新 CALLS 规则。

## 2. 函数级清点（实测）

| 行号 | 行数 | 函数 | 去向 |
|------|------|------|------|
| 40–169 | 130 | extract_and_resolve_calls | 留 calls.rs（主入口编排） |
| 170–245 | 76 | extract_delta_calls | 留 calls.rs |
| 246–297 | 52 | extract_calls_from_file | 留 calls.rs |
| 298–320 | 23 | resolve_known_enum_constructor | 留 calls.rs（小 helper，紧耦合分类） |
| 321–386 | 66 | extract_calls_tree_sitter | 留 calls.rs（核心 extraction） |
| 387–525 | 139 | collect_call_expressions | 留 calls.rs |
| 526–656 | 131 | process_call_expression | 留 calls.rs |
| 657–734 | 78 | process_method_call_expression | 留 calls.rs |
| 735–855 | 121 | classify_callee | 留 calls.rs（与 process 紧耦合） |
| 856–1054 | 199 | resolve_call_site | **迁 calls_resolve.rs**（dispatcher） |
| 1055–1254 | 200 | resolve_free_function | **迁 calls_resolve.rs**（已 pub(crate)，被 text fallback 引用） |
| 1255–1386 | 132 | resolve_qualified_path | **迁 calls_resolve.rs** |
| 1387–1464 | 78 | resolve_self_path | **迁 calls_resolve.rs** |
| 1465–1540 | 76 | resolve_super_path | **迁 calls_resolve.rs** |
| 1541–1697 | 157 | resolve_associated_function | **迁 calls_resolve.rs**（已 pub(crate)，被 text fallback 引用） |
| 1698–1730 | 33 | resolve_type_module | **迁 calls_resolve.rs**（仅 associated 引用） |

- 迁移规模：约 875 行（856–1730），calls.rs 预期 1730 → ~855 行。
- 新文件：`crates/project-model/src/calls_resolve.rs`。

## 3. 依赖与可见性设计

- 新模块复用既有依赖：`model::*`、`root_resolution::{self, ModuleResolveResult}`、`stdlib_index`、`stdlib_tables::*`、`calls_index::*`。
- 可见性调整（仅放宽到 `pub(crate)`，不做 `pub` 导出）：
  - `resolve_call_site`：`fn` → `pub(crate) fn`（calls.rs 的 process_* 继续调用）。
  - `resolve_qualified_path` / `resolve_self_path` / `resolve_super_path` / `resolve_type_module`：`fn` → `pub(crate) fn`。
  - `resolve_free_function` / `resolve_associated_function`：已是 `pub(crate)`，保持。
- `lib.rs` 新增 `pub mod calls_resolve;`（与 calls_index / calls_text_fallback 对称）。
- `calls.rs` 删除已迁移函数体，新增 `use crate::calls_resolve::*;`（或按需精确导入）。
- `calls_text_fallback.rs` 对 `resolve_free_function` / `resolve_associated_function` 的引用路径随之更新（行为不变）。

## 4. Write set

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/project-model/src/calls_resolve.rs` | 新增 | resolution 子系统整体迁入，含模块 doc（中文，注明来源） |
| `crates/project-model/src/calls.rs` | 修改 | 删除迁移函数，新增 use 语句；保留入口/extraction/process/classify |
| `crates/project-model/src/calls_text_fallback.rs` | 修改（如需） | 仅更新引用路径，不改逻辑 |
| `crates/project-model/src/lib.rs` | 修改 | 新增 `pub mod calls_resolve;` |

## 5. Forbidden set

- `model.rs` / `graph.rs` / `output.rs` / `imports.rs` / `item.rs` / `manifest.rs` / `module_path.rs` / `root_resolution.rs` / `source.rs` / `stdlib_index.rs` / `stdlib_tables.rs` / `calls_index.rs`：不改。
- `diagnostic.rs` / `Cargo.toml`：不改，不新增依赖。
- 所有 `fixtures/`：不改任何 golden / expected。
- 不修改任何 resolution 语义、confidence / reason 值、分类逻辑。
- 不做大范围重排；移动保持函数原顺序。
- 仅 `pub(crate)`，不做 `pub` 导出。

## 6. Stop-line

1. 零语义变更：纯移动，函数体逐行一致（除可见性修饰符与 use 路径）。
2. 不在本轮混入新 CALLS 策略、stdlib 条目、confidence 调整。
3. 不改 public API / CLI output / graph schema / expected fixtures。

## 7. 改前基线（2026-10-06，已取证）

- `cargo test --test project_model_call_expected_compare --test project_model_graph_emit --test project_model_graph_contract`：11 + 58 + 10，全部通过。
- c1-same-module smoke（`analyze --root fixtures/call-resolution/c1-same-module --language rust --format json`）：nodes=7、edges=6、CALLS=1、dangling=0。
- 基线快照：`/tmp/calls4-baseline-c1.json`。

## 8. 验证要求（改后必须重跑并对齐）

1. `cargo fmt --check`
2. `git diff --check`
3. `cargo test --test project_model_call_expected_compare --test project_model_graph_emit --test project_model_graph_contract`：11+58+10 全过，零 regression。
4. c1 smoke：nodes=7、edges=6、CALLS=1、dangling=0，与基线一致。
5. `wc -l`：calls.rs ~855 行，calls_resolve.rs ~875 行；`cargo test -p gitnexus-project-model` 通过。

## 9. Comment Policy

- 新模块顶部中文 module doc：说明来源（calls.rs 第4刀整体迁出）、职责（resolution dispatcher + 6 strategy）、stop-line（无类型推断）。
- 函数文档注释原样保留，不新增语义注释。
