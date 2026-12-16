<!-- version: 1.3.4 -->
<!-- Last updated: 2026-07-26 -->

Last reviewed: 2026-10-06

**Project:** CodeLattice · **Environment:** dev · **Daily governance:** CodeLattice-native

## Purpose

CodeLattice 是本地代码图谱分析核心，目前面向 Rust、Cangjie、ArkTS、TypeScript、C、C++、Python、Shell、Objective-C 项目提供符号提取、调用解析、结构图生成、质量检查、MCP sidecar、WebUI workbench 和提交前变化审查能力。它的旧工作名是 `gitnexus-rust-core`；旧名只作为历史事实、兼容 flag/package 名或迁移文档保留。

**治理关系：**
- CodeLattice 日常开发治理优先使用本仓原生命令与脚本。
- GitNexus-RC 是历史治理来源、早期架构决策记录和跨仓 milestone 参考，不再是 CodeLattice 日常 detect-changes 的默认入口。
- 早期语言支持决策、fixture 设计、confidence/reason 策略来源于 GitNexus-RC `docs/language-support/`；新决策优先沉淀在 CodeLattice `docs/` / `docs/plans/`。
- 跨仓 handoff / milestone 如确实涉及 GitNexus-RC，再同步记录到 GitNexus-RC。

## Scope

| Boundary | Rule |
|----------|------|
| **Reads** | `crates/`, `fixtures/`, `docs/`, `scripts/`, `webui/`, `Cargo.toml`, `AGENTS.md` |
| **Writes** | `crates/`, `fixtures/`, `docs/`, `scripts/`, `webui/`, `AGENTS.md` |
| **Executes** | `cargo fmt`, `cargo test`, `cargo run`, `rustc` (fixture validation), CodeLattice smoke scripts |
| **Off-limits** | GitNexus-RC runtime/adapter/schema, live repos (open-nwe/cangjie), production analyze |

## Execution Sequence (complex tasks)

For multi-step work：
1. 先做 preflight（设计 + 风险评估），记录到 `docs/plans/`
2. 冻结 execution card（write set / forbidden set / stop-line）
3. Implementation
4. Closure review
5. 如涉及跨仓变更，同步记录到 GitNexus-RC

**跨仓操作规则：**
- 修改 CodeLattice 后必须至少运行 `cargo fmt --check` + `git diff --check` + 相关测试；提交前优先运行 `scripts/codelattice-precommit-check.sh`
- Commit 后 push gitcode master
- Push 失败时记录错误，继续后续低风险工作
- 不做 destructive git 操作

## Stop-lines (MVP)

以下内容是 CodeLattice MVP 的明确 stop-line：

- **No production replacement** — CodeLattice 不是 GitNexus-RC TypeScript adapter 的默认替代
- **Graph CALLS edge must not be dangling** — schema v0.2 可产 CALLS edge，但 source/target 必须指向已存在 node
- **Method dispatch remains low-confidence heuristic only** — 允许 blind method-name / explicit receiver-type annotation heuristic；禁止 full receiver type inference / trait solving
- **External crate support remains bounded** — 允许 std/core/alloc direct path 和 imported stdlib/prelude type 的有限解析；禁止任意 external crate API symbol resolution / sysroot index
- **No type inference / trait solving** — 不推断变量类型，不做 trait bound satisfaction
- **No macro expansion** — `foo!()` 不展开
- **No full cfg evaluator** — cfg-gated `mod` 只标记 `unknown`
- **No `cargo metadata` execution** — 只用 manifest-derived project model
- **No proc-macro / build.rs** — 不执行
- **No commercial distribution without release gate** — 发布包、安装器、市场投放需单独 release gate
- **No live repo modification** — 不改 open-nwe / cangjie / warp / openfang 源码
- **No GitNexus-RC runtime/schema modification** — 不改 GitNexus-RC adapter / graph schema / package

## Active Bug Gate

### Graph schema v0.2 CALLS dangling-edge bug

状态：**已修复（Rust-core `f1502a6`，复核 OK）**

复核（2026-05-04，after Rust-core `8739f7a`）：

- `--include calls --include graph` on `c1-same-module`: `symbolNodes=2`、`CALLS=1`、`danglingEdges=0`
- 新增 endpoint integrity test 已通过。
- 若该 smoke 再次失败，必须重新打开本 gate。

### External crate call stats hardcoded-zero bug

状态：**已修复（Rust-core `dda27b3`，复核 OK）**

修复（2026-05-04）：

- 根因：`output.rs` 中 `call_external_crate_total` 和 `call_external_crate_classified` 硬编码为 0。
- 修复：从 `call_list` 计算：`call_external_crate_total` = `call_kind == "external-crate"`，`call_external_crate_classified` = `known_crate.is_some()`。
- 新增 test `external_crate_stats_are_computed`：验证 c10 fixture stats 非零且与 actual calls 一致。

验证：
- `cargo fmt --check` clean
- `cargo test` 85/85 pass（含新增 stats test）
- c10: `callExternalCrateTotal=3`、`callExternalCrateClassified=3`

防守规则：
- 不再接受 stats 字段硬编码默认值；新增 stats 必须从 output 数据源计算。
- 若 stats 再次退回零，必须重新打开本 gate。

### Large source file quality watch

状态：**ACTIVE quality watch；不是 stop-line，但继续扩大 CALLS 方向前必须显式处理。**

当前观察（2026-10-06）：

- `crates/project-model/src/calls.rs` 已拆分至 850 行（2026-10-06 第四刀 resolution 子系统提取，1730→850）。
- 第四刀 `calls_resolve.rs`（913 行，含 Slice A1 同文件优先规则约 16 行）：resolve_call_site dispatcher + resolve_free_function / resolve_qualified_path / resolve_self_path / resolve_super_path / resolve_associated_function / resolve_type_module 整体迁出，行为等价；5 个 `fn` 放宽为 `pub(crate)`，其余保持；`calls_text_fallback.rs` 仅更新引用路径。
- 第三刀 `calls_text_fallback.rs`（444 行）：extract_calls_text_fallback / parse_text_call / find_outermost_call / classify_text_callee / resolve_call_site_text 整体迁出，行为等价；共享函数 `resolve_free_function` / `resolve_associated_function` 提升为 `pub(crate)` 留在 calls.rs，未复制逻辑。
- 第二刀 `calls_index.rs`（427 行）：CalleeIndex / ImportBindingTable / CallerIndex 三个查询索引 + builder + impl（2026-07-26）。
- 第一刀 `stdlib_tables.rs`（485 行）：prelude type / trait method / type method 映射表 + 辅助函数（2026-05-04）。
- 等价性证据（2026-10-06 第四刀）：call_expected_compare 11 + graph_emit 10 + graph_contract 58 全过，c1 smoke（rebuild 后二进制）nodes=7、edges=6、CALLS=1、dangling=0，与改前基线一致。
- 等价性证据（2026-08-17 self-analysis 对照）：拆分前后 CALLS 边数一致（3222），仅 4 条边 confidence 0.90→0.85（同模块解析变跨模块，源于文件物理移动本身）。
- CALLS resolution rate 基线 62.0%（19948/32177，2026-10-06 workspace-crates self-analysis 口径：resolved = reason 非 call-target-unresolved；Slice A1（same-file preferred）带来 +97 ambiguous→resolved 翻转，严格口径 52.8%→53.1%；STDLIB 扩表（859c62ee）带来 +393 resolved（+1.2pp），全部来自 receiver-type-method-resolved 1742→2136；剔除 mcp_server.rs 后核心 rate 为 63.0%）。旧 65.7%（2026-05-08）为小代码库时代口径，仅作历史参考。
- 继续新增 CALLS 策略前，需再次评估是否进一步拆分。

质量要求：

1. 继续新增 CALLS strategy 前，必须先判断能否抽出小型 helper / table / strategy section；不能无界追加到 `calls.rs`。
2. 如果暂不拆分，closure review 必须说明为什么暂不拆，并记录当前行数与新增复杂度。
3. 新增逻辑必须带 fixture/harness 或 CLI smoke；不能只靠真实项目统计证明。
4. 不允许通过大范围重排来掩盖语义变更；拆分应保持行为等价并先跑全量测试。

### MCP server 单文件冻结

状态：**ACTIVE freeze（2026-10-06 起）；不是 stop-line，但是高风险区，新增必须走小步。**

- `crates/cli/src/mcp_server.rs` 约 3.3 万行，占 workspace 自测 43% call sites；
  任何改动都会经由 `project-model` 依赖扇出到 14 个生产 crate（detect-changes 常报 critical
  即此结构性扇出，非语义风险）。
- 新增 MCP 工具优先复用 facade modes / 现有 handler，不直接追加顶层 handler；
  确需新增时单 commit 只加一个工具，并附带 regression test + dogfood 断言。
- 本文件不做大刀拆分（枢纽密集，拆分风险收益比已递减）；重构以小 helper 抽取为限。

## Verification

```bash
cargo fmt --check    # Formatting check
cargo test           # All tests
scripts/codelattice-precommit-check.sh
```

## Comment Policy

语义代码注释默认使用中文，必要英文术语保留。必须注释的区域：
- ambiguous / no-edge / low-confidence / fallback 逻辑
- dedupe / project ownership / graph policy
- stop-line / absence assertion
- confidence/reason 值的选择理由

## Reference Docs

- `docs/architecture/` — 架构文档（graph schema / output contract / confidence policy / project model）
- `docs/decisions/` — 决策记录（command authority / known limitations / no-edge policy）
- `docs/plans/codelattice-orchestration-rules.md` — 本项目多模型流水线调度规范（4.1-flash 执行 + 6.3-astra 审核/升级 + 省 Token 约束）
- [GitNexus-RC `docs/language-support/`](https://gitcode.com/aiulms/gitnexus-rc) — 治理来源（TASK_TRACKER / RISK_LEDGER / GOVERNANCE / plans）

## Changelog

| Date | Version | Change |
|------|---------|-------|
| 2026-10-06 | 1.3.4 | Added mcp_server.rs single-file freeze; workspace inspect default --exclude convention (docs). |
| 2026-10-06 | 1.3.3 | Recorded calls.rs fourth extraction (calls_resolve.rs, 1730→850 lines); quality-watch counts refreshed. |
| 2026-08-17 | 1.3.2 | Recorded calls.rs third extraction (calls_text_fallback.rs, 2119→1694 lines); refreshed roadmap for graph-quality debt cleanup. |
| 2026-07-26 | 1.3.1 | Recorded calls.rs second extraction (calls_index.rs, 2364→1984 lines); updated CALLS quality-watch to reflect deferred text-fallback slice. |
| 2026-05-20 | 1.3.0 | Switched daily CodeLattice governance to native `codelattice detect-changes` / `scripts/codelattice-precommit-check.sh`; legacy GitNexus Tool is fallback/comparison only. |
| 2026-05-09 | 1.2.0 | Renamed public project identity from GitNexus Rust-core to CodeLattice; indexed repo as codelattice. |
| 2026-05-04 | 1.1.0 | Added active bug gate for graph schema v0.2 dangling CALLS edges; refreshed CALLS/method/external stop-lines to match landed reality. |
| 2026-05-04 | 1.0.0 | Initial AGENTS.md for Rust-core minimum governance. |

<!-- codelattice-native:start -->
# CodeLattice — Native Governance

This project now uses CodeLattice-native tools for daily self-review. Legacy GitNexus-Tool commands are fallback/comparison only.

## Always Do

- **MUST assess impact before editing important symbols.** Prefer CodeLattice MCP tools such as `codelattice_impact_preview`, `codelattice_change_review`, `codelattice_symbol`, or `codelattice_workspace` depending on the scope. Report risk level and likely blast radius before high-risk edits.
- **MUST run native precommit governance before committing** unless the user explicitly asks for a narrower check:

```bash
scripts/codelattice-precommit-check.sh
```

- **MUST run native detect-changes before committing** when the full precommit script is too expensive:

```bash
target/debug/codelattice detect-changes --root . --language rust --scope all --compact
```

- **MUST warn the user** if native detect-changes or impact analysis reports `high` or `critical` risk before proceeding with commit/push.
- When exploring unfamiliar code, prefer CodeLattice MCP facade tools first (`codelattice_project`, `codelattice_symbol`, `codelattice_workspace`) and use `rg` / source reads for local confirmation.

## Never Do

- NEVER treat static analysis as compiler/runtime/coverage proof.
- NEVER delete code solely because a static tool labels it unreachable/dead; use framework entry hints, external API surface, and human review.
- NEVER rename symbols with find-and-replace when a graph-aware path is available.
- NEVER commit without either `scripts/codelattice-precommit-check.sh` or `codelattice detect-changes` output.
- NEVER use `npx gitnexus` for CodeLattice governance.

## Native CLI

```bash
# Native change review
target/debug/codelattice detect-changes --root . --language rust --scope all --compact

# Native precommit bundle
scripts/codelattice-precommit-check.sh

# Optional fuller gate
scripts/codelattice-precommit-check.sh --full
```

## Legacy Fallback

Use the legacy GitNexus-Tool CLI only when native CodeLattice checks are unavailable or when a task explicitly needs historical GitNexus process-flow comparison:

```bash
node /Users/jiangxuanyang/Desktop/GitNexus-RC-Tool/gitnexus/dist/cli/index.js detect-changes --repo codelattice --scope all
```

If native and legacy outputs disagree, trust native CodeLattice for CodeLattice-owned fields and document the discrepancy in closure notes.
<!-- codelattice-native:end -->
