# 多语言增量热更新（Delta Overlay）架构重构与扩展 v1

- **Risk Tier:** L3（缓存 / 增量快照一致性、`mcp_server.rs` 冻结区瘦身）
- **Date:** 2026-12-30
- **Status:** Completed

## 1. 目标与范围

1. **瘦身并统一架构**：把 `crates/cli/src/mcp_server.rs` 中重复出现的内存层（Layer 1）与持久层（Layer 2）增量 overlay 代码提取为独立子模块 `crates/cli/src/mcp_server/delta_overlay.rs`，主文件仅保留入口调用，净删约 1,000 行重复代码。
2. **修复监控盲区**：
   - `SOURCE_EXTENSIONS` 补齐 `go`、`mjs`、`cjs`、`mts`、`cts`、`pyi`；
   - `MANIFEST_FILES` 补齐 `go.mod`、`go.work`、`pyproject.toml`、`CMakeLists.txt`。
3. **补齐主流语言全图同构增量符号覆盖**：
   - 替换旧版伪 ID（`symbol:ts-delta::...`）提取器；
   - 为 `typescript`、`javascript`、`python`、`go`、`c`、`cpp`、`arkts` 实现与各自全量图 **ID、属性、fileId、DEFINES/CONTAINS 边完全同构**的单文件增量替换。
4. **打开能力声明**：在 `crates/cli/src/mcp_facade.rs` 中将上述 7 种语言（按对应 `tree-sitter-*` feature gate）与既有 `rust`、`objc` 一并声明为 `supportsDeltaOverlay: true`；`cangjie` 与 `shell` 维持 `false`。

## 2. 边界与 Stop-lines

- **适用模式**：仅限 `ReadMode::Query` 下的单类文件变更（`FileAdded` / `FileModified` / `FileRemoved`）。`ReadMode::Review`、`MixedFiles` 与 `cangjie` 必须继续走完整快照（`freshness::requires_full` 不变）。
- **混合快照诚实性**：只要触发过替换/删除/失败，快照必须保持 `complete: false`、`snapshotKind: "mixed_delta_baseline"`、`analysisStatus: "partial"`。
- **零悬空边**：增量写入的每一条边（`DEFINES` / `CONTAINS` / `INCLUDES` / `CALLS`）在插入前必须校验 `source` 与 `target` 同时存在于 `gv.nodes_by_id`；非 Rust 语言禁止盲目拼接 `symbol:` 前缀。
- **根目录逃逸防护**：读取任何变更文件之前必须完成 `canonicalize(root.join(rel_path)).starts_with(&root_canonical)` 校验；越界 symlink、读取失败或解析失败一律先清理该文件旧符号并记录 `entry.delta.failures`，不得保留幽灵符号。
- **不改对外 MCP 工具面**：不新增顶层工具，保留既有 `deltaSymbolCount` / `deltaFiles` / `deltaCallCount` / `fresh_delta_plus_stale_baseline` / `tombstone` / `missingEvidence` 响应字段兼容。
- **不触碰红线文件**：不修改 `AGENTS.md`、`docs/cangjie-support.md`、`docs/plans/codelattice-orchestration-rules.md` 以及任何桌面真实仓库（延迟实测仅在 `/tmp` 副本上执行）。

## 3. 文件级设计

| 文件 | 变更 |
|---|---|
| `crates/arkts/src/lib.rs` | 仅重导出 `is_arkui_builtin_component`，避免增量层复制内置组件列表 |
| `crates/cli/src/mcp_server/delta_overlay.rs` | 新增统一增量 overlay 模块（purge、路径准入、Rust/ObjC 迁入、TS/JS/Py/Go/C/C++/ArkTS 全图同构单文件提取、`apply_stale_delta_overlay`、`finalize_delta_snapshot`） |
| `crates/cli/src/mcp_server.rs` | 注册 `mod delta_overlay;`；补齐 `SOURCE_EXTENSIONS` / `MANIFEST_FILES`；两处 stale 分支改为单行调用 `apply_stale_delta_overlay`；移除重复代码与废弃 `extract_tsjs_delta_symbols` |
| `crates/cli/src/mcp_facade.rs` | 按 feature gate 开启 7 种新语言的 `supportsDeltaOverlay` |
| `crates/cli/tests/multilang_delta_overlay.rs` | 新增端到端契约测试（modify/add/delete、ID 同构、零悬空边、manifest 失效、Review 全量、能力声明） |

## 4. Verification & Closure

### 代码规模与整洁度
- `crates/cli/src/mcp_server.rs`：`36,475 → 34,326` 行（净减 **2,149 行**），移除 Layer 1 / Layer 2 重复增量分支及废弃 `symbol:ts-delta::...` 伪 ID 逻辑。
- 新增 `crates/cli/src/mcp_server/delta_overlay.rs`（默认特性与 9 特性下均为 **0 warning**）。
- `gitnexus-rust-core-cli` 库编译警告从 63 降至 60。
- `crates/arkts/src/lib.rs` 无需改动（已公开重导出 `is_arkui_builtin_component`）。

### 测试结果
- `cargo fmt --check` & `git diff --check`：PASS
- `cargo check -p gitnexus-rust-core-cli`（默认特性）：0 error，`delta_overlay.rs` 0 warning
- `multilang_delta_overlay`（9 特性）：**9/9 pass**（含 7 语言字符级 `delta_id == full_id`、纯单类 `FileAdded`/`FileRemoved` `mixed_delta_baseline`、manifest 失效、`ReadMode::Review` 强制 `fresh_snapshot`）
- `delta_overlay::tests`：**1/1 pass**（`push_checked_edge` 拒绝悬空边 + 修改/删除后零悬空边）
- `memory_tests`：**15/15 pass**（1 ignored）
- `objc_contract`：**27/27 pass**
- `mcp_multilang_call_evidence`：**8/8 pass**
- `mcp_server ts_delta`：**4/4 pass**
- `mcp_server delta`：**23/23 pass**
- `gitnexus-arkts`：**9 unit + 5 integration pass**

### 真实仓库 `/tmp` 副本延迟实测（Debug 二进制，未修改桌面原仓）
| 语言 | 仓库（文件数） | 冷启全量 | 改 1 行增量 | 提速倍数 | 快照类型 |
|---|---|---|---|---|---|
| Go | `ag-ui/sdks/community/go` (107) | 634.2 ms | 144.9 ms | **4.38×** | `mixed_delta_baseline` |
| TypeScript | `vscode-textbuffer` (8) | 101.0 ms | 26.3 ms | **3.84×** | `mixed_delta_baseline` |
| C++ | `klogg` (79) | 1384.2 ms | 325.1 ms | **4.26×** | `mixed_delta_baseline` |

### 顺带发现（未在本轮扩大范围）
- `codelattice_review_plan` 内部调用的是 `ReadMode::Query`（`handle_review_plan`），若后续需要所有 review-plan 入口都强制全量快照，可在独立小任务评估；真正的 `ReadMode::Review` 入口（如 `codelattice_production_assist` / `codelattice_changed_symbols`）已验证强制全量。
