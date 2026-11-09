# 项目边界与查询输出正确性修复包 — Execution Card

日期：2026-10-23
状态：已冻结，可实施
上游：`2026-10-23-project-boundary-query-correctness-preflight.md`

## 1. Write set

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/cli/src/graph_projection.rs` | 新增 | 图→符号/模块投影、kind 归一化、DEFINES 文件归属、确定性排序、capability/completeness/match envelope helpers |
| `crates/cli/src/lib.rs` | 修改 | module 声明；profile 投影改用共享 helper；输出契约字段；`--scope`；CLI `symbols` 子命令 |
| `crates/cli/src/mcp_server.rs` | 修改（≤3 处） | GraphView 摄入复用共享归一化；symbol search 复用共享查询/范围契约；root 分类复用 workspace-model；不新增 handler |
| `crates/cangjie/src/extractors/symbol.rs` | 修改 | `CangjieSymbol` 可见性字段；modifiers 解析；默认/成员有效可见性；测试构造点补字段 |
| `crates/cangjie/src/graph.rs` | 修改 | symbol properties 输出 name/sourcePath/visibility/declaredVisibility/visibilitySource/ownerName |
| `crates/cangjie/src/extractors/references.rs` | 修改 | 通配 import 只绑定包内 effective-public 声明；包边界校验 |
| `crates/workspace-model/src/lib.rs` | 修改 | 统一 walker（ignore crate）、include/exclude、ScanCompleteness、root scope 分类 |
| `crates/workspace-model/Cargo.toml` | 修改 | 增加 `ignore = "0.4"` |
| `crates/cangjie/tests/visibility.rs` | 新增 | 显式/默认/成员/unknown/通配 import 公开性回归 |
| `crates/cli/tests/analyze_projection_contract.rs` | 新增 | portable-smoke 22 符号、public-only、modules、分页对账、unknown 字段、真实空集、分页空页；Rust 兼容 |
| `crates/cli/tests/project_scope_contract.rs` | 新增 | 单项目+嵌套 manifest、真 workspace、同名符号、历史副本、requested/effective |
| `crates/workspace-model/tests/scan_completeness.rs` | 新增 | .gitignore 嵌套/否定、非 Git、include/exclude、截断原因、partial 计数 |
| `crates/cli/tests/cangjie_inspect.rs` | 修改（如需） | 既有仓颉契约字段补 visibility 断言 |
| `docs/plans/2026-10-23-*` | 修改 | 实施记录与最终证据 |

自动生成但必须检查：`Cargo.lock`（仅 ignore/globset 及其依赖）。

## 2. Forbidden set

- `crates/project-model/src/calls*.rs`、`stdlib_tables.rs`：CALLS 解析不改。
- `crates/analysis-engine`、`analysis-scheduler`、`understanding-gateway`：不改。
- 不新增 MCP 顶层 handler；不拆分 `mcp_server.rs`。
- 不改 `fixtures/cangjie/portable-smoke` 源码（它是 RED 证据）。
- 不改 live repo、GitNexus-RC、用户记忆。
- 不做字面量索引、kind 注册关系、跨语言边。
- 不调整评分阈值来“修掉”公开 API 查询缺口。
- 不把 inspect/analyze 文件数强行改成一致。

## 3. Slice 顺序与 stop-line

### Slice A — RED + 投影（先做）

1. 新增测试：portable-smoke full=22、symbols=0、modules=0（RED）。
2. 实现 graph_projection；symbols/modules 走共享投影。
3. 断言：
   - symbols 全量集合大小 = full graph symbol node 数 = 22；
   - 每条有非空 name/kind/file/line；无重复 id；
   - 分页并集 id 集合 = 全量 id 集合；
   - modules 覆盖所有有符号文件，symbolCount 求和 = 22；
   - Rust fixture 同样对账且字段不回退。
4. Stop：若 full graph 本身 <22，先停下查提取，不允许改 fixture 或放宽
   断言。

### Slice B — root scope

1. 测试先行：根 `Cargo.toml`（非 workspace）+ 子 `Cargo.toml` →
   single_project；workspace 根 → needs_project_selection/workspace；
   单子项目根 → effectiveRoot=子项目且 requestedRoot 保留。
2. 实现 `classify_root_scope` 并接入 CLI auto-entry 与 MCP diagnose。
3. Stop：任何静默选择（多个同分候选）都判失败。

### Slice C — 仓颉可见性

1. 测试先行：显式 public/private/protected/internal、无修饰符默认、
   internal 类型中的 public 成员、unknown、通配 import 越界。
2. AST modifiers 解析 + graph 传播 + 消费者过滤。
3. Stop：unknown 不得被 public-only 选中或排除为 private；通配 import
   不得跨包绑定。

### Slice D — workspace 扫描

1. 测试先行：嵌套 .gitignore、否定规则、非 Git 目录、include/exclude、
   深度/条目截断、read 失败。
2. 统一 walker；保留 SKIP_DIRS；返回 completeness。
3. Stop：触顶时 `complete` 必须为 false；过滤必须在遍历期生效（用
   目录内不可读/巨量子目录验证不会先遍历后隐藏）。

### Slice E — 结果契约

1. 测试先行：unsupported、failed、zero match、empty page 四态可区分。
2. envelope 加 capability/completeness/match/conclusionScope。
3. Stop：实现错误不得标 unsupported；零匹配结论不得泛化。

### Slice F — CLI symbols

1. 测试先行：排序确定性、分页、kind/visibility/file 过滤、真实空集。
2. 复用 MCP 查询与范围契约，新增子命令。
3. Stop：不得复制一份独立查询逻辑；输出与 MCP 查询字段/排序一致。

## 4. 验证门（按顺序）

1. `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie`
2. `cargo test -p gitnexus-workspace-model`
3. 受影响 CLI 测试：
   `cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie --test analyze_projection_contract --test project_scope_contract --test cangjie_inspect --test productization_commands --test mcp_server`
   （按改动面逐步缩小；绿线复用，不反复跑全仓。）
4. `cargo fmt --check` + `git diff --check`
5. 手动 smoke：
   - portable-smoke full/symbols/public-only/modules 对账；
   - Rust fixture symbols/modules 对账；
   - root 单项目/嵌套/workspace 三例；
   - `codelattice symbols` 排序/分页/过滤。
6. 记录：`git rev-parse HEAD`、测试二进制路径 + `shasum` + mtime、
   构建 features。

## 5. 回滚

每个 Slice 独立可回滚；共享 helper 不改变既有输出字段的语义。若仓颉
可见性导致非仓颉语言回归，立即回退 Slice C 的消费者改动，保留 AST 字段
与测试证据，重新评估。

---

## 6. 2026-10-23 审查反例追加 Slice（G–L）

来源：`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review-20261023-c2rrgsjg`
原始 JSON 与 fixture。原则：保留已修好的投影/扫描/查询行为，只修下列语义缺口；
不重做整包，不扩展语义关系索引。

### Slice G — 执行完整性

1. RED：invalid-UTF-8 文件不得出现在 `analyzedFiles`；`completeness.complete=false`；
   `match.status` 的零结果不得表述为完整范围否定；MCP `analysisComplete=false`。
2. 仓颉分析输出 `analysis` 报告：discovered / analyzed / failed(stage,reason)。
3. CLI symbols/modules 与 MCP symbol search 从报告派生 completeness，不硬编码 true。
4. Stop：发现文件与成功分析文件必须分开；部分分析不得给完整范围结论。

### Slice H — 仓颉 visibility

1. RED：普通类型成员默认 `internal`；interface 成员 public；extend 成员归属被扩展类型；
   owner 无法确定时 `unknown`，不得成为 public 顶层函数。
2. `parse_declared_visibility` 成员默认改 internal；extendDefinition 提取 owner；
   有效可见性按 owner 求交，owner 未知则 unknown。
3. 修正原测试中断言 private 的错误预期。
4. Stop：unknown 不得折叠成 public/private。

### Slice I — import 可访问性

1. RED：同模块合法 protected 显式导入保留 Uses 边；`pkg.*` 不绑定子包成员；
   internal 仅在声明包及子包可导入；private/unknown 不产边。
2. 按 importer 包 / target 包 / 同模块（同一 cjpm 工程）判断可导入性；
   通配 import 只匹配目标包直属文件。
3. Stop：上下文不足时不产边，不猜。

### Slice J — workspace 候选

1. RED：Cargo `[workspace] members/exclude` + 根 `[package]` 时，候选 = 根 package +
   members，排除 exclude；excluded 项目不得被 router 选中。
2. 解析 manifest members/exclude 与根 package 身份；不执行 cargo metadata。
3. Stop：不得退回“扫到 manifest 就是候选”。

### Slice K — 查询契约一致性

1. RED：CLI/MCP 对 `foo()`、`foo`、限定名、symbol id、Rust trait 返回同一集合与
   同一归一化 kind；同输入范围一致。
2. CLI/MCP 共用 `symbol_matches_query` 与 `normalize_symbol_kind`。
3. Stop：不得复制第二套 matcher。

### Slice L — closure 修正

1. 明确 inventory/inspect 尊重 .gitignore，语言分析可能仍读取 ignored 文件；
   差集通过 `fileScope` 展示，不为数字一致隐藏。
2. 更新闭环记录、二进制身份与剩余限制。

---

## 7. 2026-10-23 review2 追加 Slice（M–P）

来源：`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review2-20261023-j_el6ev1`。
原则：保留既有投影/扫描/查询修复，只补下列四个验收缺口；不扩展语义关系索引。

### Slice M — 执行完整性三态与恢复树

1. RED：Rust 非 UTF-8 文件必须出现在 failedFiles（stage=read），不得计入
   analyzedFiles；Cangjie 语法错误文件即使 parser 返回 Tree 也必须按 parse
   失败记账，且不得把恢复树中的 `Lost` 当成真实符号。
2. `merged_completeness` 与 MCP search 增加 `analysisStatus`
   （complete/partial/unknown）；无 analyzer report 时 `complete=false`、
   `analysisComplete=null`，不得 `unwrap_or(true)`。部分/未知结论不得使用
   完整范围措辞。
3. Rust CLI 从 `sourceOwnership` 生成 `analysis` 报告（read 失败 +
   tree-sitter-parse-error 诊断）；Cangjie 两处分析路径使用
   `tree_has_material_error_nodes`：MISSING 或含非空白文本的 ERROR 才算
   实质错误，纯空白 ERROR（合法 fixture 也会出现）不判失败。
4. Stop：扫描完整不能推出分析完整；恢复树符号不得进入 analyzed 文件；
   不得把未知状态伪装成 complete。

### Slice N — 可见性声明事实与有效推导分离

1. RED：跨文件 `public extend Box` 的 public 方法在第二轮 owner 求交后
   不得变成 declared=internal；同文件/跨文件 extend、非公开 owner 与重复
   计算必须稳定。
2. `CangjieSymbol` 增加 `declared_visibility_source`；有效可见性计算只在
   非显式声明时补默认值，显式 public/private/protected 永不被覆盖；
   `visibility_source` 只表达有效结论来源。图节点补充
   `declaredVisibilitySource`。
3. Stop：重复调用 `apply_project_effective_visibility` 必须幂等；非公开
   owner 仍收窄 effective，但 declared 保持声明事实。

### Slice O — import 模块边界

1. RED：同模块 protected 显式/通配导入可解析；跨模块 protected 不可解析；
   跨模块 public 显式/通配可解析。
2. 删除调用点的 `same_module=true` 常量；按源文件所属 cjpm 模块根
   （`CangjiePackageInfo.module_dir` 最长匹配）判定，上下文缺失时不产边。
3. Stop：不得用包名前缀代替模块身份；不得为 protected 猜测跨模块绑定。

### Slice P — 根 package 查询源码边界

1. RED：根 package 与 excluded 项目含同名 `rootEntry` 时，选中根 package
   的查询只能返回根源码；根 package 与 workspace 同目录时同样成立。
2. 路由结果携带 `selectedProjectIdentity` 与 `sourceBoundary`
   （excludedSourcePrefixes）；边界随 routed 参数进入 search，在 `limit`
   截断前过滤 projected symbols 与 suggestions，并在
   `resultContract.scopeSelection` 显式声明结果范围。
3. Stop：不得只过滤路由证据；不得让 repository-scope 结果冒充选中项目
   查询结果；显式 repository 分析仍可保留，但必须标明范围。

---

## 7. 实施记录（Slice G–L，2026-10-23）

### 7.1 完整性（G）

- 仓颉 `inspect_cangjie_project` 统一 read/parse/extract 单次遍历，产出
  `analysis { complete, discoveredFiles, analyzedFiles, failedFiles[{file,stage,reason}], reasons }`；
  读取/解析/抽取失败只进入 `failedFiles`，不再伪装为 analyzed。
- CLI `run_cangjie_analysis_with_trace` 与 MCP resultContract 从同一报告派生
  completeness；无报告时默认 `complete=false`（reason: report not produced），
  不硬编码 true。
- `symbols`/`modules`/`symbol search` 的空结果在 partial 分析下返回
  `no_matches_incomplete_analysis`，`conclusionScope` 明确“未建立全项目否定”。

### 7.2 可见性（H）

- 普通类型成员缺省 `internal`；interface 成员隐式 `public`；显式修饰符保留。
- `extendDefinition` 提取被扩展类型作为 owner；effective visibility = 声明可见性
  与 owner 可见性的较窄者；owner 无法确定时 declared/effective/source 均为
  `unknown`，不进入 public 顶层集合。
- 修正原测试中“成员缺省 private”的错误预期，新增 extend/interface/unknown 用例。

### 7.3 import 可访问性（I）

- `import_visibility_allows`：public 全局；protected 同 cjpm module；internal 仅
  声明包及其子包；private/unknown 或上下文不足 → 不产边。
- 显式 import 以解析目录 + 声明包前缀绑定（支持 `pkg.module.Symbol`），
  嵌套子包不能冒充目标模块；通配 import 只绑定精确目标包的直属 top-level 符号。
- protected 同工程显式 import 恢复 Uses 边；`pkg.*` 不递归子包。

### 7.4 workspace 候选与路由（J）

- `workspace_selection` 解析 Cargo/cjpm `[workspace] members/exclude`、uv
  `[tool.uv.workspace].members`、package.json workspaces，并识别根 package；
  候选 = 根 package（若存在）+ 命中 members − exclude；不执行 `cargo metadata`。
- MCP 路由候选共用该集合；根 package 与 workspace 共用目录时，路由证据排除
  嵌套项目路径，避免 excluded 项目经根 package 命中。
- 修复 root package 被选中后再次进入同一 workspace 根的无限递归：选中根等于
  请求根时跳过二次自动路由。

### 7.5 查询契约（K）

- CLI symbols 与 MCP symbol search 共用 `extract_symbols_from_result` +
  `symbol_matches_query` + `normalize_symbol_kind`。
- 覆盖 `foo()`/`foo`、owner/module 限定名、精确 symbol id、Rust trait →
  interface；包名不再参与限定名拼接，避免短查询因包名子串误命中。
- MCP search 合并 GraphView 中仅存在于增量 overlay 的符号，保持 delta 验收。

### 7.6 门禁与证据

- `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie` → 全绿（含
  graph_contract 24、visibility 6）。
- `cargo test -p gitnexus-workspace-model` → 9 + 2 pass。
- `cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie --lib` → 67 pass。
- `review_regressions` 4 pass；`analyze_projection_contract` 8、
  `project_scope_contract` 8、`workspace_inspect` 8、`cangjie_inspect` 8 pass。
- `mcp_server` 全量见 closure §4；最终二进制身份与剩余限制同步记录在 closure。

---

## 8. Review3 补充（2026-10-23，Slice Q–S）

### Slice Q — 项目边界贯穿所有 symbol mode

1. RED：`codelattice_symbol` 的 context/callees 在根 package 被选中后仍返回
   excluded 项目的同名候选、片段与推荐；graph 只做局部过滤；call_chains
   直接读原始分析图；async resumeCall 丢边界参数。
2. 实现：
   - 新增 `ProjectSourceBoundary`（excluded source prefixes）与
     `get_scoped_analysis`：所有分析型 mode 从同一 scoped `GraphView` /
     scoped analyze result 读取。
   - `GraphView::scoped_to` 过滤节点、重建/裁剪 symbol 索引、丢弃任一端点
     已移除的边并过滤 diagnostics；`scope_analysis_result` 对原始图做同样
     裁剪，保证不产生 dangling edge。
   - search/context/callers/callees/graph 输出均带 `scopeSelection`
     （含空结果返回路径）；context 的 `disambiguation.recommendedNextCalls`
     携带同一 `sourceBoundaryExcludedPrefixes`。
   - call_chains 在构造 candidates/chains 前过滤 nodes/edges；large-project
     deferred 分支过滤 sample files；`build_resume_call` 白名单透传边界。
   - 路由证据对 member 候选同样按自身路径剥离嵌套 project 前缀，不只对
     workspace 同目录的根 package 生效。
3. Stop：不得各 handler 各写一套边界；不得输出端点缺失的边；不得新增
   顶层 MCP handler；不改变 repository-scope 显式分析语义。

### Slice R — suggestions 先限界再评分

1. RED：`root-suggestions-only.json` 中 excluded 同名符号参与距离评分并
   挤占 `take(limit)`；旧实现还在输出后读取
   `properties.sourcePath` 过滤，而建议对象实际字段是顶层 `file`。
2. 实现：`fuzzy_symbol_suggestions` 接收 `ProjectSourceBoundary`，在
   distance 计算、排序与截断之前过滤节点；删除错误的
   `properties.sourcePath` 后置过滤。
3. Stop：边界过滤不得发生在排序/截断之后；建议对象继续使用顶层 `file`。

### Slice S — owner 定义身份与歧义

1. RED：两个不同包的同名 public class 被按 `(kind, visibility)` 去重成一个
   owner，`Box.candidate` 得到 effective=public。
2. 实现：owner 索引保留每个定义的文件/kinds/visibility 计数；同名定义数
   不为 1 时视为歧义，owner 缺失，成员 effective/visibilitySource=unknown，
   显式 declared visibility 与 declared source 保持不变；public-only 不收录。
3. Stop：不为消除歧义选择任意 owner；不引入类型推断或 trait solving。

### 8.4 本轮验证

- RED→GREEN：
  - `cangjie --test visibility ambiguous_same_name_owners_are_not_deduplicated_by_kind_and_visibility`
  - `cli --test review_regressions ambiguous_cross_package_owner_keeps_declared_but_unknown_effective_visibility`
  - `cli --test mcp_server mcp_symbol_all_modes_respect_selected_project_boundary`
  - 新增单元测试 `project_boundary_scopes_candidates_edges_and_diagnostics`、
    `resume_call_preserves_project_source_boundary`
- 回归：cangjie 全量 115 unit + 各 integration 全绿；CLI
  `review_regressions` 10、`analyze_projection_contract` 8、
  `project_scope_contract` 8、`workspace_inspect` 8、`cangjie_inspect` 18
  全绿；`mcp_server` 353/354，唯一失败 `mcp_smoke_rust_only` 是外部
  GitNexus-RC-Tool 缺 `commander`，手工执行同一 smoke 可复现且与本轮代码无关。
- 门禁：`cargo fmt --all --check`、`git diff --check`、默认
  `cargo check -p gitnexus-rust-core-cli` 均通过。

---

## 9. Review4 追加 Slice（T–W，2026-10-23）

来源：`/var/folders/ky/dv5j49rn7mlfjt54k3bqp83c0000gn/T/codelattice-review4-frozen-20261023-yg90_t7m/`。
原则：保留 Slice G–S 已绿行为（routed 边界、owner 歧义、可见性链、扫描 ignore），
只补四类缺口。每项先落 RED 断言（精确集合），再最小修复。

### 9.1 Write set（增量）

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/workspace-model/src/lib.rs` | 修改 | `ProjectIdentity` / `project_source_boundary` / `SourceBoundary`；供 CLI/MCP 共用 |
| `crates/workspace-model/tests/workspace_candidates.rs` | 修改 | 单项目嵌套独立 package 的 identity/boundary 精确断言 |
| `crates/project-model/src/output.rs` | 修改 | `extractionInputs { included, skipped }`；阶段化报告输入 |
| `crates/project-model/src/model.rs` | 修改 | `ExtractionInputsReport` / `SkippedInput{file,stage,reason}` 类型（只新增字段/类型） |
| `crates/project-model/tests/`（现有或新增） | 修改/新增 | 无 package ownership 文件必须进 `skipped`，不得进 `included` |
| `crates/cangjie/src/project.rs` | 修改 | 发现器返回 `CjDiscovery { files, errors }`；不吞 read_dir/DirEntry 错误 |
| `crates/cangjie/src/graph.rs` | 修改 | 分析报告并入 discovery 结果（`failedFiles[stage=discovery]`、`reasons`） |
| `crates/cangjie/tests/parse_recovery.rs` 或新增 | 修改/新增 | 确定性 I/O 故障注入（测试专用 env hook）+ 真实权限反例 |
| `crates/cli/src/lib.rs` | 修改 | Rust/Cangjie 分析报告阶段化；symbols/modules 单项目边界；`analyze_scope_contract` 如实声明 |
| `crates/cli/src/graph_projection.rs` | 修改 | 共享 `analysis_completeness(report)`、`project_scope_selection(boundary)` helper |
| `crates/cli/src/mcp_server.rs` | 修改（冻结内小改） | routed=false 边界派生；共享 completeness；增量 overlay 替换/删除/失败记账；不新增 handler |
| `crates/cli/tests/project_scope_contract.rs` | 修改 | 单项目符号边界、MCP 各 mode、建议、resume 精确断言 |
| `crates/cli/tests/analyze_projection_contract.rs` | 修改 | Rust stages / skippedFiles / incomplete no-match |
| `crates/cli/tests/review_regressions.rs` | 修改 | 增量替换/删除/失败/幂等精确断言（MCP session） |
| `crates/cli/tests/mcp_server.rs` | 修改（如需） | 新增 MCP 边界/完整性回归；不改既有断言语义 |

自动生成：`Cargo.lock`（无新依赖时不变）。

### 9.2 Forbidden set（Review4）

- 不重做 Slice P/Q/R/S 已修好的 routed 边界语义；不改其测试期望。
- 不改 `crates/project-model/src/calls*.rs`、`stdlib_tables.rs`、`analysis-engine`、
  `analysis-scheduler`、`understanding-gateway`。
- 不新增 MCP 顶层 handler；不拆分 `mcp_server.rs`。
- 不修改 review4 fixture（`probe.py` 生成物）作为“修复”手段；不弱化断言。
- 不执行被分析项目构建脚本；不做类型推断/宏展开。
- 不 stage/commit/push；不改 live repo / GitNexus-RC / 用户记忆。

### 9.3 Slice 顺序与 stop-line

- **T 边界**：workspace-model 派生 identity/boundary → CLI symbols/modules →
  MCP 所有 mode（含未路由）→ 建议/异步恢复。Stop：仍有边界外候选/边/建议 →
  失败；`scopeSelection=null` 且 `routed=false` → 失败。
- **U 阶段**：project-model `extractionInputs` → CLI 报告阶段化 → 空结果限制。
  Stop：可读未提取文件进 analyzed → 失败；`complete=true` 且 skipped 非空 → 失败。
- **V 发现完整性**：cangjie discovery errors → 报告合并 → CLI/MCP 共享
  completeness。Stop：read_dir 错误被吞 → 失败；CLI/MCP 结论不一致 → 失败。
- **W 增量**：overlay 替换/删除/失败 → 共享快照 → ID 身份。Stop：同文件同位置
  重复声明 → 失败；旧 complete 支撑当前否定 → 失败。

### 9.4 验证门（复用绿线，不反复全仓）

1. `cargo test -p gitnexus-workspace-model`
2. `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie`（定向
   visibility/parse_recovery/discovery）
3. `cargo test -p gitnexus-project-model`（定向 output/extraction inputs）
4. `cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie
   --test analyze_projection_contract --test project_scope_contract
   --test review_regressions`；MCP 定向用例
   （`mcp_server symbol_search`、边界/增量用例）
5. `cargo fmt --all --check` + `git diff --check`
6. 手工冻结二进制复跑 `probe.py`（新 scratch 目录 + 新 cache）与
   `delta_probe.py`，记录 SHA-256。

### 9.5 回滚

每个 Slice 独立可回滚；共享 helper 失败时回退到旧路径但保留 RED 测试与证据，
不得删除测试来“变绿”。

### 9.6 实施记录（T–W，2026-10-23）

- **T 边界**：`workspace-model` 新增 `ProjectIdentity` / `ProjectSourceBoundary` /
  `derive_project_source_boundary`（单项目根/根 package/唯一子项目/workspace 四类，
  身份名取自 manifest，不取目录名）。CLI `analyze --profile symbols|modules`、
  `symbols`、`analyze --profile full`（新增 `scopeContract`）与 MCP
  `codelattice_symbol` 全部 mode 共用同一派生边界；MCP 未路由时注入
  `sourceBoundaryExcludedPrefixes` + `projectScopeSelection` + `projectIdentity`，
  `resultContract.scopeSelection` 不再因 `routed=false` 为 null；
  建议调用/异步 resume 白名单同步携带。
- **U 阶段**：`project-model` 输出 `extractionInputs {included, skipped}` 与
  `extraction_stage_report`；CLI `analysis` 报告拆
  `discovered/read/parsed/extracted/analyzed/failed/skipped`，
  `complete = failed.is_empty() && skipped.is_empty()`；`fileScope` 透出
  skippedFiles 与 stagedFiles。Rust 分析不再以“可读且无诊断”反推成功。
- **V 发现完整性**：仓颉 `discover_source_files` 记录 read_dir/DirEntry 错误，
  `merge_discovery_into_analysis` 并入分析报告（stage=discovery）；
  `run_cangjie_analysis_with_trace` 显式调用 merge，MCP/CLI 同源报告。
- **W 增量**：`DeltaState` + `baseline_analyze_result`；改动/删除前
  `purge_delta_nodes`，失败（read/parse/identity）不保留旧符号；
  `finalize_delta_snapshot` 用当前 GraphView 重建节点/边/诊断，声明
  `snapshotKind=mixed_delta_baseline`、`complete=false`、
  `replacedFiles/removedFiles/historicalFiles`；delta 身份继承同文件
  baseline package/module（新文件用 package node 前缀 + `src/` module 规则），
  不再产生 `symbol:::crate::name`。
