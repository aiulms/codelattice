# 项目边界与查询输出正确性修复包 — Preflight

日期：2026-10-23
状态：设计已冻结，待实施
范围：CLI/MCP 查询投影、root 语义、仓颉可见性、workspace 扫描完整性、结果契约、CLI symbol 查询

## 1. 输入与已确认反例

已确认 RED（本轮必须先保留失败态，再做最小修复）：

```bash
target/debug/codelattice analyze --root fixtures/cangjie/portable-smoke \
  --language cangjie --profile full
# full: summary.symbolCount = 22

target/debug/codelattice analyze --root fixtures/cangjie/portable-smoke \
  --language cangjie --profile symbols --profile-page-size 0
# RED: symbols = 0

target/debug/codelattice analyze --root fixtures/cangjie/portable-smoke \
  --language cangjie --profile symbols --public-only --profile-page-size 0
# RED: symbols = 0

target/debug/codelattice analyze --root fixtures/cangjie/portable-smoke \
  --language cangjie --profile modules --profile-page-size 0
# RED: modules = 0
```

根因（代码证据）：

1. `crates/cli/src/lib.rs` 的 `extract_symbols_from_result` 把节点身份写成
   `label == "symbol"`，并把 `properties.symbolKind` / `properties.kind`
   限制为小写白名单。仓颉图节点实际是
   `kind == "symbol"`、`label == <symbol name>`、
   `properties.kind` 为 PascalCase（`Function` / `Class` / `Init` / ...），
   于是全部被过滤掉。
2. `extract_modules_from_result` 同样只认 `label == "symbol"`；仓颉节点没有
   `properties.sourcePath`，文件归属只存在于 `DEFINES` edge（file → symbol）。
   没有 sourcePath 时 module key 退化为空串，且不存在任何 symbol 命中。
3. 仓颉 emitter 未输出 `visibility`，AST 提取器也没有可见性字段；因此即使
   symbols 投影修好，`--public-only` 仍无法得到正确公开声明集合。
4. `crates/cli/src/mcp_server.rs` 已有 `normalize_node_properties`（Cangjie
   PascalCase → lowercase、startLine → lineStart、label → name），但
   GraphView 摄入层只把它用于节点归一化，未补 sourcePath/visibility；
   `handle_symbol_search` 仍以 `lineStart` / `sourcePath` 为主路径。
5. `workspace-model` 的两个遍历器各自硬编码 `SKIP_DIRS` + 点目录，不读取
   `.gitignore`，也没有 include/exclude 或截断原因；`inspect` 与
   `scan_workspace_inventory` 已经出现口径分叉。
6. `diagnose_root`（MCP）和 `build_workspace_auto_entry`（CLI）把
   “根有 manifest 且子目录也有 manifest”直接判为 workspace；用户显式指定
   单项目根时会被子项目路由劫持。

## 2. 影响分析

本包不改变图提取语义（除仓颉新增 visibility 属性），但会改变查询投影、
root 分类与扫描器行为。按消费者列影响：

| 区域 | 变更点 | 直接消费者 | 风险与处置 |
|------|--------|------------|------------|
| CLI analyze profile | symbols/modules 识别与字段补齐、分页集合 | CLI `analyze --profile`、WebUI quick profile、测试 | 中；用 full graph ↔ 分页集合对账，保留 Rust 旧字段 |
| MCP GraphView | 仓颉 sourcePath/visibility 归一化 | symbol_search、public API、诊断、impact | 中高；仅共享 helper，不新增 handler，不改 edge 语义 |
| Cangjie AST/graph | `CangjieSymbol.visibility`、graph `visibility`/`sourcePath`/`name` | 仓颉图、引用、通配 import、MCP/CLI 投影 | 中；结构体新增字段会触及测试构造点，需全量编译回归 |
| workspace-model | 遍历器统一 ignore + 截断原因 + root scope | CLI inspect/workspace/analyze auto、MCP workspace/router、job | 高；`ignore` crate 接管过滤后必须证明 SKIP_DIRS、锚定、否定、非 Git 目录行为 |
| CLI symbol 查询 | 新子命令，复用共享查询 | 新入口 | 低；不改既有命令输出 |
| mcp_server.rs | 仅装配共享 helper、补字段，不新 handler | MCP 全 facade | 高（单文件冻结）；限制在 3 处以内小改，逐项测试 |

爆炸半径：`workspace-model` → `cli`（inspect/workspace/analyze/summary/job/MCP）；
`cangjie` → `cli`（cangjie legacy + analyze + MCP）。`project-model` 与
CALLS 解析不在本包写集内。

## 3. 契约设计

### 3.1 符号投影（CLI/MCP 共用）

新增 `crates/cli/src/graph_projection.rs`（纯函数，无新 MCP handler）：

- `is_symbol_node`：接受 `kind == "symbol"` **或** `label == "symbol"`；
  不以 kind 白名单作为身份判据。
- `normalize_symbol_kind`：PascalCase → kebab/lowercase 稳定值
  （`Function→function`、`Class→class`、`Interface→interface`、
  `TypeAlias→type-alias`、`Init→init`、`Macro→macro`），未知值保留
  lowercase 原值并同时输出 `rawKind`。
- 字段优先级：`name` ← properties.name → label（仅 symbol node）；
  `file` ← properties.sourcePath → fileId/file node via `DEFINES`；
  `line` ← lineStart → startLine；`owner` ← properties.ownerName /
  `Owner.init` 名称解析。
- modules 语义固定为 **file-level grouping**：`module = source file path`，
  `symbolCount` 为该文件符号数，`publicSymbolCount` 为 effective
  visibility=public 的数量；不把 package 与 file 混为一谈。
- 分页前先构造完整集合；输出 `totalItems` 必须等于 full graph 中同口径
  符号数，分页并集无漏项、无重复。

### 3.2 Root 语义

新增 workspace-model `classify_root_scope(root, inventory)`：

- 根有 manifest 且 manifest **不是** workspace manifest → `single_project`
  （子 manifest 记为 `nestedProjects`，不改变 effective root）。
- 根有 workspace manifest（Cargo `[workspace]`、package.json
  `workspaces`、pnpm-workspace.yaml）→ `workspace`。
- 根无 manifest 且子项目 ≥2 → `workspace`；恰 1 个 → `single_project`
  但 `effectiveRoot` 必须是该子项目，并在证据中给出 requested→effective。
- 歧义（多个候选、同名符号、历史副本）→ `needs_project_selection`，
  不静默选一个。
- 所有 query/analyze 返回 `requestedRoot`、`effectiveRoot`、
  `requestedLanguage`、`effectiveLanguage`、`scope`、`cacheKey`；
  单项目分析缓存键必须使用 effective root。

### 3.3 仓颉可见性

`CangjieSymbol` 新增：

- `declared_visibility`：`public|protected|internal|private|unknown`；
  从 definition 的 `modifiers` 子节点读取；无 modifiers 时为语言默认值。
- `effective_visibility`：类型成员还要与 owner 类型可见性求交
  （public 成员在 internal 类型中 effective=internal；owner 未知则
  成员 effective=unknown）。
- `visibility_source`：`explicit|language-default|owner-derived|unknown`。

默认规则按仓颉语言规则落地并在测试中固定：顶层声明无修饰符 = `internal`；
类型成员无修饰符 = `private`；解析不出 modifiers 结构时 = `unknown`
（绝不默认 public/private）。

传播：graph symbol properties 输出 `visibility`（effective）、
`declaredVisibility`、`visibilitySource`、`ownerName`、`sourcePath`；
public-only 只认 `visibility == "public"`。通配 import 只绑定目标包内
top-level 且 effective=public 的声明，并先验证包边界（目录/包名匹配）。

公开 API 查询必须把“完整公开声明清单”（确定性：effective=public 的全部
声明）与“启发式 API 候选”（评分/调用证据）分开返回，候选评分不得排除
清单成员。

### 3.4 Workspace 扫描

`workspace-model` 引入 `ignore` crate（本地 registry 已缓存）：

- `WalkBuilder::new(root)` 同时启用 `.gitignore` / `.ignore`，嵌套规则、
  否定规则、非 Git 目录一致生效；显式 include/exclude 作为 overlay：
  include 先限定候选，exclude 最后排除；过滤在遍历时生效。
- 保留 `SKIP_DIRS` 作为无条件安全排除（node_modules/target 等）。
- 扫描返回 `ScanCompleteness { complete, partial, truncated, reasonCodes,
  visitedEntries, maxDepth, maxEntries, readErrors }`。深度/条数触顶或
  read_dir 失败 → `complete=false` + 原因；计数字段明确标注是否完整。
- inventory、inspect、workspace graph、MCP router 共用同一 walker 配置。
- inspect 与 analyze 的文件数差异用 `fileSetDiff`（仅在两者都 complete
  时生成）解释，不强行对齐数字。

### 3.5 能力/结果契约

所有查询 envelope 增加：

```json
{
  "capability": {"status": "supported|unsupported|failed",
                 "language": "...", "reason": null},
  "completeness": {"complete": true, "partial": false, "truncated": false,
                   "reasons": [], "scanScope": {...}},
  "match": {"status": "matches|no_matches|empty_page|error",
            "beforeFilters": 0, "afterFilters": 0,
            "unknownVisibility": 0},
  "conclusionScope": "within this complete supported scan"
}
```

`unsupported` 只用于语言/能力确实未实现；实现错误走 `failed`。零匹配时
结论措辞限定为“在本次完整扫描且受支持的范围内未发现”，不表述为项目
不存在该能力。

### 3.6 CLI symbol 查询

新增 `codelattice symbols --root ... [--language ...] [--query ...]
[--kind ...] [--visibility ...] [--file ...] [--page ...] [--page-size ...]`。
与 MCP symbol search 共用 `graph_projection` + 范围契约；确定性排序
(file, line, kind, name, id)，分页元数据与 analyze symbols 同 schema。

## 4. 后续执行包（本包不做）

- 字面量索引（字符串命中 ≠ 声明/引用关系）。
- kind 注册关系（注册表命中需独立证据类型）。
- 仓颉 → C ABI → Python 跨语言关系（同名 ≠ CALLS；需真实用例、证据类型、
  fixture 与负例）。
先定义用例与验收 fixture，不在本包内以启发式冒充跨语言边。

## 5. Stop-lines

1. 不修 visibility 而放过 kind/label 投影 RED；必须先补 RED 测试再修。
2. 不把 `unknown` 可见性当 public 或 private；不使用评分阈值裁掉
   effective=public 的确定声明。
3. 不把 partial/truncated 扫描包装成完整结果；不在 read 失败时返回空集
   冒充“未发现”。
4. 单项目根不因子 manifest 静默切换 effective root；workspace 歧义必须
   显式 `needs_project_selection`。
5. 不改 `mcp_server.rs` 的 handler 数量；不新增顶层 handler；不重构该文件。
6. 不改 live repo / GitNexus-RC；不沿用旧 GitNexus-Tool 结论。
7. 不做字面量索引、kind 注册、跨语言边。
8. 不通过大范围重排掩盖语义变化；每步保持可回滚、可对账。

## 6. 验收门

1. RED 先行：portable-smoke 的 symbols=0 / modules=0 断言先失败。
2. 最小修复后：
   - symbols 全量 22，public-only 仅公开声明（Point/Size/Add/... 精确清单）；
   - modules 覆盖率 = 有符号文件数，计数与 full graph 一致；
   - 分页并集 = 全量集合（id 集合相等），无空 file 路径；
   - unknown visibility 显式计数。
3. 正负例：同名符号、私有成员、internal 类型中的 public 成员、
   通配 import 越界、默认规则、解析失败 unknown、真实空集、分页空页、
   扫描截断、嵌套 .gitignore/否定规则/非 Git 目录。
4. Rust 兼容：Rust symbols/modules 输出字段与计数不回退。
5. root：单项目根 + 子 manifest 不切换；真 workspace 需选根；
   requested/effective/cacheKey 一致。
6. `cargo fmt --check`、`git diff --check`、受影响测试；记录源码 commit、
   测试二进制路径/mtime/hash、构建 features。

---

# 附：Review4 反例修复包（2026-10-23，Slice T–W）

证据目录：`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review4-frozen-20261023-yg90_t7m/`
（`REVIEW.md`、`probe.py`、`delta_probe.py`、原始 JSON、冻结二进制
`744f120f4bcb6f5a88124281d8badb41ee80376ddc3e805c0cb9fd629783f1a7`）。
Review3 已完成的行为（候选/边/建议的 routed 边界、owner 歧义、可见性链）保持不变，
本包只修下列四类“边界/完整性/增量”语义缺口。

## 7. 反例、根因与修复方向

### 7.1 T — 项目边界不能依赖 workspace 路由

- 反例：根 `Cargo.toml` 仅 `[package]`；根 `src/lib.rs` 与独立嵌套 package
  `artifacts/snapshot/src/lib.rs` 都定义 `rootEntry`。CLI `analyze --profile symbols`
  标 `scope=single-project` 却输出 2 条；MCP search/context `routed=false`，
  `scopeSelection=null`，返回 2 条。
- 根因：`ProjectSourceBoundary` 只由 workspace 路由结果（`sourceBoundary`）生成；
  `classify_root_scope` 已知道 `nestedProjects`，但单项目路径从未把
  “根项目身份 + 嵌套独立项目排除前缀”变成查询边界；CLI 投影不做边界过滤。
- 修复方向：
  - `workspace-model` 新增共享 `project_source_boundary(root, classification)`：
    `ProjectIdentity { name, manifest, root }` +
    `excludedPrefixes`（`scope=single-project` 时为 `nestedProjects`；
    workspace 根 package 选中时为既有成员/excluded 逻辑）。
  - CLI `analyze --profile symbols/modules` 与 `symbols` 子命令在
    `scope=single-project` 时按同一前缀过滤，并输出 `scopeSelection`
    （`kind=project-source-boundary`、`basis`、`projectIdentity`、
    `excludedSourcePrefixes`）。
  - MCP 所有分析型查询 mode（search/context/callers/callees/graph/call_chains/
    impact/suggestions）与异步 resume 在 `routed=false` 时也派生并透传边界；
    `scopeSelection` 不再允许因未路由而为 null。
  - 无法派生唯一项目身份时（无 manifest / 多候选）不得冒充单项目：
    声明 `scope=repository`（或 `needs_project_selection`）并给出依据；
    显式 repository-scope 分析可保留，但必须 `scopeSelection.scope=repository`。

### 7.2 U — Rust 分析报告必须来自真实阶段结果

- 反例：`src/lib.rs` 合法 + 根级 `outside.rs`（`pub fn Lost( { @@@`）：
  `outside.rs` 进入 `analyzedFiles`，`complete=true`，`failedFiles=[]`，
  符号只有 `okay`。
- 根因：`project-model/output.rs::build_extraction_inputs` 对无 package ownership
  的源文件静默跳过（不读、不解析、不提取）；`cli/lib.rs::run_rust_analysis`
  却用 “discovered 且可读且无 parse diagnostic” 反推 analyzed。
- 修复方向：project-model 输出结构化提取输入报告
  （`extractionInputs { included, skipped[{file, reason}] }`）；CLI 分析报告拆分
  `discoveredFiles / readFiles / parsedFiles / extractedFiles / analyzedFiles /
  failedFiles[{file,stage,reason}] / skippedFiles[{file,stage,reason}]`。
  `analyzedFiles ⊆ extractedFiles`（真正完成 read+parse+extract）；
  可读但未进入提取的文件只能进 `skippedFiles`，并让
  `complete = failedFiles.is_empty() && skippedFiles.is_empty()`；
  空结果结论受 `complete` 与覆盖范围限制。

### 7.3 V — 发现失败进入共享完整性契约

- 反例：仓颉 `src/blocked` chmod 000 时 CLI `complete=false`（scan 侧 read-error），
  MCP `analysisStatus=complete`、`failedFiles=[]`、`match=no_matches` 且
  结论措辞为完整范围。
- 根因：`cangjie/src/project.rs::collect_cj_files` 吞掉 `read_dir` 与
  `DirEntry` 错误；MCP completeness 只读语言分析报告，未合并发现完整性。
- 修复方向：仓颉发现器返回 `discovery { complete, errors[{path, reason}] }`，
  分析报告并入 `failedFiles[stage=discovery]` / `reasons`；CLI 与 MCP 共用
  `analysis_completeness(report)` helper 派生同一
  `analysisStatus/complete/failedFiles/reasons`。权限反例测试必须确认
  实际拒绝读取（`EACCES`）；特权运行环境下使用确定性 I/O 故障注入
  （测试专用 env hook，必须先断言注入生效），不得静默跳过。

### 7.4 W — 增量投影必须替换/删除/记账

- 反例：同一 MCP 会话把 `pub fn stableName` 改为私有同名函数后，search 返回
  同文件同位置 public/private 两条；delta ID 为
  `symbol:::crate::stableName`（丢 package）；把合法文件改成语法错误后
  仍 `analysisStatus=complete`、`failedFiles=[]`、`no_matches`。
- 根因：`McpCache::get_or_analyze` 的 stale 分支只向 GraphView 追加新节点，
  不替换同文件旧符号、不处理删除、delta 提取未传 package/module、
  提取/读取失败被 `Err(_) => Vec::new()` 吞掉；search 用“baseline 投影 ∪
  新 ID”并集，旧 complete 继续支撑当前结论。
- 修复方向：引入结构化增量层
  `DeltaOverlay { replacedFiles: BTreeMap<file, Vec<SymbolNode>>,
  removedFiles: BTreeSet<file>, failures: BTreeMap<file, reason>,
  baseRevision }`；有效快照 = baseline − 被替换/删除文件的全部旧符号 + 新符号；
  `nodes_by_id`/`symbols_by_name` 同步删除旧身份；新符号 ID 继承同文件
  baseline 的 package/module（owner-qualified），无 baseline 时从
  `sourceOwnership` 派生，仍不能确定则声明身份不完整而不是造 ID；
  删除文件 = tombstone（不产符号）；任一 delta 失败 →
  completeness `partial` + 失败文件 + `delta` 原因，当前“不存在”结论
  只能表述为 `no_matches_incomplete_analysis`；保留旧证据必须标
  `historical`/`staleSnapshot=true`，不得作为当前代码的否定证据。

## 8. Stop-lines（Review4）

1. 不以 `routed=false` 作为“无需项目边界”的理由；不把 repository-scope 结果
   冒充单项目查询结果。
2. 不以“可读且无诊断”反推 read/parse/extract 成功；skipped 不得计入 analyzed；
   `complete` 不得强于实际覆盖范围。
3. 不吞 `read_dir`/目录项错误；不完整分析不得给完整范围空集结论；
   测试环境不因特权而跳过权限反例（改用确定性注入并断言生效）。
4. 增量只追加不替换 → 禁止；同文件同位置 public/private 重复声明 → 禁止；
   delta ID 缺 package/module → 禁止；用旧 complete 支撑当前“不存在” → 禁止。
5. 不新增 MCP 顶层 handler；`mcp_server.rs` 保持单文件冻结，只复用现有
   handler 与小 helper。
6. 不修改路由已绿的语义（Slice P/Q/R/S）；不改 live repo / GitNexus-RC；
   不 stage/commit/push。

## 9. 验收门（Review4）

精确集合断言，不用“非空/包含”代替：

1. 单项目 fixture：CLI symbols = `{src/lib.rs::rootEntry, rootHelper}`（严格 2 条），
   `excludedSourcePrefixes=["artifacts/snapshot"]`；MCP search 同名查询 = 1 条；
   context 候选 = 1 条；callees/callers/graph 无非边界端点；建议不含边界符号；
   async resume 保留边界参数。
2. `rust-stray`：`analyzedFiles=["src/lib.rs"]`、`skippedFiles=["outside.rs"]`
   （`stage=extract`, `reason=no-package-ownership`）、
   `failedFiles=[]`、`complete=false`；`symbols` 仍只有 `okay`；
   `match.status=no_matches_incomplete_analysis`（查询 `Lost` 时）。
3. 仓颉不可读目录：`analysisStatus=partial`、`failedFiles` 含
   `stage=discovery` 的 `src/blocked`；CLI 与 MCP 同一 `complete=false` 与 reasons；
   零结果 `no_matches_incomplete_analysis`；确定性注入分支必须被断言执行。
4. 增量：修改可见性后同文件同位置只有 1 条（private）；ID 含 package；
   删除文件后查询不再返回旧符号且无 tombstone 残留；改坏后
   `analysisStatus=partial`、`failedFiles` 含该文件、无完整范围否定；
   新增文件、重复查询结果稳定（幂等）。
5. `cargo fmt --all --check`、`git diff --check`、受影响测试（cangjie /
   workspace-model / cli 目标测试）全绿；记录二进制 SHA-256 与 features。
