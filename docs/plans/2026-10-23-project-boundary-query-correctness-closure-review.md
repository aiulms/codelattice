# Project Boundary & Query Correctness — Closure Review

日期：2026-10-23
状态：implemented（含 Slice G–L 审查反例修复），未提交（working tree changes only）
源码基线：`72f36399df8580010ee9e6effdf54f8d433868d2`
构建 features：默认 CLI（`cargo check`）+ `tree-sitter-cangjie`（Cangjie/MCP 测试）

## 1. RED → GREEN

初始反例（修复前）：

- `fixtures/cangjie/portable-smoke` 完整分析 `symbolCount=22`；
- `analyze --profile symbols` 返回 0 条，`--public-only` 仍为 0；
- `analyze --profile modules` 返回 0 条；
- 根因：Cangjie 节点 `kind=symbol` / `label=<name>` / `properties.kind=PascalCase`，
  CLI 投影按 Rust 形状识别；可见性字段缺失是独立第二层。

修复后证据（本轮测试）：

- `cangjie_symbols_profile_matches_full_graph_exactly`：id 集合严格等于完整图 22 条；
- `cangjie_public_only_is_exact_effective_visibility_set`：精确 18 条；
  `App` / `App.init` / `helper` / `main` 不在公开集；
- `cangjie_modules_group_by_file_and_account_for_every_symbol`：3 个文件行合计 22；
- `cangjie_pagination_union_equals_full_set_and_empty_page_is_distinct`：
  分页并集等于全量集合，无重复，第 99 页为 `empty_page`；
- `rust_projection_remains_compatible`：Rust 9 条符号保持兼容；
- `real_empty_project_distinguishes_supported_zero_match`：
  真实空项目为 supported + `no_matches`，不是 unsupported。

最终二进制端到端复跑原始反例（2026-10-23 13:01，`target/debug/codelattice`
SHA-256 `0f4d0896…88b72`，`tree-sitter-cangjie`）：

- symbols：`beforeFilters=22, afterFilters=22, unknownVisibility=0`，`match=matches`；
- symbols `--public-only`：`beforeFilters=22, afterFilters=18`，22 中精确保留 18；
- modules：3 个文件，`symbolCount` 合计 22。

### 1.1 审查反例复查（Slice G–L，2026-10-23）

反例来源：`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review-20261023-c2rrgsjg`。
每条先固化为 RED，再做最小修复；下表为复查后的实际输出语义。

| 反例 | 修复后行为 | 证据 |
|------|------------|------|
| invalid-UTF-8 文件被算入 analyzed | 仅进入 `failedFiles[stage=read]`；`complete=false`；`analyzedFiles` 不含该文件；CLI/MCP 空结果状态为 `no_matches_incomplete_analysis` | `invalid_utf8.json` / `mcp-invalid-utf8.json` 重跑；`invalid_utf8_file_is_discovered_but_not_analyzed`、`mcp_invalid_utf8_reports_partial_analysis_not_complete_absence` |
| 普通成员默认 public/private 误判 | 普通类型成员缺省 `internal`；interface 成员隐式 `public`；显式修饰符优先 | `visibility.json`；`visibility.rs` 6 项 |
| extend 成员丢失 owner 或折叠为公开顶层 | extend 成员 owner = 被扩展类型；effective = 声明 ∩ owner；owner 未知时三段均 `unknown` | `extend_members_get_owner_and_effective_visibility`、`extend_of_unknown_owner_stays_unknown_not_public_top_level` |
| protected 显式 import 丢边 | 同 cjpm module 的 protected 显式导入恢复 Uses 边 | `protected-import-new.json`；`protected_explicit_import_keeps_reference_edge` |
| `pkg.*` 绑定子包成员 | 通配 import 仅绑定精确目标包的直属 top-level 可访问符号 | `wildcard-subpackage-new.json`；`wildcard_import_does_not_reach_subpackage_members` |
| workspace 候选包含 excluded/非成员 | 候选 = 根 package + members − exclude；排除项不进入 `recommendedProjectRoots`，也不能经根 package 路由证据命中 | `mcp-excluded-project.json` / `mcp-root-package.json`；`mcp_workspace_candidates_use_members_exclude_and_root_package`、`workspace_candidates.rs` 2 项 |
| CLI/MCP 查询结果不一致 | 共用投影 + matcher；`foo()`、限定名、精确 ID、trait→interface 同集合同 kind | `cli-call-query.json` / `mcp-call-query.json`、`cli-trait-query.json` / `mcp-trait-query.json`；`mcp_symbol_search_and_cli_share_query_and_kind_contract` |

## 2. 交付内容

### 2.1 投影契约

- 新增 `crates/cli/src/graph_projection.rs`：符号识别、kind/visibility 归一化、
  `DEFINES` 文件归属、全 kind 提取、file-level modules、确定性排序、
  query tokenizer，CLI / MCP 共用。
- `analyze` symbols/modules 增加 `counts`、`coverage`、`fileScope`、
  `capability`、`completeness`、`match`、requested/effective root/language/scope。
- MCP `GraphView` 复用同一投影；symbol search 返回 visibility/owner/modulePath
  与 `resultContract`。

### 2.2 项目根语义

- 新增 `classify_root_scope`：根 manifest 非 workspace → single-project，
  不因嵌套 manifest 切换；真正的 workspace manifest（Cargo/cjpm/uv/package.json/pnpm）
  或无根 manifest 多项目 → workspace。
- workspace auto-route 遇到同等证据（同名符号/历史副本）返回
  `needs_project_selection` + `ambiguity`，不再静默选第一名。
- CLI `symbols` 的 `scopeKey` 改为 effective root + effective language。
- full analyze 输出新增 `analyze_scope_contract`：workspace 上显式指定语言时
  返回 `scope:"workspace"` + `analysisScope:"language-wide-over-requested-root"`，
  不再硬编码 single-project。

### 2.3 Cangjie 可见性链

- AST → `CangjieSymbol`：`declared_visibility` / `effective_visibility` /
  `visibility_source`；普通类型成员缺省 `internal`，interface 成员隐式
  `public`，extend 成员归属被扩展类型，effective = 声明与 owner 较窄者；
  owner 未知时保持 `unknown`，不折叠为 public/private，也不进入 public 顶层集合。
- 图节点传播 visibility 字段；public-only 只保留 effective `public`。
- import 可访问性按声明包/导入包/模块判定：public 全局；protected 同 cjpm
  module；internal 仅声明包及子包；private/unknown 或上下文不足不产边。
- 显式 import 以解析目录 + 声明包前缀绑定（支持 `pkg.module.Symbol`）；
  通配 import 只绑定精确目标包的直属 top-level 可访问声明，子包成员不参与。
- MCP external API surface 新增完整 `publicDeclarations`（不受 0.35 评分阈值影响），
  与启发式 `externalSurfaceSymbols` 明确分离。

### 2.4 扫描与完整性

- `ignore::WalkBuilder` 统一 inventory/inspect/workspace graph 遍历：
  `.gitignore`/`.ignore`/git exclude、`require_git(false)`、嵌套否定规则；
  include/exclude 在遍历期生效。
- 仓颉分析产出 `analysis` 报告：`discoveredFiles` / `analyzedFiles` /
  `failedFiles[{file,stage,reason}]` / `complete` / `reasons`。read/parse/extract/
  references 失败不会被计入 analyzed。
- CLI/MCP completeness 从该报告派生；无报告时默认 `complete=false`
  （reason: report not produced），不再硬编码 `complete/analysisComplete=true`。
- 深度/条目/读失败产出 `ScanCompleteness`（partial/truncated/reasons），
  不再把部分计数当完整结果。
- inspect 输出 `sourceFilesByLanguage`；analyze 输出 `fileScope`
  （analyzed / visible / onlyInScan / onlyInAnalysis），用差集解释差异。

### 2.6 workspace 候选与路由

- `workspace_selection` 解析 Cargo/cjpm `[workspace] members/exclude`、uv
  `[tool.uv.workspace].members`、package.json workspaces，并识别根 package
  身份；候选 = 根 package（若存在）+ 命中 members − exclude。未执行
  `cargo metadata`（遵守 stop-line）。
- 无法解析 members 时才退回嵌套 manifest 证据；不再“扫到 manifest 即为候选”。
- 根 package 与 workspace 共用目录时，路由证据排除所有嵌套项目路径，
  excluded/非成员符号不能经根 package 命中。
- 修复根 package 被选中后再次进入同一 workspace 根的递归：选中根等于请求根
  时跳过二次自动路由，不再栈溢出。

### 2.7 CLI/MCP 查询一致性

- CLI symbols 与 MCP symbol search 共用 `extract_symbols_from_result`、
  `symbol_matches_query`、`normalize_symbol_kind`。
- 覆盖 `foo()`/`foo`、owner/module 限定名、精确 symbol id、Rust trait →
  interface；同一输入范围返回同一集合与 kind。
- 包名只参与多 token 覆盖，不参与限定名；ID 只做精确匹配，避免包名/路径
  子串把无关符号纳入短查询。
- MCP search 合并仅存在于增量 overlay 的 GraphView 符号，保持 stale-baseline
  场景下刚修改文件仍可被搜索。

### 2.5 结果契约与 CLI 查询

- `codelattice symbols`：确定性排序、query/kind/visibility/file 过滤、
  分页、`matches|no_matches|empty_page`、`unsupported` 与 `execution_failed`
  分离、扫描范围与结论边界。
- `codelattice inspect --include/--exclude`：与扫描器同一过滤语义。

## 3. 行为兼容变化（有意）

- `analyze --profile symbols/modules` 的 requested/effectiveRoot 统一为 canonical；
  `root` 字段保持原输入，兼容旧消费者。
- symbols/modules 新增字段，不删除旧字段；`symbols` 覆盖全部已提取 kind。
- MCP `externalSurfaceSymbols[].kind` 从原始 `"symbol"` 变为归一化 kind；
  compact 模式新增 visibility/visibilitySource/owner。
- workspace root 上同名符号打平时，从“自动选第一”变为“要求显式选根”。
- workspace 上显式 `--language` 的 full analyze 从谎报 `single-project`
  改为 `workspace` + `language-wide-over-requested-root`。
- inspect/analyze 扫描开始尊重 `.gitignore`（此前部分路径不遵守），
  这是修复而非回退；文件集差异通过 `fileScope` 解释。
- MCP external API compact 输出中，`publicDeclarations` 只带声明身份字段，
  `externalSurfaceSymbols` 才带 score/cautionLevel，避免确定清单被误读为评分结果。
- 仓颉普通成员缺省可见性由 private 修正为 `internal`；public-only 集合随之变化
  （portable-smoke 仍为 22 中 18 条，但语义来源改为 effective visibility）。
- workspace 候选新增“真实根 package”：根既有 `[package]/[project]` 又有
  workspace 时，根自身也是候选；旧测试中的候选数从 2 调整为 3（backend、
  frontend、root [project]），workspace 级回答与 effective language 不变。
- workspace 根的 `codelattice_symbol` 若选中根 package，不再二次进入 workspace
  路由；同根路由只分析一次，避免递归。
- 查询匹配收紧：包名不再拼入限定名，symbol ID 只做精确匹配；避免 `same`
  这类短查询因包名 `same-names` 命中模块节点。
- 分析完整性失败时，空结果从 `no_matches` 改为
  `no_matches_incomplete_analysis`，属于修复性行为变化。

## 4. 验证记录

最终一轮（2026-10-23 16:09–16:10 本地，源码已 `cargo fmt --all`）：

- `cargo fmt --all --check` → pass
- `git diff --check` → pass
- `cargo check -p gitnexus-rust-core-cli`（默认 features）→ pass
- `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie` → 237 pass / 1 ignored / 0 failed
- `cargo test -p gitnexus-workspace-model` → 18 + 9 + 2 pass
- `cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie --lib` → 67 pass
- `--test review_regressions` → 4 pass
- `--test project_scope_contract --test analyze_projection_contract --test workspace_inspect --test cangjie_inspect`
  → 8 + 18 + 8 + 8 pass
- `--test mcp_server`（可运行项）→ 350 pass / 0 failed；唯一排除项
  `mcp_smoke_rust_only` 为环境阻塞：它调用的 `scripts/alpha-trial-smoke.sh`
  需要 `GitNexus-RC-Tool/gitnexus/dist` 的 node 依赖，本机缺少 `commander`，
  与本次代码无关（见 §6）。
- 定向补充（已包含在全量中）：workspace 相关 23 pass；symbol 相关 67 pass。

新增/更新的契约断言（均为精确集合或显式状态，不做“非空”断言）：

- 分页并集 == 完整图集合、无重复、越界页 `empty_page`；
- public-only == effective public 精确集合（22 中 18，`App`/`App.init`/`helper`/`main` 排除）；
- invalid-UTF-8 文件只在 `failedFiles`，`analyzedFiles` 不含；零结果状态为
  `no_matches_incomplete_analysis`，`conclusionScope` 不覆盖全项目；
- protected 同 module 显式 import 恢复 Uses；`pkg.*` 不绑定子包成员；
- Cargo/cjpm/uv/package.json workspace 候选 = 根 package + members − exclude；
  excluded 项目不能经根 package 路由证据命中，也不会触发 root→root 递归；
- `.gitignore` 文件出现在 `onlyInAnalysis`，`fileScope` 解释而非强行对齐计数；
- inspect `--include/--exclude` 在遍历期生效；
- CLI/MCP 对 `foo()`/`foo`、限定名、symbol id、trait kind 返回同一集合；
- 执行失败 payload 为 `execution_failed`/`not_determined`/`not_run`，不折叠为 unsupported/no_matches；
- 同名符号平票 → `needs_project_selection`，不静默选根；
- 已有 Rust symbols/modules 投影保持兼容（9 条）。

手工二进制 smoke（`target/debug/codelattice`，`tree-sitter-cangjie`）：

```text
analyze --root fixtures/cangjie/portable-smoke --language cangjie --profile symbols
→ match.status=matches, beforeFilters=22, afterFilters=22,
  unknownVisibility=0, complete=true, analyzedFiles=3, failedFiles=[]
```

测试二进制身份（构建 features：`tree-sitter-cangjie`；源码基线 HEAD
`72f36399df8580010ee9e6effdf54f8d433868d2` + 本轮未提交改动）：

| Binary | SHA-256 | mtime |
|--------|---------|-------|
| `target/debug/codelattice` | `427f314272574bdde6c5c8b9e892f417c5271906a17a4a6d8f3bb3a478d0f4c7` | 16:09 |
| `target/debug/deps/mcp_server-85c79049bc5a42f8` | `966a747045a28b377c18bf5069bf204508d8e5505f9707e85ff62e6b64a38016` | 16:09:15 |
| `target/debug/deps/review_regressions-a1fd3f2809a72af5` | `9ec62ecba1740a8fa95881c00bc83c87de6295129ff355ff8dbb3eecd92f111f` | 16:10:20 |
| `target/debug/deps/gitnexus_cangjie-32aa2af8496cf82c` | `50680598bfff59f814adf802e6a4536332d926c4a0a3b42266dd713499173bae` | 16:09:56 |
| `target/debug/deps/gitnexus_workspace_model-2bc2e9be8e09221d` | `98dd7a15f7ee6f02b9d31188734e50e031b4a35ac3599ca7f00cfd1b8135ee67` | 16:10:16 |
| `target/debug/deps/project_scope_contract-fdeb815e99ba3388` | `987b79882d52b777e77ff7f684e889577100a083e5976e963af5e212ca75ad6b` | 16:10:31 |
| `target/debug/deps/analyze_projection_contract-aa3c193b1b3d4bef` | `4c643ad5548ea603700146877e45ce156267df60a758e0bbb762a983c3611a72` | 16:10:31 |
| `target/debug/deps/workspace_inspect-d755e8ee92bdf934` | `e42a5dc02b6489be9ae00c680b08f28fc8c7f85900a7464dbbde6b13d295cbeb` | 16:10:31 |
| `target/debug/deps/cangjie_inspect-36cbcfe347d24455` | `5a563f619d1bac9631e8a871b6a46d4709f14a70c87ce7718e39acac202871d1` | 16:10:31 |

## 5. 扫描范围与 `.gitignore` 语义（修正旧描述）

旧 closure 把“inventory/inspect/analyze 都尊重 `.gitignore`”写成同一句话，容易被误读为
三者文件集必然一致。实际语义是两套范围：

| 范围 | 是否尊重 `.gitignore` | 说明 |
|------|----------------------|------|
| workspace inventory / `inspect` / workspace graph 遍历 | 是 | `ignore::WalkBuilder` 在遍历期应用 `.gitignore`/`.ignore`/git exclude、嵌套否定与 include/exclude。 |
| 单语言分析（`analyze` 语言适配器） | 否（可能读取 ignored 文件） | 语言适配器按自身源码发现规则读取文件；ignored 文件仍可能被解析并出现在图中。 |

两套范围不强行对齐：

- `analyze` 的 `fileScope` 明确列出 `analyzed`、`visible`、`onlyInScan`、
  `onlyInAnalysis`；`.gitignore` 命中但语言分析读取到的文件出现在
  `onlyInAnalysis`，只出现在 inventory 的出现在 `onlyInScan`。
- 计数差异通过差集解释，不以“把某一侧过滤掉/补齐”的方式制造一致。
- 因此 inventory 的 `scan.complete=true` 与语言分析的 `analysis.complete=true`
  是两个独立事实：前者表示遍历未截断，后者表示所有 discovered 源文件成功
  read/parse/extract；两者都不能替代对方的完整性证明。

## 6. 剩余限制 / 后续包

- `mcp_smoke_rust_only` 未通过（环境阻塞，not-run）：`scripts/alpha-trial-smoke.sh`
  调用的 `GitNexus-RC-Tool/gitnexus/dist/cli/index.js` 缺少 node 依赖
  `commander`。按 stop-line 不改 GitNexus-RC 运行时/依赖；本包以
  `--skip mcp_smoke_rust_only` 得到 350/350 可运行项通过，并在 §4 显式记账。
- 测试 harness 的 `McpSession` 原先把 server stderr 设为未读取的 pipe；长任务
  日志填满缓冲会阻塞 server，表现为 job 测试死锁。已改为 `Stdio::null()`
  （测试侧修复，不改变产品日志行为）。
- 根 package 与 workspace 共用目录时，MCP 路由候选与路由证据已排除嵌套项目；
  但直接执行 `analyze --root <workspace-root>` 仍是 repository-scope 分析，
  会把根下所有可发现包（包括 excluded 目录）并入同一张图。这是既有
  “按目录分析”语义，本包不改变；需要单包图时应把根指向该 package。
- 显式 import 的模块/包边界基于声明包前缀与解析目录；若同一目录混放多个
  声明包且存在同名符号，仍按“多候选 → no-edge”处理，不猜测。
- extend 成员的 owner 只从 `extendType` 文本提取；复杂泛型/限定类型文本
  可能无法精确匹配 owner，此时保持 `unknown`。
- 字面量索引、kind 注册关系、Cangjie → C ABI → Python 跨语言关系：
  见 `2026-10-23-semantic-relation-index-followup-preflight.md`，本包只冻结用例、
  证据类型和 fixture 计划，不产边。
- `mcp_server.rs` 仍处于单文件冻结；本轮仅做小型 helper/现有 handler 内改动，
  未新增顶层 handler、未做大拆分。
- 未运行 `scripts/codelattice-precommit-check.sh`（按用户要求不提交，采用其指定的
  fmt/diff/受影响测试门）；未 stage / commit / push；未改 live repo、GitNexus-RC、
  用户记忆。

---

## 6. 2026-10-23 review2 追加闭环（M–P）

反例与完整 JSON：`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review2-20261023-j_el6ev1`。
本节修正此前记录中与源码不一致或未覆盖的四点。

### 6.1 执行完整性（修正“扫描完整可退回分析完整”的描述）

修复前证据：

- `rust-read-error`：`analysisReported=false`、`analysisCompleteSource=scan-only`、
  `complete=true`；非 UTF-8 的 `src/broken.rs` 从未进入失败清单。
- `syntax-error`：`analyzedFiles=["src/main.cj"]`、`complete=true`，且恢复树中的
  `Lost` 被提取为真实符号。

修复后：

- CLI/MCP 统一 `analysisStatus=complete|partial|unknown`；
  `complete` 只由 `scanComplete && analysisComplete == true` 推出；无 analyzer
  report 时 `analysisComplete=null`、`complete=false`，并加入
  `language-analysis:not-reported` 原因，不再 `unwrap_or(true)`。
- Rust `run_rust_analysis` 生成 `analysis` 报告：从 `sourceOwnership` 记录
  discovered/analyzed；读失败（含非 UTF-8）记 `stage=read`；
  `tree-sitter-parse-error` 诊断记 `stage=parse`。文本级 calls/imports 会读取
  package 外 `.rs` 文件，因此这些已读取文件计入分析范围，但仍与失败文件严格分开。
- Cangjie 在 parser 返回 Tree 后检查恢复结果。`tree_has_material_error_nodes`
  把 MISSING 或含非空白源码的 ERROR 视为实质错误；纯空白 ERROR 是 grammar
  噪声（合法 fixture `portable-smoke/src/lib/types.cj` 本身也含一个换行 ERROR），
  不据此否定整文件。实质错误文件记 `stage=parse`，且不提取恢复树符号。

### 6.2 可见性（修正“可见性来源只有一列”的描述）

修复前：跨文件 public extend 的 `Box.expanded` 在第一轮 owner 未知时把
`visibility_source` 改写为 unknown，第二轮据此重算 declared，得到
`declared=internal / source=language-default`，显式 public 事实丢失。

修复后：`CangjieSymbol` 分离 `declared_visibility_source` 与
`visibility_source`；有效可见性推导只对非显式声明补默认值，显式
public/private/protected 永不改写。图节点同时输出
`declaredVisibility`、`declaredVisibilitySource`、`visibility`、
`visibilitySource`。`public extend Box { public func expanded() }` 在跨文件
full analysis 中保持 `declared=public`、`effective=public`；
`public` 方法位于 internal owner 时仍收窄为 effective=internal（OwnerDerived）。
重复调用 `apply_project_effective_visibility` 已验证幂等。

### 6.3 import 可访问性（修正“同模块判断已实现”的描述）

此前 `is_importable` / `find_importable_symbols_in_package` 的 `same_module`
实参是常量 `true`，因此跨模块 protected 也被绑定。

修复后：按源文件所属 cjpm 模块根判定（`CangjiePackageInfo.module_dir` 最长
匹配；根 package 与 workspace member 各成模块）。上下文缺失时
`same_module=false`，protected 不产边。验证矩阵：

| 场景 | 显式 import | 通配 import |
|------|-------------|-------------|
| 同模块 protected | 允许（既有测试） | 允许（新增） |
| 跨模块 protected | 拒绝（`secret` 无 Uses 边） | 拒绝 |
| 跨模块 public | 允许（`allowed` 有 Uses 边） | 允许 |

### 6.4 根 package 查询边界（修正“路由证据即查询边界”的描述）

修复前：路由证据已排除 nested/excluded 项目，但 routed search 仍在整个
workspace 根上执行；根与 `artifacts` 同名 `rootEntry` 时返回 2 条。

修复后：

- router 增加 `selectedProjectIdentity` 与 `sourceBoundary`
  （`excludedSourcePrefixes`）；边界随 routed 参数传入 search。
- search 在 `limit` 截断前过滤 projected symbols 与 suggestions，避免边界外
  同名符号挤掉边界内结果；`resultContract.scopeSelection` 明确
  `kind=project-source-boundary` 与排除前缀。
- 根 package 与 workspace 同目录时，排除所有嵌套 project（含 member 与
  excluded）；选中 member 时排除其自身边界内的嵌套项目。显式
  repository-scope `analyze` 仍返回全仓结果（workspace-leak 实测 4 条，
  `scope=workspace`），但不冒充选中项目查询（MCP routed query 只返回
  `src/lib.rs` 1 条）。

### 6.5 验证记录（本轮，2026-10-23 17:2x 本地）

- `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie` → 全绿
  （含 visibility 9、parse_recovery 2、graph_contract 24 等）
- `cargo test -p gitnexus-workspace-model` → 18 + 9 + 2 pass
- `cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie --lib` → 68 pass
- `--test review_regressions` → 9 pass
- `--test analyze_projection_contract --test project_scope_contract
  --test workspace_inspect --test cangjie_inspect` → 8 + 18 + 8 + 8 pass
- `--test mcp_server symbol_search` → 19 pass
- MCP 定向：root package 边界、Rust 非 UTF-8、Cangjie 恢复树、既有
  invalid-UTF-8、workspace 自动路由/同名歧义 → 各 1 pass
- `cargo fmt --all --check` → pass；`git diff --check` → pass；
  `cargo check -p gitnexus-rust-core-cli`（默认 features）→ pass

二进制身份（构建 features：`tree-sitter-cangjie`；HEAD
`72f36399df8580010ee9e6effdf54f8d433868d2` + 未提交改动）：

| Binary | SHA-256 | mtime |
|--------|---------|-------|
| `target/debug/codelattice` | `b91164195a5feec3edf9448ea418142b0a0f7f5b003d934bbea375264b13c932` | 17:29 |

### 6.6 剩余限制

- Cangjie 实质错误文件整体跳过，不产部分符号；这只保证“不放宽完整性”，
  不代表已实现恢复式局部提取。
- Rust parse-error 文件会记入 failedFiles，但 item 提取器已有的恢复符号仍
  可能留在图中；完整性为 partial，查询不得据此宣称完整范围结论。
- 同名 owner 分布在多个包时，跨文件 extend 的有效可见性仍保持 unknown，
  不选任意一个 owner。
- 根 package 查询仍在 repository/workspace 图上执行后按源码边界过滤，不是
  单独的根 package 分析；结果通过 `scopeSelection` 标明过滤范围。
- `mcp_server.rs` 仍处于单文件冻结；本轮只改现有 search/routing 路径，
  未新增顶层 handler、未做大拆分。
- `mcp_smoke_rust_only` 的环境依赖问题（GitNexus-RC-Tool 缺 `commander`）
  未在本轮处理；不改 GitNexus-RC。
- 未 stage / commit / push；未改 live repo、GitNexus-RC、用户记忆；未扩展
  字面量索引、kind 注册关系或跨语言边。

---

## 7. Review3 追加收口（2026-10-23）

### 7.1 反例与根因

| 证据 | RED 观察 | 根因 |
|------|----------|------|
| `root-context.json` | 根 package 选中的 context 返回 2 个候选，含 `artifacts` 同名符号 | 只有 search 消费边界；context 直接用未 scoped 的 GraphView |
| `root-callees.json` | callees 的 sourceCandidates / edges 含 excluded 项目 | 同上；BFS 在整张 workspace 图上运行 |
| `root-suggestions-only.json` | 边界外同名符号挤掉合法建议 | suggestions 先评分/截断，再用错误的 `properties.sourcePath` 后置过滤 |
| `ambiguous-owner.json` | 两个不同包的同名 public class 得到 effective=public | owner 索引按 `(kind, visibility)` dedup，丢失定义身份 |

### 7.2 修复

- 引入 `ProjectSourceBoundary`、`GraphView::scoped_to` 与
  `get_scoped_analysis`，作为 search/context/callers/callees/graph 的共用约束。
  所有候选、歧义判断、分页、源码片段、推荐调用均从 scoped 视图产生；
  `scopeSelection` 在正常与空结果路径都显式标注范围。
- scoped 图只保留两端仍存在的边；graph mode 额外要求边的两端出现在本次
  `matchedNodes` 中，避免输出 dangling endpoint。call_chains 在构造 candidates
  与 chains 前过滤原始 nodes/edges，large-project deferred 的 sample files 同样
  按边界过滤。
- suggestions 接收 boundary，在距离评分、排序和 `take(limit)` 之前过滤；
  输出统一使用顶层 `file`。推荐调用携带 `sourceBoundaryExcludedPrefixes`，
  避免后续查询在 workspace 根重新路由到 excluded 项目。
- async resumeCall 白名单加入 `sourceBoundaryExcludedPrefixes`。
- 路由探测对 member 候选也按自身路径剥离嵌套 project 前缀，边界不再只对
  根 package 生效。
- Cangjie owner 索引保留每个定义的文件/kind/visibility 计数；同名定义数
  不为 1 即判歧义，不选任意 owner，effective/visibilitySource=unknown，
  显式 declared visibility 与 declared source 保持不变，public-only 不收录。

### 7.3 GREEN 证据

- 新增跨 mode 契约：`mcp_symbol_all_modes_respect_selected_project_boundary`
  验证 search/context/callees/callers/graph/call_chains 与 typo suggestions；
  context 只 1 个 `src/lib.rs` 候选、无 artifacts 推荐；callees 目标均在
  `src/lib.rs`；callers 来源均在 `src/lib.rs`；graph 边端点全部在
  emitted node 集合内；call_chains 的候选与 exitFile 均在 `src/lib.rs`；
  typo `root enty` 的 suggestions 仅 `["src/lib.rs"]`。
- 新增 owner 反例：`ambiguous_same_name_owners_are_not_deduplicated_by_kind_and_visibility`
  与 `ambiguous_cross_package_owner_keeps_declared_but_unknown_effective_visibility`
  均 GREEN：declared=public、effective=unknown、source=unknown，两个 Box 定义
  保持两条，public-only 不含 `Box.candidate`。
- 新增单元测试：`project_boundary_scopes_candidates_edges_and_diagnostics`
  验证跨边界边被丢弃、diagnostics 过滤；`resume_call_preserves_project_source_boundary`
  验证异步恢复参数保留边界。
- Cangjie 全量：115 unit + alias_reference 11、constructor 14、
  cross_file_import 7、cross_file_reference 3、endpoint_integrity 12、
  function_call 10、graph_contract 24、graph_parity 6、import_resolution 10、
  manifest 5、multi_project 4、parse_recovery 2、reference 7、
  tree_sitter_smoke 3、visibility 10 全绿。
- CLI：`review_regressions` 10、`analyze_projection_contract` 8、
  `project_scope_contract` 8、`workspace_inspect` 8、`cangjie_inspect` 18 全绿。
- `mcp_server` 353/354；唯一失败 `mcp_smoke_rust_only` 由外部
  `GitNexus-RC-Tool/gitnexus/dist/cli/index.js` 缺 `commander` 导致，手工执行
  `bash scripts/alpha-trial-smoke.sh --rust-only` 同样复现，与本轮改动无关，
  未修改 GitNexus-RC。
- `cargo fmt --all --check`、`git diff --check`、默认
  `cargo check -p gitnexus-rust-core-cli` 通过。

### 7.4 对既有描述的修正

- §6.4 原称 suggestions 已在 `limit` 前过滤；实际旧实现是先截断再用错误字段
  后置过滤。本轮才真正满足“先限界、再评分/排序/截断”。
- §6.6 原称同名 owner 歧义时 effective 保持 unknown；旧 owner 索引会先 dedup，
  该结论对“两个不同包的同名 public class”并不成立。本轮修正后才成立。
- 项目边界此前只贯穿 search；本轮起 context/callers/callees/graph/call_chains
  与异步 resume 共用同一约束。

### 7.5 已验证范围与剩余限制

已验证：

- 根 package 与 workspace 同目录、含 member/artifacts 的 Rust workspace 上，
  routed symbol 查询的全部 mode 不再返回 excluded 候选、片段、边或建议。
- graph/call_chains 结果子图无 dangling endpoint。
- 两个不同包的同名 public owner 不再被合并；成员有效可见性为 unknown。
- 异步 resume 参数保留边界（单元级）。

剩余限制：

- 根 package 查询仍是在 repository/workspace 分析图上裁剪，不是独立的根
  package 分析；边界外分析开销仍存在。
- 边界传播依赖 routed 调用；显式 repository-scope 分析仍返回全仓，并以
  `scope=workspace` 标明，不冒充选中项目查询。
- call_chains 的边界节点路径目前以 `sourcePath` 为主；仓颉节点无该字段时
  依赖原始图边端点裁剪，未额外做 DEFINES 反查。
- async resume 仅单测覆盖白名单透传，未构造真实大项目 job 的端到端边界断言。
- owner 歧义只保证“不选任意 owner”，未新增包/模块身份到成员输出。

### 7.6 二进制与工作区

- HEAD：`72f36399df8580010ee9e6effdf54f8d433868d2` + 未提交改动。
- 构建 features：`tree-sitter-cangjie`。
- `target/debug/codelattice` SHA-256：
  `afbb70c3de053ebba76bc270ae6f91e1cb449f80ebdd3ae1808c0de1e6c13bd3`
  （mtime 17:54）。
- 保持未 stage / commit / push；未改 live repo、GitNexus-RC、用户记忆；
  未扩展语义关系索引。

---

## 8. Review4 收口（2026-10-23，Slice T–W）

复核证据：`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review4-frozen-20261023-yg90_t7m/`
（REVIEW.md + probe.py / delta_probe.py + 原始 JSON + 冻结二进制
`744f120f…f1a7`）。本节替换此前“routed 边界即查询边界”“analyzedFiles =
read+parse+extract”与“suggestions 已先限界”等描述中已不成立的部分。

### 8.1 反例、根因、修复

| 反例 | 旧行为 | 根因 | 修复 |
|------|--------|------|------|
| T 单项目边界 | CLI symbols 含 `artifacts/snapshot` 两个 rootEntry；MCP search/context `routed=false` 返回 2 条且 `scopeSelection=null` | 边界只由 workspace 路由产生；`classify_root_scope` 的 nestedProjects 未变成查询边界；CLI 投影无边界 | 新增 `workspace-model::{ProjectIdentity, ProjectSourceBoundary, derive_project_source_boundary}`（身份名取 manifest；单项目根排除嵌套独立 package）；CLI symbols/modules + `symbols` + full `scopeContract` 与 MCP 全部 symbol mode 共用；未路由请求注入 `sourceBoundaryExcludedPrefixes/projectScopeSelection/projectIdentity`；建议/异步 resume 透传 |
| U Rust 阶段 | 可读但从未进入提取的 `outside.rs` 被算入 `analyzedFiles`，`complete=true` | `build_extraction_inputs` 静默跳过无 package ownership 文件；CLI 以“可读 + 无诊断”反推成功 | project-model `extractionInputs{included,skipped}` + `extraction_stage_report`；CLI 报告拆 discovered/read/parsed/extracted/analyzed/failed/skipped；`complete = failed.is_empty() && skipped.is_empty()` |
| V 发现完整性 | 仓颉 `src/blocked` 不可读时 MCP `analysisStatus=complete`、`no_matches` | `collect_cj_files` 吞 `read_dir`/DirEntry 错误；MCP 只读语言报告 | `discover_source_files` 记录错误 + `merge_discovery_into_analysis`（stage=discovery）；`run_cangjie_analysis_with_trace` 显式 merge；CLI/MCP 共用 analyzer 报告 |
| W 增量投影 | 改 public→private 出现同文件同位置两条；delta ID `symbol:::crate::`；改坏后仍 complete/no_matches | stale 分支只追加节点；delta 提取丢 package/module；read/parse 失败被 `Err(_) => Vec::new()` 吞掉；无替换/删除 | `DeltaState` + `baseline_analyze_result`；`purge_delta_nodes`（替换/删除/失败先清旧节点）；`finalize_delta_snapshot` 由当前 GraphView 重建 nodes/edges/diagnostics；`snapshotKind=mixed_delta_baseline`、`complete=false`、`replacedFiles/removedFiles/historicalFiles/discardedFromBaseline`；delta 身份继承同文件 baseline package/module（新文件用 package node 前缀 + `src/` module 规则） |

附带修正：
- MCP mtime 跟踪扩展名此前只有 rs/cj/ets/ts/tsx/js/jsx/json/toml/md，修改
  C/C++/Python/Shell/ObjC 源文件不会触发 stale；现已补齐到全部已支持源文件扩展名。
- `discardedFromBaseline` 去重；旧证据被丢弃时 `historicalFiles=[]`，不再把
  已删除旧事实标成可引用的历史证据。

### 8.2 冻结二进制复跑（probe.py / delta_probe.py）

证据目录：`/tmp/codelattice-review4-final4-20261023-184502/`
（`probe.py`、`delta_probe.py`、`probe.out`、`delta.out`、各 raw JSON、二进制
SHA-256 `93ef3acda9d0a62b4d530bdad7403df15ef92955ee05828abd5cf448d6343362`）。
（`final2`/`final3` 目录为中间构建，仅作历史对照；结论以 final4 为准。）

| 反例 | 复跑结果 |
|------|----------|
| 单项目 CLI symbols | 2 条，均 `src/lib.rs`；`scopeSelection.kind=project-source-boundary`、`excludedSourcePrefixes=["artifacts/snapshot"]`、`projectIdentity.name=rootpkg`；`analysisScope=requested-root-all-sources`、`projectionScope=project`、`queryScope=single-project` |
| 单项目 MCP search/context | search `matchCount=1`（src/lib.rs），`resultContract.scopeSelection` 非空并带排除前缀；context `matchCount=1`、候选仅 src/lib.rs |
| Rust stray | `analyzedFiles=["src/lib.rs"]`、`skippedFiles=[{file:outside.rs,stage:extract,reason:no-package-ownership}]`、`failedFiles=[]`、`complete=false`、`analysisStatus=partial`；symbols 仅 `okay` |
| 仓颉不可读 | CLI/MCP 均 `partial`；`failedFiles=[{file:src/blocked,stage:discovery,reason:read-dir-error: Permission denied (os error 13)}]`；MCP 零结果 `no_matches_incomplete_analysis` |
| 增量可见性 | 改后 `matchCount=1`、`visibility=private`、`id=symbol:delta-root::crate::stableName`；`snapshotKind=mixed_delta_baseline`、`analysisStatus=partial` |
| 增量解析失败 | `matchCount=0`、`failedFiles=[{file:src/lib.rs,stage:parse}]`、`discardedFromBaseline=["src/lib.rs"]`、`no_matches_incomplete_analysis` |

### 8.3 测试与门禁（本轮）

- 新增 `crates/cli/tests/review4_contract.rs`（5 项，精确集合断言：
  单项目边界/建议、Rust 阶段与空结果、发现完整性、增量可见性与 tombstone/parse）。
- 更新 `analyze_projection_contract::file_scope_reports_gitignored_file_as_only_in_analysis`：
  package 外根级 `ignored.rs` 不再算 analyzed，改为 `skippedFiles(extract,
  no-package-ownership)` + `onlyInAnalysis=[]`（修正此前错误契约）。
- `cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie,tree-sitter-objc --lib` → 70 pass。
- CLI 集成：`review4_contract` 5、`analyze_projection_contract` 8、
  `project_scope_contract` 8、`review_regressions` 10、`workspace_inspect` 8、
  `cangjie_inspect` 18、`objc_contract` 7 全绿。
- `--test mcp_server -- --skip mcp_smoke_rust_only` → 353 pass / 0 fail
  （唯一排除项仍是外部 `GitNexus-RC-Tool` 缺 `commander` 的环境阻塞）。
- `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie` 全绿；
  `cargo test -p gitnexus-project-model`（10）、`cargo test -p gitnexus-workspace-model`
  （18+4+9+2）全绿。
- `cargo fmt --all --check`、`git diff --check` 通过；默认 features `cargo check` 通过。

### 8.4 剩余限制（Review4 后）

- 增量 overlay 只刷新“变更文件的符号”；未变更文件仍来自旧基线，因此完整性恒为
  `mixed_delta_baseline/partial`，不做当前范围否定。
- delta 身份派生依赖同文件 baseline 或 package node 前缀；两者都缺失时记
  `identity/package-ownership-unknown` 失败并不输出符号（不造 `::crate::` ID）。
- 失败/删除文件的旧符号被丢弃（不保留历史证据），因此 `historicalFiles` 恒空；
  丢弃清单在 `discardedFromBaseline`。
- 单项目根的查询边界按 nested manifest 排除嵌套独立 package；若嵌套 package 实为
  根项目的 path dependency，其符号同样不进入项目查询（可在后续包加显式
  repository-scope 选项）。
- 未实现的 delta 语言（C/C++/Python/Shell）现在会因 mtime 跟踪触发 stale，但
  仍无符号级 delta 提取：它们会走既有 stale 路径（不伪造 complete），
  不在本包范围内扩展为逐语言 delta。

### 8.5 二进制/工作区

- HEAD：`72f36399df8580010ee9e6effdf54f8d433868d2` + 未提交改动。
- 构建 features：`tree-sitter-cangjie`、`tree-sitter-objc`。
- `target/debug/codelattice` SHA-256：
  `93ef3acda9d0a62b4d530bdad7403df15ef92955ee05828abd5cf448d6343362`。
- 关键测试二进制（最终一轮）：
  - `review4_contract-6b0a5dcdc43acb8e` `bf976788d8c2f5b02b83f133fdc0522b4132b1e14c4389055f7abef4b3679843`
  - `objc_contract-c4bebc33dbcf0276` `daf93c4c04fcb6ed96e3d763e23512e8589095c7d0030f872f813138b5e9ab10`
  - `mcp_server`：353 pass（本轮重跑；二进制按 target/debug/deps/mcp_server-* 最新）
- 未 stage / commit / push；未改 live repo、GitNexus-RC、用户记忆。

---

## 9. Objective-C 接入收口（2026-10-23，测试计数为最终一轮）

设计与执行卡：`2026-10-23-objective-c-integration-preflight.md` /
`2026-10-23-objective-c-integration-execution-card.md`。语言 ID `objc`。

### 9.1 grammar 与 ABI

- `tree-sitter-objc = "=3.0.2"`（精确 pin；Cargo.lock 参与身份）。
- 语法 ABI = 14；运行时 tree-sitter 0.26.8 支持区间 [13, 15]，`set_language`
  成功；测试同时断言提取器用到的 10 个 grammar node kind 存在。
- feature `tree-sitter-objc` 关闭时：`is_objc_parser_available()==false`、
  capability `unsupported/feature-disabled`、`analyze_objc_project` 返回 Err，
  不 panic、不返回“空的成功”。

### 9.2 已实现（exact）

- 文件：`.m` 为入口；仅纳入被 `.m` 引号 `#import`/`#include` 解析命中的项目
  `.h`（canonical 去重；`ownerSources` 排序 + `ownershipEvidence`）；未被引用的
  `.h` 不进入图；`.mm` 进 `skippedFiles`/`unsupported-file`。
- 符号：C 函数定义/声明；`@interface`/`@implementation` class；category（含匿名
  extension `Foo()`）；`@protocol`（含 forward）；方法 `-`/`+`（selector 重建
  `foo:bar:`、`selectorParts`、自定义 getter=/setter=）；property；跨文件
  声明↔定义按 `(owner, selector, isClassMethod)` 配对并写 `pairedSymbolId` +
  `declarationKind`；同 owner 重复声明不合并（`ambiguous=true`）；同名 selector
  不同 owner 各自成节点；稳定 ID `sym:objc:<kind>:<file>:<owner>:<name>:<decl>:<line>`。
- 解析健康度：ERROR 与 MISSING **同时**计数（数量+区间），
  `clean|recovered|failed`；宏相关 ERROR 仅在错误文本与 `#define` 名称重叠时标
  `macro-related`（不做宏展开）；任一 non-clean/failed/skipped → `complete=false`；
  空结果 `no_matches_incomplete_analysis`。
- 调用：C 直接调用分层（同文件 0.90 / 项目头声明 0.80 / 唯一名称 0.65）；
  函数指针、歧义、无唯一目标 → 不产边。ObjC 消息：嵌套消息逐条记录
  （`[[Foo alloc] init]`→2 条）、self/super/`[Class ...]`/显式类型变量；
  无依据时**不产 CALLS**，保留 selector/selectorParts/receiverText/receiverKind/
  containerOwner/reason/resolution，并写入 `unresolvedCalls` + 每个 drop 一条
  `call-without-endpoint` diagnostic；CALLS 端点必须存在（endpoint integrity 测试）。
- 可见性：所有符号 `visibility=unknown`、`visibilitySource=unknown`；
  头文件声明只作为 `apiSurfaceEvidence=declared-in-project-header` 独立证据；
  `--public-only` / CLI `symbols --visibility public` → `capability.status=unsupported`、
  `reason=objc-visibility-not-modeled`、`match.status=unsupported`，
  不返回空集冒充“没有公开声明”。
- MCP `codelattice_external_api_surface`：objc 分支明确 unsupported +
  `publicDeclarations=null` + `publicDeclarationsSource=unsupported-objc-visibility-not-modeled`，
  同时以 `headerDeclaredEvidence`（仅 `.h` 声明，不含 `.m` 定义）作为独立证据；
  summary/match 同步声明 unsupported。

### 9.3 集成面

- CLI：`--language objc` / `auto`（`.m`/`.mm` 检测）、`analyze` 分发、
  `symbols` 查询、`--profile symbols/modules/full`、`scopeSelection`（与 Review4 T
  共用边界）、capability 传递；`--format bridge` 对 objc 明确拒绝（无 bridge schema）。
- MCP：language feature 检查、auto 解析、engine_bridge 项目级分析、entry-point/
  framework/API-surface/migration 提示、schema language enum 加入 `objc`；
  不新增顶层 handler。
- workspace-model：`.m`/`.mm` → `objc`，`is_language_supported("objc")`。
- 增量：mtime 跟踪含 `.m/.h/.mm`；`.m`/`.h` 编辑走 ObjC delta 提取（与完整分析
  相同的 `sym:objc:…` ID），替换旧版本并声明 `mixed_delta_baseline`；`.mm` 记
  unsupported（不伪造成功）。
- 构建：`crates/objc`（`gitnexus-objc`）+ CLI feature `tree-sitter-objc`；
  关闭时 CLI/MCP 显式 unsupported。

### 9.4 验证

- `cargo test -p gitnexus-objc --features tree-sitter-objc` → 35 pass / 0 fail
  （calls 10、extraction 8、grammar_abi 4、headers 7、parse_health 6；
  1 ignored doctest）。
- `cargo test -p gitnexus-objc`（feature off）→ 3 pass。
- CLI `objc_contract`（`--features tree-sitter-cangjie,tree-sitter-objc`）8 pass：
  selector/`+`-`-`/owner/声明-定义配对/重复声明不合并、public-only unsupported、
  头文件归属与去重、ERROR+MISSING、未解析消息保留且无 CALLS/无悬空边、
  `.mm`-only unsupported、MCP external API surface unsupported+header evidence、
  编辑 `.m` 后增量替换。
- `objc_feature_disabled`（默认 features）断言 feature 关闭时 CLI 明确失败/unsupported。
- 冻结二进制 smoke：`fixtures/objc/{selectors,headers,calls,messages,parse_errors,
  objective_cpp_only}` 全部可分析，CALLS 无悬空端点；`messages` fixture：
  messagesTotal=19 / resolved=10 / unresolvedCalls=9（8 unresolved + 1 ambiguous），
  每个 drop 均有 diagnostic；`parse_errors`：errorCount=1、missingCount=1、
  recovered=2、complete=false。
- 全仓受影响门禁见 §8.3；`cargo fmt --all --check`、`git diff --check`、
  默认 features `cargo check` 通过。

### 9.5 明确未支持 / 能力边界

- 不实现 Objective-C++（`.mm`）、Xcode 工程/`project.pbxproj`/target membership、
  宏展开或 `#ifdef` 求值、类型推断（仅同文件显式声明）、动态派发/swizzling/
  forwarding、protocol conformance 求解、头文件之间的传递 import、尖括号系统头
  （不建 external 节点）、struct/enum/typedef/ivar 节点（ivar 只供类型提示）、
  C 函数声明/定义 `pairedSymbolId`（仅方法配对）。
- `self` 实例方法不沿父类链上溯（仅 `super`/`[Class ...]` 允许唯一父类链）。
- 项目边界：ObjC 适配本身不解释 Xcode target；查询边界沿用 Review4 T 的
  manifest-derived 边界（objs 无 manifest 时为 unknown-scope/repository，如实声明）。
- 增量只刷新变更文件的符号；未变更文件的 CALLS/消息边保持基线（完整性 partial）。

### 9.6 二进制/工作区（Review8 修复后最终身份）

- HEAD `72f36399df8580010ee9e6effdf54f8d433868d2` + 未提交改动（含 Review5/6/7/8
  收口包）；features `tree-sitter-cangjie,tree-sitter-objc`；
  `target/debug/codelattice` SHA-256
  `60a54530c10a0904bcb3d62342914059f2fb96333cd7143daabca4f2d4cccc89`。
- 独立冻结路径：
  `/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review8-fix-20261023-r1b3t92_/final/codelattice`。
- 历史复核身份链：Review5 冻结 `93ef3acda9…` → Review6 冻结 `e5aafc16…` →
  Review6 收口 `f8945658…`（真实路径
  `/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review7-20261023-nzl8aqe5/reported/codelattice`）→
  Review7 复核独立冻结 `bb47644cdec22448049497c7f2fe73abfa008f3a5267efbe50e6b674e0ff6529`
  （真实路径 `/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review7-20261023-nzl8aqe5/codelattice`，与报告
  身份不同源的 debug 构建，两份均在复核中复现 3/3 RED）→ Review7 收口
  `cc614f54…`（Review7 契约 3/3 OK，Review8 新反例 3/3 RED）→ 本轮
  `60a54530…`（Review8 / Review7 / Review6 契约各 3/3 OK）。
- 未 stage / commit / push；未改 live repo、GitNexus-RC、用户记忆。
  （2026-10-23 晚更新：用户显式授权后已同步本地安装版
  `~/Desktop/CodeLattice-Tool`——release 全语言构建（含 Review8 改动），
  doctor 全绿含 `objcSupport=True`、toolCount=50；随后为目录排除表收口
  （执行卡 §12）与 source-only 候选嵌套折叠（执行卡 §13）两次 promote，
  安装二进制最终 SHA-256
  `d8e1c26823e3e60298ba95373446acfa878bba240cf83584d026f377260d8d91`；
  旧 9/18 版自动备份为 `*.replaced-20261023131446`。上文各轮的"未安装"
  声明在其验证时点成立。）

### 9.7 Review5 收口包（2026-10-23 第二轮）

上游复核：review5（REVIEW.md，冻结二进制 `93ef3acda9…`）。旧四组反例与既有绿线
全部保留并在新二进制复跑通过；本节只记录六项边界修复。

修复（对应 REVIEW.md 1-6）：

1. **显式根不向上扩大（R1）**：`analyze_objc_project_typed` 改用
   `discover_objc_project`（只在请求根下扫描）；`find_objc_project_root`
   保留为独立"找根建议"能力。空根如实 `ProjectNotFound`，不再返回父目录符号。
2. **发现失败进入统一完整性报告（R2）**：`walk_dir_tracked` 记录
   read_dir / 目录项错误（`ObjcDiscoveryError`，reason 前缀 `read-dir-error:` /
   `dir-entry-error:`，与 Cangjie `CjDiscoveryError` 同契约，共用测试注入
   环境变量 `CODELATTICE_TEST_FAIL_READ_DIR`）；错误进
   `failedFiles[stage=discovery]`，`complete=false`，空结果结论为
   `no_matches_incomplete_analysis`（不再把"扫不到"当"没有源码"报 ProjectNotFound）。
3. **符号身份唯一（R3）**：`compute_id` 加入 category、`+`/`-`、column——
   同一行声明/定义 `+ping`/`-ping` 四条符号 ID 全唯一；全图节点无重复 ID，
   投影精确集合 4/4，配对按 +/- 各自进行。全量与增量共用同一 ID 派生。
4. **C 链接性与词法作用域（R4）**：
   - `ProjectIndex` 保留 `is_static`；解析顺序改为：同文件定义（0.90，先于全局
     歧义判定）→ 非 static 唯一定义（0.80 头声明 / 0.65 名称唯一）→ 同文件
     `extern` 声明（0.80 `same-file-declaration`）→ 仅剩跨文件 static 时
     unresolved `static-internal-linkage`（绝不连接内部链接定义）。
   - `TypeHints` 增加带作用域区间的 `scoped_bindings`（C 函数参数 + 方法参数 +
     局部声明，作用域 = 所属函数/方法体 compound 区间）；receiver 分类先查
     当前作用域遮蔽再查类名——`void invoke(id Foo){[Foo ping];}` 判定
     Variable/id → unresolved-receiver，不产边。
5. **头文件准入全量/增量共用（R5）**：
   - basename 不再当命中：唯一同名 → `include-basename-only-candidate` 诊断
     （候选，不产 INCLUDES）；多个同名 → `include-ambiguous`；不再有
     `unique-basename` 分辨率。
   - 新增 `project_header_admission`（discover + resolve_project_headers），
     MCP 增量路径（两处）用它做 `.h` 准入：未引用头文件被编辑不入增量图；
     `sync_objc_header_admission` 在 import 增删改后同步头文件节点与
     INCLUDES 边（新准入入图 + 补边，失准入 purge + notice）。
6. **入口与构建集成（R6）**：
   - CLI `symbols`：显式 root+language 且工作区无候选/嵌套项目时直接按请求根
     分析（单 `.m` 项目可查询）；workspace / 多候选选根规则不变。
   - MCP initialize `serverInfo.objcSupport`（feature 门控）；
     `analysis-scheduler` `is_source_extension` 增 `m`/`mm`；
     scripts（codelattice-mcp / install-mcp / promote-to-local-tool /
     package-release / installed-acceptance / build-workbench-cli）feature
     列表加 `tree-sitter-objc`；`release-manifest.sh` 增 `objcSupport` 探测、
     features 与 `supportedLanguages.objc=phase-a`；`webui-runner.py`
     SUPPORTED/扩展名映射加 objc（`.mm` → `unsupported:objcpp`）。

**产品入口支持矩阵（如实声明）**：

| 入口 | objc 支持状态 |
|------|---------------|
| CLI `analyze/symbols --language objc` | 支持（`.m` + 项目相关 `.h`；`.mm` unsupported） |
| MCP facade（symbol/graph 等 language dispatch） | 支持（不新增 handler） |
| MCP `codelattice_external_api_surface` | 明确 unsupported（`objc-visibility-not-modeled`）+ header 证据 |
| 增量/缓存（MCP 会话） | 支持 `.m`/`.h`（共用头文件准入）；`.mm` 记 unsupported |
| 共享 scheduler | `.m`/`.mm` 源文件分类已接入（本包） |
| WebUI runner | 语言映射已接入（`.m`→objc；`.mm`→unsupported:objcpp）；深度 UI 验证未做 |
| 构建/发布脚本 | feature 列表与能力字段已声明；**未实际安装/promote/打包发布**（源码配置层面） |

验证（只跑新增与受影响，未重跑全仓）：

- `cargo test -p gitnexus-objc --features tree-sitter-objc` → 45 passed
  （新增 root_boundary 2、discovery_errors 3、calls 3、extraction 1、headers 1）。
- CLI 契约（`--features tree-sitter-cangjie,tree-sitter-objc`）：`objc_contract` 17
  （新增 9：根边界/发现失败/同行投影/static+遮蔽/缺路径头/单源 CLI/MCP partial/
  MCP 单源/MCP 头准入）、`review4_contract` 5、`project_scope_contract` 8、
  `analyze_projection_contract` 8、`review_regressions` 10 → 48 passed。
  （更正：初版把 review4/project_scope 计数写反；2026-10-23 按实际测试日志
  修正为 5/8，合计不变。）
- `objc_feature_disabled`（默认 features）1 passed；`gitnexus-workspace-model` 9；
  `gitnexus-analysis-scheduler` 6；`gitnexus-cangjie --test discovery_errors` 2
  （共享 env 契约无回归）。
- 旧四组反例 probe（probe.py / delta_probe.py，新二进制）：单项目边界 /
  outside.rs skipped / 仓颉不可读 partial / 增量替换与 parse failure 全部保持。
- 新六项反例（verify_review5_fixes.py，新二进制）：R1-R6 全 PASS
  （含 serverInfo objcSupport、MCP delta 头准入 0→0 / 1→0）。
- `cargo fmt --all --check`、`git diff --check` 通过。

剩余限制（诚实边界）：

- 跨文件 static 调用仅当同文件有声明/定义时产边，否则 unresolved
  `static-internal-linkage`——不连接任何内部链接定义。
- 词法遮蔽按函数/方法体区间判定（不做完整作用域链/块级精确区间合并）。
- MCP delta 的头文件准入每轮重算（discover + 全部 `.m` import 解析），
  未做增量缓存；大项目下该路径有额外扫描成本。
- WebUI runner 仅完成语言映射声明，未做端到端 UI 验证。

### 9.8 Review6 收口包（2026-10-23 第三轮）

上游复核：review6（REVIEW.md，冻结二进制 `e5aafc16…`，正确契约 3/3 RED）。
保留既有全部绿线，只修三个残留（对应 REVIEW.md 1-3）：

1. **多绑定遮蔽不回退类消息（S1）**：`scoped_lookup` 改为三态
   （`NoBinding` / `Unique` / `BoundAmbiguous`）。"绑定存在但不确定"与
   "无绑定"分离——遮蔽证据存在即禁止类名回退；不确定时 unresolved
   （reason `ambiguous-receiver-binding` 或动态类型 `unresolved-receiver`），
   不降 confidence 保边。"最近有效声明"按作用域区间覆盖 + 声明点先于使用 +
   最深作用域选择（词法判定，非类型推断）。其它作用域局部绑定不再作为
   文件级确定类型回退依据（`has_scoped_binding` 排除跨作用域证据）。
   反例 `void invoke(Foo *Foo) { { id Foo = 0; [Foo ping]; } }` 无 CALLS、
   保留 unresolved 诊断；单层 id 参数遮蔽/真类消息/显式实例类型回归保持。
2. **头文件增量同步 INCLUDES/ownerSources/ownershipEvidence（S2）**：
   `sync_objc_header_admission` 对**全部**已准入头文件执行——节点缺失才
   提取符号，但归属属性刷新与 INCLUDES 边确保无条件执行（节点已存在不再是
   跳过理由；编辑过的头文件 purge 后重插必须重建边）。(source,target) 去重
   保证重复查询无重复边。MCP graph 模式节点投影透传
   `ownerSources`/`ownershipEvidence`（仅节点携带时输出，不改其它语言形状）。
   仅改注释/多 owner/import 增删/头文件退出后重进：全量与增量相关关系
   精确集合一致，端点存在。
3. **symlink 根边界（S3）**：canonical requested/effective root 是源码边界。
   `walk_dir_tracked` 用 `symlink_metadata` 区分链接；链接目标 canonical 化后
   必须在 canonical root 内才纳入（目录/文件统一策略）；根外目标记
   `ObjcSymlinkExclusion` 诊断（`symlink-target-outside-root`，不降 complete——
   边界决策不是失败）；根内别名按 canonical 去重；链接环由 canonical visited
   集合防护；根本身为符号链接 canonicalize 后正常工作。不是输出路径改写：
   越界目录/文件不会被读取。无法解析的断链记 `symlink-unresolvable` 发现错误。

验证（只跑新增及受影响；未重跑全仓/MCP 353/安装发布/WebUI E2E）：

- `gitnexus-objc`（`--features tree-sitter-objc`）49 passed（新增 calls 1：
  嵌套遮蔽；root_boundary 3：根外目录链接/根外文件链接、根内别名去重+
  符号链接根、链接环）。
- CLI 契约（`--features tree-sitter-cangjie,tree-sitter-objc`）：`objc_contract`
  21（新增 4：嵌套遮蔽 CLI、头文件仅改注释 INCLUDES/ownerSources 保持、
  多 owner 增删与重进同步、symlink 越界不入图不命中）、`review4_contract` 5、
  `project_scope_contract` 8、`analyze_projection_contract` 8、
  `review_regressions` 10。
- `objc_feature_disabled`（默认 features）1；`gitnexus-cangjie --test
  discovery_errors` 2（共享 env 契约无回归）。
- review6 契约检查（新二进制复制到独立目录重跑 review6_probe /
  minimal_header_probe / review6_contract_checks）：3/3 由 FAIL 转 OK。
- Review5 验证脚本 10/10 PASS；旧四组反例 probe（probe.py / delta_probe.py）
  exit 0 保持。
- `cargo fmt --all --check`、`git diff --check` 通过。

剩余限制（诚实边界）：

- "最近有效声明"是词法近似：同深度同位置多类型（病态重定义）保守
  unresolved；未实现完整块级作用域链/类型推断（stop-line 保持）。
- MCP delta 头文件准入仍每轮重算（discover + 全部 `.m` import 解析），
  未做缓存；大项目下有额外扫描成本。
- symlink 策略默认拒绝根外目标，无显式授权扩围的参数（未新增跨项目链接功能）。

### 9.9 Review7 收口包（2026-10-23 第四轮）

上游复核：review7（REVIEW.md；报告二进制 `f8945658…` 与复核独立冻结
`bb47644c…` 均复现，正确契约 3/3 RED）。保留 Review6 三点绿线，只修两类遗漏：

1. **增量源码准入统一（A）**：新增 `objc_delta_path_within_root`——ObjC 增量
   两条缓存路径（内存 stale 覆盖与持久缓存）共用同一
   `extract_objc_delta_files`，在**读取源码之前**检查 `root.join(rel)` canonical
   化后是否在 canonical root 之内；`.m`/相关 `.h` 统一策略，`.mm` unsupported
   保持。新增外链、原文件替换成外链：只记排除诊断（notice），不读内容、不产
   符号/边；替换场景旧符号随 purge/removed 退出。根内别名 canonical 身份与
   全量一致去重；重复查询幂等（无状态写入）。`scan_file_mtimes` 的 walk 同步
   遵守链接边界：指向根外的 symlink 条目（目录/文件）不进入变更扫描（根内
   别名行为不变）；这是通用根边界保证，只影响根外 symlink 条目，不改其它
   语言的语义。不是最终输出过滤——越界源码不被读取。
2. **显式绑定收集补齐（B）**：`walk_type_hints` 的 `declaration` 遍历全部
   declarator（`id other = 0, Foo = 0;` 两条 init_declarator 都收集，声明点
   取各自 declarator 起始）；新增 for-in 处理——无 `condition` 字段的
   `for_statement` 记录循环变量（`for (id Foo in xs)` / `for (Foo *f in xs)`）
   及其循环体作用域区间。绑定语法支持面已在源码与执行卡列清（C 参数 /
   ObjC 方法参数 / 局部声明含多 declarator / for-in 循环变量为带作用域绑定；
   property / ivar / 文件级声明为文件级回退证据）。两个 id Foo 反例无 CALLS、
   保留 unresolved reason；真类消息、明确实例类型、参数/嵌套遮蔽与 C 函数
   调用绿线保持；未降 confidence、未关闭消息解析。

验证（只跑新增及受影响）：

- `gitnexus-objc`（`--features tree-sitter-objc`）50 passed（新增 calls 1：
  multi-declarator + for-in 反例）。
- CLI 契约（`--features tree-sitter-cangjie,tree-sitter-objc`）：`objc_contract`
  24（新增 3：外链新增不带入且幂等并对照全量、原文件替换成外链旧符号退出且
  不带入、两个绑定反例）、`review4_contract` 5、`project_scope_contract` 8、
  `analyze_projection_contract` 8、`review_regressions` 10。
- `objc_feature_disabled` 1；`gitnexus-cangjie --test discovery_errors` 2。
- 新二进制（`cc614f54…`）复制到独立目录重跑：`neighbor_probe.py` +
  `review7_contract_checks.py` 3/3 OK；`review6_probe.py` +
  `minimal_header_probe.py` + `review6_contract_checks.py` 3/3 OK（同目录
  连续两轮，验证幂等）；Review5 验证脚本 10/10；旧四组 probe exit 0。
- `cargo fmt --all --check`、`git diff --check` 通过。

剩余限制（诚实边界）：

- mtime 边界检查按 canonical root 判定，依赖 `symlink_metadata`+`canonicalize`；
  竞态替换（扫描与读取之间链接被换）下读取前仍有第二道 admission 检查兜底。
- for-in 之外的循环/条件作用域形态（如 C23 for 声明）沿用既有保守路径；
  未建模作用域的绑定不会进入 scoped 集合，receiver 三态查找保守处理。
- 其它语言的增量/mtime 行为未在本次验证范围（根外 symlink 边界是通用保证，
  其余语义不变）。

### 9.10 Review8 修复收口（2026-10-23）

用户授权直接修复。上游复核为
`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review8-20261023-vbg3oyiz/REVIEW.md`；
冻结二进制 `cc614f54…`，三个正确契约 RED。原始证据未覆盖。
本轮证据根：
`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review8-fix-20261023-r1b3t92_/`。

实际修复：

1. `declaration` 使用多值 `declarator` 字段，保留裸 identifier、指针及
   initialized 声明。单/多声明、有/无 initializer 的矩阵验证了遮蔽；
   `id Foo;` 不再连到类方法，明确实例类型与真类消息仍有正确 CALLS。
2. for-in 使用实际循环体范围，覆盖块体、单语句及 if 单语句，不向循环外泄漏。
   核对 pinned grammar.json 后确认：普通 for 有 `body` 字段，for-in 分支
   则是右括号后的 `_non_case_statement`，未命名字段。实现按该结构读取，
   不再以 compound_statement 或 node-types 的字段合集代替实际语法。
3. ObjC 读源准入返回 canonical 相对身份；提取、header admission、稳定 ID
   和文件快照使用该身份。由快照生成的修改/删除清单自然使用相同 purge 键；
   文件/目录别名去重，目录 canonical visited 防环。内存与持久缓存的别名
   新增、删除、重进、重指向及目标编辑均与当前全量 `(id,file,name)` 集合一致，
   重复查询幂等。头文件和源文件别名均有精确 ID 集合断言。
4. ObjC 持久缓存新增 `objc_semantics_version=1`，旧版缺失/不匹配时重建，
   避免源码未变却沿用修复前图。新缓存可正常复用；其它语言不写此字段，
   继续使用原词法路径快照。Rust/Cangjie/TypeScript 路径键兼容有断言。

RED → GREEN 与最终验证：

- `binding-red.log`：两个新增矩阵测试均在 class/variable 断言 RED；
  `alias-red.log`：内存、持久两条路径均出现额外 Alias.m 身份而 RED；
  `cache-version-red.log`：旧缓存错误复用而 RED。各自 GREEN 日志保留。
- 最终冻结二进制见 §9.6，`final-identity.json` 记录 SHA-256、mtime、features
  及修改源码/fixture 的 SHA。`final/` 保存原脚本的独立副本与原始 JSON。
- `adjacent_probe.py` → Review8 契约 **3/3 OK**；`neighbor_probe.py` →
  Review7 契约 **3/3 OK**；Review6 probe + minimal header probe → **3/3 OK**。
  三组均在同一最终冻结二进制上执行，无重试救绿。
- ObjC crate feature on **52 passed**（calls 17，其中 Review8 新增 2 个矩阵），
  feature off **3 passed**；各有 1 个既有 ignored doctest。
- CLI feature on：lib **72**、objc_contract **27**、analyze_projection **8**、
  project_scope **8**、review4 **5**、review_regressions **10**，全部通过。
- MCP 定向 **20**：cache 17、跨进程持久缓存 1、Rust modified delta 1、
  TypeScript/Rust grammar 隔离 1。CLI objc_feature_disabled **1** 通过。
- 默认 features `cargo check`、`cargo fmt --all --check`、`git diff --check`
  均通过；未重跑全仓或依赖外部 GitNexus-RC npm 的 smoke。

范围与剩余限制：

- 原生静态 impact 为 medium（带 stale-baseline 标记，仅作调用关系定位）。
  `mcp_server.rs` 当前 35,367 行；仅修改现有 helper/缓存路径及内部测试，
  未新增顶层 handler、未拆分、未引入新 CALLS strategy。
- 本轮修复显式声明事实与已有 for-in 范围，不实现完整 C/ObjC 作用域系统、
  receiver 类型推断、宏展开、ObjC++ 或 Xcode target 解释。
- 增量仍只刷新变更文件，混合快照保持 partial；不宣称跨文件关系已全量重算。
- canonical 准入和文件读取不是原子操作；扫描/检查/读取之间的并发文件系统
  替换竞态仍未解决。目录/链接失败语义沿用既有报告，不宣称安全沙箱。
- 未 stage/commit/push，未安装或替换日常 MCP，未改 live repo、GitNexus-RC
  或用户记忆；保留此前未提交的并行改动。
