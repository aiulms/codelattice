# 真实 cangjie/CJGUI 只读验证记录

> 日期：2026-12-16
> 类型：真实源码只读静态分析验证
> 状态：已完成（未修复任何问题，仅记录、复现、分类）
> 隔离原始输出：`/tmp/codelattice-real-validation-20261216/`（`out/`、`out/mcp/`、`logs/`、`probe/`）

---

## 1. 授权范围与未执行事项

**授权范围（仅本轮）：**

- 读取并分析真实 `cangjie` 仓内的 `runtime/cjgui` 源码。
- 使用当前 CodeLattice 工作树构建的开发版 CLI/MCP 对真实源码做本地静态分析。
- 所有 `HOME`、`CODELATTICE_CACHE_DIR`、日志和原始输出均放在新的 `/tmp/codelattice-real-validation-20261216/` 隔离目录。

**明确未执行：**

- 未修改真实业务仓任何文件、mtime、manifest、stage/commit 状态。
- 未运行 `cjc`、`cjpm build/test`、生成器或任何会产生构建产物的编译/测试。
- 未安装/promote CodeLattice，未重启生产 MCP，未操作既有生产进程。
- 未在真实仓创建 `bindings.json`、`codelattice.generated.json` 或 `codelattice.test.json`。
- 未修改 CodeLattice 源码来修复本轮发现的问题。
- 未执行真实仓上的 stale/variant 变异测试（只读禁止修改真实 native 文件或 mtime）。
- 静态分析结果不等同于编译、链接、测试执行或运行时证明；未验证真实应用运行。

**真实仓分析前后状态：**

- 分析前：`/tmp/codelattice-real-validation-20261216/out/git-status-before.txt`（109 行 `git status --short`）。
- 分析后：`/tmp/codelattice-real-validation-20261216/out/git-status-after.txt`（109 行）。
- `diff -q` 结果：**完全一致**（`GIT_STATUS_IDENTICAL`）；HEAD 仍为 `23543a6037d8d364820441dc8ee57686dc29e00f`，branch `main`。
- 未观察到分析过程在真实仓产生任何文件。

---

## 2. 真实项目及二进制身份

### 2.1 真实项目

| 项目 | 值 |
|------|-----|
| 仓库根 | `/Users/jiangxuanyang/Desktop/cangjie` |
| git HEAD | `23543a6037d8d364820441dc8ee57686dc29e00f` |
| branch | `main` |
| 工作树 dirty | 是（分析前已有 109 行 `git status --short`：大量预存 modified / untracked / deleted 文件；本轮未改动） |
| 实际 CJGUI/Cangjie 项目根 | `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui` |
| CJGUI/native 根 | `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui/native` |
| 项目 manifest | `runtime/cjgui/cjpm.toml`（`name = "cjgui"`, `src-dir = "src"`, dependency `cjgui_shared_operation_core = path "./shared_operation_core"`, `[ffi.c] cjgui_internal_renderer = { path = "./native/lib" }`） |
| 实际分析根 | `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`（默认单项目范围只发现 `src/**/*.cj`） |

### 2.2 CodeLattice 开发版身份

| 项目 | 值 |
|------|-----|
| binary 绝对路径 | `/Users/jiangxuanyang/Desktop/codelattice/target/debug/codelattice` |
| SHA-256 | `5669e67f6298b488722d2d61e938cb91b4a4b5acdb7c84f6911e9d25e9176bda` |
| 构建命令 | `cargo build -p gitnexus-rust-core-cli --bin codelattice --features "tree-sitter-cangjie,tree-sitter-arkts,tree-sitter-typescript,tree-sitter-javascript,tree-sitter-c,tree-sitter-cpp,tree-sitter-python,tree-sitter-objc"` |
| CodeLattice HEAD | `1a53e3d012ac1840fb9797a5f743545b3f0ed2ea` |
| CodeLattice branch / dirty | `master`；dirty（本轮开始前 53 行 `git status --short`，包含前序未提交工作；本轮仅新增本验证文档） |
| feature | 默认 `tree-sitter-extraction` + `tree-sitter-cangjie`、`tree-sitter-arkts`、`tree-sitter-typescript`、`tree-sitter-javascript`、`tree-sitter-c`、`tree-sitter-cpp`、`tree-sitter-python`、`tree-sitter-objc` |
| 运行确认 | 未使用已安装生产版；MCP `tools/list` 返回 6 个 facade 工具；Cangjie/FFI native `parserAvailable=true` |
| MCP 环境 | `CODELATTICE_MCP_DAILY=1`，`HOME=/tmp/codelattice-real-validation-20261216/mcp-home`，`CODELATTICE_CACHE_DIR=/tmp/codelattice-real-validation-20261216/mcp-cache`；CLI baseline 使用独立 `/tmp/.../cache` |

> 说明：bin target 身份以路径、SHA、构建命令和实际行为共同确认；本次只使用 `target/debug/codelattice` 这一开发构建。

**隔离原始输出主要路径：**

- CLI baseline：`/tmp/codelattice-real-validation-20261216/out/baseline-analyze.json`（73 MiB）及 `baseline-analyze-summary.txt`
- 项目盘点/注解/FFI 复算：`inventory.txt`、`annotations*.txt`、`native-file-counts.txt`、`ffi-discovery-replica.txt`、`scope-contract.txt`
- Oracle/对照：`rg-bind-all-src.txt`、`oracle-*.txt`
- MCP 原始响应：`/tmp/codelattice-real-validation-20261216/out/mcp/*.json`
- 阶段汇总：`phase1_cold.json`、`phase2_queries.json`、`phase3_domains.json`、`phase5_expanded.json`；phase4 原始响应 `impact-ffi_supported_visible.json` 等及 `logs/phase4-extra.stdout.log`
- 进程 stderr：`/tmp/codelattice-real-validation-20261216/logs/*.stderr.log`

---

## 3. 项目规模、默认范围和预算

### 3.1 真实文件盘点（`runtime/cjgui`，排除 `target/.cache/.cjgui/.gitnexus`）

| 扩展名 | 文件数 | 字节数 |
|--------|-------:|-------:|
| `.cj` | 2,592 | 61,385,559 |
| `.m` | 237 | 4,401,192 |
| `.mm` | 0 | 0 |
| `.h` | 148 | 1,843,827 |
| `.c` | 193 | 5,729,835 |
| `.inc` | 93 | 3,064,230 |
| **合计** | **3,263** | **76,424,643** |

**目录分布（主要）：**

| 目录 | `.cj` 等实际内容 |
|------|------------------|
| `src`（默认生产项目源目录） | 956 `.cj`，19,052,235 bytes |
| `shared_operation_core` | 42 `.cj`，923,620 bytes |
| `examples` | 141 `.cj`，3,724,615 bytes（+1 `.m`） |
| `templates` | 110 `.cj`，2,850,558 bytes |
| `probe` | 56 `.cj`，1,886,331 bytes（+9 `.m`） |
| `platforms` | 1,273 `.cj`，185 `.c`，108 `.h`，8 `.inc`；包含 OHOS snapshot、Linux evidence/frozen inputs 等 |
| `native` | 227 `.m`，40 `.h`，8 `.c`，85 `.inc`，2 `.cj` |
| `demo` | 10 `.cj` |
| `build.cj` / `independent_consumer_tmp_20260913` | 各 1 `.cj` |

**最大文件与长行：**

- 全项目最大：`platforms/linux/evidence/notification-same-source-20261022/candidate2/inputs/packages/framework/src/composable_ui_window.cj`，1,489,468 bytes。
- 默认 `src` 最大：`src/composable_ui_generated.cj`，210,886 bytes（另有 167 个图符号：7 class / 152 method / 8 init）。
- 其他大文件：`platforms/ohos/snapshot/src/composable_ui_window.cj` 571,566 bytes；`examples/rule_set_window_app/src/main.cj` 371,995 bytes；`templates/windows_application/asset_library/src/main.cj` 343,543 bytes；`platforms/linux/native/cjgui_linux_session.c` 338,149 bytes；`platforms/ohos/snapshot/src/composable_ui_generated.cj` 243,738 bytes。
- `.cj` 超长行：>1000 字符 20 行；>4096 字符 0 行（均未触发默认单文件 8 MiB 阈值）。

**prod / tests / examples / templates / SDK snapshot 实际目录：**

- prod：`src`（956 `.cj`，其中包含大量同目录 `*_test.cj`；CodeLattice 能通过文件名 `_test.cj` 归类为 test role）。
- tests：`runtime/cjgui/tests` 只有 2 个 Python 文件，没有 `.cj`；真实 Cangjie 测试集中在 `src/*_test.cj` 与 `probe/`。
- examples：`runtime/cjgui/examples`（141 `.cj`，多个独立 `cjpm.toml` 项目）。
- templates：`runtime/cjgui/templates`（110 `.cj`，含 macos/windows/application 模板）。
- probe：`runtime/cjgui/probe`（56 `.cj`，多个独立 probe 项目）。
- SDK/snapshot/artifacts：
  - `platforms/ohos/snapshot`：426 files、12,165,487 bytes（411 `.cj`，含 `composable_ui_generated.cj` 副本）
  - `platforms/windows/sdk`：3 files、32,958 bytes（Markdown）
  - `platforms/ohos/artifacts`：6 log files（30,916 bytes）
  - `platforms/linux/artifacts`：12 files（2,960,821 bytes，PNG/PPM）
  - `artifacts`：26 files（8,289,030 bytes）
  - `platforms/linux/evidence`：2,722 files（506,722,392 bytes，含 frozen inputs、截图、日志、少量 `.cj/.c/.h` 副本）

**注解/FFI 文本形态（默认 `src` 范围）：**

- `@When`：973 处代码注解，分布 119 个 `.cj` 文件，25 种条件形态。主要形态：
  - `os == "macOS"` 436；`os != "macOS"` 177；`os == "Windows"` 55；`os == "Linux"` 55；`os != "Windows"` 25；多平台 `os == ... || ...` 若干；
  - 非 os 变量条件：`cjgui_ohos_slider_capture == "on"` 57、`!= "on"` 33、与 os 组合若干（如 `os == "Linux" && cjgui_ohos_slider_capture != "on"` 20）。
- `@C`：44 行代码注解（主要在 `runtime_renderer_session_values.cj`、`composable_ui_mac_text_continuation.cj`、`composable_ui_window_source_opening.cj` 等）。
- `foreign`：`src` 内 65 个 `foreign { ... }` 块 + 286 行 `foreign func` 文本声明；基线图中有 **745 个 FFI 节点**（`foreign` 701 + `@C` 44）。
- 特殊 manifest 检查：
  - `bindings.json`：**不存在**
  - `codelattice.generated.json` / `.codelattice/generated.json`：**不存在**
  - `codelattice.test.json`：**不存在**

### 3.2 默认分析范围与 baseline

**Baseline 命令（默认预算，未调大任何预算）：**

```bash
/usr/bin/time -l env HOME=/tmp/codelattice-real-validation-20261216/home \
  CODELATTICE_CACHE_DIR=/tmp/codelattice-real-validation-20261216/cache \
  /Users/jiangxuanyang/Desktop/codelattice/target/debug/codelattice \
  analyze --root /Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui --language cangjie
```

结果（`baseline-analyze.json`）：

- discoveredFiles **956**，analyzedFiles **954**，failedFiles **2**，`analysis.complete=false`。
- 实际发现范围：**只有 `src/**/*.cj`**（956 个）；`shared_operation_core`、`examples`、`templates`、`probe`、`platforms`、`native`、`demo` 等未进入 discoveredFiles。
- `scopeContract`：`analysisScope=requested-root-all-sources`、`scope=single-project`、`projectIdentity={name:"cjgui",manifestFile:"cjpm.toml",relativePath:"."}`，并列出 nested independent projects 的 `excludedSourcePrefixes`；但实际单项目 discover 仍只看 `src-dir=src`。
- 图规模：nodes **18,868**（symbol 17,910 / sourceFile 956 / package 1 / repository 1）；edges **34,059**；CALLS **10,136**；`unresolvedCalls` 59418 个语法点，`candidateCount` 求和 14,505。
- CALLS reason：`cangjie-function-call` 4140、`cangjie-method-call` 4098、`cangjie-same-module-package-function` 1646、cross-file wildcard import 201、cross-file explicit import 51。
- failedFiles（均为 tree-sitter ERROR/MISSING 解析失败，非 budget 跳过）：
  1. `src/composable_ui_ui_document_test.cj`: `tree-sitter recovery contains ERROR/MISSING nodes at 91:57`
  2. `src/composable_ui_modal_return_test.cj`: `tree-sitter recovery contains ERROR/MISSING nodes at 173:54`
- 默认预算没有触发 `size-limit` / `memory-limit` / `candidateIndexIncomplete` / `total-size-limit`：最大 `src` 文件 210,886 bytes，`src` 源码总量约 19 MiB，低于默认 256 MiB retained source budget 与 512 MiB total budget。
- 默认图遍历预算在 lifecycle target 上触发 `traversalTruncated`（见 §8 与 §9 的显式扩 `limit=200` 对照，基线结果原样保留）。
- FFI 索引默认预算触发两个硬编码上限（见 §6）：
  - `ffiCangjieNodeBudgetExhausted`：limitNodes **64**，totalNodes **745**
  - `ffiNativeFileBudgetExhausted`：limitFiles **64**（实际可发现 native 文件 **636** / 15,272,967 bytes）
  - 另因 native file budget 触发 `ffiIndexLimited`（blocking=true）。

---

## 4. bindRangeTextSession 实际结果

### 4.1 符号搜索（精确声明与重载）

精确查询参数（cold baseline 搜索，也是 MCP cold analysis 探针）：

```json
{"root":"/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui","language":"cangjie","mode":"search","query":"bindRangeTextSession","compact":false,"pageSize":50,"forceSync":true}
```

实际结果（`out/phase1_cold.json`、`out/mcp/impact-*.json`）：**默认范围内精确声明共 2 个，无其他重载**。

| target | 精确 ID | owner | file:line | signature | visibility | condition |
|--------|---------|-------|-----------|-----------|------------|-----------|
| primary（public） | `sym:src/composable_ui_window.cj:Function:CjguiComposableUiWindow.bindRangeTextSession#6` | `CjguiComposableUiWindow` | `src/composable_ui_window.cj:2446` | `(nodeId: Int64, semanticId: String, source: CjguiRangeTextSource, sink: CjguiRangeTextEditSink, resourceId: Int64, nodeKind: Int64, materializeLimit!: Int64 = 65536, compositionArbitration!: Bool = false, materializeUtf16Limit!: Int64 = 0): CjguiTextSession` | `public` | `null` |
| lifecycle（internal） | `sym:src/composable_ui_window_text_binding_lifecycle.cj:Function:CjguiWindowTextSessionLifecycle.bindRangeTextSession#6` | `CjguiWindowTextSessionLifecycle` | `src/composable_ui_window_text_binding_lifecycle.cj:56` | 同上 | `internal` | `null` |

元数据：两个节点 `arity=6`、`unboundGroup=496`。全仓文本检查在默认范围之外还存在副本声明（`platforms/ohos/snapshot/src/composable_ui_window.cj:8139`、`platforms/ohos/main_core/src/composable_ui_window.cj:2429`、`platforms/ohos/main_core/src/composable_ui_window_text_binding_lifecycle.cj:56`、OHOS 测试脚本内嵌字符串），不在默认分析范围，不参与本次全仓统计（见 §5/§9）。

### 4.2 impact / callers 结果

**统一查询参数模板（所有平台/compact 查询均使用此结构）：**

```json
{"root":"/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui","language":"cangjie","mode":"impact","symbol":"<精确 ID>","compact":false,"change":"signature","platform":"<all|Linux|Windows|macOS>"}
```

`change:"signature"` 仅通过查询参数模拟“修改签名”，未修改任何源码。

#### Primary（public）

- compact=true（daily answer）与 compact=false（完整 result）都返回：
  - `fanIn = 0`，`fanInBasis = "confirmed_edges_only"`；`fanOut = 0`
  - confirmed **0** / candidate **4** / unattributed **89** / excluded **1**
  - groups：`production=1`，`test=92`，`example=0`，`sdkSnapshot=0`（groups 统计不含 excluded；合计 93）
  - byPlatform：`candidate {"*":4}`、`excluded {"*":1}`、`unattributed {"*":83,"macOS":6}`、`confirmed {}`
  - `risk = "UNKNOWN"`；`coverageStatus = "partial"`；`reviewRequired = true`；`decisionStatus = "needs_review"`
  - gaps：`failedFiles`(blocking)、`receiverCoverageUnknown`(blocking)、`dynamicDispatch`(blocking, detail=`owner_has_declared_bases`)、`pendingCandidateSites`(blocking, count=4)、`unattributedSitesPending`(blocking, count=89)、`externalConsumers`(blocking=false)
  - `impactReport.reportBudget.utf8Bytes = 7097`（limit 12288，tokenizer `not-measured`）；`truncated` / `displayTruncated` 为 true（由 tests 显示截断导致）；`nextCall` 为 callers 续查入口（page=0,pageSize=6）。
- candidate 代表项（4 条，全部来自 test 文件）：
  - `src/composable_ui_window_input_event_routing_test.cj:451:24`（caller `OhosOwnedRangeRoutingFixture.init`）
  - `src/composable_ui_window_input_event_routing_test.cj:466:17`（`OhosOwnedRangeRoutingFixture.rebindSource`）
  - `src/composable_ui_window_text_binding_reentry_test.cj:73:26`（`TextBindingReentrySource.readRangeText`）
  - `src/wave14_context_request_test.cj:167:12`（`wave14ContextBoundSession`）
  - 均 `basis=receiver_unknown`，但 receiver 已解析为 `CjguiComposableUiWindow`（`declared_receiver_type`），因 owner 有 declared bases 未升级 confirmed。
- excluded 1 条（正确排除内部自调用）：
  - `src/composable_ui_window.cj:2451:21`，`siteExpression="textSessionLifecycle.bindRangeTextSession"`，`basis="receiver_owner_mismatch"`，证据明确 `receiverOwner=CjguiWindowTextSessionLifecycle`、`targetOwner=CjguiComposableUiWindow`、`receiverTypeFile=src/composable_ui_window_text_binding_lifecycle.cj:5`。
- `nextCall`：`{"detail":"Use codelattice_symbol mode=callers with page/pageSize for candidate/attributed sites.","language":"cangjie","mode":"callers","name":"sym:src/composable_ui_window.cj:Function:CjguiComposableUiWindow.bindRangeTextSession#6","page":0,"pageSize":6,"root":"/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui"}`。

#### Lifecycle（internal）

- 同样 compact=true/false：
  - confirmed **0** / candidate **1** / unattributed **89** / excluded **4**
  - groups：`production=2`，`test=88`；byPlatform：`candidate {"*":1}`、`excluded {"*":4}`、`unattributed {"*":83,"macOS":6}`、`confirmed {}`
  - `risk = "HIGH"`；`coverageStatus="partial"`；`reviewRequired=true`；`decisionStatus="needs_review"`
  - gaps：`failedFiles`(blocking)、`receiverCoverageUnknown`(blocking)、`pendingCandidateSites`(blocking)、`unattributedSitesPending`(blocking)、`traversalTruncated`(blocking；默认 `limit=50` 下 `traversalTruncated=true`、`impactedNodeCount=26`)
  - `reportBudget.utf8Bytes = 7088`（limit 12288）
  - 唯一真实 lifecycle 调用 `src/composable_ui_window.cj:2451:21` 被列为 candidate 1（`receiver_unknown`），不是 confirmed；excluded 4 可见代表项 3 条（`src/composable_ui_window_input_event_routing_test.cj:451,466`、`src/composable_ui_window_text_binding_reentry_test.cj:73`），均 `receiver_owner_mismatch` 且带 receiver/target owner 证据；第 4 条因 representatives 3 条展示上限未展示（excluded total=4）。

#### 平台查询（all / Linux / Windows / macOS）

- primary 和 lifecycle 的 4 个平台查询结果计数、groups、byPlatform、gaps、risk、review/decision **完全相同**；只有 `snapshot.platform`（及 impactReport `platform` 字段）和 report bytes 随输出标签变化（primary：all 7097 / Linux 7099 / Windows 7101 / macOS 7099 B）。
- primary 的 6 个 macOS-only 调用点（位于 `@When[os == "macOS"]` 函数）在 byPlatform 中归入 `unattributed.macOS=6`，但即便请求 `platform="Linux"` 或 `platform="Windows"` 仍计入总 unattributed 89；平台参数未对计数做过滤（见 §9 P4）。

### 4.3 大结果分页

- **unattributed 分页**：从 full evidence 的 `unattributed.nextCall`（`mode=callers,name=<id>,unboundOnly=true,page=0,pageSize=12,cursor=v1:...`）原样回传：
  - primary：8 页，89 sites，89 个唯一 `(file,line,column)`，无重复、`stale_cursor` 0 次；单页约 2319.9–2392.9 ms（中位 2348.3 ms）。
  - lifecycle：8 页，89 sites，89 唯一，无 stale；单页约 2356.2–2442.8 ms（中位 2391.9 ms）。
- **pending candidate 分页**：以 `pendingOnly=true,page=0,pageSize=2` 起始：
  - primary：2 页（page 0/1），total=4，sites=4，唯一 4，无 stale；耗时约 2.38–2.39 s/页。
  - lifecycle：1 页，total=1，sites=1，无 stale。
- 默认 `pendingCallersTruncated=false`（primary pending 4 ≤ pageSize 6）；未只使用第一页结论；分页已完整续查。

### 4.4 Symbol callers

- `codelattice_symbol` 精确查询：`{"root":".../runtime/cjgui","language":"cangjie","mode":"callers","name":"<精确 ID>","compact":false}` 与 `compact=true`：
  - primary compact=true：`coverage={incomingEdges:0,resolvedCount:0,pendingCallerSites:4,unattributedSiteCount:89,excludedSiteCount:1,confirmedCallerCount:0,coverageStatus:"partial",reviewRequired:true,decisionStatus:"needs_review"}`，`fanIn=0`，`risk=UNKNOWN`。
  - primary compact=false：`result.callEvidence` 计数相同；`edgeCount=0,totalEdges=0`（无 confirmed CALLS 边），`pagination.truncatedByMaxEdges=false`。
  - lifecycle compact=true：`coverage={incomingEdges:0,resolvedCount:2,pendingCallerSites:1,unattributedSiteCount:89,excludedSiteCount:4,confirmedCallerCount:0,coverageStatus:"partial",reviewRequired:true,decisionStatus:"needs_review"}`，`fanIn=0`，`risk=HIGH`。compact=false 同样保存于 `out/mcp/symbol-callers-lifecycle-compact-false.json`。

---

## 5. 独立人工 oracle 与工具结果对照

> Oracle 不使用 CodeLattice 的分类作为真值；使用 `rg` 清点 `src/**/*.cj`（默认范围）中所有 `bindRangeTextSession` 文本命中，逐条排除声明/注释，并阅读 receiver 声明/初始化/参数/字段类型与 enclosing `@When`。默认范围内共 **104 个真实调用点**（2 个声明 + 104 个调用），其中 **103 个静态目标指向 public `CjguiComposableUiWindow.bindRangeTextSession`，1 个静态目标指向 internal `CjguiWindowTextSessionLifecycle.bindRangeTextSession`**（`src/composable_ui_window.cj:2451`）。未发现动态/多态/人工无法判断的调用点（所有 receiver 在源码中有显式类型、构造器、字段/参数注解或 helper 显式返回类型，例如 `sourceHandoffWindow(): CjguiComposableUiWindow`）。Oracle 文件清单与逐点位置见 `out/oracle-comparison.txt`、`out/oracle-call-contexts.txt`、`out/oracle-platform-breakdown.txt`。

### 5.1 数量对照

| 指标 | 结果 |
|------|------|
| 文本真实调用点（`src`） | 104（public 103 + lifecycle 1） |
| 工具 confirmed（public/lifecycle） | 0 / 0 |
| 工具 confirmed 中人工确认正确 | **0**（没有误确认；也没有真正确认） |
| 工具 confirmed 误确认清单 | **无** |
| 工具 candidate（public/lifecycle） | 4 / 1 |
| 工具 unattributed（public/lifecycle） | 89 / 89 |
| 工具 excluded（public/lifecycle） | 1 / 4 |
| public target 覆盖：confirmed+candidate+unattributed | **93 / 103 = 90.29%**（4 candidate + 89 unattributed；均为真实 public 调用点） |
| public target 遗漏调用点 | **10**（7 个 parse 失败文件内 + 3 个 named-arg 调用点，见下） |
| 假空（人工有调用但 confirmed/candidate/unattributed 全零） | **无**（primary 有 4 candidate + 89 unattributed；lifecycle 有 1 candidate + 89 unattributed） |
| lifecycle target 保守集合 | candidate 1 = 唯一真实 lifecycle 调用；但 89 unattributed 实际是 public 调用（不是 lifecycle 调用），工具已明确标注 `syntax_only_not_callers`；1/90 精确率风险 |
| excluded 可审计性 | primary excluded 1 有完整 `receiver_owner_mismatch` 证据；lifecycle excluded total=4，可见代表项 3/3 有证据，第 4 项被 3 条展示上限隐藏，无法从报告单条审计 |
| 逐平台对照 | public oracle：97 个无条件调用 + 6 个 `@When[os == "macOS"]` 调用（`source_handoff_test.cj:3556`、`native_lifetime_test.cj:174`、`text_binding_reentry_test.cj:111,144,442,464`）；工具 byPlatform 正确标出 macOS 6，但平台查询参数不过滤总数 |

### 5.2 遗漏的 10 个 public 调用点

1. **7 个在 parse-failed 文件** `src/composable_ui_modal_return_test.cj`：
   - `173`、`196`、`227`、`308`、`366`、`394`、`417`；每个调用 receiver 都是局部 `let window = CjguiComposableUiWindow(ModalReturnCarrierTestController())`（静态 public target）。
   - 该文件在 baseline `failedFiles` 中是第 2 个 parse 失败文件（`tree-sitter recovery ... at 173:54`）；目标 evidence 只以 `failedFiles` gap（count=2）暴露该文件，不列出这 7 个丢失调用点；属于已披露覆盖缺口。

2. **3 个 named-optional-arg 调用点**在 `src/composable_ui_source_handoff_test.cj`：
   - `1145`、`1185`、`2490`；源码形如 `window.bindRangeTextSession(..., materializeLimit: 8)` / `... materializeLimit: 512`。
   - baseline 图节点的 `unresolvedCalls` 中确实存在这三条：`argumentCount=8`、`argumentFormUnknown=true`、`reason=receiver_unknown`、`unboundGroup=496`、`candidateCount=0`；而目标 `arity=6`、`unboundGroup=496`。它们既不在 candidate/unattributed，也不在 excluded，且目标 impact 的 gaps 没有任何一项披露这三个遗漏（没有 arity mismatch gap）。**独立预期**：应至少进入 unattributed/candidate，或产生显式覆盖率/参数匹配缺口；当前是静默遗漏（见 §9 P1）。

### 5.3 真实平台差异

- 默认范围 104 个调用点中 6 个位于 `@When[os == "macOS"]` 测试函数；Oracle Linux/Windows 视图下这 6 个不应算作编译平台调用点，但默认工具请求 `platform=Linux` 时总数仍包含它们（仅 byPlatform 字段标注 macOS）。
- public target 的 confirmed 0；没有任何单平台结果被冒充为全局 confirmed；`platform_win`/`nonwin` 目标在平台上仍是 candidate，而非 confirmed（见 §6）。

---

## 6. 真实平台 / FFI / 生成代码结果

### 6.1 `@When` 真实目标

选取两个真实多平台/复杂条件场景（查询参数模板同 §4.2，`change:"signature"`，`compact:false`，平台 all/Linux/Windows/macOS）：

1. **同文件双平台函数**（`src/composable_ui_window.cj`，调用点 `src/composable_ui_window_input_event_routing.cj:78`）：
   - Windows 声明 ID `sym:src/composable_ui_window.cj:Function:cjguiFinishWindowSelectionGesture#3@L13.1`，condition `@When[os == "Windows"]`，contract `platform=conditional, platforms=["Windows"]`。
   - 非 Windows 声明 ID `...@L19.1`，condition `@When[os != "Windows"]`，contract `platform=unknown, platforms=null`（`os !=` 未识别）。
   - 两个查询均：confirmed **0** / candidate **1**（caller `CjguiWindowSelectionInput.deliverConsumed` @ `src/composable_ui_window_input_event_routing.cj:78`，reason `ambiguous_definition`，platform site `*`）/ unattributed 0 / excluded 0；`risk` Windows 为 MEDIUM、非 Windows 为 UNKNOWN；gaps 含 `failedFiles` + `pendingCandidateSites`（非 Windows 另含 `targetPlatformConditionUnknown`）。
   - all/Linux/Windows/macOS 四个平台查询结果计数、gaps、risk 完全一致（仅 snapshot.platform 标签变化）；没有出现把单个平台分支误确认为全局 confirmed 的情况；**但**平台参数无过滤作用，且 `os !=` 被判 unknown。

2. **复杂非 os 条件**（`src/runtime_renderer_text_geometry.cj`）：
   - `sym:src/runtime_renderer_text_geometry.cj:Function:internalRendererFocusAcceptedNode#4@L136.1`（condition `@When[cjgui_ohos_slider_capture == "on"]`）与 `...@L148.1`（condition `@When[cjgui_ohos_slider_capture != "on"]`）；调用点 `src/composable_ui_window_focus_recovery.cj:392`。
   - 实际两目标：confirmed 0、candidate 1（reason `ambiguous_definition`）、unattributed 0、excluded 0；contract `platform=unknown`；gap `targetPlatformConditionUnknown`（blocking）+ `pendingCandidateSites`；各平台查询输出同样相同。复杂表达式诚实保持 unknown，未误确认。

### 6.2 FFI 真实结果

**实际 native 文件数与索引发现数：**

- 按 CodeLattice FFI `NATIVE_EXTS`（c/h/m/mm/cpp/cc/cxx/hpp/hh/hxx）与 skip dirs 统计真实仓：**636 个 native 文件，15,272,967 bytes**：
  - `.c` 193、`.h` 148、`.cpp` 58、`.m` 237（`.inc` 不在 FFI native 扩展名内，但源码/头文件中另有 93 个 `.inc`）。
- 默认 FFI `discover_native` 硬编码 `MAX_NATIVE_FILES=64`；只读复算（`out/ffi-discovery-replica.txt`）显示它遍历 219 个目录项后在 `platforms/ohos/host_main/cjgui_host_entry_table.cpp` 达到 64 个并停止：
  - 64 个文件 2,354,675 bytes（约 2.25 MiB，未触发 8 MiB 读预算）；
  - 全部来自 `platforms/ohos/**`、`platforms/windows/native/**`、`probe/**`；
  - **`native/` 目录 0 个文件被扫描**，`native/cjgui_native_bridge.h`、`native/cjgui_macos_system_preferences.m`、`native/cjgui_async_multiline_measure.h/.m`、`native/cjgui_internal_renderer.h` 均不在扫描集。
- FFI 节点：真实默认图 **745 个 FFI 节点**（701 foreign + 44 @C），超过硬编码 `MAX_FFI_NODES=64`；只处理按 id 排序前 64 个。

**实际查询与结果（binary 同 §2；`mode=impact, change="signature", compact=false`）：**

| 目标（精确 ID） | 实际 FFI 输出 |
|-----------------|---------------|
| `sym:src/composable_ui_animation.cj:Function:cjgui_macos_reduce_motion_enabled#0`（`src/composable_ui_animation.cj:14`，`foreign func ...(): Int32`，非空实际 native header/def：`native/cjgui_native_bridge.h:613`、`native/cjgui_macos_system_preferences.m:15`） | `ffi.status=unverified`；binding `cj_to_native` status unverified，`signature=null`，reason=`unsupported Cangjie signature`；`nativeFacts=[]`；snapshotCurrent=true；gaps `ffiCangjieNodeBudgetExhausted{limitNodes:64,totalNodes:745}`、`ffiNativeFileBudgetExhausted{limitFiles:64}`、`ffiIndexLimited`；同时 impact 有 confirmed Caller 1（`src/composable_ui_animation.cj:9`，与 FFI 无关） |
| `sym:src/composable_ui_platform_state.cj:Function:cjgui_macos_window_visible#1`（`src/composable_ui_platform_state.cj:380`，`foreign func cjgui_macos_window_visible(windowNumber: Int64): Int32`，实际 header `native/cjgui_native_bridge.h:634`，定义 `native/cjgui_macos_system_preferences.m:108`） | `ffi.status=unverified`；binding `cj_to_native` status unverified，**signature 已识别为 `i32(i64)`**，但 reason=`native probe rejected: platforms/ohos/host_main/cjgui_host_appearance.h: partial parse: ...; platforms/ohos/host_main/cjgui_host_arkts_rules.h: partial parse: ...`；header/definition 均 null、nativeFacts=[]；snapshotCurrent=true；同一组 FFI budget gaps；重启首个全量响应 `cacheHit=true`、`cacheLayer=persistent`、time 29,117.7 ms |
| `sym:src/composable_ui_platform_state.cj:Function:cjgui_macos_window_minimized#1`（`src/composable_ui_platform_state.cj:382`，同型 scalar） | `ffi.status=unverified`，signature `i32(i64)`，reason 同上 partial parse poison；header/definition null；snapshotCurrent=true；gaps 同上 |
| `sym:src/async_multiline_measure.cj:Function:CjguiAsyncMultilineMeasurePoll#3`（`src/async_multiline_measure.cj:29`，`(handle: UInt64, outHeight: CPointer<UInt32>, outFailure: CPointer<Int32>): Int32`，header `native/cjgui_async_multiline_measure.h:67`，def `native/cjgui_async_multiline_measure.m:721`） | `ffi.status=unverified`；binding unverified，signature=null，reason=`unsupported Cangjie signature`（指针签名按 stop-line 保留 unverified）；gaps 同上；`confirmed=0, candidate=1` |
| `sym:src/composable_ui_mac_text_continuation.cj:Struct:CjguiInternalPointerCaptureContinuationOffer`（`@C` struct，`src/composable_ui_mac_text_continuation.cj:5`） | 存在 `native_to_cj` direction 1 条；binding status unverified，reason=`unsupported Cangjie signature`；definition 仅指向 `src/...:5` 的 `cangjieDefinition`，header/nativeFacts 空；gaps 同上 |
| `sym:src/composable_ui_window_source_opening.cj:Function:cjgui_internal_begin_source_view#11`（@C export，`src/composable_ui_window_source_opening.cj:25`，id 排在 64 名之后） | `ffi.status=unverified`；`bindings=[]`，directions cjToNative=0/nativeToCj=0；gaps 同上；说明 64 节点截断导致此 @C export 完全未进入 FFI 索引 |

**FFI 检查结论：**

- `.cj → native` 方向在上述 automatic 绑定中均有 `direction=cj_to_native` 条目，但**没有任何条目标为 confirmed**；原因叠加：
  1) 64 个 Cangjie FFI 节点截断（745 total）；
  2) 64 个 native 文件预算全部被 OHOS/Windows/probe 占用，根 `native/` 目录未扫描；
  3) 扫描集中一个 OHOS header partial parse 会把 `probe_errors` 写入每个绑定，导致所有自动绑定 reason 被 poison 为 `native probe rejected...`；即使签名合法、目标实际在 `native/` 有 header+definition，也无法确认；
  4) 零参数 `foreign func ...(): Int32` 因签名解析空参数列表返回 `unsupported Cangjie signature`（见 §9 P2）。
- `.native → .cj`：仅观察到 `@C` struct 的 `native_to_cj` 方向条目（unverified）；没有 confirmed native_to_cj binding；@C export 目标因 64 节点截断 bindings 为空。
- header 声明是否被误当 definition：本轮真实输出中所有采样 binding 都在 signature/probe 阶段被拒绝，未产生 native header/definition 事实（nativeFacts=[]），**未观察到 header 被误当 definition**；但同样无法证明真实 header-only 场景的正向行为（FFI 单元 fixture 覆盖了该规则，本轮未运行/未修改业务仓）。
- static/internal linkage、宏展开、不支持的指针/结构体签名：均保持 unverified 或 unsupported；没有 confirmed 误确认；macros 未展开。
- snapshot/stale：所有采样查询 `snapshotCurrent=true`，未出现 `ffiSnapshotStale`；未在真实仓修改 native 文件或 mtime 做变异测试（按授权禁止）。
- 实际预算缺口已在输出中显式暴露：`ffiCangjieNodeBudgetExhausted`（64/745，blocking）、`ffiNativeFileBudgetExhausted`（64，nonblocking）、`ffiIndexLimited`（blocking）；没有 `ffiNativeReadUnavailable`（扫描 2.25 MiB < 8 MiB）。

### 6.3 生成代码与 SDK/snapshot

- `src/composable_ui_generated.cj`（210,886 bytes，167 symbols）：文件头只有手写说明 `// Experimental runtime-generated UI: ...`，没有 `Generated by`、`DO NOT EDIT`、generator/spec 标记；仓内未发现 `codelattice.generated.json`/`.codelattice/generated.json`；未发现可明确生成该 `.cj` 的 generator/spec（`src/generated_rules/` 是手写规则模块；`scripts/macos_static_codegen.py` 是构建 wrapper/cache 代码，不足以证明生成该源码）。
- 对生成文件真实消费者目标 `sym:src/composable_ui_generated.cj:Function:CjguiGeneratedUiStructureHolder.beginCandidateRefresh#0`（`src/composable_ui_generated.cj:782`）查询 `impact`（精确参数同 §4.2，platform all）：
  - `generated.status = "not_configured"`，`manifestLoaded=false`，`manifestPath=null`，`provenance=[]`，`specOutputs=[]`，`gaps=[]`；没有猜测/伪造来源，也没有把文件名里的 `generated` 当作 manifest。
  - 普通 CALLS 图照常给出 confirmed **10** / candidate 0 / unattributed **63** / excluded 0（groups production=1, test=72；`risk=HIGH`；`coverageStatus=partial`；`reviewRequired=true`；gaps failedFiles/receiverCoverageUnknown/unattributedSitesPending/externalConsumers；report bytes 6568）。
  - confirmed representatives 包含 `src/composable_ui_collection_view_test.cj:531`、`src/composable_ui_effects_validation_test.cj:102`、`src/composable_ui_generated_region.cj:298` 等；tests 为 totalTestFiles=19、shown 8（cap）、direct-confirmed 3 个文件（`collection_view_test.cj` 7、`effects_validation_test.cj` 2、`generated_scroll_test.cj` 7）——生成文件消费者确实通过普通 CALLS/测试选择进入报告，但无生成来源 provenance。
- SDK/snapshot 区分：
  - 默认分析仅 `src/**/*.cj`，`platforms/ohos/snapshot`（411 `.cj`/12.16MB）、`platforms/windows/sdk`、`artifacts`、`platforms/linux/evidence` 等均**不在 discoveredFiles**；仓库存在同文件名的 snapshot/evidence 副本（例如 `platforms/ohos/snapshot/src/composable_ui_generated.cj:243,738 bytes` 与 `platforms/linux/evidence/.../composable_ui_generated.cj:317,414 bytes`），默认结果无法区分或报告它们对当前 `src` 的影响。
  - 无 manifest 时 `generated` 索引没有为 `composable_ui_generated.cj` 生成显式 gap（仅 `status=not_configured`）；这是“未猜来源”，但也意味着不存在将 `*generated*` 文件名提升为 gap 的提醒（见 §9 覆盖限制）。

---

## 7. 测试选择结果

- `codelattice.test.json` 不存在，因此两次目标查询均：
  - `tests.commands=[]`、`commandBasis="no_explicit_test_configuration"`、`tests.commandsExecuted=false`；
  - 没有从目录名推断测试命令。
- **primary（public target）**：`totalTestFiles=13`，`tests.files` 展示 **8** 条（`tests.truncated=true`，每文件 evidence 有界且部分 `truncated=true`），全部 basis 为 `candidate-dependent`（因 confirmed=0）：
  1. `src/composable_ui_mac_text_restore_continuation_test.cj` candidate-dependent evidenceCount=2 truncated=false
  2. `src/composable_ui_prepared_candidate_test.cj` candidate-dependent evidenceCount=8 truncated=true
  3. `src/composable_ui_reading_layout_focus_test.cj` candidate-dependent evidenceCount=1 truncated=false
  4. `src/composable_ui_source_handoff_test.cj` candidate-dependent evidenceCount=51 truncated=true
  5. `src/composable_ui_split_callback_order_test.cj` candidate-dependent evidenceCount=2 truncated=false
  6. `src/composable_ui_static_layout_owner_test.cj` candidate-dependent evidenceCount=1 truncated=false
  7. `src/composable_ui_window_input_event_routing_test.cj` candidate-dependent evidenceCount=2 truncated=false
  8. `src/composable_ui_window_native_lifetime_test.cj` candidate-dependent evidenceCount=1 truncated=false
- **lifecycle（internal target）**：`totalTestFiles=11`，展示 8 条（`truncated=true`），全部 `candidate-dependent`：包含上述 1,2,3,4,5,6,8 以及 `src/composable_ui_window_text_binding_command_test.cj` (evidenceCount=2)。
- **测试选择与人工 oracle 对照**：
  - 人工 oracle 认定包含 public target 调用的测试文件共 **14 个**（`mac_text_restore_continuation_test` 2、`modal_return_test` 7、`prepared_candidate_test` 8、`reading_layout_focus_test` 1、`source_handoff_test` 54、`split_callback_order_test` 2、`static_layout_owner_test` 1、`window_input_event_routing_test` 2、`window_native_lifetime_test` 1、`window_text_binding_command_test` 2、`window_text_binding_reentry_test` 14、`window_text_session_retirement_test` 6、`ordinary_window_return_test` 1、`wave14_context_request_test` 1）。
  - 工具 `totalTestFiles=13` = 14 减去 parse 失败的 `composable_ui_modal_return_test.cj`；工具推荐的 13 个已解析测试文件全部是 direct oracle 测试文件；但：
    - `modal_return_test.cj` 7 个 direct 调用因 parse 失败完全未进入测试建议（已由 failedFiles gap 披露文件，不列具体调用）；
    - `tests.files` 仅展示 8 条，剩余 5 条（reentry/retirement/ordinary_return/wave14/text_binding_command 中未展示的）只有 total 计数，无法在报告中列出依据或分页取回；
    - `source_handoff_test.cj` evidenceCount=51 而 oracle=54，差 3 条即 §5.2 的 named-arg 静默遗漏；
    - 所有测试依据为 `candidate-dependent`，未出现 `direct-confirmed`（因为 confirmed 0）；对比生成代码目标有 confirmed CALLS 时，测试选择能给出 `direct-confirmed`（见 §6.3）。
- 推荐测试**遗漏人工认定的直接测试**：`composable_ui_modal_return_test.cj`（7 调用）以及 display 上限隐藏的 5 个文件（不在 `tests.files` 列表中，仅在 `totalTestFiles` 计数中）；`source_handoff_test.cj` 仍在推荐列表中但少 3 条 evidence。

---

## 8. 性能和资源

> 合成/真实数字均为本机隔离进程采样，不是 SLA；RSS 用进程树 `ps` 采样，CLI 用 macOS `/usr/bin/time -l`。

### 8.1 冷启动 / 热查询 / 缓存

| 指标 | 数值 | 备注 |
|------|------|------|
| CLI baseline cold `analyze` wall time | **35,313.7 ms** | 输出 73 MiB JSON；`maximum resident set size=1,473,282,048 bytes = 1,405.0 MiB`；`peak memory footprint=1,192,838,584 bytes = 1,137.5 MiB` |
| MCP cold first `symbol search`（forceSync, compact=false, pageSize=50） | **64,587.7 ms** | 进程树峰值 RSS **1400.0 MiB**（单进程最大 1380.5 MiB，对应 analyze 子进程；MCP 进程采样约 989 MiB 峰值） |
| `project quick`（warm, compact=true） | 576.8 ms | sourceFileCount=956, symbolCount=17910 |
| 新进程首个 full impact（persistent cache hit, forceSync=true） | **29,117.7 ms** | `cacheHit=true`, `cacheLayer=persistent`；峰值 RSS ~739.2 MiB；另有 phase2 首次 compact 27,989.8 ms、phase5 28,757.8 ms |
| MCP hot `change_review impact compact=true`（同进程 9 次） | **p50 369.8 ms / p95 388.7 ms** | 9 次范围 362.3–388.7 ms；热查询 RSS 738.5 MiB |
| symbol `callers` compact=true / false | primary 2,408.5 / 2,569.4 ms；lifecycle 2,407.7 / 2,449.9 ms | 每次约 2.4 s |
| unbound 分页（8 页，pageSize=12） | primary 单页 2319.9–2392.9 ms，总 18,828.6 ms；lifecycle 单页 2356.2–2442.8 ms，总 19,163.6 ms | 每页 12 条；89 条无重复/无 stale |
| pending 分页（pageSize=2） | primary 2 页 4,768.6 ms；lifecycle 1 页 2,420.8 ms | 无 stale |
| 缓存目录 | 87 MiB；facade persistent entry 1 个（49,390,352 bytes，trackedFiles=1112，analysisDurationMs=35770） | 全部位于 `/tmp/.../mcp-cache` |
| report bytes | primary 7097 / lifecycle 7088 / expanded 6967 / generated 6568 B | 全部 ≤ limit 12288；`tokenizer=not-measured`；启动/热查询 `truncated/displayTruncated=true`（主要是 tests 显示截断） |

### 8.2 默认遍历预算与显式扩预算对照

- 默认 `limit=50`（`CODELATTICE_GRAPH_MAX_VISITED` 默认 2000，`CODELATTICE_GRAPH_MAX_QUEUE` 默认 1000）：
  - lifecycle full impact：`traversalTruncated=true`，`impactedNodeCount=26`，impactedEdges CALLS=25/DEFINES=1，gaps 含 `traversalTruncated`(blocking)，report bytes 7088，risk HIGH、partial、needs_review；counts 0/1/89/4 不变。
  - primary：`traversalTruncated=false`，impactedNodeCount=3。
- 显式扩预算对照（独立缓存副本 `/tmp/codelattice-real-validation-20261216/mcp-cache-expanded`，新建 HOME，未改 baseline）：
  - 查询 `impact symbol=<lifecycle ID> compact=false change=signature limit=200 depth=2 forceSync=true`；
  - `cacheHit=true`、`cacheLayer=persistent`、28,757.8 ms、峰值 RSS 737.9 MiB；
  - `traversalTruncated=false`，`impactedNodeCount=27`（+1 个 `OWNS_SOURCE` 节点），gaps 不再有 `traversalTruncated`（仍有 failedFiles/receiverCoverageUnknown/pendingCandidateSites/unattributedSitesPending），report bytes 6967，confirmed/candidate/unattributed/excluded 仍 0/1/89/4，risk HIGH、partial、needs_review。
  - 未对 FFI 64 文件/64 节点预算做扩预算：这些是代码内硬编码常量（非 env 可调），不修改 CodeLattice 无法扩；默认缺口已保留在基线报告。
- 未触发：`size-limit`、`memory-limit`、`total-size-limit`、`candidateIndexIncomplete`、`callSiteIndexLimited`（默认 analysis 无这些 skipped files/gaps）。

### 8.3 失败/缺口原始记录

- failedFiles：2 个 parse 失败（`src/composable_ui_ui_document_test.cj`、`src/composable_ui_modal_return_test.cj`）；`analysis.complete=false`；`failedFiles` gap blocking=true。
- 目标 impact gaps：
  - primary：`failedFiles`, `receiverCoverageUnknown`, `dynamicDispatch`, `pendingCandidateSites`, `unattributedSitesPending`, `externalConsumers`(nonblocking)
  - lifecycle：`failedFiles`, `receiverCoverageUnknown`, `pendingCandidateSites`, `unattributedSitesPending`, `traversalTruncated`（基线；扩预算后移除），无 `dynamicDispatch`（owner 无 bases）
  - FFI 采样：`failedFiles`, `ffiBindingIncomplete`, `ffiCangjieNodeBudgetExhausted`, `ffiIndexLimited`（部分含 `pendingCandidateSites`）
- 诊断原文/完整响应均保存在 `/tmp/codelattice-real-validation-20261216/out/` 与 `out/mcp/`。

---

## 9. 确定 bug、覆盖限制、无法判断项

> 以下所有问题的 binary 均为 `/Users/jiangxuanyang/Desktop/codelattice/target/debug/codelattice`，SHA-256 `5669e67f6298b488722d2d61e938cb91b4a4b5acdb7c84f6911e9d25e9176bda`；真实仓 HEAD `23543a6037d8d364820441dc8ee57686dc29e00f`，branch `main`。除特别说明外 root 均为 `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`，language `cangjie`，查询为 MCP stdio。

### 9.1 确定性 Bug（可稳定复现）

#### P1. 三个 named-optional-arg 调用点未进入任何证据桶，且无 gap 披露

- **查询参数**：`{"root":"/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui","language":"cangjie","mode":"impact","symbol":"sym:src/composable_ui_window.cj:Function:CjguiComposableUiWindow.bindRangeTextSession#6","compact":false,"change":"signature"}`；另 `mode=callers,name=<id>,pendingOnly=true` 及 `unboundOnly=true` 分页全量。
- **真实位置**：`src/composable_ui_source_handoff_test.cj:1145`、`:1185`、`:2490`（`window.bindRangeTextSession(..., materializeLimit: 8/512)`）。
- **实际输出**：这三条只在 baseline 图 caller 节点的 `unresolvedCalls` 中存在（`argumentCount=8`, `argumentFormUnknown=true`, `unboundGroup=496`, `candidateCount=0`, reason `receiver_unknown`）；目标 `arity=6`, `unboundGroup=496`；目标 impact 返回 confirmed 0/candidate 4/unattributed 89/excluded 1，`gaps` 无 arity/参数匹配项；三行未出现在 pendingCallers、unattributed pages 或 excluded。
- **独立预期**：接收者静态为 `CjguiComposableUiWindow`（`sourceHandoffWindow` 返回类型显式声明），应进入 candidate/unattributed（或至少进入显式“可选参数/arity 未匹配”覆盖率缺口）；不应静默消失。
- **可稳定复现**：是；重复查询与全量分页均相同（raw: `out/mcp/impact-primary-compact-false-all.json`、`out/oracle-comparison.txt`）。

#### P2. 零参数 Cangjie FFI 签名解析失败（合法定宽标量被标为 unsupported）

- **查询参数**：`{"root":"/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui","language":"cangjie","mode":"impact","symbol":"sym:src/composable_ui_animation.cj:Function:cjgui_macos_reduce_motion_enabled#0","compact":false,"change":"signature"}`。
- **真实位置**：`src/composable_ui_animation.cj:14` `foreign func cjgui_macos_reduce_motion_enabled(): Int32`；实际 native header `native/cjgui_native_bridge.h:613`、definition `native/cjgui_macos_system_preferences.m:15`。
- **实际输出**：`ffi.bindings[0]`：`direction=cj_to_native`、`status=unverified`、`signature=null`、`reason="unsupported Cangjie signature"`、`nativeFacts=[]`；`ffi.status=unverified`；gaps 含 FFI budget/IndexLimited。签名解析在 `()` 空参数列表分支出错（`split(',')` 产生空段），所以还没能进入 native 发现阶段。
- **独立预期**：无参数 + 返回 `Int32` 属于定宽标量形态；至少应解析出 `i32()` 签名并继续 header/definition 核对（即使因 native 文件预算仍不能 confirmed，也不应是“unsupported signature”）。
- **可稳定复现**：是；查询单独复现（raw: `out/mcp/impact-ffi_scalar-all.json`）。

#### P3. FFI 扫描预算与 partial-parse 归因导致所有真实自动绑定不可确认

- **查询参数**：`{"root":"/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui","language":"cangjie","mode":"impact","symbol":"sym:src/composable_ui_platform_state.cj:Function:cjgui_macos_window_visible#1","compact":false,"change":"signature"}`（另查 `...minimized#1`、`CjguiAsyncMultilineMeasurePoll#3`、`CjguiInternalPointerCaptureContinuationOffer`、`cjgui_internal_begin_source_view#11`）。
- **真实位置**：`src/composable_ui_platform_state.cj:380`（`foreign func cjgui_macos_window_visible(windowNumber: Int64): Int32`）；实际 header/definition 位于 `native/cjgui_native_bridge.h:634` / `native/cjgui_macos_system_preferences.m:108`；扫描到的 partial-parse 文件位于 `platforms/ohos/host_main/cjgui_host_appearance.h` 等。
- **实际输出**：
  - FFI gaps：`ffiCangjieNodeBudgetExhausted{limitNodes:64,totalNodes:745}`（blocking）、`ffiNativeFileBudgetExhausted{limitFiles:64}`（nonblocking）、`ffiIndexLimited`（blocking）；nativeFacts=[], header=null, definition=null。
  - `ffi.bindings[0]` signature 已识别 `i32(i64)`，但 reason 为 `native probe rejected: platforms/ohos/host_main/cjgui_host_appearance.h: partial parse...; platforms/ohos/host_main/cjgui_host_arkts_rules.h: partial parse...`；`ffi.status=unverified`。
  - 只读复算 `discover_native`：在 64 个文件上限处停在 `platforms/ohos/host_main/cjgui_host_entry_table.cpp`，扫描集全为 OHOS/Windows/probe，**根 `native/` 目录 0 文件**；实际 native 文件 636 个（15.27MB）。
  - 64 名之后 @C export（`cjgui_internal_begin_source_view#11`，`src/composable_ui_window_source_opening.cj:25`）返回 `ffi.bindings=[]`，cjToNative/nativeToCj 均 0。
- **独立预期**：扫描应至少覆盖当前项目根 `native/` 的 header/definition，或明确暴露“native/ 未扫描”的独立缺口；单个无关 header 的 partial parse 不应让所有绑定 reason 被同一错误覆盖；64 节点截断应保证剩余目标可解释；目前支持的真实 scalar 无法获得 confirmed 绑定。
- **可稳定复现**：是；FFI 输出确定性相同；`ffiDiscoveryReplica` 与工具 gap/错误路径一致（raw: `out/mcp/impact-ffi_supported_visible.json`、`out/mcp/impact-ffi_export_beyond64.json`、`out/ffi-discovery-replica.txt`、`out/native-file-counts.txt`）。

#### P4. `platform` 查询参数不筛选证据计数/缺口/风险

- **查询参数**：同一 primary/lifecycle 及 `platform_win`/`platform_nonwin` 目标分别执行 `{"root":".../runtime/cjgui","language":"cangjie","mode":"impact","symbol":"<id>","compact":false,"change":"signature","platform":"all"}` 和 `"Linux"` / `"Windows"` / `"macOS"`。
- **真实位置**：primary `src/composable_ui_window.cj:2446`；macOS-only 6 个调用点如 `src/composable_ui_source_handoff_test.cj:3556`、`src/composable_ui_window_native_lifetime_test.cj:174`、`src/composable_ui_window_text_binding_reentry_test.cj:111,144,442,464`；platform target 条件 `src/composable_ui_window.cj:12,19`。
- **实际输出**：四个平台值返回的 confirmed/candidate/unattributed/excluded、groups、byPlatform、gaps、risk、coverage/review/decision 完全一致；只有 `snapshot.platform`（和 impactReport `platform` 标签/字节长度）变化。primary 的 6 个 `@When[os == "macOS"]` 调用点仍在总 unattributed 89 中计入 `platform=Linux`/`Windows` 的查询。
- **独立预期**：若 `platform` 参数表示平台视图，Linux/Windows 查询应过滤平台不相交/仅 macOS 的源码调用点（或显式说明参数仅用于报告标签，不做过滤）；目前输出易被读作该平台的全量证据。
- **可稳定复现**：是；`phase2_queries.json`、`phase3_domains.json` 及 `out/mcp/impact-*-{all,Linux,Windows,macOS}.json`。

### 9.2 覆盖限制（保守或已披露缺口；不是误确认）

| # | 限制/问题 | 真实位置与查询 | 实际输出 vs 独立预期 | 可复现 |
|---|-----------|----------------|----------------------|--------|
| C1 | `os != "..."` 条件被标 unknown；简单双平台 `@When[os != "Windows"]` 也未确认 | `src/composable_ui_window.cj:19`；`platform_nonwin` 查询参数同 §6.1 | target `platform=unknown`，gap `targetPlatformConditionUnknown`(blocking)，candidate 1 `ambiguous_definition`；预期 `os != "Windows"` 至少可推导 Windows 补集（Linux/macOS），或至少明确白名单不支持；当前保守不误确认。 | 是 |
| C2 | 非 os `@When`（如 `cjgui_ohos_slider_capture`）保持 unknown，属白名单限制但真实项目大量使用 | `src/runtime_renderer_text_geometry.cj:135,147`；`src` 中 57 + 33 处该变量条件 | `targetPlatformConditionUnknown`；candidate 1；独立预期是白名单无法求值，保持 unknown 合理，但不能确认相关平台调用。 | 是 |
| C3 | 方法确认极保守：103 个静态可确定 public 调用，confirmed=0；局部构造器/显式返回类型未传播；owner 有 interface bases 就标 `dynamicDispatch` | primary ID；`data/impact-primary-*`；graph 目标 owner `CjguiComposableUiWindow` 有 8 个 declared bases（`src/composable_ui_window.cj:22`），candidate receiver 已解析为 `CjguiComposableUiWindow` 仍 candidate | confirmed0/candidate4/unattr89；独立 oracle 103 public 调用 receiver 类型均静态可确定；无 false confirm，但漏确认 103 且 3 个 named-arg 静默漏；`dynamicDispatch` 因 bases 触发，偏保守。 | 是 |
| C4 | 两个 parse 失败文件导致 `analysis.complete=false`；`composable_ui_modal_return_test.cj` 7 个 direct 调用缺失（文件级 gap 已披露） | failedFiles 文件 `src/composable_ui_ui_document_test.cj:91:57`、`src/composable_ui_modal_return_test.cj:173:54`；`modal_return_test.cj:173,196,227,308,366,394,417` | 目标 evidence 无这 7 个 site；gap failedFiles count=2 examples 列文件；独立 oracle 认为 7 个静态 public 调用应被计入或显式列为 skipped call；当前文件级披露、调用级未列。 | 是 |
| C5 | 测试选择显示上限 8 文件/文件内 evidence 有界，无分页；5 个测试文件只在 total 中；modal 文件因 parse 失败遗漏 | `tests.totalTestFiles=13` vs `files.len=8`；primary tests.files 见 §7；modal 文件缺失 | 独立 oracle 14 个测试文件有调用；工具 13 个含全部可解析测试文件，但报告只显示 8，`source_handoff` evidenceCount 51 vs 54（受 P1 影响）；`tests.truncated=true` 但无 `tests.files` 续查入口。 | 是 |
| C6 | 默认 scope 只分析 `src`（956/2592 `.cj`），排除 `shared_operation_core`、examples、templates、probe、platforms、native、snapshot/artifacts | baseline analyze `discoveredFiles=956`；inventory by_top；`scope-contract.txt` | 默认结果不覆盖 path dependency `shared_operation_core`（42 `.cj`）及任何 examples/templates/OHOS snapshot/SDK/evidence 副本；独立预期是若项目依赖 SDK 需单独分析/workspace，当前结果不能代表全仓。 | 是 |
| C7 | FFI 只接受极小标量子集（`Int32`/`Int64`/`UInt32`）且不支持指针/结构体/`UInt64`；真实 FFI 大量使用 `UInt64`/指针 | `CjguiAsyncMultilineMeasurePoll`（`src/async_multiline_measure.cj:29`）pointer; `@C struct`（`src/composable_ui_mac_text_continuation.cj:5`）；`src` 745 FFI 节点 | 均为 `unsupported Cangjie signature`、unverified；无 confirmed 误确认，但覆盖率极低。 | 是 |
| C8 | 默认图遍历 `limit=50` 对 lifecycle 触发 `traversalTruncated`；`CODELATTICE_GRAPH_MAX_VISITED/QUEUE` 不是此 limit 的唯一来源 | lifecycle full impact：`traversalTruncated=true, impactedNodeCount=26`；扩 `limit=200` 后 27 / false | 基线保留 gap；扩预算 (`limit=200`) 见 §8.2，报告字节 7088→6967、risk/coverage 不变；属于默认显示/遍历上限，不是图的语义缺失。 | 是 |
| C9 | 生成文件无 manifest/header/spec，`generated.status=not_configured`、无 gap；默认 scope 不包含 `platforms/ohos/snapshot` 等副本 | `src/composable_ui_generated.cj`（210,886B，167 symbols）；查询 `CjguiGeneratedUiStructureHolder.beginCandidateRefresh` | 未猜来源（好），但也没有文件名/内容级“generated-like file, provenance unknown”gap；消费者 10 confirmed 只来自普通 CALLS；SDK snapshot/artifacts 未进入默认分析；没有显式 provenance 时无法判断生成文件与其 spec/generator 关系（见 §10）。 | 是 |
| C10 | 排除项展示上限 3 导致 lifecycle excluded total=4 只展示 3 条；无法逐条审计第 4 条 | lifecycle full impact `excludedSiteCount=4`，representatives 3 条均带 `receiver_owner_mismatch`；primary excluded1 完整可审计 | 已展示的 3 条有完整 evidence；第 4 条被 top3 限制隐藏；独立预期要么全部可审计或提供续查；当前只能看到计数。 | 是 |

### 9.3 无法判断项

1. **运行/编译语义**：没有运行 `cjc`/`cjpm build/test`/应用，不能证明任何 confirmed/CALLS 对应实际编译链接成功或运行时行为；`native/` 真实符号是否存在、链接是否成功未验证。
2. **FFI 真实 header/definition 匹配**：由于 P2/P3，采样 automatic 绑定未走到 header/definition 匹配；无法判断真实 `native/` 头文件声明是否与定义严格一致，也无法验证 header-only/static/internal/宏场景的实际表现（仅能从源码确认存在，不能从本轮工具输出确证）。
3. **真实 stale 变异**：只读授权禁止改真实 native mtime/内容，未做真实仓 stale 测试；本轮 `snapshotCurrent=true` 只说明当前静态 snapshot 自洽，不等于跨工作树变更处置已验证。
4. **生成来源**：`src/composable_ui_generated.cj` 未找到显式 manifest/受控文件头/spec/generator；无法判断是否存在仓外生成器，或其真实 provenance；`src/generated_rules/` 与 `scripts/macos_static_codegen.py` 不是该文件的明确生成链。
5. **默认范围外影响**：`shared_operation_core`、examples/templates/probe、platforms/ohos/snapshot、platforms/linux/evidence、native 等不在默认单项目分析范围内；无法判断这些副本/消费者对本目标的影响，不能把分片/默认范围结果拼成“全仓完整”。
6. **人工未知 receiver**：本次默认 `src` 内 104 个调用均可从源码显式类型/构造/返回值注释确定静态目标，未发现动态/人工无法判断者；但这不是编译器类型检查，且仓库其他默认范围外文件未做人工 oracle。

---

## 10. 是否具备进入生产晋级验证的条件

**结论：目前不具备进入生产晋级验证条件（建议继续停留在真实只读观察/修复前阶段）。**

阻断项（均已在 §9 给出可复现证据）：

1. **P1 静默遗漏**：真实目标 `bindRangeTextSession` 有 103 个静态 public 调用，工具 confirmed=0、保守覆盖 93/103=90.3%，且 3 个 named-optional-arg 调用既不在任何证据桶也无 gap 披露；这会在生产影响判断中产生不可见漏报。
2. **P2/P3 FFI 不可用**：零参数 scalar 签名解析失败；64 文件/64 节点硬预算未扫描根 `native/` 目录且 partial-parse 污染所有绑定，真实 FFI 全部 unverified，无法满足生产所需的外部 native 证据。
3. **P4 平台查询误导**：`platform=Linux/Windows/macOS` 仅改标签不过滤；真实仓有 6 个 macOS-only 调用点；平台条件含大量 `os !=` / 非 os cfg 被标 unknown；需要明确平台过滤契约后再做平台影响门禁。
4. **测试选择不完整**：parse 失败文件 `modal_return_test.cj` 的 7 个 direct 测试调用缺失，`tests.files` 展示上限隐藏 5 个测试文件且 `source_handoff_test.cj` evidence 少 3 条；没有测试命令配置，不能给出可执行门禁。
5. **性能/资源**：真实项目 MCP cold 64.6s、persistent-restart 首个 full impact 29.1s、热 impact p50 369.8ms/p95 388.7ms，CLI baseline 峰值 RSS 1,405 MiB、MCP 进程树峰值约 1,400 MiB；即使 hot 可接受，重启重载成本高，且 unbound 分页约 2.3s/页（8 页 ~19s），需要性能门限决策。
6. **范围/生成来源不透明**：默认只覆盖 `src`，未覆盖 path dependency `shared_operation_core`、examples/templates/probe、platforms snapshot/evidence 与 native 副本；生成文件无 manifest/header provenance；任何“全仓完整/生成代码安全”结论都还不能成立。

**正向可确认的部分（可继续保留为保守能力）：**

- 没有观察到任何 false confirmed（0 confirmed 中误确认 0）；候选/未归属/排除桶语义互斥且不把未归属冒充调用者；排除项（可见部分）带可审计证据。
- 复杂 `@When` 条件（含非 os 变量）未被错误确认，诚实保持 unknown；简单平台条件未出现单平台冒充全局确认。
- 分页 8 页×89 条与 pending 2 页×4 条均无重复、无 stale_cursor 误报；report 均低于 12,288 B 预算且 tokenizer 明确未测量；显式 `limit=200` 对照可验证并保留默认截断证据。
- 真实仓分析前后 `git status --short` 逐行一致，未写入真实业务仓；所有缓存/输出均限制在 `/tmp/codelattice-real-validation-20261216/`。

---

## 11. 第三轮修复与真实只读复验（Closure，2026-12-16）

> 本节追加记录第三轮工作包 A–D 的修复与复验；§10 是修复前基线结论，历史保留不删。
> 原始输出：`/tmp/codelattice-real-validation-r3-final2-20261216/`（`out/validation.json`、`out/mcp/`、`out/analyze.json`、`logs/`、`probe/`）。
> 静态分析不等同于编译、链接、测试执行或运行时证明；以下结论保持 static-only。

### 11.1 约束与真实仓状态

- 本轮只改 CodeLattice 源码、fixtures、scripts 和 docs；保留既有未提交工作，未 reset/checkout/clean；未修改真实业务仓、未运行 `cjc`/`cjpm`、未执行生成器、未提交/推送、未安装/promote、未重启生产 MCP。
- **真实仓外部变化说明**：原始基线（§2）HEAD 为 `23543a6037d8d364820441dc8ee57686dc29e00f`（109 行 dirty）。本轮进行期间真实仓在外部发生了新提交（观察到 `b4bb751a`、`edfb8d53`、`75bdb91b` 等），工作树 dirty 行数变化到 77 行；这些变化不是 CodeLattice 写入。未做任何还原操作。第三轮最终复验固定并记录当时 HEAD：`75bdb91be2ed689119eb0d243f9474efe911eb0b`，branch `main`，`git status --short` 77 行 / SHA-256 `e4aff7b0d6a8afc64caa94106ea584888971f25d06f1e32f0a7b28c27985c4d8`；脚本结束时 HEAD 与 status **完全一致**（`headUnchanged=true`、`statusIdentical=true`）。
- 复验使用的开发版 binary SHA-256：`a078763b74ef1863a9d848e41148a0080ff3f47faf75e1c84a78438c906a6911`；使用全新隔离 HOME/cache，未复用旧 binary 结果冒充修复后结果。
- 真实项目 oracle 仍为 104 个 `bindRangeTextSession` 调用点（public 103 + lifecycle 1）。

### 11.2 第三轮修复摘要

1. **工作包 A — named/default 参数不静默丢弃**
   - `crates/cli/src/mcp_server/call_evidence.rs`：新增 `target_has_named_or_default`、`argument_form_known`、`argument_matching`、`arity_compatible`；candidate/unattributed/pending 输出 `argumentMatching`；仅在 argument form 与 target arity 都可证明（无 `argumentFormUnknown`、target 无 named/default 参数）时才把 arity 不一致放入 `excluded`；固定 arity 负例继续保留 excluded。
   - `crates/cangjie/src/extractors/references/evidence.rs`：`:`/`inout` 形态标记 `argumentFormUnknown=true` 与 `argumentMatching=unknown_named_or_default`；`graph/package_calls.rs` 的 `unboundGroup` 对 `argumentFormUnknown` 站点同样分组。
   - 测试：`named_default_argument_sites_are_not_silently_dropped` 覆盖全部桶/分页/排除负例并状态转为 GREEN；真实 3 个 named 调用点 1145/1185/2490 均以 `unknown_named_or_default` 可检索，source_handoff evidence 51→54，且未进入 confirmed CALLS。

2. **工作包 B — 三值平台视图与过滤**
   - `crates/cangjie/src/extractors/platform.rs` 与 `crates/cli/src/mcp_server/call_evidence.rs`：`PlatformTruth{True,False,Unknown}` + 三值 `==`/`!=`/`&&`/`||`/括号求值；非 os 原子保持 Unknown；`all` 不枚举补集；真实过滤将不适用站点放入独立 `platformFilteredOut`（包含 counts/groups/byPlatform/sites），不混入 receiver/signature excluded；目标不适用输出 `targetNotApplicableOnPlatform` 且调用方/possibleCallerIds 清零；目标 unknown 输出 `targetPlatformConditionUnknown`；tests 收集也过滤并保留 gap。
   - `unbound.rs`/`review_evidence.rs` 支持 pending/unbound 平台过滤和 cursor；`review_view.rs`/`review_pages.rs`/`daily.rs`/`impact_report.rs` 的 compact 路径裁剪空平台对象以保持决策卡片预算；平台条件绑定 cursor（跨平台复用返回 stale_cursor）。
   - 真实复验：primary all 为 0/4/92/1 + parseFailed7；Linux/Windows 为 0/4/86/1 + filtered6（6 个 macOS-only 测试点），macOS 为 0/4/92/1；`win_only` 目标 Windows candidate1、Linux/macOS targetNA=true 且无调用方；`non_windows`（`os != "Windows"`）Linux/macOS candidate1、Windows targetNA=true；非 os 条件 target 在各平台均保留 `targetPlatformConditionUnknown`；tests/unbound 跨平台 cursor 均拒绝 `stale_cursor`。

3. **工作包 C — FFI 零参数、发现角色预算与 partial-parse 隔离**
   - `crates/cli/src/native_bindings.rs`：`signature` 支持仓颉空参数 `i32()`、C/ObjC 仅显式 `(void)` 视为零参数（裸 `()` 不证明），指针/结构体/别名/未知返回保持 unsupported；`native_index` 按目标名称隔离 partial parse，干净声明仍可核验，目标 token 落入 ERROR/MISSING 或目标声明受影响时给出可定位 name_error；标准 include guard/`__cplusplus` 包装视为透明（其他条件编译仍阻断）。
   - `crates/cli/src/mcp_server/ffi_index.rs`：角色优先 `declared_ffi_path → project_native → project_root`，排除 examples/templates/probe/platforms/artifacts/shared_operation_core/临时 consumer 并输出角色/排除原因/文件数；预算可配（默认 512 文件/16MiB/4096 FFI 节点/256KiB manifest，env 可调）且输出 budget/ffiNodesTotal/ffiNodesPrepared；主扫描不完整输出独立 blocking gap；按需目标验证可越过 64 节点（747 FFI 节点下 `beyond64` 目标仍可确认），不预建全笛卡尔积；无关 parse error 进入非阻塞 diagnostics，目标相关 parse error 阻断。
   - 测试：`ffi_zero_arg_signature_and_parse_error_isolation`、`ffi_partial_parse_same_file_isolates_unrelated_errors_and_still_blocks_target`、`ffi_role_priority_excludes_examples_and_supports_declared_path`、`ffi_target_beyond_64_nodes_is_verified_on_demand`、`ffi_native_budget_truncation_has_blocking_gap` 全部通过。
   - 真实复验：`cjgui_macos_reduce_motion_enabled` → confirmed `i32()`（header `native/cjgui_native_bridge.h:613`，definition `native/cjgui_macos_system_preferences.m:15`）；`cjgui_macos_window_visible` → confirmed `i32(i64)`（header `:634`，definition `:108`），虽有 91 个 unrelated partial-parse fileError diagnostics 仍不被毒化；指针 `CjguiAsyncMultilineMeasurePoll` 与 struct `CjguiInternalPointerCaptureContinuationOffer` 保持 unverified（`unsupported Cangjie signature`）；`cjgui_native_bridge_shader_function_missing_classify`（越过 64 节点）→ confirmed `i32()`（header `:891`，definition `native/cjgui_macos_bridge_programs.m:1205`）；scan：`declared_ffi_path` `native/lib` 0 files（reason 保留），`project_native` 275/275 scanned（4,603,815 bytes），`project_root` 0，excluded 362（examples1/probe9/platforms352 等），budget `{maxNativeFiles:512,maxTotalBytes:16777216,maxFfiNodes:4096,maxManifestBytes:262144}`；`runtimeVerified=false`、`macroExpansion=false`、`staticOnly=true`，未声称链接成功。

4. **工作包 D — parse 失败可见性与测试/证据分页**
   - `crates/cangjie/src/graph/syntax_fallback.rs`（新增）+ `graph/pipeline.rs`/`graph.rs`：有界纯文本 syntax-only 扫描（跳过注释/字符串/声明），输出 `syntaxOnlyCallSites`（`basis=parse_failed_syntax_only`、`parseFailed=true`、`confirmed=false`、`receiverInferred=false`），不产生 CALLS/节点，保留 failedFiles/gap；集成测试 `parse_failed_file_exposes_bounded_syntax_only_call_sites_and_keeps_gap` 通过。
   - `call_evidence.rs`/`review_evidence.rs`/`mcp_server.rs`：输出 `parseFailedSiteCount`、`unverifiedCallSites`，测试选择支持 `testsPage/testsPageSize/testsCursor` 与 `testFile/testEvidencePage/testEvidencePageSize/testEvidenceCursor`（复用现有 change_review facade 参数，不新增顶层 MCP 工具）；cursor 绑定 snapshot/schema/language/platform/target/页大小/文件；parse-failed test 文件无匹配语法点时进入 `tests.unverifiedFiles`；`tests.commands` 在无显式配置时保持空数组。
   - 测试：`parse_failed_syntax_sites_and_tests_pagination_are_complete_and_cursor_bound` 覆盖分页/游标/parse-failed fallback；真实结果：tests 14 个文件 2 页取全；modal 7 条语法-only 调用（173/196/227/308/366/394/417）2 页取全且全部 `confirmed=false`；source_handoff 54 条证据 11 页取全、唯一位置 54（含 1145/1185/2490）；`ui_document_test.cj` 通过 `tests.unverifiedFiles` 显式列出（basis `parse_failed_unverified`，syntaxOnlySites=0）；`tests.commandBasis=no_explicit_test_configuration`、`commands=[]`、`commandsExecuted=false`。

### 11.3 真实只读复验对照（修复前 §4–§8 → 第三轮）

| 项 | 修复前基线 | 第三轮（binary `a078763b…`，HEAD `75bdb91b…`） |
|----|------------|---------------------------------------------|
| public target 计数 | confirmed0/candidate4/unattr89/excluded1；tests total13 | confirmed0/candidate4/unattr92/excluded1 + parseFailed7；active 96/103 + 7 explicit parse-failed = 103/103 |
| public 104 oracle 去向 | 89 active + 4 candidate +1 excluded；modal 7 缺失 | public 103：4 candidate +92 unattributed +7 parse-failed syntax-only（全部显式）；lifecycle 1：explicit excluded / lifecycle target candidate1；无静默缺失 |
| named/default 3 站点 | 不在任何桶/无 gap | source_handoff 1145/1185/2490 均在 unbound 分页且 `argumentMatching=unknown_named_or_default`；evidence 51→54 |
| tests files/evidence | files 上限 8 隐藏 5 个；source_handoff 51；modal 缺失 | files 14 个 2 页取全；source_handoff 54 条 11 页取全；modal 7 条 2 页取全（syntax-only）；ui_document 在 unverifiedFiles；commands=[] |
| 平台过滤 | platform 参数仅改标签；Linux/Windows 仍含 6 个 macOS-only；os!= 未知 | Linux/Windows unattr86 + filtered6（6 个 macOS-only 独立列出），macOS/all unattr92；all 不枚举补集；targetNA/unknown 显式；跨平台 tests/unbound cursor `stale_cursor` |
| FFI scalar | reduce_motion unverified（signature null；64 文件/64 节点预算缺口；partial parse 污染） | reduce_motion confirmed `i32()`（header `native_bridge.h:613`，def `system_preferences.m:15`）；window_visible confirmed `i32(i64)`（header `:634`，def `:108`）；91 个 parse diagnostics 隔离不毒化 |
| FFI 复杂/beyond64/扫描 | 无目标确认；无根 native 扫描 | pointer/struct unverified（unsupported sig）；shader beyond64 confirmed `i32()`（header `:891`，def `bridge_programs.m:1205`）；scan 275/275 project_native，excluded 362，budget 4096 nodes / 512 files；`runtimeVerified=false` |
| graph integrity | baseline dangling 0（旧图） | CLI analyze：nodes 18,903 / edges 34,102 / CALLS 10,144 / dangling CALLS **0** / callsToPrimaryTarget **0**；failedFiles 2（两个真实 parse 失败仍保留 gap，analysisComplete=false） |
| cold search / RSS | 64,587.7 ms；tree 1400.0 MiB / single 1380.5 MiB | 45,748.3 ms；tree 1402.6 MiB / single 1382.7 MiB |
| persistent restart | 29,117.7 ms；RSS ~739.2 MiB | 5,159.5 ms；RSS 734.6 MiB；persistent hit |
| hot impact 9x | p50 369.8 / p95 388.7 ms | p50 373.2 / p95 421.0 ms；RSS 735.4 MiB |
| CLI analyze | 35,313.7 ms；RSS 1405.0 MiB | 9,864.2 ms；RSS 1,104.1 MiB（同机隔离；节点数因真实仓外部变化略增） |
| tests/unbound 分页 | unbound 8 页 ~2.3s/页；无 tests 分页 | unbound 8 页 2.24–2.58s/页；tests 2 页 0.50s；source_handoff 11 页 0.48–0.53s/页 |
| 生成代码 | `generated.status=not_configured`，无 gap | 同左（不猜 provenance；`not_configured`, gaps=[]） |
| 静态范围/限制 | 仅 `src` 958 文件；范围外未覆盖 | 仍仅默认 `src`（958 source files）；`shared_operation_core`/examples/templates/probe/platforms snapshot/evidence/native 不纳入默认；`failedFiles`/`reviewRequired=true`/`decisionStatus=needs_review` 仍显式；不声称全仓、编译、链接或运行时证明 |

### 11.4 第三轮验证门禁

- `cargo fmt --check`、`git diff --check`：clean。
- `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie --no-fail-fast`：全部 target 通过（0 failed，1 ignored 既有 ignored）。
- `cargo test -p gitnexus-rust-core-cli --lib --tests --features "tree-sitter-cangjie,tree-sitter-arkts,tree-sitter-typescript,tree-sitter-javascript,tree-sitter-c,tree-sitter-cpp,tree-sitter-python,tree-sitter-objc" --no-fail-fast`：全部通过（含 `bridge_roundtrip` 26、`cangjie_editor_regressions` 5、`mcp_server` 全量、`call_evidence_report`）。
- 等效 full workspace gate：`NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost cargo test --workspace --all-features --no-fail-fast` exit 0；不带 NO_PROXY 时仅 understanding-gateway 的 one real-socket SSE 测试因环境代理返回 502（设置 NO_PROXY 后同一测试通过，非源码失败）；默认 features 下 workspace 的 `review_regressions` 因 Cangjie feature 未启用而失败，已由上面的全语言 feature 测试覆盖。
- 三份 dev-query 脚本：`dev-query-owner.py`、`dev-query-unbound.py`、`dev-query-multilang.py` 均 exit 0；owner 分页 <7000 B、multilang compact 最大 19,981 B (<20,000)、Cangjie/多语言/overload/兼容性断言全通过。
- `scripts/codelattice-precommit-check.sh`：exit 0（fmt/diff、productization_commands、mcp_server、两个 smoke、native detect-changes 全部完成）；detect-changes 报告 risk **critical**（26 tracked + 37 untracked = 63 files、100 changed symbols、19 affected projects），这是 `mcp_server.rs` /跨仓依赖扇出的结构性 high/critical 提醒，按 AGENTS.md 在提交前警示；本轮未提交/未推送。
- `python3 scripts/scale-call-evidence.py --files 10000`：`completed=true`；cold analysis 49,481.8 ms；impact cold first 1,250.0 ms；hot p50 1,204.8 / p95 1,314.3 ms；report 7,690 B（limit 12,288）；confirmed9950 / unattributed50；restart persistent hit 2,004.2 ms / peak RSS 305.1 MiB；changedSymbols 12 页 300=300 唯一且 cursor stale 拒绝；peak RSS process1 589.9 MiB；预算/取消/改源降级按预期。
- 真实仓只读性：分析前后 HEAD 与 `git status --short` 完全一致（hash 相同）；所有临时/输出均写入 `/tmp/codelattice-real-validation-r3-final2-20261216/`，未写入真实业务仓。

### 11.5 第三轮结论

- 第三轮判据在当前真实仓 HEAD（`75bdb91b…`，只读观察窗口内）均得到真实输出证据：named/default 不再静默丢弃；public 103 调用均显式（96 active + 7 parse-failed syntax-only），104 oracle 全部有去向；平台过滤、tests/evidence 分页和 cursor 绑定生效；FFI 零参数与受支持标量到达真实 header/definition 核验且复杂形态保持 unverified；无关 partial parse 不毒化其他目标；无 false confirmed、无 dangling CALLS。
- 仍保留的诚实限制：默认 scope 仅 `src`，不覆盖 `shared_operation_core`、examples/templates/probe、platforms snapshot/evidence/native 副本；静态分析不是编译/链接/测试/运行证明；两个真实 parse 失败仍使 `analysisComplete=false` 并保留 blocking gap（7 个 modal 调用仅 syntax-only/unverified，未生成 confirmed）；目标 owner 有 interface bases 时动态分派仍保守 candidate；未创建任何测试配置、未生成测试命令；未访问默认范围外 oracle。是否晋级生产仍由 owner 决策；本轮未 commit/push/install/restart。
