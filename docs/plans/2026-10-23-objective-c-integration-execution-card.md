# Objective-C 接入 — Execution Card

日期：2026-10-23
状态：已冻结，可实施
上游：`2026-10-23-objective-c-integration-preflight.md`
Review5 追加冻结：见本文末「Review5 收口包」（2026-10-23 第二轮）

## 1. Write set

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/objc/Cargo.toml` | 新增 | package `gitnexus-objc`；`tree-sitter = "0.26"`、`tree-sitter-objc = "=3.0.2"`、`tree-sitter-language`；feature `tree-sitter-objc` |
| `crates/objc/src/lib.rs` | 新增 | 公开 API（project/extract/graph/parser availability） |
| `crates/objc/src/project.rs` | 新增 | 项目根识别、`.m`/`.h` 发现、头文件归属与去重、`.mm` 检测 |
| `crates/objc/src/extractors/{mod,symbol,message,include}.rs` | 新增 | 符号/消息/include 提取；selector 重建；ERROR/MISSING 统计 |
| `crates/objc/src/graph.rs` | 新增 | graph 输出（节点/边/diagnostics/analysis 报告） |
| `crates/objc/tests/*.rs` | 新增 | 提取契约、selector、嵌套消息、同名不同 owner、头文件去重、ERROR/MISSING、未解析 receiver、endpoint integrity |
| `fixtures/objc/**` | 新增 | 最小项目与负例 fixture（含宏错误、未解析 receiver、category、protocol、C 函数） |
| `Cargo.toml`（workspace） | 修改 | `members` 增加 `crates/objc` |
| `crates/cli/Cargo.toml` | 修改 | `gitnexus-objc` 依赖 + feature `tree-sitter-objc` |
| `crates/cli/src/lib.rs` | 修改 | 语言 registry/detect、`run_objc_analysis`、`symbols`、auto 检测 |
| `crates/cli/src/mcp_server.rs` | 修改（冻结内小改） | `check_language_feature` + language dispatch 复用现有 handler；不新增 handler |
| `crates/cli/src/graph_projection.rs` | 修改（如需） | objc kind 归一化/分析报告读取 |
| `crates/cli/tests/objc_contract.rs` | 新增 | CLI 验收：selector/头文件/C 函数/ERROR/MISSING/边界/禁用 feature |
| `crates/cli/tests/review_regressions.rs` | 修改（如需） | MCP 增量编辑 `.m` 后替换语义 |
| `crates/workspace-model/src/lib.rs` | 修改 | `.m`/`.mm` 语言识别、supported 集合 |
| `docs/plans/2026-10-23-objective-c-*` | 修改 | 实施记录 |
| `Cargo.lock` | 自动 | 新增 tree-sitter-objc 及其依赖，必须检查只含预期包 |

## 2. Forbidden set

- 不实现 `.mm`、Xcode 工程解释、宏展开、动态分派/类型推断。
- 不产无依据 CALLS / 悬空边；不猜 receiver 类型。
- 不把 objc 符号默认 public；public-only 必须 unsupported。
- 不新增 MCP 顶层 handler；不拆分 `mcp_server.rs`。
- 不改 C/C++ 适配语义（可复用其模式，不复制其可见性规则）。
- 不改 live repo / GitNexus-RC；不 stage/commit/push；不执行被分析项目构建。

## 3. Slice 顺序

### Slice O1 — crate + grammar/ABI
1. 新增 `crates/objc`（空骨架 + project 发现），workspace member。
2. ABI/版本测试：`LANGUAGE.abi_version()` 兼容、parser 可初始化；
   feature 关闭时 `is_objc_parser_available()=false` 且分析返回 unsupported。
3. Stop：版本不能用 `^`；ABI 不兼容时必须 fail-fast 给出明确错误，不静默降级。

### Slice O2 — 符号提取
1. RED 测试先行：fixture 中 `@interface`/`@implementation`/category/protocol/
   method/property/C function 的精确集合（名称+owner+selector+declarationKind）。
2. selector 重建、`+`/`-`、自定义 getter/setter、声明/定义配对。
3. 同名 selector 不同 owner → 两条符号。
4. Stop：不得按名称合并不同 owner；不得丢失 selector 冒号。

### Slice O3 — 头文件与解析健康度
1. `.m` import 的 `.h` 纳入、`ownerSources`、去重；未引用头文件排除；
   `.mm` unsupported。
2. ERROR/MISSING 双计数、parseStatus、宏相关标注、recovered 列表。
3. Stop：不得用“无 ERROR”判定干净；不得因宏忽略错误。

### Slice O4 — 调用与图
1. C 调用解析（同文件优先、唯一匹配、否则 ambiguous/unresolved 无边）。
2. ObjC 消息：receiverKind、self/super/class/typed-variable 解析；未解析保留
   selector/receiver/reason；嵌套消息逐条记录。
3. graph 输出 + endpoint integrity 测试（无悬空边）。
4. Stop：无依据不产边；target 不存在不产边。

### Slice O5 — 集成
1. CLI language registry/detect/`run_objc_analysis`/`symbols`。
2. MCP language dispatch + `check_language_feature` + cache/delta 扩展名。
3. workspace-model 语言识别；单项目边界（Review4 T）对 objc 生效。
4. Stop：不支持路径必须 `unsupported`，不返回“空集=没有”。

### Slice O6 — 验收与收口
1. `cargo test -p gitnexus-objc`、CLI `objc_contract`、受影响既有测试。
2. 手工 smoke：`analyze --language objc --profile symbols/full`、
   `symbols --query`、MCP search。
3. closure 记录：实现/受限/未支持/环境阻塞四类结论 + 二进制身份。

## 4. 验证门

1. `cargo test -p gitnexus-objc --features tree-sitter-objc`
2. `cargo test -p gitnexus-workspace-model`
3. `cargo test -p gitnexus-rust-core-cli --features tree-sitter-objc
   --test objc_contract --test analyze_projection_contract
   --test project_scope_contract --test review_regressions`
4. MCP 定向：`--test mcp_server objc`（若新增用例）
5. `cargo fmt --all --check`、`git diff --check`
6. 记录 `git rev-parse HEAD`、二进制 SHA-256、features、grammar 版本

## 5. 回滚

`crates/objc` 与 CLI 集成分层回滚：先撤 CLI/MCP 暴露（保留 crate 与测试），
再撤 crate。禁用 feature 时必须退化为 `unsupported`，不得 panic 或返回空集。

---

## 6. 实施记录（2026-10-23）

- **O1 grammar/ABI**：`tree-sitter-objc = "=3.0.2"`；grammar ABI=14 ∈
  tree-sitter 0.26.8 [13,15]；`set_language` + 10 个 node kind 断言；
  feature 关闭 → unsupported/feature-disabled（Err，不 panic）。
- **O2 符号**：class/category（含匿名 extension）/protocol/method/property/
  C function；selector 重建与 `selectorParts`；`+`/`-`；声明-定义配对
  `pairedSymbolId`；重复声明 `ambiguous` 不合并；同名 selector 不同 owner 独立。
- **O3 头文件/健康度**：仅引号 import 命中的项目 `.h`（canonical 去重、
  `ownerSources` + `ownershipEvidence`）；`.mm` skipped/unsupported；
  ERROR+MISSING 双计数 + 区间 + `macro-related`；non-clean/failed/skipped →
  `complete=false`；空结果 `no_matches_incomplete_analysis`。
- **O4 调用**：C 分层解析；ObjC 消息 self/super/class/typed variable；
  嵌套消息逐条记录；无依据不产边；`unresolvedCalls` 保留 selector/receiver/
  reason + 每 drop 一条 diagnostic；endpoint integrity 测试。
- **O5 集成**：CLI `--language objc`/auto/analyze/symbols/profile/capability；
  MCP feature 检查/engine_bridge/schema enum；workspace-model 语言映射；
  mtime 跟踪 + `.m`/`.h` ObjC delta（相同稳定 ID）；`--format bridge` 拒绝。
- **O6 验证**：objc crate 35+3；CLI `objc_contract` 8；`objc_feature_disabled`
  1；MCP 353；冻结二进制 fixture smoke；`fmt`/`diff-check`/默认 check 通过。
- **API surface**：MCP `codelattice_external_api_surface` 对 objc 明确
  unsupported（`objc-visibility-not-modeled`），`publicDeclarations=null`，
  以 `headerDeclaredEvidence`（仅 `.h` 声明）作为独立证据，不套用 C/C++ 规则。
- 与上一包的接口：查询边界来自 Review4 T 的 `ProjectSourceBoundary`；
  完整性沿用 U/V/W 的 `complete/analysisStatus/snapshotKind` 契约；
  `public-only` 对 objc 返回 unsupported 而不是空集。

---

## 7. Review5 收口包（2026-10-23 第二轮，冻结）

上游复核：`/var/folders/.../codelattice-review5-20261023-d3mqw8v9/REVIEW.md`。
旧四组反例与 48 条绿线保留，不重做；本包只补 Review5 确认的六项边界。

### 7.1 追加 write set

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/objc/src/{lib,project,resolve,graph}.rs` | 修改 | R1 显式根不向上；R2 发现失败记账；R3 ID 唯一化；R4 链接性/词法作用域；R5 basename 不再当命中 |
| `crates/objc/src/extractors/{symbol,mod}.rs` | 修改 | ID 含 `+/-`、category、列位；方法记录 category；TypeHints 带作用域区间 |
| `crates/objc/tests/{calls,extraction,headers,discovery_errors}.rs` | 新增/修改 | 六项反例的 RED |
| `crates/cli/src/lib.rs` | 修改 | R6 symbols 显式语言直连单源根 |
| `crates/cli/src/mcp_server.rs` | 修改（冻结内小改） | R5 objc delta 头文件准入；R6 initialize `objcSupport` 字段；不新增 handler |
| `crates/cli/tests/{objc_contract,review_regressions}.rs` | 修改 | CLI/MCP 契约 |
| `crates/analysis-scheduler/src/lib.rs` | 修改 | `is_source_extension` 增 `m`/`mm` |
| `scripts/{codelattice-mcp,install-mcp,promote-to-local-tool,package-release,codelattice-installed-acceptance,codelattice-build-workbench-cli,release-manifest}.sh`、`scripts/webui-runner.py` | 修改 | feature 列表/能力字段/扩展名映射加 objc；只改源码配置，不实际安装/发布 |
| `docs/plans/2026-10-23-project-boundary-query-correctness-closure-review.md` | 修改 | §9.6 最终二进制身份 + Review5 收口记录 |

### 7.2 追加 forbidden set

- 不通过去重、减预期数量或放宽断言隐藏 ID/投影冲突。
- 不给 basename 兜底造 INCLUDES；不确定 import 只能是候选/诊断。
- 不跨文件连接 static（内部链接）C 函数；不用文件级类型提示冒充当前作用域证据。
- 不弱化真实多项目选根（workspace/多候选仍需显式选择）。
- 不实际安装、promote、打包发布或替换日常 MCP。

### 7.3 验证门（只跑新增与受影响）

1. `cargo test -p gitnexus-objc --features tree-sitter-objc`
2. `cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie,tree-sitter-objc
   --test objc_contract --test review4_contract --test review_regressions
   --test project_scope_contract --test analyze_projection_contract`
3. `cargo fmt --all --check`、`git diff --check`
4. 复跑 objc_probe.py 六个新反例（新构建二进制）确认翻转

### 7.4 Review5 收口实施记录（2026-10-23）

- **R1**：`analyze_objc_project_typed` → `discover_objc_project`（无回溯）；
  `find_objc_project_root` 保留为建议 API。crate 测试 root_boundary 2 条。
- **R2**：`ObjcDiscoveryError` + `walk_dir_tracked` + env 注入
  （`CODELATTICE_TEST_FAIL_READ_DIR`，与 Cangjie 共用契约）；graph 报告合并
  `failedFiles[stage=discovery]`；发现失败导致的空结果不再报 ProjectNotFound。
  crate 测试 discovery_errors 3 条；CLI/MCP partial 契约测试各 1 条。
- **R3**：`compute_id` = kind/file/owner/category/name/decl/`+`-`-`/line/column；
  全图与投影 ID 唯一，配对按 +/- 各自进行。crate 测试 1 条 + CLI 投影精确集合 1 条。
- **R4**：`FunctionCandidate.is_static` + 解析顺序（同文件定义 → 非 static 唯一 →
  同文件声明 → static-internal-linkage unresolved）；`ScopedBinding` 作用域绑定 +
  `scoped_type_at`（receiver 分类先遮蔽后类名）。crate 测试 3 条 + CLI 1 条。
- **R5**：basename 命中下线（`include-basename-only-candidate` / `include-ambiguous`）；
  `project_header_admission` 共享准入 + MCP 增量两处接入 +
  `sync_objc_header_admission`（入图/补 INCLUDES 边/purge）。crate 1 + CLI 1 +
  MCP 会话级头准入同步 1 条。
- **R6**：CLI symbols 单源直连（workspace/多候选规则不变）；serverInfo
  `objcSupport`；scheduler `.m`/`.mm`；六个脚本 + release-manifest + webui-runner。
  CLI 单源 1 + MCP 单源 1 条。
- **验证**：objc crate 45；CLI 契约 48（objc_contract 17）；feature_disabled 1；
  workspace-model 9；scheduler 6；cangjie discovery_errors 2；fmt/diff-check 通过；
  旧四组 probe + 新六项 verify 全 PASS。最终二进制见 closure §9.6。
- **最终身份**：HEAD `72f36399df8580010ee9e6effdf54f8d433868d2` + 未提交改动；
  `target/debug/codelattice` SHA-256
  `e5aafc16eb7cf95d95d189645e3a803d2d62ce23bf1873ae75ec15da53d9817d`。
- 未 stage/commit/push；未安装/promote/发布；未替换日常 MCP。

---

## 8. Review6 收口包（2026-10-23 第三轮，冻结）

上游复核：`codelattice-review6-20261023-kfe8zig5/REVIEW.md`（冻结二进制
`e5aafc16…`，3/3 RED）。既有绿线与 Review5 成果保留，只修三个残留。

### 8.1 Write set

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/objc/src/resolve.rs` | 修改 | S1 三态词法查找（无绑定/唯一/绑定但不唯一），绑定存在即禁止类回退 |
| `crates/objc/src/extractors/symbol.rs` | 修改 | ScopedBinding 记录声明位置（选择最近有效声明） |
| `crates/objc/src/project.rs` | 修改 | S3 symlink 边界策略（根外目标不纳入 + 环防护 + 诊断） |
| `crates/objc/src/graph.rs` | 修改 | symlink 排除诊断进 diagnostics |
| `crates/cli/src/mcp_server.rs` | 修改（冻结内小改） | S2 sync 对全部已准入头文件确保 INCLUDES + ownerSources/ownershipEvidence 刷新 |
| `crates/objc/tests/{calls,root_boundary}.rs`、fixtures | 修改/新增 | S1/S3 反例 RED |
| `crates/cli/tests/objc_contract.rs` | 修改 | S1 CLI、S2 MCP 会话（仅改注释/多 owner/import 增删/重复查询）、S3 symlink |
| `docs/plans/2026-10-23-project-boundary-query-correctness-closure-review.md` | 修改 | §9.7 计数倒置更正 + Review6 收口记录 + 最终身份 |

### 8.2 契约

- **S1**：`ScopedLookup = NoBinding | Unique | BoundAmbiguous`。有遮蔽证据
  （含不确定）绝不回退成类消息；不确定 → unresolved + reason
  （不降 confidence 保边）。选择最近有效声明（作用域区间覆盖 + 声明点在用前，
  取最深作用域）。其它作用域局部绑定不作文件级回退依据。
- **S2**：增量头文件更新必须同步 INCLUDES、ownerSources、ownershipEvidence；
  已存在节点不构成跳过理由。仅改注释/多 owner/import 增删/重复查询时，
  全量与增量相关关系精确集合一致，端点存在，无重复边。
- **S3**：canonical requested/effective root 为源码边界。默认不纳入指向根外的
  symlink 目标（目录与文件），记录诊断；根内别名按 canonical 去重；链接环由
  canonical visited 集合防护；根本身为符号链接 → canonicalize 后正常工作。
  不用输出路径改写掩盖越界读取。

### 8.3 Forbidden

- 不实现完整类型推断 / 块级精确作用域链合并（只做"最近有效声明"词法判定）。
- 不新增跨项目 symlink 授权功能；不跟随根外目标。
- 不重跑全仓；不动 Review4/5 已验收语义。

### 8.4 Review6 实施记录（2026-10-23）

- **S1**：`ScopedLookup` 三态 + `ScopedBinding.decl_start_byte`（最近有效声明：
  区间覆盖 + 声明先于使用 + 最深作用域）；`has_scoped_binding` 排除跨作用域
  文件级回退。crate calls +1、CLI objc_contract +1。
- **S2**：sync 无条件刷新归属属性 + 确保 INCLUDES（(source,target) 去重）；
  MCP graph 模式节点投影透传 ownerSources/ownershipEvidence。
  CLI objc_contract +2（仅改注释 + 多 owner/重进）。
- **S3**：`ObjcSymlinkExclusion` + walk 边界策略（symlink_metadata 区分、
  canonical containment、visited 环防护、断链记发现错误）；graph 诊断透出。
  crate root_boundary +3、CLI +1。
- **验证**：objc crate 49；objc_contract 21；review4 5 / project_scope 8 /
  analyze_projection 8 / review_regressions 10；feature_disabled 1；cangjie
  discovery_errors 2；review6 契约检查 3/3 OK；Review5 验证 10/10；旧四组
  probe exit 0；fmt/diff-check 通过。
- **最终身份**：HEAD `72f36399df8580010ee9e6effdf54f8d433868d2` + 未提交改动；
  `target/debug/codelattice` SHA-256
  `f8945658f6a449472d9bbd1b39954ec427ec2db535e4d8b64ad3a397a03e5e9f`。
- 未 stage/commit/push；未安装/发布；未替换日常 MCP；并行改动保留。

---

## 9. Review7 收口包（2026-10-23 第四轮，冻结）

上游复核：`codelattice-review7-20261023-nzl8aqe5/REVIEW.md`（报告二进制
`f8945658…` 与复核冻结 `bb47644c…` 均 3/3 RED）。保留 Review6 三点，只修两类遗漏。

### 9.1 Write set

| 路径 | 操作 | 说明 |
|------|------|------|
| `crates/objc/src/extractors/symbol.rs` | 修改 | B：declaration 遍历全部 declarator；for-in 循环变量绑定 |
| `crates/cli/src/mcp_server.rs` | 修改（冻结内小改） | A：`objc_delta_path_within_root` 读源前边界检查；mtime 扫描链接边界 |
| `crates/objc/tests/calls.rs`、fixtures | 修改/新增 | B 反例 RED（multi-declarator / for-in） |
| `crates/cli/tests/objc_contract.rs` | 修改 | A/B 的 CLI/MCP 契约（外链新增、替换成外链、幂等、绑定反例） |
| closure 文档 | 修改 | Review7 收口 + 冻结二进制真实路径/SHA |

### 9.2 契约

- **A（增量源码准入）**：ObjC 全量 / 增量（内存+持久两条缓存路径）/ mtime
  扫描复用同一 canonical root 边界。读源码**之前**检查 containment；新增外链、
  原文件替换成外链不带入根外符号，只记排除诊断；根内别名 canonical 身份去重；
  重复查询幂等。不是最终输出过滤。
- **B（显式绑定收集）**：声明列表遍历全部 declarator（`id a = 0, b = 0;`）；
  ObjC for-in（无 condition 字段的 for_statement）记录循环变量及循环体作用域。
  绑定语法支持面：C 参数 / ObjC 方法参数 / 局部声明（含多 declarator）/ for-in
  循环变量（带作用域）；property / ivar / 文件级声明（文件级回退证据）。
  尚不能建模作用域的形态走既有保守路径（resolved 不了的 unresolved），不得把
  漏提取当"没有绑定"而回退类消息。

### 9.3 Forbidden

- 不做类型推断；不关闭 ObjC 消息解析；不降 confidence 保边。
- 不改其它语言的 delta 语义（mtime 边界检查是通用根边界保证，只影响
  指向根外的 symlink 条目）。
- 不新增 MCP 顶层 handler；不 stage/commit/push。

### 9.4 Review7 实施记录（2026-10-23）

- **A**：`objc_delta_path_within_root`（读源前 canonical containment，两条
  增量缓存路径共用）+ `scan_file_mtimes` 根外 symlink 边界。CLI objc_contract
  +2（外链新增/幂等/全量对照、替换成外链）。
- **B**：`declaration` 全 declarator 遍历（各自声明点）+ for-in 循环变量
  （无 condition 字段的 for_statement，作用域=循环体）。crate calls +1、
  CLI +1。
- **验证**：objc crate 50；objc_contract 24；review4 5 / project_scope 8 /
  analyze_projection 8 / review_regressions 10；feature_disabled 1；cangjie
  discovery_errors 2；Review7 契约 3/3 OK；Review6 契约 3/3 OK（幂等复跑）；
  Review5 验证 10/10；旧四组 probe exit 0；fmt/diff-check 通过。
- **最终身份**：HEAD `72f36399df8580010ee9e6effdf54f8d433868d2` + 未提交改动；
  `target/debug/codelattice` SHA-256
  `cc614f54065eeef8a92722057764fffc7c3de9daf4c0224798677018b2f06a2e`。
- 未 stage/commit/push；未安装/发布；未替换日常 MCP；并行改动保留。

## 10. Review8 修复执行卡（2026-10-23，冻结）

### 10.1 Write set

- `crates/objc/src/extractors/symbol.rs`：多值 declarator 字段及真实 body 范围。
- `crates/cli/src/mcp_server.rs`：ObjC canonical 准入身份与快照/增量路径，
  仅小 helper 和现有路径修改；相关内部测试；ObjC 持久缓存语义版本失效。
- `crates/objc/tests/calls.rs`、`fixtures/objc/`：声明及 for-in 正反矩阵。
- `crates/cli/tests/objc_contract.rs`：内存/持久缓存别名生命周期契约。
- 本执行卡、ObjC preflight、总 closure：记录 RED/GREEN、身份及实际限制。

### 10.2 验收与 stop-line

- `id Foo;`、多声明及单语句 for-in 遮蔽类名，保留 unresolved 无 CALLS；
  明确实例声明与真正类消息继续解析，循环变量不泄漏至循环外。
- 根内别名使用物理文件 canonical 身份，新增/删除/重指向/编辑目标后
  全量与增量符号精确集合相等，重复查询幂等；保留根外拒绝和头文件归属。
- 先记录新增测试 RED，再修改实现。仅运行受影响测试、fmt/diff 和默认编译。
- 不扩大语言能力、不做类型推断/宏展开、不新增顶层 MCP handler；
  不 stage/commit/push，不改 live repo/GitNexus-RC/记忆/日常 MCP，保留并行改动。
- 中等静态影响：ObjC 绑定及共享缓存调用点；ObjC 专用身份策略不得改变
  其它语言的路径含义。最终 closure 记录实际触及点与验证边界。

### 10.3 Review8 实施记录

- 声明按多值字段提取；for-in 按 grammar 3.0.2 右括号后的实际 statement
  求范围（普通 for 的 `body` 字段作优先入口），单语句/块体/嵌套 if 均覆盖。
- canonical 准入结果用于 source/header 提取与 ID；ObjC mtime 快照 canonical
  去重并防目录环，修改/删除清单与 purge 同一身份；其它语言保持词法键。
- ObjC 持久缓存语义版本 1，升级前缓存强制重建，新缓存仍可复用。
- RED：bindings 2、内存/持久 alias 2、旧缓存复用 1；精确集合/类型断言未放宽。
- GREEN：ObjC 52（off 3）、CLI lib 72、objc_contract 27、projection 8、
  project_scope 8、review4 5、review_regressions 10、MCP 缓存定向 20、
  CLI feature-disabled 1；默认 check、fmt-check、diff-check 通过。
- 最终二进制 SHA-256：
  `60a54530c10a0904bcb3d62342914059f2fb96333cd7143daabca4f2d4cccc89`；
  Review8 / Review7 / Review6 原始契约均 3/3 OK。详细原始日志、身份与限制见
  closure §9.10；证据目录 `codelattice-review8-fix-20261023-r1b3t92_`。
- 并行改动保留，未提交/推送/安装，未改日常 MCP、live repo 或用户记忆。

## 11. 安装版同步（2026-10-23 晚，用户显式授权）

- `scripts/promote-to-local-tool.sh` doctor/manifest/wrapper 模板补
  `objcSupport`（required 列表、self-test 断言、`--version` 输出、
  manifest.profile 字段）。
- 执行 promote：release 全语言构建（当前树，含 Review5-8 全部修复）→
  安装 `~/Desktop/CodeLattice-Tool`；doctor 全绿（objcSupport=True、
  toolCount=50、self-test passed）。旧 9/18 二进制（`763575ee…`，
  commit `c35352d5`，无 ObjC）自动备份。
- 安装版身份：`bin/gitnexus-rust-core-cli` SHA-256
  `8eadfdf5b85e1348791e0a2b02f7df891d7d30b04d040fbf599611601fad235f`
  （release 构建；同树 debug 验证二进制 `60a54530…`）。
- 安装版反例 smoke（直接调用 `bin/codelattice`）：for-in / multi-declarator
  0 CALLS + unresolved 保留；根外 symlink 排除 + 诊断；同行 +/−ping 投影 4 条。
- 同步时当前树测试：objc crate 52、objc_contract 27 全绿。
- 仓库本身仍无 stage/commit/push。

## 12. 目录排除表收口（2026-10-23 晚，用户转交 cjgui 实测报告后）

上游实测：`docs/plans/2026-10-23-codelattice-gap.md` 6.8/6.9（cangjie 仓）。
报告两个问题，本轮判定：

- **`symbols` 子命令 needs_project_selection**：已被 Review5 R6（显式
  root+language 直连）+ workspace-model `.m` 扩展名识别（≥2 文件 →
  source-only single-project）覆盖；实测报告使用的是今早修复前二进制。
  当前二进制复测 `ok/matches`。无需改动。
- **`artifacts/` 副本污染**：真实存在——`EXCLUDE_DIRS` 无 `artifacts` /
  `evidence`（`.cjgui` 已由点前缀规则排除）；mtime 扫描的
  `IGNORED_DIR_NAMES` 同样缺失。全量/增量/mtime 三处需一致排除。

### 12.1 Write set / 契约

- `crates/objc/src/project.rs`：`EXCLUDE_DIRS` 增 `artifacts`、`evidence`。
- `crates/cli/src/mcp_server.rs`：`IGNORED_DIR_NAMES` 增 `artifacts`、
  `evidence`（mtime/delta 与全量一致，冻区内小改）。
- crate `root_boundary.rs` 增排除 RED。
- 边界：不做通用 `.gitignore` 解析（根非仓库根时的 ignore 语义需要单独
  包设计）；排除是名字级静态表，与其它适配一致。

### 12.2 验收

- `artifacts/`、`evidence/` 下的 `.m` 副本不进全量图/头文件池；`.cjgui`
  （点前缀）继续排除；正常源码不受影响。

### 12.3 实施记录（2026-10-23 晚）

- 判定：报告问题 2（symbols needs_project_selection）已被 Review5 R6 +
  workspace-model `.m` 识别覆盖，当前二进制复测 `ok/matches`；问题 1
  （artifacts/evidence 污染）真实存在，RED 固化后修复。
- 修复：`EXCLUDE_DIRS` / `IGNORED_DIR_NAMES` 增 `artifacts`、`evidence`
  （`.cjgui` 由点前缀规则本就排除）；全量 discovery、header 池、mtime/delta
  三处一致。
- 验证：crate root_boundary 新增排除测试（RED→GREEN）；objc crate 53、
  CLI 契约 58（objc_contract 27 + review4 5 + project_scope 8 +
  analyze_projection 8 + review_regressions 10）全绿；端到端复测
  artifacts-check 仅剩 `src/Real.m`；fmt/diff-check 通过。
- 安装版重新 promote（用户授权延续）：新 SHA
  `deff17bfa07b44d2fa94c7423c96874123c6429c8268bf3d65c0b451c04bb9f7`，
  doctor 全绿；安装版 smoke：artifacts 副本排除生效、symbols 入口 `ok/matches`。
- 边界：不做通用 `.gitignore` 解析（根非仓库根时的 ignore 语义留待单独包）；
  gap 文档（`cangjie` 仓 `docs/plans/2026-10-23-codelattice-gap.md`）属 live
  repo，本仓不改，对照结论记录于此。

## 13. source-only 候选嵌套折叠（2026-10-23 晚，用户批准）

上游实测：cjgui 复测报告确认 `native/` 形状根（父目录直接 .m + 子目录 .m）
在 `symbols` 上仍 `needs_project_selection`。根因不是歧义保护过严，而是
**双重计数**：`detect_by_extensions_visible` 按目录直接子文件建 source-only
条目，父条目作为分析根时递归覆盖子树，父子并列为候选 = 同一棵树算两次。

### 13.1 修法与边界

- `classify_root_scope` 的 source_only 处理：路径是另一候选**严格子孙**的
  条目不算独立候选（按路径段比较，"." 是所有条目的祖先）。
- 不改 `scan_workspace_inventory`（inventory 报告仍逐目录如实显示）；
  只影响根分类。manifest-backed 分支、兄弟目录歧义保护（needs-project-
  selection）原样保留。
- 不引入"文件数占多数"类阈值启发式（cjgui 报告的设想方案，明确不做）。

### 13.2 验收

- 嵌套形状（父直接 .m + 子目录 .m）→ single-project，effective root =
  requested root，`symbols` 直通；
- 兄弟形状（a/ + b/ 各自 .m，无嵌套）→ 仍 needs-project-selection；
- 既有 manifest/workspace 分支测试不变。

### 13.3 实施记录（2026-10-23 晚）

- 复核修正：cjgui 复测报告的"用错二进制"复盘不成立——`target/release/
  codelattice`（`9f977a1e`）与安装版（`deff17bf`）是**同一次 21:42 构建的两个
  bin target**（`src/bin/codelattice.rs` / `src/bin/gitnexus-rust-core-cli.rs`
  同源薄包装），行为逐字节一致；`target/release/gitnexus-rust-core-cli`
  == 安装版。此前 native/ 的失败在两个二进制上都会复现，是真实缺陷。
- 修复：`classify_root_scope` 对 source-only 候选做嵌套折叠
  （`is_strict_path_ancestor` 按路径段判严格祖先；"." 是所有条目祖先）。
  inventory 扫描层不动（仍逐目录如实报告）。
- 验证：workspace-model 36（新增 3：嵌套折叠、兄弟保护对照、深层嵌套）；
  CLI 受影响 55（project_scope 8 + analyze_projection 8 + objc_contract 27 +
  analyze_workspace + workspace_inspect）；MCP `mcp_project*` 35；fmt/diff-check
  通过。debug 与安装版三形状实测：native 形状 `ok/matches`、兄弟形状
  `needs_project_selection`（a/b 两候选，保护不变）、单层形状回归通过。
- 安装版重新 promote（授权延续）：SHA
  `d8e1c26823e3e60298ba95373446acfa878bba240cf83584d026f377260d8d91`，
  doctor 全绿（objcSupport=True / toolCount=50 / self-test passed）。
- 未做的事（明确）：文件数"绝对多数"阈值启发式（cjgui 报告设想方案，否决）；
  .gitignore 解析与 @When 建模（各自单独包）。
