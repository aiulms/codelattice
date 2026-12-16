# 公共符号调用证据、影响报告、FFI 与规模预算 —— 预检与执行卡

日期：2026-12-16
类型：preflight + execution card（实施前冻结；完成后在本文件追加收尾证据）
基线：`1a53e3d0` + 当前工作树未提交用户改动（owner / unbound / multilang 等 19 个已改文件 + 新增文件）。所有既有改动保留，不 reset / checkout / clean。

## 1. 预检结论（基于源码核实）

- `crates/cangjie/src/graph/package_calls.rs`：自由函数在绑定唯一、签名/参数无未知、失败文件不冲突时产出 CALLS；显式 receiver 方法调用只生成候选（`dispatch=unverified`），无论类型是否来自显式声明都不发 CALLS。
- `crates/cli/src/mcp_server/review_evidence.rs`：confirmed、pending、receiverCoverageUnknown 在 `counts_page` 中分散计算；`fanIn` 只表示入向 CALLS 边；`risk` 是计数/覆盖启发式。
- `crates/cli/src/mcp_server/unbound.rs`：同包同名同参数个数位置仅导航，不参与 fanIn/风险；同名函数写出返回类型仅用于排序。
- `crates/cli/src/mcp_server.rs`：`handle_impact_preview` 已有 risk/fanIn/impactMetrics/reviewFocus；`testFiles` 只从已遍历节点按路径模式挑选，不是测试选择器；BFS 深度≤3、节点上限受 `limit` 约束但无显式队列/访问预算与截断诊断。
- `@When`：`evidence.rs::conditions` 只保存原始 `condition` 文本，无白名单求值、无条件交集；`extendDefinition` 注解未纳入条件收集。
- FFI：`bindings.json` + `native_bindings.rs` 仅人工窄范围核验，且仅在 cangjie+c+cpp+objc+arkts 全 feature 下编译；无自动 foreign↔native 索引、无双向影响投影、无跨语言缓存身份。
- 生成代码：无 manifest/文件头溯源；SDK snapshot/artifacts 无角色判定。
- 巨量文件：`pipeline.rs::parse_file` 直接 `read_to_string`，无单文件/总读取预算；`source_windows` 有 6MB/32MB 上限，`read_source_snippet` 无大小准入；候选预算 8MiB 静默丢弃 `indexOnlyIds` 而不标记不完整；遍历/候选扫描无复核预算诊断。
- 既有契约测试：`crates/cangjie/tests/call_edges.rs` 固定 editor-analysis-regression 只有 2 条 CALLS（其中 `value.method()` 因旧保守策略无 CALLS）；实现安全方法确认后该测试需按新契约更新并保留负例。`platform_identity.rs` 固定自由函数条件声明保守行为，本卡保持其不变。

## 2. 影响分析

CodeGraph explore 与源码核对显示：
- `package_calls::resolve`：HIGH（Cangjie 图 CALLS/候选/反向索引唯一汇合点，影响 cangjie 集成测试、CLI inspect/graph、MCP GraphView）。
- `evidence::Evidence` / `conditions` / `receiver`：MEDIUM–HIGH（facts 进入文件事实缓存与图节点属性；改 facts 形状需提升 cangjie facts 缓存版本）。
- `GraphView::build` / `review_evidence::counts` / `handle_impact_preview`：HIGH（MCP 全部查询门面与 WebUI 快照共享；改动集中在新建模块与少量接线，保持旧字段兼容）。
- `mcp_server.rs`：ACTIVE single-file freeze。只做小接线，不追加顶层 handler/工具，不放报告组装逻辑；复杂逻辑全部进 `mcp_server/*.rs` 新小模块。
- 持久缓存 schema 需从 7 提升，Cangjie 文件事实版本从 `cj-files-5` 提升，防止旧语义复用。

## 3. 执行卡

### Write set（允许修改）

- `docs/plans/2026-12-16-call-evidence-impact-execution-card.md`
- `crates/cangjie/src/extractors/platform.rs`（新增）
- `crates/cangjie/src/extractors/mod.rs`
- `crates/cangjie/src/extractors/references/evidence.rs`
- `crates/cangjie/src/extractors/references/receiver.rs`
- `crates/cangjie/src/graph/method_calls.rs`（新增）
- `crates/cangjie/src/graph/package_calls.rs`
- `crates/cangjie/src/graph/pipeline.rs`
- `crates/cangjie/src/graph.rs`
- `crates/cli/src/mcp_server/call_evidence.rs`（新增）
- `crates/cli/src/mcp_server/impact_report.rs`（新增）
- `crates/cli/src/mcp_server/ffi_index.rs`（新增）
- `crates/cli/src/mcp_server/generated.rs`（新增）
- `crates/cli/src/mcp_server/cursor.rs`（新增）
- `crates/cli/src/mcp_server.rs`（仅接线 + 小预算参数）
- `crates/cli/src/mcp_server/review_evidence.rs`
- `crates/cli/src/mcp_server/review_pages.rs`
- `crates/cli/src/mcp_server/unbound.rs`
- `crates/cli/src/mcp_server/daily.rs`
- `crates/cli/src/mcp_server/ai_query.rs`
- `crates/cli/src/mcp_server/source_windows.rs`（如需预算诊断）
- `crates/cli/src/native_bindings.rs`（暴露受限探测 helper）
- `crates/cli/src/graph_projection.rs`（仅补新事实键投影，如需要）
- `crates/cli/src/cangjie_facts.rs`（缓存版本）
- `crates/cli/src/mcp_json_helpers.rs`（snippet 大小/行宽安全）
- `crates/cangjie/tests/call_evidence.rs`（新增）
- `crates/cangjie/tests/call_edges.rs`（方法确认契约更新 + 负例）
- `crates/cli/tests/call_evidence_report.rs`（新增）
- `fixtures/cangjie/call-evidence-*`（新增冻结 fixture/oracle）
- `scripts/scale-call-evidence.py`（新增可复现压力脚本）

### Forbidden set（禁止）

- 不修改 live CJGUI / cangjie / 其他业务仓；不做生产安装/promote；不重启用户 MCP；不 commit/push。
- 不手改 vendored `parser.c` / `grammar.json` / `grammar.js`，除非另立 vendoring 流程（本卡不需要）。
- 不新增顶层 MCP 工具；不改变六工具默认面。
- 不新增跨语言图边类型；FFI 关系只作为独立证据投影，不伪造 CALLS。
- 不做完整类型推断、trait solving、宏展开、任意 cfg/平台表达式求值；不凭其他语言经验猜测 Cangjie final/open/override 语义。
- 不把候选/未归属/排除伪装成 CALLS；不伪造 total（未知返回 null）；不把 UTF-8 字节数称 token。
- 不修改用户既有未提交文件（除本 write set 列出的合理接线）；不格式化无关文件。

### Stop-line（触发即停对应切片）

- 出现已知误确认（方法确认在动态分派/继承/重载/未知导入/失败文件下仍发边）→ 立即回撤该确认条件并改保守。
- 新增 CALLS 边出现 dangling endpoint 或旧自由函数 CALLS 行为退化。
- 旧/新缓存混用、跨 sourceFingerprint 复用 FFI/生成/调用证据。
- 报告或测试建议中出现无条件 LOW/无影响却存在 failedFiles/stale/截断/未覆盖平台。
- 预算耗尽后伪造精确 total 或随机 HashMap 前缀冒充完整结果。

## 4. 分阶段实施顺序

1. **A/B 核心**：平台白名单求值 → facts 元数据（modifiers/condition/platform）→ 安全方法确认 `method_calls.rs` → fixture/测试（含 RED→GREEN、@When 平台差异、悬空=0、bulk 样本）。
2. **A/C 统一证据与报告**：`call_evidence.rs` 统一模型（confirmed/candidate/unattributed/excluded/gap、fanInBasis、coverageStatus/reviewRequired/decisionStatus）→ `impact_report.rs` 一页报告 + 测试选择 + 大小预算 → 接入 impact/changed_symbols/symbol 门面（保留兼容字段）。
3. **D FFI/生成代码**：`ffi_index.rs` 自动+manifest 绑定、双向投影、同 fingerprint/失效校验；`generated.rs` manifest/受控文件头溯源、SDK 角色判定；接入报告与缓存身份。
4. **巨量文件/规模**：文件/总读取预算与诊断、候选/索引/遍历/页大小预算、snippet 安全、分页 cursor（fingerprint/参数/平台/schema 绑定）、合成压力脚本与可复现数据。
5. **验证与收尾**：RED/GREEN、分类对照、假空、平台差异、缓存重启/改源、大文件/预算、分页一致性、FFI 双向/失效、dangling=0、fmt/diff/test/precommit/detect-changes；记录未验证范围（真实 CJGUI 未访问）。

## 5. 验收映射

| 要求 | 落点 |
|------|------|
| 统一证据模型 schemaVersion | `call_evidence.rs` `schemaVersion: callEvidence.v1` |
| fanIn 兼容 + 口径 | `fanInBasis: confirmed_edges_only`, `confirmedCallerCount`, `pendingCallerSiteCount`, `unattributedSiteCount` |
| 分类不假空 | confirmed/candidate/unattributed/excluded 全链路 + oracle 假空测试 |
| 方法安全确认 | `method_calls.rs` 条件：显式可定位 receiver、唯一 owner/member/arity、可见性证明、无继承/open/override/未知分派、无未知条件/导入/失败冲突 |
| @When 平台 | `platform.rs` 白名单求值 + 条件交集 + 平台分组指标 |
| 一页报告 8 段 | `impact_report.rs` target/change/contract/snapshot/impact/tests/gaps/nextCall |
| 测试选择依据/命令 | `impact_report.rs` direct-confirmed/candidate-dependent/path-heuristic；仅 manifest/config 给命令 |
| FFI 双向/失效 | `ffi_index.rs` manifest + 自动唯一绑定、`.cj→native`/`native→.cj`、fingerprint/stamp 校验、无宏展开 |
| 生成代码/SDK | `generated.rs` manifest/受控文件头、file-level 无映射、role/surface 判定 |
| 巨量文件预算 | `pipeline.rs` 读取前准入 + failedFiles 诊断；候选/索引/遍历预算与 indexLimited；`cursor.rs` 分页绑定 |
| 确定性 | 全排序/有界 Top-K，HashMap 不直接决定输出顺序 |

---

# 收尾复核（Closure review，2026-12-16）

状态：实施与本地验证完成；未提交/未推送（按执行卡）。工作树原有用户改动（owner/unbound/multilang 等）保持不动，本轮只改 Write set 列出的文件；未访问 live CJGUI/cangjie 业务仓，未安装/重启生产 MCP。

## 1. 实际修改与架构

- **统一证据模型**：`crates/cli/src/mcp_server/call_evidence.rs`
  - `schemaVersion = callEvidence.v1`，统一聚合 confirmed / candidate / unattributed / excluded / coverage gaps。
  - 兼容字段 `fanIn` 保留，同时新增 `fanInBasis=confirmed_edges_only`、`confirmedCallerCount`、`confirmedCallerSymbolCount`、`pendingCallerSiteCount`、`unattributedSiteCount`、`excludedSiteCount`。
  - 每条可定位证据包含稳定 `siteId`、file/line/column、platform/condition JSON、basis/reason、declaration 引用、`truncated`/`indexLimited`。
  - 机器可读 `coverageStatus`（complete/partial/stale）、`reviewRequired`、`decisionStatus`；未处理缺口下禁止无条件 LOW（见 `handle_impact_preview` 最终抑制逻辑）。
  - `CallSiteIndex` 按成员名反向索引 unresolvedCalls（保存 Arc 引用 + offset，不复制站点），默认上限 65536（`CODELATTICE_CALL_SITE_LIMIT` 可配），超限显式 indexLimited/total=null。
  - 测试选择聚合 confirmed/candidate/unattributed 证据与 USE/ACCESS 等依赖边位置，区分 `direct-confirmed` / `candidate-dependent` / `path-or-manifest-heuristic`；仅 `codelattice.test.json` 显式配置才输出命令。
  - `compact_evidence` 为紧凑响应保留 legacy/平铺字段并避免重复嵌入完整大对象；完整内容由 `compact=false`/分页提供。
- **Cangjie 平台与安全方法确认**：
  - `crates/cangjie/src/extractors/platform.rs`（新增）：白名单求值 `os == "..."` + `&&`/`||`/括号；其他表达式保留原文并标记 Unknown；条件交集/并集/空集/未知分离；单元测试覆盖。
  - `crates/cangjie/src/extractors/references/evidence.rs`：新增 raw 条件求值结果（`platformStatus`/`platforms`）、`declaredModifiers`，并把 `extendDefinition` 注解纳入条件传播。
  - `crates/cangjie/src/graph/method_calls.rs`（新增）：安全确认条件（唯一可定位接收者类型、类型声明唯一且为无基类/非 open/abstract/sealed 的 class/struct、方法唯一且无 open/override/abstract/static/unsafe/const、固定参数形式/个数匹配、可见性证明、失败文件/缺失冲突阻断、平台白名单可求值）；按平台分区确认，支持同一调用点 Linux confirmed + `<other>` 残留候选；`<other>` 补集不能表达为有限平台时保持 residual，不冒充全局确认。
  - `crates/cangjie/src/graph/package_calls.rs`：接入显式 receiver 与直接 `this.member()` 确认；新增候选扫描预算（`CODELATTICE_CJ_CANDIDATE_SCAN_BUDGET`）/候选关联字节预算（`CODELATTICE_CJ_CANDIDATE_BUDGET_BYTES`），超限显式 `indexLimited`/`candidateIndexIncomplete` 且 `candidateCount=null`；自由函数 CALLS 行为保持不变并补充 line/column/confidenceBasis 属性；`Missing` 新增 unscoped 保守阻断。
  - `crates/cangjie/src/graph/pipeline.rs`：`AnalysisLimits`（单文件/总读取字节，环境变量 `CODELATTICE_CJ_MAX_FILE_BYTES` / `CODELATTICE_CJ_MAX_TOTAL_BYTES`）在读取/分配前准入；超限写入 failedFiles stage `size-limit`/`total-size-limit`，不复制源码、不保持 complete；配置性排除与超限跳过可区分。
  - 图缓存/文件事实版本：`CACHE_SCHEMA_VERSION` 7→8，`cj-files-5`→`cj-files-6`。
- **一页影响报告与兼容输出**：
  - `crates/cli/src/mcp_server/impact_report.rs`（新增）：`impactReport.v1` 固定 8 段（target/change/contract/snapshot/impact/tests/gaps/nextCall+truncated+staleCursor），默认 12 KiB 字节上限（`reportMaxBytes`/`CODELATTICE_REPORT_MAX_BYTES` 可配），预算耗尽逐级裁剪并记录 `reportBudget.utf8Bytes` 与 `tokenizer: not-measured`（不把字节称 token）。
  - `handle_impact_preview`/`daily::answer`/`review_pages`/`review_evidence::changed` 输出升级并保留旧字段；changed_symbols compact 新增 `impactReport`（分页时目标摘要限 1 个以控制单页字节）与 diff 行级 `change` 分类（body/signature/visibility/condition/ABI/delete/unknown；同前缀内联体修改归 body，避免误报 visibility/signature）。
  - 风险抑制：当完整证据 `reviewRequired=true` 且启发式风险为 LOW 时降为 UNKNOWN；failedFiles/stale/截断/未覆盖平台/动态分派/FFI/生成代码缺口均在 `gaps` 与 `coverageStatus` 中体现。
- **FFI 与生成代码边界**：
  - `crates/cli/src/mcp_server/ffi_index.rs`（新增）：manifest（bindings.json）+ 自动发现受限原生文件（64 文件/2000 目录项/8 MiB 读取预算）；严格验证唯一 binding、externalName、定宽签名、linkage（static/internal 报错 unverified）、平台条件、header 声明≠definition、@C 导出无 native 定义；`.cj→native` 与 `native→.cj` 双方向投影及 `cj_to_native_dependency` 依赖投影；同快照内容 hash stamp（native 文件 + bindings.json，任一侧字节变化=>stale，拒绝跨快照混用）；不执行宏展开、不伪造跨语言 CALLS 边。
  - `crates/cli/src/mcp_server/generated.rs`（新增）：版本化 manifest `codelattice.generated.v1`（`codelattice.generated.json` / `.codelattice/generated.json`）或受控文件头 `// codelattice:generated v1 spec=... generator=...`；不凭 `*_generated.cj` 文件名猜来源；无符号映射只报告 `fileLevelOnly` + `generatedFileNoSymbolMapping` gap；不执行生成器；manifest/path 显式判定 SDK snapshot/artifacts 消费面（independent/duplicate/unknown）。
  - 生成/FFI/test 清单加入 `MANIFEST_FILES` 缓存身份，新增/修改清单触发快照重建。
- **规模/分页/大文件**：
  - `crates/cli/src/mcp_server/cursor.rs`（新增）：cursor 绑定 `callEvidence.v1`、sourceFingerprint/freshness、语言/查询参数、平台、schema；`changed_symbols`、callers pending、unbound 分页均写入 cursor；源指纹/参数/平台/版本变化返回 `stale_cursor` + `restartCall.page=0`（staged 错误路径也重定位回原 root）。
  - `crates/cli/src/mcp_server/unbound.rs`：索引条目上限环境变量 `CODELATTICE_CJ_UNBOUND_LIMIT`（默认 65536），超限 total=null/indexLimited。
  - `handle_impact_preview`：BFS 增加 `CODELATTICE_GRAPH_MAX_VISITED`（默认 2000）/`CODELATTICE_GRAPH_MAX_QUEUE`（默认 1000）；热点路径改为借用 GraphView Arc 边，避免复制整组入边 JSON；Top-K 先 `would_accept` 再构造条目。
  - `crates/cli/src/mcp_json_helpers.rs`：snippet 文件大小准入（默认 8 MiB）、单行 4096 字节（UTF-8 lossy 边界安全）、总片段 16 KiB；新增有界行起始偏移缓存（最多 4 文件/200k 行/文件，按 len+mtime 失效）复用，流式读取只取目标行前缀，不复制整份大文件。
  - `scripts/scale-call-evidence.py`（新增）：默认 10,000 文件合成压力脚本，覆盖候选爆炸、巨大文件/超长行、changedSymbols 多页一致性+stale cursor、多进程重启持久缓存、取消/分析中改源、预算触发。

## 2. 新输出契约与兼容策略

- `callEvidence.v1` 对象同时保留旧字段（`incomingEdges`、`lowConfidenceIncoming`、`pendingCallerSites`、`outgoingUnresolved`、`analysisComplete`、`failedFileCount`、`conditional`、`uncertain`、`candidateIndexIncomplete`、`receiverCoverageUnknown`、`sourceCall`、`outgoingResolved`、`pendingCallersTruncated`、`nextCall`、`pendingPage`、`pendingPageSize`、`pendingCallers`、`unattributed`、`possibleCallerIds`）并新增统一字段（`fanInBasis`、`confirmedCallerCount`、`pendingCallerSiteCount`、`unattributedSiteCount`、`excludedSiteCount`、`coverageStatus`、`reviewRequired`、`decisionStatus`、`groups`、`countsByPlatform`）。完整 impact 含 `target/change/contract/snapshot/impact/tests/gaps/ffi/generated`。
- `impactReport` 作为新增平级字段加入 `change_review mode=impact`（compact 与 full 均可读；daily 短答也在 `impactReport` 给出）；`changed_symbols` compact/preview/分页含 `impactReport`（`changedSymbolsReport.v1`）与行级 `change`；原有 `risk`/`fanIn`/`impactMetrics`/`reviewFocus` 等未删除。
- 兼容性说明：`fanIn` 仍等于入向 CALLS 边数，但明确 `fanInBasis=confirmed_edges_only`；调用方不得再把 `fanIn=0` 单独当作零影响，必须结合 candidate/unattributed/gaps/coverageStatus。数值 confidence 为规则分级（`confidenceBasis=rule_grade_not_probability`），不是概率。

## 3. 验证命令与结果（真实执行）

```bash
cargo fmt --check                     # exit 0
git diff --check                      # exit 0
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie
# 全部通过：127 lib + 11 import + 2 call_edges + 9 call_evidence + 1 condition + 14 constructor
# + 7 cross_file + 3 ... 共 24 个 test binary，0 failed（含 1 ignored pre-existing）
cargo test -p gitnexus-rust-core-cli --features "tree-sitter-cangjie,tree-sitter-arkts,tree-sitter-typescript,tree-sitter-javascript,tree-sitter-c,tree-sitter-cpp,tree-sitter-python,tree-sitter-objc" --lib --test call_evidence_report
# lib 97 passed；call_evidence_report 7 passed
cargo test -p gitnexus-rust-core-cli --features "..." --test review_regressions --test review4_contract --test detect_changes_regressions --test cangjie_inspect --test productization_commands
# 18 + 2 + 30 + 5 + 10 passed
scripts/codelattice-precommit-check.sh
# 最终通过：fmt/diff/productization_commands(22)/mcp_server(347)/concurrency smoke/detect-changes smoke/detect-changes
# 原生 detect-changes 风险 critical（最终 22 变更文件、100 符号、19 受影响项目；结构性扇出+未提交大量改动，非本轮单点回归）
CODELATTICE_MCP_BIN=$PWD/target/debug/codelattice python3 scripts/dev-query-ai.py
# 通过（root/context/wait/resume/edit；独立 stdio/cancel/resume；method/overload/snippet/stale ID；grouped branches）
```

### RED → GREEN / 差异证据

- 旧 CALLS 契约 RED→GREEN：实现安全确认后 `crates/cangjie/tests/call_edges.rs` 旧断言期望 CALLS=2 实际 3（多出 `methodOnly → Value.method`）RED；按新契约更新为 3 条并保留负例（open/override/interface/base/private/重载/失败文件/未知导入仍是候选，无 CALLS）。
- 既有 dev-query 脚本（未修改，属于用户工作）中的旧保守假设与本轮有意语义变化冲突：
  - `dev-query-owner.py` 在 `assert a["fanIn"] == 0` 处失败（`Sender.push` 等显式类型方法调用现在被安全确认）；
  - `dev-query-multilang.py` 在 `assert not target["callers"]` 处失败（`Rack.viaThis` 直接 this 调用现在 confirmed）；
  - `dev-query-unbound.py` 在 `pendingCallerSites == 1` 断言处失败（`known(a: Pane).a.pulse()` 由候选升为 confirmed）。
  这些是旧契约的预期 RED，新行为由 `call_evidence_report.rs` 与 `crates/cangjie/tests/call_evidence.rs` 覆盖；未改动用户脚本本体。
- compact impact 16KiB 旧测试 RED→GREEN：`mcp_delta_impact_compact_card_has_required_fields` 曾因新增完整报告+c旧字段嵌套达 19106B >16384；通过 `compact_evidence` 去除重复嵌套后通过（347 项 mcp_server 套件在最终全量/预提交运行通过；注：该套件曾出现一次与本轮无直接关联的并行 `native_review` 偶发失败，单独与后续全量/预提交重跑均通过，未定位到确定性差异）。
- 平台差异：oracle fixture 中 `PlatformBox.go` 两个平台分支 `drivePlatform` 产生 2 条平台级 CALLS（Linux/Windows），残留 `<other>` 记为候选（byPlatform candidate `<other>`=1）并触发 `platformPartitionResidual` gap；独立 Linux caller 仅 Linux 平台确认（`platforms:["Linux"]`）；复杂 `@When[arch == "arm64"]` 保持 unknown 且不确认。
- 假空反例：oracle falseEmptyTargets 全部有 confirmed/candidate/unattributed 之一；bulk `bindRangeTextSession` 120 直接静态调用全部 confirmed（100%），10 个未知 receiver 调用保持 unattributed（非假空）；stress 10k 中 9950 confirmed + 50 unattributed。
- 排除证据：每个 excluded 代表项都带非空 `evidence`（receiver_owner_mismatch / signature_arity_mismatch / visibility_private_mismatch / platform_condition_disjoint）；无证据不列入 excluded。
- 缓存/重启/改源：`cache_restart_reuses_snapshot_and_source_change_refreshes_evidence` 验证跨进程缓存命中（cacheHit=true）且改源后 confirmed 1→2；cursor 测试验证 staged 改源返回 `stale_cursor` + `restartCall.page=0` 且 root 还原；FFI 修改 native 文件后 binding 变 stale 并产生 `ffiSnapshotStale` gap；生成 manifest 修改后快照重建并重新分类 fileLevelOnly。
- 分页与展开一致性：集成测试与 10k stress 中 300 changed symbols（pageSize=25，12 页）逐页 ID 顺序与展开完全一致、无重复、stale cursor 被拒绝后重启遍历仍一致。
- 预算反例：候选扫描/关联字节/遍历预算耗尽时返回 `candidateIndexIncomplete`/`traversalTruncated` gap、coverage partial、risk UNKNOWN，不伪造精确 total；超单文件阈值文件写入 stage=size-limit 且不泄露源码标记；unbound 超限 total=null。

## 4. 性能与资源数据（合成 10,000 文件压力，未宣称绝对 SLA）

命令：`python3 scripts/scale-call-evidence.py --files 10000 --output /tmp/cl-scale-10000.json`
（macOS arm64，debug 构建，隔离 HOME/CODELATTICE_CACHE_DIR；`/tmp/cl-scale-10000.json` 原始输出）

- 配置：10,000 个 Cangjie 源文件 + core/wide/giant，总计 sourceFileCount=10002（giant 跳过），symbolCount=10070；64 个同名重载 ×200 调用点；giant 9,437,243 字节；wide 单行 4000 汉字；配置调用点 10200。
- 冷启动首次同步分析（search forceSync）：51,140.8 ms（含持久缓存写入）。
- 目标 `Session.bindRangeTextSession` impact compact：冷首次 1,248.9 ms；热 9 次 p50 1,263.9 ms / p95 1,385.9 ms；报告 `reportBudget.utf8Bytes=6878`（limit=12288，tokenizer=not-measured）；confirmed=9950、candidate=0、unattributed=50、excluded=0；coverage=partial（giant 跳过）、reviewRequired=true，gaps=failedFiles/receiverCoverageUnknown/externalConsumers/traversalTruncated。
- 候选爆炸目标（Heavy.overloaded）：candidate_total=200、confirmed=0、truncated=true，单次响应 10,103 B（报告 6,008 B）。
- 巨大单文件：`size-limit` 跳过并形成 failedFiles gap；超长行文件 `wideLine` 可查询。
- changedSymbols 多页：300 文件，12 页 ×25 条，逐项/展开一致（300=300，unique），max_page_bytes=23,004，stale cursor 被拒绝。
- 资源：分析进程峰值 RSS 553.8 MiB（采样 `ps rss`）；重启进程峰值 302.9 MiB。
- 多进程重启：新进程首个 forceSync 请求 `cacheHit=true`、`cacheLayer=persistent`，2,142.1 ms 返回完整结果（confirmed=9950）。
- 预算：候选扫描/关联字节/遍历预算触发 `candidateIndexIncomplete` + `traversalTruncated`，coverage partial，reviewRequired=true，risk=UNKNOWN。
- 取消/改源：job_cancel 返回 cancelled；分析中写入文件后 job 结束 `facadeCacheReady=false`，`facadeCacheWarmError="Cangjie source changed or fingerprint unavailable. Retry the project job."`。
- 说明：10k 压力为合成样本，未在真实 CJGUI 全仓运行；热查询 1.26s 主要含现有每请求 freshness/mtime 扫描与 9950 边证据遍历；未宣称性能 SLA，只记录可复现原始值与复杂度/预算边界。

## 5. `bindRangeTextSession` 类场景结果

- 冻结人工样本（`crates/cangjie/tests/call_evidence.rs::bulk_bind_range_text_session_has_no_false_empty_and_is_deterministic`）：12 文件 ×10 直接调用 = 120 个 `s.bindRangeTextSession(...)` 全部 confirmed（100% 直接静态支持面召回），10 个未知 receiver `let s = makeSession(); s.bindRangeTextSession(1)` 保持 unattributed（不是 confirmed，也不假空），输出两次确定性一致、所有 CALLS 端点存在。
- 10k 压力：9950/10000 直接调用 confirmed + 50 unknown unattributed（0 candidate），证明多数十/上百调用点场景下不会把未知误报为零影响或 LOW（coverage=partial、reviewRequired=true）。

## 6. 未验证范围与决策项（诚实声明）

- **未访问真实 CJGUI/cangjie 业务仓**，未运行真实 `bindRangeTextSession` 现场；上述为冻结/合成样本，非真实全仓验收。
- 静态分析不等同编译/链接/测试执行/运行时证明；Cangjie open/override/abstract/sealed/private/internal/protected 语义按保守规则建模并以 fixture 固定，未用 cjc 编译器逐例验证；若真实语言语义更宽，保守策略表现为更多 candidate，而非误确认（仍需现场复核）。
- **有界类型传播决策项**：`Option<T>` 模式元素类型传播、辅助函数显式返回类型传播未实施；相关 receiver 继续保留 candidate/unattributed，不触碰 AGENTS stop-line（完整类型推断/宏展开/任意 cfg/trait solving/外部 crate 全量解析均未做）。构造链式 receiver（如 `Rack().checkValue(7)`）仍为 candidate。
- **FFI 限制**：仅严格语法解析定宽标量签名（Int32/Int64/UInt32 等），指针/别名/结构体/变参/C++ 非 extern "C" 等保持 unverified；native 文件发现上限 64 文件/2000 目录项/读取 8MiB，stamp 内容 hash 上限 16MiB；无宏展开/预处理求值/真实 linker 输入证明；跨语言影响仅在 FFI 证据投影，未新增跨语言图边类型（需 schema preflight）。
- **生成代码**：仅支持版本化 manifest/受控文件头；无生成器执行/符号映射推断；无 manifest 的普通 `*_generated.cj` 不猜测来源；`codelattice.test.json` 之外不从目录名推断测试命令。
- **平台**：白名单仅支持 `os == "..."` 的 `&&`/`||`/括号组合；复杂表达式保留原文 unknown；平台宇宙不做穷举，`<other>` 补集在无法表达时保守 residual。
- **真实运行**：未重启用户 MCP、未安装/推广生产、未提交/推送；未跑完整 `--full cargo test` 所有 workspace 集成套件（已跑 cangjie 全量、CLI lib/关键集成、mcp_server 347 项、precommit 全流程与 smoke；其余语言适配器仅受现有测试覆盖）。
- 旧用户脚本 `dev-query-owner.py` / `dev-query-unbound.py` / `dev-query-multilang.py` 中依赖“方法调用绝不产生 CALLS”的断言已过时；第一轮未修改脚本本体，第二轮 closure 已按新契约迁移并全部 GREEN（见下文第二轮 closure）。新契约测试见 `crates/cangjie/tests/call_evidence.rs`、`crates/cli/tests/call_evidence_report.rs`。

---

# 补强收尾（Verifier 复核缺口补齐）

针对复核提出的缺口已补齐并重新验证：

## 1. 工作包 C：传递关系测试选择与证据

- `call_evidence.rs` 新增有界反向 CALLS BFS（目标 ← caller ← test/helper）：
  - 新增测试依据 `transitive-dependent`（primary 排序：direct-confirmed > candidate-dependent > transitive-dependent > path-or-manifest-heuristic），每条证据含 `kind:"call-path"`、`hops`、完整 `path:[testSymbol, intermediate, target]`、file/line/column 与 siteId。
  - 深度/节点预算可配：`CODELATTICE_TEST_TRANSITIVE_DEPTH`（默认 2，上限 5）、`CODELATTICE_TEST_TRANSITIVE_MAX_NODES`（默认 1000）；预算耗尽返回 `tests.transitiveTruncated=true`、`tests.truncated=true` 与非阻塞 gap `testSelectionTruncated`，不冒充完整测试选择。
  - 单测 `test_selection_merges_confirmed_candidate_unbound_and_heuristic_with_explicit_commands` 验证：直接（direct-confirmed）、候选/未归属（candidate-dependent）、传递（transitive-dependent，`test-indirect → prod → api`，line=55,column=4）、依赖边启发式（path-or-manifest-heuristic）同时存在，且 `impact_report::render` 的 `tests.files` 保留 basis/path/位置。

## 2. 工作包 A/B：oracle 补齐默认参数、命名参数、构造、struct 语义

冻结 fixture `fixtures/cangjie/call-evidence-oracle` 新增并由 `crates/cangjie/tests/call_evidence.rs` 固定：

- **默认参数/命名参数**：`Formatter.label(prefix!: String)`、`Formatter.padded(value: Int64, suffix!: String = "x")`、`Formatter.optional(name!: String = "n")`；调用 `f.label(prefix: "a")`、`f.padded(1)`、`f.optional()` 全部保持 candidate（`hasNamedParameters`/argumentForm 未知，不产生 confirmed CALLS），site 带 `confirmationBlocked` 与 candidateIds。
- **构造**：同文件 `LocalWidget()` / `LocalPair(1, 2)` 构造调用由既有引用解析器产生 `cangjie-function-call` CALLS（confidence 0.80），端点完整，不混入 `cangjie-method-call`；oracle `constructorCalls` 已校验。
- **struct 语义**：
  - 无基类 `struct Point` 的 `public func shift` 与 `public mut func bump` 在显式 receiver 下确认 CALLS（`dispatch=static_unique`、`bindingBasis` 含 `closed_type_no_dynamic_dispatch`）；
  - 实现接口的 `struct Shape <: Drawable` 调用 `draw()` 保持 candidate（`declaredBases` 非常空，禁止推断动态分派），不产 confirmed CALLS。
- 主 oracle 断言 `oracle_method_confirmations_match_labeled_ground_truth`、`oracle_candidates_preserve...`、`oracle_has_no_false_empty_targets`、`oracle_named_default_parameters_constructors_and_struct_semantics` 全部通过；当前 oracle：17 条 method confirmed edges（Sender 7、Remote 3、Holder 2、PlatformBox 2、Point 2、Backup 1）、12 条 candidate/uncertain sites、3 个 false-empty 目标、2 条构造 CALLS；无悬空端点。

## 3. 规模预算：单站点候选、并发解析、内存

- **单站点候选**：`package_calls.rs::record_candidates` 支持
  - `CODELATTICE_CJ_SITE_CANDIDATE_LIMIT`（默认 12，clamp 1..64）控制展示 `candidateIds`；
  - `CODELATTICE_CJ_SITE_CANDIDATE_MAX`（默认 4096，clamp 1..100000）控制单站点可索引候选数，超限显式 `siteCandidateLimit`、`candidatesTruncated`、`indexLimited`、`candidateIndexIncomplete`；展示上限同时受 index 上限约束。
  - 集成测试 `single_site_candidate_limits_are_configurable_and_reported`：20 重载单站点调用，设置 display=3/max=4，验证 candidateCount=20、candidateIds 3 条、candidatesTruncated=true、candidateDisplayLimit=3、siteCandidateLimit=4、indexLimited/candidateIndexIncomplete=true。
- **并发解析**：`AnalysisLimits.max_parallel_parses`（`CODELATTICE_CJ_MAX_PARALLEL_PARSES`，默认 1，范围 1..16）；无文件事实缓存时按上限分批并行解析，保持输入/输出顺序确定性；有 `FileStore` 时顺序解析以确保缓存一致性。`ReuseStats.max_parallel_parses` 与 `parallel_parses_used` 可观测实际并发不超上限。
- **内存预算**：`AnalysisLimits.max_memory_bytes`（`CODELATTICE_CJ_MAX_MEMORY_BYTES`，默认 256 MiB）仅是 **retained source bytes budget**（已准入并保留在内存中的源码字节预算）；读取前检查该预算，超限文件以 stage=`memory-limit` 跳过并进入 failedFiles，覆盖不完整；`ReuseStats.peak_in_memory_source_bytes` 可观测该源码字节峰值不越界。**它不是进程 RSS 硬上限，也不限制 tree-sitter 语法树、图节点/边或 JSON 序列化总内存**；RSS 必须独立采样测量（见下文压力记录中的峰值 RSS），不能把该配置值当作进程内存上限。
- 测试 `memory_budget_and_parallel_parse_budget_are_configurable_and_bounded`：6 文件并行上限 3 时 `parallel_parses_used` 在 2..=3 且与顺序输出逐字节 JSON 一致；内存上限仅容纳首文件时第二文件被 `memory-limit` 跳过、peak 不越界。

## 4. 旧版/新版同一冻结输入差异对照

新增可复现脚本 `scripts/compare-call-evidence-baseline.py`，在冻结输入 `fixtures/cangjie/call-evidence-oracle`（文件 SHA256 已随脚本输出记录：cjpm.toml b4b4a1e4…、oracle.json 4998caea…、src/client.cj b22e556a…、src/main.cj a6b584ef…、src/types.cj cc95348a…、src/util.cj ea57a628…）上运行旧版开发二进制 `target/dev-queries/codelattice` 与新版：

```bash
python3 scripts/compare-call-evidence-baseline.py \
  --old-bin target/dev-queries/codelattice \
  --new-bin target/debug/codelattice \
  --output /tmp/cl-baseline-diff.json
```

对照结果（同一冻结输入、同一静态分析入口）：
- 旧版：82 nodes / 89 edges / CALLS=2（仅 `cangjie-function-call`）/ candidate sites=29、candidateCount 合计 8、唯一候选 ID 5 / platform partition sites=0 / dangling=0 / complete=true。
- 新版：82 nodes / 106 edges / CALLS=19（`cangjie-method-call` 17 + `cangjie-function-call` 2）/ candidate sites=14、candidateCount 合计 14、唯一候选 ID 14 / platform partition sites=2 / dangling=0 / complete=true。
- 仅新版新增 17 条 method CALLS（全部为显式声明/this/跨文件导入/extend/struct/平台分支确认），仅旧版独有 CALLS=0；新增平台边：`drivePlatform → PlatformBox.go` 分别 `platforms:["Linux"]`、`["Windows"]`，`linuxCaller → Sender.push platforms:["Linux"]`。
- 说明：该对照是静态图差异，不是编译/运行时证明；脚本不修改冻结输入。

## 5. 补强后重新执行的验证

```bash
cargo fmt --check
git diff --check
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie --no-fail-fast
# 全部通过：新增 call_evidence 11 passed（含 oracle named/default/constructor/struct、memory/parallel budget、bulk 等）
cargo test -p gitnexus-rust-core-cli --features "tree-sitter-cangjie,tree-sitter-arkts,tree-sitter-typescript,tree-sitter-javascript,tree-sitter-c,tree-sitter-cpp,tree-sitter-python,tree-sitter-objc" --lib --test call_evidence_report --no-fail-fast
# CLI lib 97 passed；call_evidence_report 8 passed（新增 single-site candidate budget；含 generated manifest 失效、transitive 单测）
scripts/codelattice-precommit-check.sh
# exit 0：productization_commands 22 passed；mcp_server 347 passed；smoke + native detect-changes 完成（风险 critical，22 变更文件/100 符号/19 受影响项目，结构性扇出）
python3 scripts/scale-call-evidence.py --files 10000 --output /tmp/cl-scale-10000.json
# exit 0；最新数据：cold 56,345 ms；hot p50 1,390.8 ms / p95 1,754.9 ms；
# report 7,123 bytes（limit 12,288，tokenizer not-measured）；confirmed=9950、unattributed=50；
# gaps 含 testSelectionTruncated（传递测试 BFS 触及 1000 节点预算，非阻塞）；
# 峰值 RSS 554.2 MiB；重启 persistent 命中 2,325.1 ms；300 项分页 12 页一致；预算/取消/改源均按预期降级。
```

遗留说明：上述补强仍不改变未验证范围（真实 CJGUI/cangjie 未访问；cjc 语义未编译器核验；FFI/generated 限制见前文）。旧用户 dev 脚本在第一轮仍与预期新语义冲突，第二轮 closure 已迁移并 GREEN。


---

# 第二轮 Closure（2026-12-16，Verifier 缺口修复）

本轮不扩展新功能、不重写已完成模块；先为缺口建立回归测试（部分测试先暴露 legacy 覆盖门禁口径不一致的 RED），再做最小修复并复跑验证。

## 1. 修复项与回归覆盖

1. **传递测试选择完整路径回溯**
   - `collect_transitive_tests` 的队列保存完整 `path` 回溯并构造 `full_path`；`hops = full_path.len() - 1`，`path` 首尾为测试源/目标，`intermediateId` 为下一跳，siteId 由完整路径生成；节点预算耗尽返回 `transitiveTruncated`。
   - 单测 `transitive_test_paths_backtrack_full_chain_for_depth_3_and_4` 覆盖 depth=3/4：断言 `hops+1 == path.len`、相邻节点均有 CALLS 边、目标 ID 正确、line/column 正确。
   - 单测 `transitive_test_budget_truncation_is_explicit_and_nonblocking` 覆盖预算截断：`tests.transitiveTruncated=true`、`tests.truncated=true`、非阻塞 `testSelectionTruncated` gap，且不把仅 test-only 非阻塞缺口升级为 `needs_review`。

2. **非 CALLS 依赖边扫描截断显式化**
   - `collect_heuristic_tests` 返回并传播 `heuristicTruncated` 到 `tests.transitiveTruncated`/`heuristicTruncated`、`tests.truncated` 与 `testSelectionTruncated` gap（`transitive`/`heuristic`/`relation`/`blocking:false`）；预算字段 `heuristicTraversalBudget.maxEdges` 输出。
   - 反例单测 `heuristic_edge_scan_truncation_after_1000_edges_is_not_silent`：1000 条非 CALLS 生产依赖后第 1001 条来自测试文件，断言 `heuristicTruncated=true`、`tests.truncated=true`、gap 显式标记 `heuristic`，不再静默丢失。

3. **统一最终门禁推导（finalize_gate）**
   - `finalize_gate` 统一从最终 `gaps` 的 blocking 标志推导 `reviewRequired`、`decisionStatus` 与 `coverageStatus`；`impact_evidence` 构造全部 gaps（含 `pendingCandidateSites`/`unattributedSitesPending`/FFI/generated/平台/接收者覆盖）后调用；`mcp_server.rs` 遍历截断追加 `traversalTruncated` gap 后调用同一函数，不再手写覆盖状态。
   - 决策状态使用 indexed-scope 表述：`needs_review` / `static_impact_confirmed_within_indexed_scope` / `no_static_impact_in_indexed_scope`（移除 `no_known_gaps` 措辞）；`coverageStatus` 由 stale/coverage blocking gap 推导，test-only 非阻塞缺口不改变覆盖结论。
   - 单测 `finalize_gate_derives_review_decision_and_coverage_from_blocking_gaps` 覆盖 `targetPlatformConditionUnknown`、`receiverCoverageUnknown`、`ffiBindingIncomplete`、`generatedFileNoSymbolMapping`、`traversalTruncated`、`testSelectionTruncated`、`externalConsumers`、`staleSnapshot`。
   - 附带修正：`fresh_snapshot` 全量重建响应中保留的 `staleReason` 只是重建原因，不再把完整新快照误判为 stale（`coverage_from`/gap/`staleCursor`/cursor snapshot token）；服务端从 root/language 派生的 `sourceBoundaryExcludedPrefixes`/`projectScopeSelection`/`projectIdentity` 不参与 cursor 参数绑定，避免 nextCall 原样回传误报 stale_cursor。

4. **消除 impact 热路径重复 analyze**
   - `daily::evidence` 拆为 `decorate_evidence`（仅补齐 legacy 字段，不重新 analyze）+ 兼容包装；`handle_impact_preview` 只调用一次 `impact_evidence`，随后 `decorate_evidence` 与 `finalize_gate`；移除第二次统一证据计算与 merge。
   - `counts_page`/`summary` 固定 `include_tests=false`，不执行测试选择/传递 BFS；`impact_evidence` 使用单次 analyze 同时生成统一证据与 legacy 平铺字段（含 `pendingCallers`/`pendingPageSize`/`countsByPlatform`/`ffiStatus`/`unattributed` 等）。
   - 单测 `pure_counts_query_never_runs_test_selection_or_transitive_bfs` 用单测探针证明 counts/summary 不触发 heuristic/transitive 扫描，而 impact 会；单测 `impact_legacy_fields_match_counts_page_and_compact_projection` 验证 legacy 字段与 counts_page 一致且 compact/full 关键字段一致。

5. **dev-query 脚本迁移（未删除负例）**
   - `scripts/dev-query-owner.py`：安全方法调用（字段/参数/构造/局部显式类型）断言 confirmed 计数（Sender.push 11→8、Backup.push 2→5），`View.unknown` 无类型 receiver 仍 unresolved/unattributed；staged 快照断言 confirmed 11/risk HIGH，确认未混用工作树 8；imports 中公共 `ping` 为 confirmed，`private secret` 保持 unresolved。
   - `scripts/dev-query-unbound.py`：`known(a: Pane)` 的 `a.pulse()` 断言 confirmed 1、pending 0，4 个 unbound 位置仍保留 unattributed 分页与行号/声明/源码负例；hint nextCall 与 pageSize=2 分页均验证。
   - `scripts/dev-query-multilang.py`：`Rack.viaThis` 对 `Rack.checkValue` 断言 confirmed，`viaBare` 仍为候选（含全局同名后 ambiguous），`hidden` 闭包绑定仍 unresolved 且候选为空；变更符号覆盖同时断言 confirmed 1 + pending 1。
   - 三份脚本均通过（owner 输出 mixed files/receivers 等 OK；unbound 输出 `OK 8420`；multilang 输出各语言/overload/compatibility 全通过，exit 0）。

6. **内存预算语义文档**
   - `pipeline.rs` 注释、`docs/decisions/known-limitations.md`、本执行卡均明确：`CODELATTICE_CJ_MAX_MEMORY_BYTES` 只是 **retained source bytes budget**（已准入并保留在内存中的源码字节预算），超限文件 `memory-limit` 跳过；**不是进程 RSS 硬上限，也不限制 tree-sitter 语法树/图节点边/JSON 序列化总内存**；RSS 独立采样。

## 2. 本轮验证

```bash
cargo fmt --check          # clean
git diff --check           # clean
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie --no-fail-fast
# 23 个 test target 全部通过：283 passed；0 failed；1 ignored（既有 ignored）
cargo test -p gitnexus-rust-core-cli --features "tree-sitter-cangjie,tree-sitter-arkts,tree-sitter-typescript,tree-sitter-javascript,tree-sitter-c,tree-sitter-cpp,tree-sitter-python,tree-sitter-objc" --lib --test call_evidence_report --no-fail-fast
# CLI lib 103 passed；call_evidence_report 8 passed
CODELATTICE_MCP_BIN=$PWD/target/debug/codelattice python3 scripts/dev-query-owner.py
CODELATTICE_MCP_BIN=$PWD/target/debug/codelattice python3 scripts/dev-query-unbound.py
CODELATTICE_MCP_BIN=$PWD/target/debug/codelattice python3 scripts/dev-query-multilang.py
# 三份均 exit 0 / GREEN（使用全语言 feature 构建的 binary）
scripts/codelattice-precommit-check.sh
# exit 0：fmt/diff clean；productization_commands 22 passed；mcp_server 347 passed；
# concurrency smoke / detect-changes smoke 通过；native detect-changes 完成（critical；23 tracked/35 untracked、58 files、100 符号、19 受影响项目）
python3 scripts/scale-call-evidence.py --files 10000 --output /tmp/cl-scale-10000-after.json
# exit 0；详见下表
```

## 3. 10k 压力修复前后对比（同一脚本/合成样本；未宣称真实 CJGUI 或 SLA）

| 指标 | 修复前 (`/tmp/cl-scale-10000.json`) | 修复后 (`/tmp/cl-scale-10000-after.json`) |
|------|--------------------------------------|--------------------------------------------|
| cold analysis | 56,345.0 ms | 53,587.7 ms |
| quick graph counts | 1,348.9 ms | 1,109.5 ms |
| impact cold first | 1,359.8 ms | 1,271.4 ms |
| hot p50 | 1,390.8 ms | 1,251.6 ms |
| hot p95 | 1,754.9 ms | 1,347.6 ms |
| report utf8Bytes | 7,123 B (limit 12,288) | 7,384 B (limit 12,288) |
| confirmed / candidate / unattributed / excluded | 9950 / 0 / 50 / 0 | 9950 / 0 / 50 / 0 |
| gap_kinds | failedFiles, receiverCoverageUnknown, testSelectionTruncated, externalConsumers, traversalTruncated | 同上 + unattributedSitesPending（统一门禁新增阻塞缺口） |
| coverageStatus / reviewRequired | partial / true | partial / true |
| process 1 peak RSS | 554.2 MiB | 567.9 MiB |
| restart persistent cache | 2,325.1 ms / peak 306.2 MiB / hit true | 2,081.7 ms / peak 302.5 MiB / hit true |
| candidate explosion | candidate 200 / report 6,092 B / response 10,187 B | candidate 200 / report 6,281 B / response 10,376 B |
| changedSymbols pagination | 12 pages ×25, 300=300 consistent/unique, max page 23,004 B, stale_cursor rejected+restart0 | 完全相同（12 pages, 300=300, max 23,004 B, stale_cursor rejected+restart0） |
| budgets | failedFiles/candidateIndexIncomplete/externalConsumers/traversalTruncated; partial/review true/risk UNKNOWN | 相同 |

说明：修复后单次 analyze 使 hot p95 下降约 23%（1,754.9→1,347.6 ms），p50 下降约 10%；report 增大 261 B、响应增大 273 B 来自统一门禁显式 `unattributedSitesPending` gap 元数据及 legacy 续查字段（仍低于 12,288 B budget）。process RSS +13.7 MiB（约 +2.5%）为同机不同运行采样波动，未宣称内存优化，也不把 `CODELATTICE_CJ_MAX_MEMORY_BYTES` 当作 RSS 上限。分页与预算/取消/改源降级行为保持一致。

## 4. 未执行与边界（诚实声明）

- 未提交、未推送、未安装/推广生产、未重启生产 MCP、未访问真实业务仓（CJGUI/cangjie）；以上全部为冻结/合成 fixture 与本地隔离进程结果，不是真实 CJGUI 验证。
- 静态图与测试选择不是编译/链接/运行时/测试执行证明；`tests.commandsExecuted=false`；未用 cjc 编译器核验语言语义。
- 未运行 workspace 全量 `cargo test`；已运行上述 Cangjie 全量包测试、CLI lib + `call_evidence_report`、三份 dev-query、precommit 与 10k 压力脚本。
- `CODELATTICE_CJ_MAX_MEMORY_BYTES` 语义仍为 retained source bytes budget；未新增 RSS 硬限制，也未声称限制 tree/graph/JSON 总内存。

---

# 第三轮 Closure（2026-12-16，基于真实 CJGUI 只读验证的 A–D 修复）

本轮按真实只读报告缺口修复“静默遗漏和误导输出”，不追求 confirmed 计数。真实仓只读复验使用新 binary 与全新隔离 HOME/cache；未改真实业务仓、未运行 `cjc`/`cjpm`/生成器、未提交/推送/安装/promote/重启生产 MCP；保留既有未提交工作，未 reset/checkout/clean。

> 真实仓 HEAD 说明：原始基线为 `23543a60…`；工作期间真实仓在外部出现新提交（观察到 `edfb8d53`→`75bdb91b` 等，dirty 行 109→77），非本轮写入。第三轮最终复验固定记录 HEAD `75bdb91be2ed689119eb0d243f9474efe911eb0b`，分析前后 status 77 行/hash 完全一致；详见 `docs/plans/2026-12-16-real-cjgui-readonly-validation.md` §11。

## 1. 工作包 A：named/default 参数不静默丢弃

- `call_evidence.rs`：`target_has_named_or_default`（`hasNamedParameters=true` / signature 含 `!:` 或 `=`）、`argument_form_known`（非 `argumentFormUnknown` 且 count 存在）、`argument_matching`（未知 form/named-default/缺失 count/arity mismatch → `unknown_named_or_default`）、`arity_compatible`。
- candidate/unattributed/pending 证据输出 `argumentMatching`；excluded 仅在 `argument_form_known(site) && target_fixed` 且 count 与 arity 都不匹配时保留可证明 arity mismatch；不再用 raw `argumentCount == arity` 丢弃未知/named/default 站点。
- `reference/evidence.rs` + `package_calls.rs`：named/default 形态保留 `argumentFormUnknown=true`、`argumentMatching=unknown_named_or_default`，并参与 `unboundGroup`。
- 测试 `named_default_argument_sites_are_not_silently_dropped`（RED→GREEN）：覆盖 candidate/unattributed/pending 分页、excluded 负例、无重复、无跨桶错误排除；真实 1145/1185/2490 三站点可检索且非 confirmed，source_handoff evidenceCount 54、`public 103` = 96 active + 7 parse-failed unverified。

## 2. 工作包 B：三值平台求值与真实过滤

- `crates/cangjie/src/extractors/platform.rs`：`PlatformTruth{True,False,Unknown}` + `evaluate_on_platform`；支持 `os ==/!= "..."`、`&&`、`||`、括号；三值定律 `false&&unknown=false`、`true&&unknown=unknown`、`true||unknown=true`、`false||unknown=unknown`；非 os 原子保持 Unknown（不实现通用 cfg）。
- `call_evidence.rs`：`PlatformFilter` + `FilteredOut`；`platform=all` 不枚举补集；指定平台把不适用 confirmed/candidate/unattributed/excluded 从 active 计数分离到 `platformFilteredOut`（含 counts/groups/byPlatform/sites，basis 独立）；目标不适用 → `targetNotApplicableOnPlatform`（blocking gap、调用方/possibleCallerIds 清零、tests 不收集）；target unknown → `targetPlatformConditionUnknown`；tests 收集/源文件/中间路径过滤；platform 写入 outputs 与 pending/unbound nextCall/cursor；`unbound.rs` 支持 platform 参数和独立 filtered 计数；`review_evidence.rs` pending/coverage 传入 platform；`mcp_server.rs` 在 impact 输出清空 targetNA 时 legacy possibleCallerIds。
- cursor：tests files/evidence 和 unbound cursor 绑定源码 fingerprint、schema、language、target、platform、页大小等；真实跨平台复用返回 `stale_cursor`；`base_impact_next_call` 保留调用方 compact 值，避免 nextCall 退化。
- 测试 `platform_view_filters_active_evidence_tests_and_not_applicable_targets` 与三值 laws 测试覆盖 confirmed/candidate/unattributed/excluded、groups/byPlatform、tests、pending/unbound 分页与 cursor；真实 primary Linux/Windows 过滤 6 个 macOS-only 站点，macOS/all 完整；`win_only`/`non_windows` 目标在多平台输出 targetNA 不同且不泄漏其他平台调用方；非 os 条件全平台保留 unknown gap。

## 3. 工作包 C：FFI 零参数、角色/预算与 partial-parse 隔离

- `native_bindings.rs`：签名解析支持 Cangjie 空参数 `()`（`i32()`）、C/ObjC 仅显式 `(void)` 为零参数、裸 `()` 不视为已证明；指针/结构体/别名/未知返回保持 unsupported（单测覆盖 empty/single/multi/whitespace/negative）。
- `native_index`：部分解析按目标名称隔离；干净声明（无 ERROR/MISSING 子树/祖先、目标 token 不在 ERROR/MISSING 区域）可生成 facts；目标声明受影响/目标 token 落入错误区域/坏文件中目标无干净声明但有代码 token → 目标级可定位 `name_error`；标准 include guard 与 `__cplusplus extern "C"` 透明白名单，其他条件编译仍阻断；完整 parse error 节点计入文件 diagnostics，不毒化无关目标。测试 `ffi_zero_arg_signature_and_parse_error_isolation`、`ffi_partial_parse_same_file_isolates_unrelated_errors_and_still_blocks_target`。
- `ffi_index.rs`：角色优先发现 `declared_ffi_path`（cjpm `[ffi.*] path`）→ `project_native`（`native/`）→ `project_root`；排除 examples/templates/probe/platforms/artifacts/shared_operation_core/independent_consumer 临时目录并输出 `excludedScopes` 与 `excludedNativeFiles`；按角色文件数/字节数/FFI 节点/清单预算确定性截断，预算 env 可配（`CODELATTICE_FFI_MAX_NATIVE_FILES/TOTAL_BYTES/NODES/MANIFEST_BYTES`），输出 `scan.roles`、`excludedScopes`、`nativeFilesScanned/TotalEligible`、`ffiNodesTotal/Prepared`、`budget`；主扫描不完整 → `ffiNativeFileBudgetExhausted` + `ffiPrimaryNativeScanIncomplete` blocking gap；`ParsedNative` 通过 `OnceLock` 惰性一次解析扫描文件，按目标名建立有界名称索引（不再逐 FFI 节点笛卡尔积），目标校验可超过 64 节点；无关 parse/read errors 输出非阻塞 `ffiNativeParseDiagnostics`。
- 真实复验：`reduce_motion` confirmed `i32()`（header `native/cjgui_native_bridge.h:613` / def `native/cjgui_macos_system_preferences.m:15`）；`window_visible` confirmed `i32(i64)`（`:634` / `:108`，91 个无关 partial-parse diagnostics 仍不阻断）；pointer/struct 保持 unverified `unsupported Cangjie signature`；`shader_function_missing_classify`（747 FFI 节点中的 beyond64 目标）confirmed `i32()`（`:891` / `native/cjgui_macos_bridge_programs.m:1205`）；scan `project_native 275/275`、excluded 362、budget `{512 files, 16MiB, 4096 nodes, 256KiB manifest}`；`runtimeVerified=false`、`macroExpansion=false`、`staticOnly=true`，不声称链接成功。

## 4. 工作包 D：parse 失败 syntax-only 与 tests/evidence 分页

- `crates/cangjie/src/graph/syntax_fallback.rs`（新增）：有界扫描跳过注释/字符串/声明，保留 dotted/bare 调用点，`basis/reason=parse_failed_syntax_only`、`parseFailed=true`、`confirmed=false`、`receiverInferred=false`；`pipeline.rs` 保留 failedFiles/missing，成功文件仍产出语法点并排序去重；`graph.rs` 新增 `syntaxOnlyCallSites`；不产生 CALLS/符号节点。集成测试覆盖失败文件语法点与 gap 保留。
- `call_evidence.rs`/`review_evidence.rs`/`mcp_server.rs`：输出 `parseFailedSiteCount`、`unverifiedCallSites`、`parseFailedSites`；失败测试文件按目标 member 注入 `parse_failed_syntax_only` 测试证据（kind call-site、relation parse_failed_file），无匹配语法点时进入 `tests.unverifiedFiles`（`parse_failed_unverified`，`syntaxOnlySites=0`）；不把失败文件当完整解析或 confirmed。
- 测试选择分页：`testsPage/testsPageSize/testsCursor` 与 `testFile/testEvidencePage/testEvidencePageSize/testEvidenceCursor` 复用现有 `change_review` 参数，不新增顶层 MCP 工具；`TestFileBuilder` 有界存储（4096 站点），输出 page/totalPages/nextCall/nextCall per-file/evidenceNextCall/truncated/evidenceTruncated/evidenceStoreTruncated；`verify_tests_cursors` 绑定 snapshot/language/platform/target/change/页大小/文件/schema 并调整 restart 参数。
- 真实复验：tests 14 个文件 2 页取全；modal 7 条 syntax-only 调用 2 页取全（173/196/227/308/366/394/417，均非 confirmed）；source_handoff 54 条证据 11 页取全且唯一 54 位置（含 1145/1185/2490）；ui_document 在 `unverifiedFiles`；未创建配置，`tests.commands=[]`、`commandsExecuted=false`。

## 5. 兼容修正（本轮测试/门禁引出）

- `call_evidence.rs`/`daily.rs`/`impact_report.rs`/`review_view.rs`/`review_pages.rs`：compact 输出裁剪空 `platformFilteredOut` 与默认 `platform=all`（保留真实过滤对象与全部计数），恢复 dev-query-owner 分页 <7000 B 与 multilang compact <20,000 B 预算；不改变 full 输出契约。
- `mcp_server.rs` `resolve_changed_symbol_query`：`changedSymbols` 裸名要求精确名称匹配（保留 ID/文件回退），修复 `OldClient` 误命中 `testOldClient` 导致的 consistency review stale 漏报；`mcp_persistent_cache_manifest_change_stale` 改为在隔离临时副本改清单，消除并行测试对共享 fixture 的瞬态竞态。
- `bridge_roundtrip.rs`/`cangjie_editor_regressions.rs`：按既定新契约更新测试口径：Cangjie `uses`/type references 不计入 callEdgeCount；静态唯一方法调用 `methodOnly → Value.method` 为第 3 条 confirmed CALLS（旧的 2 条 expectations 已更新，负例/type uses 断言保留）。
- `mcp_server.rs` impact 输出：targetNA 时 legacy `possibleCallerIds` 置空，避免展示其他平台调用方。

## 6. 验证结果（真实执行）

- `cargo fmt --check`、`git diff --check`：clean。
- Cangjie full package：全部 target 通过（0 failed，1 ignored）。
- CLI all-language features full tests：`cargo test -p gitnexus-rust-core-cli --lib --tests --features "tree-sitter-cangjie,tree-sitter-arkts,tree-sitter-typescript,tree-sitter-javascript,tree-sitter-c,tree-sitter-cpp,tree-sitter-python,tree-sitter-objc" --no-fail-fast` 全部通过（bridge 26、cangjie editor regressions 5、mcp_server 全量、call_evidence_report 等）。
- Workspace equivalent full gate：`NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost cargo test --workspace --all-features --no-fail-fast` exit 0；无 NO_PROXY 时仅 understanding-gateway real-socket SSE 测试受环境代理 502 影响，加 NO_PROXY 通过；默认 features 下 workspace `review_regressions` 因未启用 Cangjie feature 失败，由全语言 feature 测试覆盖。
- 三份 dev-query：owner / unbound / multilang 全部 exit 0（owner 输出 staged/unstaged/mixed files OK；unbound OK 8886；multilang 全语言/overload/compatibility OK）。
- `scripts/codelattice-precommit-check.sh`：exit 0；native detect-changes risk **critical**（26 tracked + 37 untracked = 63 files、100 symbols、19 affected projects，结构性扇出提醒；未提交/推送）。
- `python3 scripts/scale-call-evidence.py --files 10000`：`completed=true`；cold 49,481.8 ms；impact cold first 1,250.0 / hot p50 1,204.8 / p95 1,314.3 ms；report 7,690 B；confirmed9950 / unattributed50；restart persistent 2,004.2 ms / 305.1 MiB；changed pagination 12 页 300=300 + stale cursor 拒绝；peak RSS 589.9 MiB。
- 真实只读复验（binary `a078763b…`，HEAD `75bdb91b…`，全新隔离 HOME/cache，前后 status/HEAD 一致）：详见真实验证报告 §11；关键结果：public 0/4/92/1 + parseFailed7（103/103 显式）、named3 站点可见、tests14/2pages、modal7 syntax-only、source_handoff54/11pages、tests/unbound 跨平台 stale cursor、FFI scalar/window/beyond64 confirmed 且 pointer/struct unverified、CLI analyze dangling CALLS=0 / callsToPrimaryTarget=0、cold 45,748.3ms、restart 5,159.5ms、hot p50 373.2/p95 421.0ms、CLI analyze 9,864.2ms / RSS 1104.1MiB。

## 7. 未执行与边界（诚实声明）

- 未提交、未推送、未安装/推广生产、未重启生产 MCP、未访问/修改真实业务仓源码；真实仓外部 HEAD 在会话期间有变化，复验固定在当前 `75bdb91b…` 并保证运行窗口前后 status 一致。
- 静态图/FFI/测试建议不是编译、链接、测试执行或运行时证明；真实 FFI 只证明静态 header/definition 匹配，`runtimeVerified=false`，不声称链接成功。
- 两个真实 parse 失败保留 failedFiles gap；modal 7 调用仅 `parse_failed_syntax_only`（unverified），未伪造成完整解析或 confirmed；默认 scope 仍只覆盖 `src`，不覆盖 `shared_operation_core`、examples/templates/probe、platforms snapshot/evidence 与 native 副本。
- 未修改 vendored parser/grammar；未实现完整类型推断/trait solving/宏展开/通用 cfg/外部 crate 解析；未创建 bindings/test/generated 配置，未生成测试命令。
- `CODELATTICE_CJ_MAX_MEMORY_BYTES` 仍只是 retained source bytes budget，不是 RSS 上限；所有本机延迟/RSS 为单次环境采样，不是 SLA。
