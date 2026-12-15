# 开发版架构升级路线与执行卡

基线 225abf4f。按批独立复核，仅本地隔离开发，不晋级或提交。

1. P0 快照、工作区弱边和仓颉共同建图。验收暂存与工作目录交替、重启、部分暂存和归属，10/50/144 项目成本，普通和后台事实一致。
2. P1 仓颉文件事实按内容和分析版本复用，接 analysis-engine / scheduler。区分函数体、接口、导入、平台、清单，无法证明可复用时全建，逐案对齐全量。
3. P1 平台接口和实现、跨语言与回调注册事件。用 GUI 样本验收平台漏改、同名反例和显式证据，分开确认、候选和未知。
4. P2 先测多 MCP 持有和重复计算，再决定共享只读索引方案。验收工作区隔离、独立运行和模块边界。

## 第一批预检

CodeGraph 定位后用隔离原生 impact_preview 评估。handle_changed_symbols、handle_production_assist、build_workspace_graph、inspect_cangjie_project 为 HIGH，run_cangjie_analysis_with_trace 因 cfg 分支 UNKNOWN。风险涉及 CLI/MCP、缓存键、审查归属、图消费者和异步任务。选择 Git 原始 blob 临时视图供既有路径分析器读取，隔离缓存并核验漂移，代价是额外 I/O。删除全连接弱边，保留归属导航和真实关系。仓颉核心一次读取和解析，计时只观测。

写集限 cli、workspace-model、cangjie、对应测试、脚本与本计划。冻结区只接线。禁止 checkout、执行项目、改用户索引、生产、全局配置、用户缓存和 preview。拒绝不可靠快照，禁止悬空端点、猜类型平台或扩大调用语义。按三切片回滚。

各批共同目标是 AI 能用现有工具独立完成开发和复核。默认 stdio 握手、声明、调用优先，保留 full/CLI，不新增桌面和 WebUI 功能。P0 从项目根找声明、调用、归属、暂存/随后编辑及后台续查；P1 增量与全量对照后再验平台漏改、跨语言边界、GUI 事件回调；P2 复核多工作区版本隔离。记录典型任务通过情况、调用次数、返回字节和耗时，协议测试不能当作实际模型体验。

## 第一批实现与实测

本机构建 `target/dev-queries/codelattice`，基线 225abf4f 加未提交改动。所有测量都在临时 HOME、缓存、Git 样本或临时索引中完成，只测协议客户端，未把真实 AI 客户端接到开发版。

### 暂存审查

基线仓颉和 Rust 均把 inIndex 错报为 localEdit，行 2、调用者 1 都看似合理。现 CLI detect-changes 和 MCP changed_symbols、production_assist、change_review 共用 review_view。通过 ls-files --stage 选取 blob，用一个 cat-file --batch 流式写入私有临时目录。差异读取禁用 textconv、外部 diff，工作树比较也禁用 clean/process。前后核对索引与 HEAD，分别以原工作树、语言、内容身份验证缓存。暂存与工作树分槽，每个根的暂存槽仅保留最近版本。工作树用首尾文件元数据检查漂移。CLI 两次审查共用进程缓存。删除锚点不再借邻行声明，结果可能受 limit 限制时给出 possiblyTruncated。

样本检查了行号、片段、调用数、项目归属、后续改源、重启、同相对路径不同根、子目录、清单只留在索引、含空格改名、删除、冲突和外部驱动。502 文件审查首查 2147 ms，再查 277 ms，尾部仍是 item500。旧测试中未跟踪清单现显式纳入临时 Git 基线，工作树 stale 测试单独预热。A → B → A 的复查暴露磁盘槽落后，内存与磁盘已统一替换。

默认六工具 stdio initialize、notifications/initialized、tools/list、tools/call 通过。开发客户端启用与本机 wrapper 一致的 DAILY=1，未指定 full。一次 codelattice_change_review(mode=changed_symbols,diffMode=staged) 给出版本、项目、调用数和未映射块，样本 2090 字节、82.4 ms，普通门面改造前同任务 8191 字节且缺归属。随后 diffMode=unstaged 一次 849 字节、88.1 ms。compact=false 可展开。均为 content[0].text UTF-8 字节，不是 token 或模型正确率。full 兼容、CLI 和独立缓存重启另验。

限制：临时物化整个 Git 根，含非源码普通文件，每次仍有 I/O。冲突、符号链接、子模块、不支持的文件名、staged + baseRef 与异步 index job 明确拒绝。缺清单时不借未跟踪清单，仓颉需选清单根，Rust 源码区域可能只有未映射块。工作树乐观校验不能保证识别保留时间和尺寸的改写或读间往返；不作事务保证。HEAD 是工作树差异的比较基线。

### 工作区

移除项目全连接。按 workspace → contains 查共同成员，unsupported_boundary 每个不支持的项目在根上提示一次，共存不再进入项目影响路径。原有弱边消费逻辑仍能读旧图。Rust 与 WebUI runner 同口径，无新增界面。三次独立进程中位数，计时含启动，RSS 用 macOS /usr/bin/time -l，表中每行的有序关系三次一致。

|独立 CJPM 项目数|总边 前 → 后|JSON 字节 前 → 后|毫秒 前 → 后|峰值 RSS 字节 前 → 后|
|---|---|---|---|---|
|10|55 → 10|16323 → 6959|6.2 → 6.0|8962048 → 8880128|
|50|1275 → 50|290538 → 29920|17.5 → 9.1|11010048 → 9519104|
|144|10440 → 144|2292179 → 84194|89.2 → 17.4|25952256 → 10321920|
|混合依赖|21 → 13|9513 → 7770|6.1 → 6.2|9355264 → 9404416|

混合样本为 multi-project 增加明确的 Cargo workspace member，保留 depends_on、config_refs、script_refs、contains 和不支持边界。小样本不据此推断性能提升。WebUI 图和影响 smoke 分别 13、21 项。

### 仓颉分析

原普通路径对文件多次读取且会自动找 SDK，隔离 cjc 标记器记录一次，后台路径跳过。现在静态分析共用 graph/pipeline.rs 的 parse_file、项目绑定、引用、失败记账、去重和排序，trace 只接收阶段通知。静态路径不启动 SDK，显式 diagnostics::run_all_diagnostics 与诊断图构造仍可用。缓存语义版本升至 2。没有改变任务调度和取消控制。同步与 trace 对完整样本和含语法错误、无效 UTF-8 的样本逐图相等。平台样本旧新静态 graph 相等。默认 symbol 一次发现两个候选，各一次按 ID 验证平台调用。project job 预热后和重启后各一次复查，完整回答一致，1025 字节，热查 2.2 ms。

### 独立复跑

从仓库根执行。开发构建只选择已有试用语言。架构脚本支持 P0_BIN 指向已保留的旧构建做反例。测试使用临时副本，不对正在使用的 MCP 发请求。

```bash
D=$(mktemp -d)
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$D" CODELATTICE_CACHE_DIR="$D/cache" CODELATTICE_MCP_WRAPPER="$D/none"
export CODELATTICE_MCP_BIN="$PWD/target/dev-queries/codelattice"
unset GIT_INDEX_FILE GIT_DIR GIT_WORK_TREE CODELATTICE_MCP_TOOLSET CODELATTICE_CACHE
bash scripts/dev-query-build.sh
for s in architecture cache-tests workspace-tests project-tests regression smoke; do python3 scripts/dev-query-$s.py || exit 1; done
python3 scripts/codelattice-mcp-memory-smoke.py "$CODELATTICE_MCP_BIN"
cargo test -p gitnexus-workspace-model
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie
cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie --lib --test detect_changes_regressions
cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie --test mcp_server mcp_cangjie
cargo fmt --check && git diff --check
```

### 收尾与限制

开发二进制 SHA256 `1cc48fe08ceb83172298af8b0722468518df44f495a9c9215e28784eea472e1c`。架构 9 项、既有 9+7+15+13 项、MCP/ABI/工作区 smoke 通过。workspace-model 37 项、仓颉 261 项通过（生产 smoke 保持 ignored）、带仓颉特性的 CLI lib 80、detect_changes_regressions 2、MCP 仓颉专项 3 项通过。漂移单测在审查回调中实际改写临时源码，得到 worktree_changed。内存 smoke 的普通、恢复、job 三路径各保留 16 淘汰 4，磁盘 20 命中。单大图 footprint 峰值 437.5 MiB、命中时 200.8 MiB、4 秒阈值无请求后 73.2 MiB，重启持久命中。

原生脚本用临时副本仅改仓库定位、报告路径和最终 detect-changes 的 GIT_INDEX_FILE，避免污染测试仓。首次并行 346/347，native compact 显式 helper 案例未获得预期证据数组，单独重跑通过。未定位首次失败根因。RUST_TEST_THREADS=4 整组两次通过，最终 22+347、并发和 detect-changes smoke 均通过。临时索引下 daily / strict 分别两次，12 文件、51 变更符号、17 未映射块、4 直接、12 高置信间接，critical。两次各自身份、行号、版本、归属、项目与摘要相同。没有用数量替代身份校验。格式与差异检查通过。未跑全 Cargo 工作区、真实业务、真实用户缓存或端到端 AI 实验。保留现有 preview 及无关 .DS_Store。未提交、推送或安装。

以下命令可从同一基线重新创建本批临时审查索引，避免把临时索引导出给 cargo test 的 Git 样本。

```bash
(
  export GIT_INDEX_FILE="$D/p0.index"
  git read-tree HEAD
  git add -- crates/cangjie/src/graph{.rs,/pipeline.rs} crates/cli/{Cargo.toml,src/lib.rs,src/mcp_server.rs,src/mcp_server/review_view.rs} crates/workspace-model/src/lib.rs docs/plans/2026-12-15-architecture.md scripts/{dev-query-architecture.py,dev-query-cache-tests.py,dev-query-workspace-tests.py,webui-runner.py}
  git diff --cached --check
  "$CODELATTICE_MCP_BIN" detect-changes --root . --language rust --scope staged --limit 1500 --compact
  "$CODELATTICE_MCP_BIN" detect-changes --root . --language rust --scope staged --limit 1500 --compact --strict-workspace
)
```

下一批等独立复核回派，优先在 parse_file 边界验证文件事实复用和全量等价。当前每个新版本仍完整物化，仓颉尚未做文件级增量。

## 第二批预检与执行卡

延续第一批未提交版本。CodeGraph 与原生隔离 impact_preview 显示 map_hunks_to_symbols、inspect_observed、build_scheduler_metadata、lookup_analysis 和 extract_with_facts 为 HIGH，trace 入口有 cfg 歧义 UNKNOWN。先修纯删除锚点，后做仓颉文件级复用。开发写集限 cli、cangjie、analysis-engine/scheduler、对应测试脚本及本计划。保留既有预览和第一批工作。不读盲测资料，隔离 HOME/cache、临时 Git 及索引，构建测试并发不超过 2。不提交、部署、改生产和真实仓库。

红例中 Rust 和仓颉函数内部纯删除均为空，整条尾函数删除也为空。只接受锚点两行同属存活符号。增量只复用相同根、路径、版本与内容的文件事实，校验引用上下文，重建全局可见性、导入、候选和端点，失败回退。禁用事实缓存作为逐案全量对照。量化解析、引用、读取和内存成本，不把命中次数等同于耗时收益。

补充预检。run_project_analysis_once 与 build_warm_cache_entry_from_result 隔离 impact_preview 均为 HIGH。后台生成图和发布之间有漂移窗口，增加任务前内容指纹与预热时复核。仅改 CLI engine_bridge 和冻结区的小接线，复用已有调度器。无法核实时拒绝预热。

## 第二批开发版结果

开发构建 `target/dev-queries/codelattice` SHA256 `402b981d9371fd43f948a91a29703e36ceb80a1269f3127a2ed2bc0ab7961f69`。保留 225abf4f 上第一批修改，不发布。可单独回退删除映射、仓颉文件事实与调度校验。关闭缓存用 CODELATTICE_CACHE=off，复核时用新进程。

- P0 复现的 stay 内部纯删除原有 0 个符号、1 个未知块。现以新侧锚点 n 和 n+1 同属声明为准，内部删一行命中 stay，删尾函数 tail 不会归 quiet，同时发生也只映射内部块。两语言、两入口、暂存及工作树、6 种边界和多段组合共 48 次验证。
- 原先同大小保时改名后查不到 show。现在调度器对 cj 与 cjpm.toml 增加内容指纹，整图语义版本 3。任务开始与发布复核，203 文件任务读完时改名实测拒绝预热，重试返回 show。调度指纹为既有 FNV64，非密码学保证。只比较首尾，无法保证并发反复改回原值或外部链接目标的原子快照。
- analysis-engine 单槽原子持久化，根与路径分区，校验源内容、清单组合、分析与解析版本、载荷摘要。CLI 适配器用 SHA256，源码大于 256 KiB 跳过，读取上限每槽 4 MiB。清单变化让整组文件失效。旧路径不会加入新图，磁盘槽尚无跨路径回收。坏槽、错键和损坏内容全部回退后可复用，坏源保留诊断。没有第二个驻留文件索引，未保存源码和语法树。临时暂存视图通常位于缓存下，禁用文件复用。
- 声明、包与导入可独立复用，局部引用还须比对对应导入绑定及待解析函数集合。可见性、绑定表、签名、条件、候选和最终边每次重新汇合。三文件样本不变解析 0，函数体或签名修改解析 1，目标改名解析 2（含 1 个重绑），改私有解析 3（含 2 个重绑），清单解析 3。平台、导入、增删、重命名、错误和恢复、混改及跨根都对照禁用缓存的全量 graph，含分析报告。没有复用最终图上的调用结论。
- 502 文件、29809 字节合成样本，冷建 2017.2 ms 对全量 1902.4 ms，三个单文件编辑分别 115.6 / 115.9 / 111.0 ms 对全量 1889.1 / 1884.1 / 1915.4 ms。均读取 502、解析 1、复用 501 份声明和引用，磁盘 JSON 642999 字节。时间含 CLI 进程、序列化与输出，不含 Python 比较。sourceReads 只计建图阶段，MCP 整图命中校验及任务首尾校验额外读源码，parsePassesPerFile 是上界。未实现按字节区间增量、局部图更新或省去所有读盘。
- 默认六工具 stdio 初始化与列表后，两进程 5 次调用。draw 查询 729 字节 23.7 ms，签名变化后 job 一次 9284 字节 204.8 ms（文件命中 2，解析 1），续查和重启均明确 no_matching，各 790 字节 3.3 / 5.5 ms。恢复签名再查 729 字节 20.2 ms。仅 content text UTF-8 字节，未测 token 或真实 AI 行为，未参与盲测。
- engine 10、scheduler 7、仓颉 261（生产 smoke 忽略）、CLI lib 81、detect_changes_regressions 2、MCP 仓颉 3 通过。compact 首次失败未归因，单例通过后，用独立缓存重复 mcp_change_review_native 两个案例，单线程和双线程各两轮通过。不能排除并发偶发问题。

复跑沿用第一批隔离环境和命令，补充以下步骤。在临时索引子 shell 内先按第一批清单加入 12 文件，再加入以下 11 文件，然后运行同样的 daily 和 strict。禁止把 GIT_INDEX_FILE 传递到临时样本的测试进程。

```bash
export CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 RAYON_NUM_THREADS=2
python3 scripts/dev-query-deletions.py
python3 scripts/dev-query-incremental.py
cargo test -p gitnexus-analysis-engine -p gitnexus-analysis-scheduler
cargo test -p gitnexus-rust-core-cli --test mcp_server mcp_change_review_native
# 仅在临时索引子 shell 内
GIT_INDEX_FILE="${D:?}/p0.index" git add -- crates/analysis-engine/src/cache.rs crates/analysis-scheduler/{src/lib.rs,tests/scheduler.rs} crates/cangjie/src/extractors/{imports,references,symbol}.rs crates/cli/src/{cangjie_facts,engine_bridge,mcp_server/freshness}.rs scripts/dev-query-{deletions,incremental}.py
```

### 第二批收尾

架构 9、既有 44、删除 48 个组合、增量 6 组和补充的第 7 组（双模块清单 src-dir 改至 out、超 256 KiB 源文件重复跳过）、MCP/ABI/工作区 smoke 通过。内存回归同根 30 命中，20 根三路径各保留 16、淘汰 4，持久命中 20。50 个 job 仅保留最近 32 份状态及详情。36000 函数大图估计 328264633 字节，预算外单项可再次命中。footprint 峰值 428.2 MiB，命中 172.8 MiB，无请求 6 秒（阈值缩至 4 秒）60.9 MiB。对应命中和空闲时 DefaultMallocZone 活跃分配 304.1 MiB、109 KiB。重启持久命中。单次测量不保证峰值上界。

隔离原生脚本第一次 346/347，仓库根 production_assist_returns_docs_fields 明确返回 worktree_changed，运行期间确实编辑了本计划。冻结写入后 22+347、并发及 detect-changes smoke、fmt 与 diff 通过。不能凭此认定第一批 compact 失败同因，该测试显式关闭缓存。临时索引 23 文件，原生 critical，90 个符号、26 个未知块，直接项目为根、analysis-engine、analysis-scheduler、cangjie、cli、workspace-model，另 10 个高置信关联。按 Rust 静态范围审查，无法证明运行时覆盖。未跑完整 Cargo 工作区，未动生产、真实用户缓存、预览、真实 Git 索引或其他仓库。下一批等独立复核后按路线进入平台、跨语言与事件证据。

## 第三批预检和执行卡

CodeGraph 定位 build_schedule、discover_project_source_files 和门面。原生隔离 impact_preview 对 build_scheduler_metadata、scan_file_mtimes 和 run_project_analysis_once 为 HIGH，build_schedule、项目模型符号有重名 UNKNOWN。复现两组 7 路径，.sources、target/generated、out/.cb/src 普通改名与同长保时改名均在内存和重启返回旧图。原因是从根枚举提前跳过。调度器增加受限文件输入，CLI 复用 CJPM 清单、构建成员和源码发现，范围不可靠不命中缓存。保留其他语言与图契约。
第二步复用默认 symbol 门面按需查静态证据，平台按显式接口和条件逐项核对，原生按显式清单和声明定义签名核对，回调只追明确注册形态。禁猜平台、类型、链接和运行时执行，不加 CALLS。写集限 scheduler、CLI、必要的仓颉事实、独立 fixture、测试与本记录。保持冻结区小接线，不动生产、用户缓存/配置、索引、业务仓、预览或独立评测。失败降为未知。按新鲜度与证据查询两片回退。

取证预检。handle_symbol_with_routing 为 HIGH，discover_files、native、run 和 overview 多义 UNKNOWN。选择现有 symbol 增加按需 evidence 模式。用分析图中的声明范围、条件和已解析边核实来源。复用 dev_bindings 原生解析器，外部名仅指显式清单对应关系。无运行时验证，不改变普通回答。

## 第三批开发版结果

路径 `target/dev-queries/codelattice`，SHA256 `bdc7d1d1bce6a77a6679304c2b9f5ed29c5f862c9ecebd748760fc007fe80f59`，225abf4f 上累积本地改动。试用见 docs/guides/dev-queries.md。

### CJPM 新鲜度

复用 resolve_workspace_manifest、active_members、discover_source_files，由 CLI source_schedule 给 scheduler 传源码和清单路径。任务前后、普通及持久命中、项目规模判定、文件时间检测均遵循此输入集，版本 4。来源不能核对时调度无 reuse 决定，预热报错，保留普通分析诊断。单独使用 scheduler 的无路径通用入口仍是目录递归，项目客户端须用适配器。显式根以下沿用分析器跳过隐藏子目录和 target 的语义。未新增外部路径支持，不能保证符号链接环、并发改回或非原子读盘时的一致性。

- 基线两份独立脚本各 7 个根，两次均有 3 个根在进程内、重启后返回旧名。修后 14/14 新名正确。新增默认 stdio 测试覆盖七路径、保时改写、新增删除、job 和重启。多成员根需显式选项目，用 full 的 symbol_search 单独验证包含 .src 的成员。选定子项目仍走正常门面。
- 最初只改调度指纹，vendor/1.cj 改写仍导致重建，再查到旧 mtime 枚举也收录了它，改成按实际源码根取时间。基线对照 GUI 副本，vendor、node_modules、target/tmp、.artifacts 各 250 个 4 KiB 无关 .cj，加入前后同根 symbol_search 查 mount。加入后首次由 none 44.92 ms 变为 memory 3.00 ms，随后 5 次中位数 17.15 → 2.54 ms，未加入时 1.05 → 1.24 ms。指纹与 job 文件范围不随这些文件增加。源码内容读取按清单选中范围，Markdown 检查、工作区路由仍可能枚举其他目录的元数据。没有承诺全请求恒定时间。
- 502 文件改一处仍解析 1、复用 501，三次 122.1 / 109.2 / 116.0 ms 对关缓存 1834.0 / 1845.5 / 1856.8 ms，逐图一致。大项目链路测得冷提示 9 ms、job 2263 ms、热查均值 28 ms，保留冷门槛，较上一批多次元数据检查有代价。

### 按需静态证据

红例为缺少 evidence 模式，另有跨文件遗漏。当前沿用六工具 codelattice_symbol，传 mode=evidence、language=cangjie、root 指向 fixtures/dev-queries/gui 的绝对路径，name 为下表之一。普通回答不附加结果，图上不新增边或常驻索引。默认、daily 和 full 均经 initialize、initialized、tools/list、tools/call。每项一次工具调用，下面为 daily 的 content text 字节与耗时，含冷暖差异，不是 token 或盲测。

| name | 字节 / ms | 范围与结果 |
|---|---|---|
| Writer | 1756 / 15.2 | 显式基类，Linux 签名原文一致，Windows 不同。删方法提示未声明。同一单模块同包的公开接口支持跨文件候选，异包不关联。同名歧义降级 |
| measure | 1083 / 15.3 | render 的直接调用和清单 gui_width、头文件、C 定义 |
| cursor | 925 / 2.6 | gui_cursor 在 .m 中的 C ABI 定义，不含 ObjC 消息派发 |
| mount / onSave / registerClick | 902 / 14.9，904 / 1.9，938 / 1.8 | 可按三端 name 或快照 ID 反查单语句静态传参，位置 src/main.cj 第 24 行。遮蔽、同名重载、字符串保留未知 |

只比较实际发现的显式实现，未提供目标平台清单时无法断言整个平台文件缺失。签名按原文，参数改名也可能提示差异。回调检查限 256 KiB 内同文件、顶层无参 Unit 调用者、单语句 register* 和无参 Unit 回调，不推断闭包、保存或触发。native_bindings 从 dev_bindings 示例抽出，CLI 仍复用，MCP 限项目根 bindings.json、project 为点号、64 文件及 8 MiB，externalName 是清单声明而非链接验证。缺清单、歧义、签名不合、仅字符串均不确认。不同文件非事务读取，源码变更后应重查。

### 第三批复跑与回归

按第一批隔离环境，设 CARGO_BUILD_JOBS=2、RUST_TEST_THREADS=2、RAYON_NUM_THREADS=2。运行下列命令和前两批的 Rust 专项。复核临时索引时承接前两批的 p0.index（必须已 read-tree HEAD 并加入 23 文件），末行仅对临时索引执行。

```bash
bash scripts/dev-query-build.sh
for s in evidence deletions incremental architecture cache-tests workspace-tests project-tests regression smoke; do python3 scripts/dev-query-$s.py || exit 1; done
python3 scripts/codelattice-mcp-memory-smoke.py "$CODELATTICE_MCP_BIN"
GIT_INDEX_FILE="${D:?}/p0.index" git add -- docs/guides/dev-queries.md crates/cli/examples/dev_bindings/{query,main}.rs crates/cli/src/{native_bindings,source_schedule,mcp_server/cj_evidence,mcp_server/daily}.rs scripts/dev-query-evidence.py fixtures/dev-queries/gui
```

新增 evidence 9 项通过，包含 502 个文件放在 target/generated 时冷查拦截、预热后查链和查绑定。原有删除 48 组合、增量 7、架构 9、开发 44 和 smoke 通过。engine/scheduler 17、仓颉 261（生产 smoke 忽略）、CLI lib 81、detect-changes 2、MCP 仓颉 3 通过。内存测试三入口保留 16、淘汰 4，持久 20 命中，50 job 历史有界。大图 footprint 峰值 435.7 MiB、热查 200.9 MiB、无请求回收后 74.8 MiB，DefaultMallocZone 活跃分配 304.1 MiB 降至 109 KiB，重启持久命中。单轮数值波动，不声称减少了常驻峰值。

治理收尾。临时索引隔离执行原生脚本（与第一批相同，仅调整定位、临时报告路径和最终审查的索引），22+347、并发和变更 smoke、fmt 和 diff 均过。compact 旧偶发本次没再出现，仍未归因。默认审查 100 符号触及展示上限，改用 --limit 1500 后 daily 与 strict 均为 critical，36 文件、1 重命名、113 符号、38 未映射块，7 直接、10 高置信关联，未截断。两模式各重跑一次，按完整记录排序后变更符号一致，归属与项目列表相同。未跑全 Cargo 工作区、真实仓库、真实链接或客户端 AI 体验，不参与盲测。未改生产或用户索引，未提交发布。待独立复核后下一批先量化多进程重复持有和计算，再决定共享策略。

## 第四批 P2 预检与执行卡

CodeGraph 和隔离 impact_preview 定位。native、resolve 重名 UNKNOWN，try_load_persistent、save_persistent、lookup_analysis、probe_analysis_cache、get_or_analyze 为 HIGH。C 头文件三例已复现，遍历每个 declarator，嵌套、冲突和条件保守处理。先量化独立进程握手、顺序/并发、异根、恢复和空闲，按结果决定是否局部协调。现有图和文件事实均同目录临时写入再 rename，MCP 内有单进程互斥，未见跨进程合并。只在测试开关下采集计数。禁止常驻服务、跨根复用、生产替换、用户缓存/索引/配置、现有进程、业务仓、预览和盲测。写集限 CLI 原生解析和缓存小接线、测试脚本与文档，分两片可回退。仅创建小规模隔离进程，空闲测试缩短间隔，不把 RSS 合计等同于系统增量。

P2 技术判断。facade_auto_job_check 和 run_subcommand_with_timeout 为 HIGH，list_succeeded_jobs MEDIUM。基线四进程同根同时冷查有 4 次构建和 24 次解析，顺序和闲置恢复各读 2 遍完整 JSON，单进程活跃堆约 6 MiB。选择复用原子发布的不可变磁盘版本，尝试有时限的同槽首建协调，跳过无本地关联 job 的小型仓颉项目重复探测。保留每进程独立内存索引，避免跨进程改图和版本迁移。ADAPTER 失败、超时、禁用时独立运行。禁止拿长期锁阻塞其他请求或同步绕过大项目限流。

## 第四批 P2 开发结果

### 原生声明

复核脚本在隔离副本复现了三个问题。多项里重复原型或签名冲突均误肯定，唯一有效声明位于第二项却漏查。现遍历每个 declarator，按目标标识符取行号，保留共享类型、链接与条件检查，复杂指针与括号声明不能直接套用定宽签名。三例分别为 unknown、unknown、static_binding。脚本 test_declarator_list 的 12 种列表含首中尾、换行、重复、静态条件、非目标、字符串和指针，CLI 和 MCP 同验。旧版其中 11 种跑红 6 种，后补的括号嵌套也降级。未引入类型推断、预处理或真实链接。

### 多进程对照

本地开发构建 `target/dev-queries/codelattice`。原始第三批 bdc7d1d1，补 C 修复和显式 trace 计数的基线 c4cdda9602d6e9477794348a0687fab32525f39962728cb9aace6109403dbc11，改后测量 34cfa0f90b9fbca832a849fcd4b0cca89c7e3c044282800c8607205963e91b2b。仅纠正一行任务判断注释后最终开发构建 b32afb5d1a713ceab83f09f8e5f1c79e3d826684c707525c9c031ca91c9ee564。分别保留临时目录 /tmp/cl-p4.wCPPOK 下 measured、after-bin 和 baseline、after 原始 JSONL。下面的时间仅为本机调试构建单轮，不估计生产收益。

默认六工具 stdio 初始化和列表后，用相同临时缓存、独立子进程查询 entry 的 callees，断言精确目标。每根 6 文件、720 个简单函数加入口和目标。每进程 Rayon 限 1，最大 4 客户端。serial 依次查同根，parallel 同根并发，distinct 不同根但同相对路径、不同目标。冷查栏按进程顺序，热查和恢复为各进程中位数，单位 ms。构建、解析和整图 JSON 解码列按一次组内查询累加，来自 opt-in stderr trace，未统计协议 JSON 解码。热查各组均无构建和整图解码，恢复均未重新解析。

| 进程及方式 | 冷查前 → 后 | 构建/解析文件/解码 | 热查 | 空闲恢复 | 恢复解码 |
|---|---|---|---|---|---|
| 1 serial | 225.7 → 207.7|1/6/0 → 1/6/0|14.6 → 12.6|82.2 → 56.9|2 → 1 |
| 2 serial | 224.9/82.9 → 204.4/59.2|1/6/2 → 1/6/1|13.3 → 12.4|80.4 → 57.0|4 → 2 |
| 2 parallel | 222.0/222.0 → 254.1/204.7|2/12/0 → 1/6/1|16.6 → 12.6|80.2 → 57.7|4 → 2 |
| 2 distinct | 220.8/220.9 → 202.7/202.6|2/12/0 → 2/12/0|15.2 → 13.2|77.3 → 58.2|4 → 2 |
| 4 serial | 202.5/75.9/74.7/77.0 → 205.7/58.3/58.9/59.1|1/6/6 → 1/6/3|13.2 → 14.2|75.0 → 58.0|8 → 4 |
| 4 parallel | 212.9/212.8/212.8/212.8 → 262.9/210.0/260.6/260.6|4/24/0 → 1/6/3|14.1 → 13.6|75.7 → 58.4|8 → 4 |
| 4 distinct | 207.4/207.3/207.4/207.2 → 204.6/204.9/204.6/205.1|4/24/0 → 4/24/0|13.5 → 13.2|75.8 → 59.2|8 → 4 |

同根并发减少重复构建，但其他三个客户端的首次返回慢约 48–50 ms。暖查询无稳定速度收益。未引入 mmap 或守护进程。磁盘快照通过原子发布复用，进程内仍需独立反序列化和建 GraphView，常驻副本数量不变。按当前证据，替换所有查询所依赖的 JSON/Arc 索引不符合小范围可逆目标。

vmmap -summary 逐进程测量，MiB。DefaultMallocZone 活跃分配前后均约 0.03（仅启动和握手）→ 6.13（冷及热）→ 0.03（无请求 5.5 秒，阈值临时调至 4 秒）→ 6.13（恢复）。四进程活跃分配合计约 24.5 MiB。进程 footprint 原版热查 16.0–17.0，改后 16.3–17.0，改后仅启动 3.53–3.59，空闲 16.3–17.0，恢复 16.4–17.1，峰值至 17.3。此规模下释放堆没有立即让物理页回落。只读库 resident 改后约 36.4 → 43.6，可能包含共享页。未测共享页独占比例和全系统物理增量，未将 RSS 相加，未含已退出分析子进程的临时峰值。

### 复跑和边界复核

沿用本计划的隔离 HOME、缓存、构建与上三批测试命令。scripts/dev-query-processes.py 用临时目录与隔离子进程。可用同一个最终二进制关闭开关作行为对照。仅临时索引子 shell 中在之前的清单上加末行。

```bash
python3 scripts/dev-query-processes.py --verify
CODELATTICE_CJ_COORDINATE=off python3 scripts/dev-query-processes.py
python3 scripts/dev-query-processes.py
GIT_INDEX_FILE="${D:?}/p0.index" git add -- crates/cli/src/{mcp_job,mcp_server/cold_start}.rs scripts/dev-query-processes.py
```

- source_schedule 负责 CJPM 调度输入，analysis-scheduler 核对文件内容，analysis-engine 承载文件事实，仓颉 pipeline 汇合和校验。文件槽以根、路径分开，清单、源码与适配版本不同不能复用。相同路径只覆盖一份，两个根共 12 个文件槽，改名三次再同路径编辑实测 15 个。旧路径无自动清理。
- MCP 的 cold_start 仅协调 Query 下仓颉整图缺槽的首建，等待者看到发布或约 500 ms 后按常规路径验证，非阻塞锁不支持时独立运行。正式 job、已有过期槽、超时和独立缓存目录都可能重复构建。无任务且不超过原同步阈值 10 文件时跳过门面多余探测，保留真正的读取与校验。有同根 job 或大项目仍按原路径，可能解码两次。未改外部协议、单进程预算和空闲周期。
- 锁由内核在退出时释放，零字节文件保留以免竞争者换 inode。清图不会清文件事实和锁槽。异常终止可能留下隔离临时文件，读取只认正式槽。--verify 实测同大小保时更新及还原、同路径不同根、整图错版本/格式/语言/语义/根、截断内容、禁缓存、禁协调、四客户端竞读均过。中断模拟用私有子进程持相同系统锁写半份临时文件并异常退出，未杀真实 MCP。占锁超时后独立查询成功，后续重启读正式槽。版本校验使用已有缓存协议版本和仓颉语义常量，不是每次二进制 SHA 自动失效。没有保证并发改回原值或手工篡改有效载荷的原子一致性。
- 完成 P0、两项 P1 和 P2 开发版验收，保持独立运行。新增多声明用例后 evidence 10、删除 48 组合、增量 7、架构 9、原 44 与 smoke 均过。Rust engine/scheduler、仓颉、CLI lib、detect_changes_regressions、MCP 仓颉通过。内存回归 20 根三路径各保留 16 淘汰 4，磁盘 20 命中，50 job 回收正常。36000 函数大图峰值 439.8 MiB、热查 203.2、空闲 75.1 MiB，重启持久命中。未执行全工作区 cargo test、生产分析、真实业务、独立盲测或发布。旧 compact 偶发仍无确定归因。

### 全路线收尾

按第一批隔离方式复跑原生 precommit。fmt、diff、22 个 productization、347 个 MCP（含旧 compact）、并发与变更 smoke 通过。Rust 专项 engine/scheduler 17、仓颉 261（生产 smoke 忽略）、CLI lib 81、变更 2、MCP 仓颉 3。最后一次 --verify 在最终构建持锁 518.5 ms 后完成独立降级，重新运行第三批独立脚本与 evidence 10 项均通过。临时索引排除 preview 和 .DS_Store，daily / strict 各两次 --limit 1500 结果均为 critical，39 文件、123 符号、40 未映射块、7 直接项目、10 高置信关联，未截断。按完整记录排序比较符号内容，归属、未知块、项目和摘要相同。静态 critical 与未知块需人审，不等于运行时故障或覆盖证明。本地待独立复核，未提交、推送、安装或修改生产配置。

## P2 补验预检与执行卡

复核脚本在独立副本复现 10 文件一次建图、11 文件各解析 11、502 文件各解析 502。CodeGraph 与原生隔离 impact_preview 对 spawn_project_job_worker、submit_project_job、try_warm_facade_cache_from_result、warm_from_result、facade_auto_job_check、try_load_persistent、run_project_analysis_once 均为 HIGH。同步协调未覆盖默认异步入口，需修正 P2 结论。选择仅为自动触发的仓颉冷建携带内部策略标志，保留队列、显式 job 和限流。worker 在持有进程内锁之前等待，正常缓存校验通过才接管分析结果，再走原预热和发布前复核。不能确认、写者退出或等待到期独立分析。拒绝共享可变图和后台服务。写集限 CLI 缓存 helper、任务小接线、engine 统计可见性、隔离测试与文档，不动预览、用户索引、生产、盲测及其他仓库。回退沿用 CODELATTICE_CJ_COORDINATE=off。

### P2 补验结果与适用范围

基线 225abf4f 加本路线未提交改动，旧开发构建 b32a…e564。最终 target/dev-queries/codelattice SHA256 `1e2d2251417308f1d0aa11186b9c6a3df31d0d8f03e46a616af24c7c1a6e9a16`。从仓根用隔离环境运行，脚本仅以临时样本启动自己的 stdio 子进程。

```bash
bash scripts/dev-query-build.sh
export CODELATTICE_MCP_BIN="$PWD/target/dev-queries/codelattice"
python3 scripts/dev-query-job-sharing.py
python3 scripts/dev-query-processes.py --verify
python3 scripts/codelattice-mcp-memory-smoke.py "$CODELATTICE_MCP_BIN"
```

更正上一节异步范围。默认仓颉查询触发的冷 miss 也参与协调，显式分析、强制及过期重建不保证消重。前台仍按原阈值判断，后台只用本地文件锁和原校验逻辑。等待者占一个本地调度名额，期间可查状态和取消，不占用进程内全局锁等其他写者。锁等待预算 5 秒，折中覆盖本样本约 2 秒冷建，超时不限制随后的本地分析时长。目录、版本、语言、CJPM 输入与内容指纹、完整性及发布前指纹需通过校验。原图不复制给第二个持久槽。任务分别报告来源、命中、解析量，恢复仍要解码、读取并校验输入和构建进程内索引。预热失败的自动任务保留错误，不能报成功。mcp_server.rs 35650 行只接线，协调在 cold_start.rs 143 行，状态与排队由 mcp_job 管理。无新工具、常驻服务或协议依赖。

隔离记录 /tmp/cl-jobs.INdbQ5 下 red、final-green（复核脚本副本）及 final-share。两进程各完成默认六工具握手、entry → alpha、自动任务状态、详情与实际 resumeCall，显式 job 保持 project-once。10 文件一直一次建图，11 文件从 11+11 到 11+0，502 从 502+502 到 502+0。复核脚本的 502 最慢从 2259.3 到 2337.7 ms（轮询间隔 100 ms）。新脚本同构建开关对照如下，单位 ms 和 MiB，单轮样本不能证明稳定延时收益。

|502 文件|拿 jobId|到续查完成|footprint / 峰值|活跃堆|
|---|---|---|---|---|
|关闭协调，两边独建|5.9 / 5.9|2154.8 / 2129.2|23.9 / 24.1，24.0 / 24.1|7.95 / 7.95|
|开启，首建与恢复|7.3 / 7.3|2153.8 / 2245.0|27.0 / 27.1，20.2 / 20.4|7.95 / 7.97|

收益是少一次全图分析。每个进程仍独立持图，库驻留页可能共享，不累计为系统独占量。不同根和关闭持久缓存均各建一次。持锁时重复请求沿用原任务，取消后排队的另一根正常启动。损坏图、同长保时改写、清单改隐藏源码根均拒旧图。超时 5041.1 ms 后本地建图（文件事实可复用）。仅终止临时写者后另一端解析剩余 327 份并查对。建图中改源，首建失败且未就绪，另一端重算一份并返回 delta。退出时机影响重算份数。没有模拟远程文件系统和真实业务仓。

专项和常规回归通过，含 evidence 10、纯删除 48、incremental 7、architecture 9、缓存 9、工作区 7、项目 15、regression 13、smoke、同步 --verify 和内存回收（大图命中 footprint 201.6，空闲无新请求 74.6 MiB）。Rust engine/scheduler 17、仓颉 261（生产 smoke 忽略）、CLI lib 81、变更 2、MCP 仓颉 3 通过。上述常规回归后只调整 worker 排版，最终构建重跑补验与原脚本。

隔离 precommit 全过（22 productization、347 MCP 含 compact、并发及变更 smoke）。默认窗口只显示 100 符号。临时索引排除预览及 .DS_Store，--limit 1500 日常与严格各两次，均 critical，40 文件、141 符号、41 未映射块、7 直接项目、10 高置信关联，未截断。两次按完整记录排序后符号、项目、归属和未映射块一致。先前 compact 偶发失败仍未归因。仅开发版，未提交推送或部署。
