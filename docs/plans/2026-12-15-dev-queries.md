# 本地开发版查询路线与执行卡

冻结基线为 f0e3c0d3 加未提交 MCP 内存修复，独立的 debug codelattice（tree-sitter-cangjie），不碰安装、全局配置、用户缓存、业务仓或 desktop 预览。所有试验只用隔离进程、fixture 或合成快照。写集 crates/cangjie、crates/cli、fixtures、scripts 和本计划。禁止推送部署、执行目标代码、类型推断、条件求值和伪造跨语言调用。

1. CodeGraph 与本仓 impact_preview 确认提取及发边 HIGH（2–7 文件），symbol_node_id 名字有歧义。先复现，再让声明、来源、目标与诊断共用身份，唯一旧 ID 不变。AST 记录未解析调用，候选不进 CALLS。
2. 门面与风险 HIGH（3–5 文件），tools_list MEDIUM。走现有 symbol/change_review，小模块投影，精确定位优先，保留原协议，测声明和调用负担。复测内存。避免引入新 SDK，语言服务如能提供带配置和版本的绑定可另作证据。
3. 跨语言先以声明、签名、显式绑定和源码位置做只读证据，未知不连边。以快照复用为优先，避免服务器膨胀。
4. 对照基线和两个独立工作区的静态快照，检查包依赖、接口、平台、回归建议及跨分支风险。单独评估每片，保留可运行命令和局限。

### 第二批执行卡补充

实际重现 C++ portable-smoke duplicate_edges，既有冻结报告也记录失败。扩写集仅加 crates/cpp/src/graph.rs。build_cpp_graph HIGH、resolve_callee MEDIUM，限制无类型接收者的候选集和低置信度，不删重复证据遮掩问题。workspace 合并、compare_runs、图投影与服务循环 HIGH，C/C++/ObjC/TS 初始化 MEDIUM，优先只读复用已有 parser 与 JSON，跨语言与多快照通过本地开发命令单独试用，MCP 不注册新工具。禁止把显式映射冒充运行时链接。
C++ 图过滤后仍红，确认 receiver 缺失。扩写集加 crates/cpp/src/extractors/call.rs，extract_field_call HIGH。只按 AST 字段分离，不推断类型。

### 快照执行卡补充

build_detect_changes_report、compute_workspace_impact、handle_compare_runs 均 HIGH。基线 analyze 单图 7 calls，analyze-workspace 合并后 0 edges，sourceId/targetId 未命名空间化。merge_edge、build_graph_section、build_insights 均 HIGH。修复别名，WebUI 透传仓颉声明事实，测试跨命名空间同名、端点和平台。拒绝从截断或不完整快照证明删除。

对照发现 job 专用 run_cangjie_analysis_with_trace 有独立分析循环，原生同名歧义 UNKNOWN，按查询入口 HIGH 处理。扩写集 crates/cli/src/lib.rs 仅接通共享事实。旧 job 预热后 runSave 错报 no_direct_calls，必须用独立进程验证。CJPM 工作区父图已经覆盖成员时跳过重复合并，失败或部分分析不作覆盖证明。

重新判断缓存复用。改条件 Windows → Darwin 后旧图仍被返回，job 成功也没有刷新。warm_from_result 和 get_or_analyze 均 HIGH，涉及 4 文件，后者 32 个直接调用方。仓颉没有能重建条件和反向候选的增量补丁，过期时重建，显式 job 发布新结果。保持其他语言增量策略。

## 开发版试用和收尾复核

本地开发构建为 target/dev-queries/codelattice 和 target/dev-queries/dev_bindings。运行入口仅需 Python 3.9+ 标准库。两个产物独立于治理脚本的默认构建。以下命令在仓库根执行，每个查询进程各用临时 HOME 和缓存。

```bash
bash scripts/dev-query-build.sh
python3 scripts/dev-query.py ask
python3 scripts/dev-query.py ask 'sym:src/main.cj:Function:saveFile#0@L8.1'
python3 scripts/dev-query.py ask methodOnly fixtures/cangjie/editor-analysis-regression
python3 scripts/dev-query.py ask Writer fixtures/dev-queries/cj
python3 scripts/dev-query.py ask shared fixtures/dev-queries/packages
python3 scripts/dev-query.py abi measure
python3 scripts/dev-query-smoke.py
python3 scripts/dev-query-bench.py --daily
python3 scripts/dev-query-bench.py --pair
python3 scripts/codelattice-mcp-memory-smoke.py target/dev-queries/codelattice
```

试用 AI 客户端可给独立临时会话指定 stdio 命令 `python3 $HOME/Desktop/codelattice/scripts/dev-query.py mcp`。脚本设置 CODELATTICE_MCP_TOOLSET=ai 和 CODELATTICE_MCP_DAILY=1。用 codelattice_symbol 的 search、callers、callees 或 codelattice_change_review 的 impact。普通查询带 root、language=cangjie、symbol，搜索用 query。compact=false 查看完整结果。带分页、深度等详细要求时仍走原路径。未改变全局 MCP 配置。跨语言、结构对照和工作区差量另走本地命令。已验证 stdio 协议，未接入正在使用的 AI 客户端。

### 1. 声明和调用证据

- 修改前同文件 saveFile 两个 ID 相同，两个平台调用归在一起，runSave 没有调用线索。现在第 6、8 行各有一个独立 ID，只连各自调用。第 9 行列出两个带条件候选，风险 UNKNOWN。调换顺序、去掉一支、同参数个数重载、端点闭合和歧义不发边均有回归。碰撞后缀按行和行内顺序生成，只适用于当前快照。换序或编辑后重新查询位置。残缺精确 ID 不允许模糊命中。
- 旧版 methodOnly 和 target 都显示零条。现在前者第 12 行第 47 列 receiver_unknown，提供第 5 行 Value.method 供核对，无 CALLS，后者新鲜且分析完整时返回 no_direct_calls。空集结论只覆盖分析器识别的直接调用形式。影响摘要与正文风险保持一致。Writer 可反查同文件显式列出接口名的 FileWriter，Writer.flush 只有声明。CJPM 的 alpha/beta 先选项目再用局部 ID 定位，实测分别只有各自的调用方。
- 普通查询、项目 job 和跨进程恢复均验证，条件修改 Windows → Solaris → Darwin → FreeBSD 分别覆盖磁盘、内存和显式更新。MCP 持久版本 3 → 4，旧缓存重新分析，未清用户缓存。过期仓颉图需要完整重建，可能增加修改后的首次查询时间。
- 不求值 @When，不推断当前平台、接收者类型或接口满足性。候选来自静态声明。官方语言服务若能返回附带源码版本、目标配置和定义位置的绑定，可另作高置信证据，本轮未接 SDK。
- 修复 C++ portable-smoke 的 logger.log 被当作同名自由函数问题。仅从 AST 提取 receiver，保留低置信限制。未扩展 C++ 类型推断。

### 2. 响应负担

对照为内存修复后的同机 debug 仓颉构建，试用为上述五种语言特性 debug 构建。冻结旧二进制作参数调用 `python3 scripts/dev-query-bench.py "$BASE" --tokens`，新构建用 `python3 scripts/dev-query-bench.py --daily --tokens`。可选 --tokens 需另备 tiktoken 与 o200k_base 编码数据。对照结果为实测 UTF-8 字节和该分词器 token，未计 JSON-RPC 封装、客户端提示词及模型输出。每题新进程执行 tools/list 后测首次请求和随后六次中位数，单位毫秒。每次回答新旧各一次 tools/call，旧版未能答出未解析原因和平台候选。精确追查某一分支再发一次 ID 查询。

| 问题 | 字节 前→后 | token 前→后 | 冷 前→后 | 暖 前→后 |
|---|---:|---:|---:|---:|
| tools/list 六项紧凑 JSON | 14544→8932 | 3198→2169 | — | — |
| caller | 7554→581 | 1682→163 | 29.13→16.25 | 32.42→2.22 |
| methodOnly | 7366→811 | 1626→217 | 26.51→16.09 | 30.75→2.27 |
| saveFile | 7545→552 | 1705→166 | 33.74→11.89 | 31.47→1.83 |
| runSave | 7123→1003 | 1584→286 | 28.80→11.31 | 31.39→1.75 |
| target | 7353→587 | 1623→164 | 34.60→16.04 | 34.18→2.29 |
| methodOnly impact | 8858→811 | 2052→217 | 29.66→15.31 | 32.19→1.62 |
| saveFile impact | 9015→552 | 2141→166 | 35.33→10.38 | 34.39→1.31 |

同特性复核只启用 tree-sitter-cangjie，caller 和 methodOnly 字节与 token 一致，冷 31.01/18.76，暖 2.88/2.37。冷查询有波动。暖查询省去主循环等待最多 25 ms 的轮询及允许工具的重复构表。未测真实业务规模，也未证明所有查询都提速。

### 3. 绑定证据

原先单语言快照没有可核对的完整桥接链。开发命令读取 fixtures/dev-queries/bindings.json 列出的范围，measure 实测从 cj/src/main.cj 第 9 行 width 到第 4 行 foreign 声明，再到 native/display.h 和 display.c 各第 2 行，显式映射和 i32(i32) 一致。activeTab 反向验证 @C 导出。layout 限 C++ extern "C"，cursor 限 Objective-C 文件内 C 函数，tabCount 仅检查 ArkTS 显式模块命名导入。五例通过。缺映射、去标记、同名重复定义、签名变化、纯字符串、缺 C linkage、错误模块等八个反例均为 unknown。仅支持有限定宽整数，未验证真实链接、动态注册、运行时转换，也不据此添加跨语言 CALLS。

### 4. 对照和多工作区

```bash
d=$(mktemp -d)
cp -R fixtures/dev-queries/baseline "$d/left"
cp -R fixtures/dev-queries/baseline "$d/right"
python3 scripts/dev-query.py snapshot fixtures/dev-queries/baseline "$d/base.json"
chmod 444 "$d/base.json"
# 编辑临时副本，或直接运行 dev-query-smoke.py 自动生成下述三组变更
python3 scripts/dev-query.py snapshot "$d/left" "$d/left.json" --base "$d/base.json"
python3 scripts/dev-query.py snapshot "$d/right" "$d/right.json" --base "$d/base.json"
python3 scripts/dev-query.py compare "$d/base.json" "$d/left.json" "$d/right.json"
```

- 旧 workspace 合并后 0 条边，修复后 24 条，含 7 条调用。CJPM 聚合样本 8 个重复计入的符号回到 4 个。仅对完整、未截断、无同键重载的仓颉快照计算可解析调用依赖，间接关系排除直接可达的同一对包。公开变化限可见性、符号、签名和显式父类型。未解析绑定另列。临时 Git 样本验证 snapshot 会附 native detect-changes 摘要，空行变动识别 1 文件、0 符号、1 未映射块。
- size 移入 metrics 后 storage → editor 消失，新增 storage → metrics、ui → metrics 和间接 editor → metrics，editor 与 storage 循环消失。按反向调用路径建议 testDraw 和 testSave，附前后版本和行号，testsRun=false。平台样本标出仅 Linux 修改，Windows 未动，需要人工确认是否漏改。
- 两个工作区并行生成差量。只读基线 3012 字节，左右差量 966 和 716 字节。左边改 Document.length 与 size 返回值，右边只改 ui/window.cj，报告 ui::draw 第 8 行仍按旧签名引用 size 的潜在冲突。基线 SHA-256 不变，错误基线被拒绝，单边重查一致。每个工作区仍独立完整分析，差量用于存储和对照。没有实现跨进程共享常驻图或增量解析。
- 两个独立 MCP 同时处理各加 3000 个函数的同源副本，只查到自己新增的 leftOnly 或 rightOnly。基线每进程活跃堆 25.2 MiB，试用 25.5 MiB。footprint 峰值分别为 48.6/48.7 和 50.5/50.6 MiB。新增证据有成本，此样本不足以支持引入共享服务。

### 5. 回归与风险

内存脚本重测同根 31 次命中 30 次，20 根普通分析、持久恢复、预热各保留 16 淘汰 4。第 32、50 次任务后清图的活跃堆 2152/2153 KiB。36000 函数超预算单图活跃堆 304.1 MiB，连续两次内存命中。footprint 峰值 426.5 MiB，任务后 302.1 MiB，缩短至 4 秒超时后静置 6 秒，未发新请求时活跃堆 107 KiB、footprint 70.2 MiB。恢复和重启后 demo35999 准确命中持久缓存。原始内存对照见同目录 2026-12-15-mcp-memory.md。

```bash
cargo fmt --check
git diff --check
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie
cargo test -p gitnexus-cpp --features tree-sitter-cpp
cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie,tree-sitter-c,tree-sitter-cpp,tree-sitter-objc,tree-sitter-arkts --lib --test mcp_server --test productization_commands
# 使用独立 HOME 和 CODELATTICE_CACHE_DIR，保留原 RUSTUP_HOME 与 CARGO_HOME
CODELATTICE_MCP_BIN="$PWD/target/debug/codelattice" bash scripts/codelattice-precommit-check.sh
```

相关测试仓颉 261 通过、1 忽略，C++ 13，CLI 79+387+30。原生 precommit 默认特性 22+347、并发和 detect-changes 17 项通过。全工作区 critical，临时 Git 索引仅纳入本次和上一轮内存修改仍 critical，44 文件、106 个变更符号、初次 18 个静态受影响项目，补齐记录后复测 19 个（比全工作区报告多出本次的 packages 样本），30 个未知块均为新文件，涉及两处不支持的 C# fixture 边界。重点复核共享服务循环、过期重建、跨项目边界和风险投影。未执行全工作区全特性测试、真实项目、长时间驻留、生产安装或发布。原用户索引与 desktop 预览未写入。

## 第二轮预检与执行卡

独立复核后重新判断。WebUI 的 150 个节点中仅 90 个分给符号，展示窗口不能证明工程完整。CodeGraph 定位 build_graph_section、inspect_cangjie_project 和 ImportBindingTable。原生评估展示与合并 HIGH（3–4 文件），分析与绑定 HIGH（3–6 文件），门面和影响 HIGH（5 文件），tools_list MEDIUM。选择已有 analyze 完整 CJPM 图、按文件和端点核验、分组匹配重载，再以独立差量保存，避免额外服务器和重复图拷贝。显式限单 CJPM 根含成员，拒绝混合、越界、歧义和部分解析。保留展示上限。

写集为 scripts/dev-query*、scripts/dev_review.py、crates/cli/src/webui_snapshot.rs、MCP 门面及 daily helper、crates/cangjie/src/extractors/references*、crates/cli/examples/dev_bindings、定向测试及本计划。沿用本页隔离与禁止项。先冻结红例，再验证大图尾部变化、移动与重载、正式握手、模块边界、条件继承、值绑定和两边 API 冲突。无法证明绑定就保留缺口。禁止全图无界复制、平台求值、改用户安装、缓存和既有服务。

补充 call_chains。老路径仅读 source/target、type 和名字子串，丢失仓颉 sourceId/targetId 和精确 ID。原生链路 HIGH，沿用小 helper，走已裁剪的 GraphView，设深度与数量上限，歧义时返回候选并停止遍历。

同包补边需等待全部文件声明事实齐备。扩写集限 crates/cangjie/src/graph.rs 入口、私有 helper 和 crates/cli/src/lib.rs 的同一处调用。attach_declaration_facts 与 module_root_for_file 为 MEDIUM，发边 HIGH，job 入口同名歧义按 HIGH 处理。仅完整分析、同模块同声明包、可见且唯一的顶层函数可绑定，拒绝条件或导入冲突。

补充复核发现函数参数 foo 遮蔽同包 foo 时误连。记录局部绑定并拒绝按名字补边，不推断函数值。route_ask_intent、build_whatif_result HIGH（2–3 文件），只让其已有链路构造函数复用仓颉查询，非仓颉协议不变。

### 第二轮收尾与试用（待独立复核）

本节覆盖上一轮关于快照输入、重载、缓存和试用参数的说明。开发产物仍为 target/dev-queries/codelattice、target/dev-queries/dev_bindings，脚本运行时隔离 HOME 和缓存。快照用 Python 3.11+ 标准库 tomllib。基线和差量格式升至 cj-review.2 和 cj-delta.2，旧版曾静默漏项，请以源码重新生成，不混用。MCP 缓存版本 5，避免复用缺少条件和同包边的旧图。

```bash
bash scripts/dev-query-build.sh
python3 scripts/dev-query.py --help
python3 scripts/dev-query.py ask saveFile --chains
python3 scripts/dev-query.py ask 'sym:src/main.cj:Function:saveFile#0@L8.1' --chains --depth 2
python3 scripts/dev-query.py ask runSave --chains --direction downstream
python3 scripts/dev-query.py ask MultiInitClass.init fixtures/cangjie/portable-smoke --page 0
d=$(mktemp -d)
python3 scripts/dev-query.py snapshot fixtures/cangjie/portable-smoke "$d/base.json"
python3 scripts/dev-query-regression.py -v
python3 scripts/dev-query-smoke.py
python3 scripts/dev-query-bench.py --daily
python3 scripts/codelattice-mcp-memory-smoke.py target/dev-queries/codelattice
```

- 第一轮本地二进制跑初始 9 组测试，16 个失败断言、6 个错误。91、145、149、150 条均只保存 90 条，151 和 3500 报错，portable-smoke 的两个构造函数冲突。单独补测 call_chains，单文件与跨文件均为空，两个平台无歧义提示。扩充边界后第二轮 13 组通过。第一轮 MCP、ABI、工作区 smoke 通过。
- snapshot 改为一次读取 analyze 的完整仓颉图，不经过 WebUI。对照清单、文件哈希、分析报告、数量、文件所有权、行范围、所有边端点及调用两端身份。不完整、混合、越界、没有唯一键、错误基线等拒绝比较。WebUI 保留 90 个符号窗口，检查实际保留节点和边。89/90/91/145/149/150/151/3500 每个样本都保存全部声明，并且只检出末尾函数的返回类型变化。
- 单文件 3500 个公开函数，f3499 从 Int32 改为 Int64。macOS /usr/bin/time -l 实测 debug 基线 3.60 秒、1035128 字节；差量 3.59 秒、1 条、436 字节；对照 0.04 秒。三次最大 RSS 分别约 85.2、85.3、33.6 MiB。每次生成仍全量分析，差量只减少落盘和复查负担。耗时取单轮，未用于推断真实工程性能。
- 项目标识以 CJPM 包名或工作区成员清单校验。模块、包、声明名含所属类型、条件、种类分组，组内签名优先，剩一旧一新时按签名变化配对。多对多保留新增删除并列 ambiguousGroups，重载不靠行号配对。只挪行单列 lines。portable-smoke 完整 22 条。签名为语法文本，不能证明类型等价。没有 package 的文件按模块目录隔离，不补未声明的包关系。
- 同包补边限完整图和未被文件内、导入、局部绑定占用的简单调用，要求模块和声明包一致、唯一、可见、参数数目吻合且无条件。覆盖私有、重载、不同 CJPM 成员、参数遮蔽、条件。保留 @When 原文及外层类型、foreign 条件。外层条件和 ArkTS import type 分别从正常绑定副本单独改动，均降为 unknown。无类型推断或运行时验证。
- 正式 stdio initialize、initialized、tools/list、tools/call 通过。name 和 symbol 兼容，15 个同名声明通过 candidateCount、truncated、page、pageSize、nextPage 分三页取全。call_chains 同时支持 query，复用单跳缓存和已筛选邻接表，A → B → C 的两个直接调用可从两端或中间查询，深度 1 明确截断。精确选择 Windows 只到 saveWindows，歧义和未解析位置进入 missingEvidence。保留现有大项目同步延迟分析门槛，深度至多 6，路径默认紧凑最多 5 条，详细最多 20 条。
- 两侧独立修改 baseline 中 editor::size 至 Int64 / UInt32 会提示接口冲突，两边同改无提示，删除对修改和异文件调用方仍有回归。建议仅供静态复查。开发版日常工具声明 9150 字节、o200k_base 2230 tokens，caller / methodOnly 回答 581 / 811 字节，暖中位 2.34 / 2.57 ms。
- 复跑上节仓颉测试 261 通过、1 忽略，五特性 CLI 79 + 387 + 30 通过。原生 precommit 产品化 22、MCP 347、并发和 detect-changes 17 项通过，静态 critical 涉及 19 项目。内存回归三入口均保留 16 淘汰 4，36000 函数活跃堆 304.1 MiB，footprint 峰值 423.2 MiB，任务后 291.9 MiB，缩短空闲测试回落到 58.3 MiB，活跃堆 107 KiB，持久命中正常。
- 限制为单个完整 CJPM 根或其工作区，成员身份变化需要重建基线。扫描忽略 .git、.codegraph、target、build、node_modules，常用混合语言后缀会拒绝，未支持任意构建布局、任意同名别名、宏条件求值、编译器语义、真实仓库与长驻压测。没有提交、安装或发布。

最终 cargo fmt --check、git diff --check 和独立临时索引 diff --check 均通过。仅纳入本轮及先前本地开发修复的临时索引 detect-changes 为 critical，47 文件，122 个变更符号，静态覆盖 18 个项目，31 个未映射块均为新文件。真实 Git 索引保持不变。独立复核重点为完整图、失效策略和调用链边界。

## 第三轮预检与执行卡

第二轮开发构建为对照。CodeGraph 定位 extract_with_facts、package_calls 和缓存，隔离原生评估声明汇合和发边 HIGH（3–6 文件），get_or_analyze HIGH（32 个直接调用方），查询、冷启动门槛和缓存探测 HIGH（2–5 文件）。同包候选不能按文件先后选择。复用模块和声明包索引，简单自由函数按可见性和确知位置参数个数过滤，不能证明则给候选。大型链路走现有缓存读取流程，在进入分析前明确停止，避免探测再加载或过期回退重算。严格对照仍默认，可选 CJPM 声明范围绑定基线，披露排除项。
写集限仓颉 references、evidence、graph/package_calls、相关测试，CLI mcp_server.rs 和 cj_chains helper，scripts/dev-query*、dev_review.py、本计划和开发试用短文档。先保留移动、同参、预热后重查和范围红例，验证三条入口一致、500 文件边界、持久恢复、裁剪、失效及口径不兼容。沿用隔离和停线，不接触用户缓存、安装或真实工程，不提交发布。

### 第三轮收尾与试用（待独立复核）

统一入口见 [开发版试用](../guides/dev-queries.md)。本轮只衔接第二轮工作树，没有改动本机安装。构建仍为 target/dev-queries/codelattice 和 target/dev-queries/dev_bindings。

- 原二进制初试 6 组，12 个失败断言、2 个错误。pick(1) 在两参文件中被错误绑定，移动到一参文件才正常。相同参数个数、条件、默认参数也会过早绑定。502 个文件预热后返回空链，单次试用命令不能续查，原先没有可选范围。
- 项目内简单自由调用延迟到包声明齐备后选择。索引按模块、声明包、名称分组，逐调用点只过滤同名组。校验可见性和位置参数数目，构造器、导入及变量遮蔽保留各自处理。未知保留正反查候选，单个有条件的定义也不证明平台适用。没有实现可选参数调用匹配、参数类型推断、完整词法作用域或跨模块猜测。MCP 缓存版本 6，避免复用上一轮错误绑定。
- 两个旧预期随新口径调整。一个条件分支仍需保留候选，另有无条件单分支确认可发边。零参数和一参数两个不同签名中零实参只连前者，同参数个数仍保留歧义。原有同文件 reason 和 0.80 置信度契约经测试发现偏差后已恢复。
- 500 文件可直接查链。大于 500 的仓颉项目只读新鲜缓存，沿用同根、语言、strict、源码、清单和调度检查，未命中或过期时在同步分析之前返回预热提示。按排除前缀裁剪邻接表，原图只读分析完整性。查询入口不提交任务，开发脚本遇到提示在同一会话预热一次并重发，状态轮询约 90 秒上限，适用于独立短命令。长期使用需保持同一 stdio 会话。tools_list MEDIUM，补齐现有 wait 和 timeoutMs 参数声明，handle_facade_job HIGH 未改。
- 实测 502 个文件冷请求约 9 ms，任务与状态检查约 2085 ms，连续精确 ID 查链均为 fresh_snapshot 内存命中，平均约 13 ms，保留一个缓存项、同步未命中计数 0。修改源码后旧图被拒，第二次预热返回 newLeaf，重启恢复持久命中 1 次，再改源码后新进程拒用旧持久图。501 文件单命令直接返回两跳链。数字为本地 debug 单轮实测，未承诺真实工程时延。
- 默认 strict 保留。--scope cjpm 在 editor-analysis-regression 中保存 8 个符号，披露 syntax 下 7 份独立样例和 README，额外 Python 与 C 文件也披露。按活动成员和 src-dir 校验，排除项不参与结构和 Git 变化结论。第三版快照绑定范围与模块身份，拒绝混用旧基线、不同范围、重定向目录、丢失的已选文件和解析错误。该范围有意拒绝判断整文件删除。真正的文件删除建议在完整严格范围内复核。
- 复跑 scripts/dev-query-project-tests.py 7 组、scripts/dev-query-regression.py 13 组以及 scripts/dev-query-smoke.py 的 MCP / ABI / workspace 通过。仓颉 261 通过、1 忽略，五特性 CLI 79 + 387 + 30 通过。cargo fmt --check 和 git diff --check 通过，隔离原生 precommit 默认特性 22 + 347、并发及 detect-changes 17 项通过，全工作区风险 critical，静态覆盖 18 项目。未运行真实业务、全工作区全特性、编译器语义或长时驻留验证。
- 内存脚本两轮通过。20 根三入口各保留 16、淘汰 4。单独运行时 36000 函数超预算图活跃堆 304.1 MiB，缩短超时后无新请求回落到 107 KiB，持久恢复准确。footprint 峰值 423.4 MiB，任务后 263.4 MiB，空闲后 179.1 MiB，其中 DefaultMallocZone 报空闲约 168 MiB。与其他测试并跑时峰值 489.2 MiB、空闲后 320.6 MiB，活跃堆同样为 107 KiB。分配器留存和系统计量存在波动，不能承诺释放图后系统立刻归还全部页面。
- 仅本地开发改动（含前三轮和内存修复）通过临时索引 diff --check。独立 detect-changes 为 critical，49 文件、123 个变更符号、18 个静态关联项目，33 个未知块均为新文件。两个 desktop 预览未纳入，真实索引未改变。未提交、推送或部署。

## 第四轮预检与执行卡 · 2026-12-15

CodeGraph 定位 extract_with_facts、ImportBindingTable 和 emit_cangjie_reference_edges。引用入队后仍可能因目标不唯一被丢弃。原生 impact_preview 给出 HIGH，build_with_packages、extract_with_facts、attach_declaration_facts 分别跨 3、4、5 文件，emit_cangjie_reference_edges HIGH，get_or_analyze 有 32 个直接调用方，run_cangjie_analysis_with_trace 有歧义。潜在影响包括 CLI、MCP、job、持久恢复和快照。
依据[仓颉包导入指南](https://docs.cangjie-lang.cn/cjnative/user_manual/source_zh_cn/package/import.html)，同名函数可以参与重载。复用可见性和项目导入表，简单调用统一在图节点齐备后判定，按文件与名称索引。未知外部星号保留导入原文，不推断导出表。保留独立提取和构造器。
写集限仓颉 references 及小 helper、graph 汇合、CLI 汇合与缓存版本、开发查询脚本测试及本指南报告。先红后绿，复查原生治理与内存。禁止类型和平台求值、悬空边、全图逐调用扫描、修改安装或预览、真实仓与用户缓存、提交推送。缺证据保留位置，旧结果拒绝混用。

## 第四轮结果 · 导入函数

- 对照第三轮本地二进制和第四轮开发构建，同一份 baseline 副本仅增加 size(x: Int32)。第三轮 draw 无直接调用且无缺口，对照误删 draw 和 persist 两条边、storage → editor 和 editor/storage 环。第四轮两处均命中 size#0，反查 2 条，调用、直接依赖与环增删均为 0，公开接口只多一参版。初始 5 组红例 10 个断言失败、2 个缺失字段错误，最终 8 组导入场景通过。测试中修正重复使用同一差量输出文件名，保留快照拒绝覆盖规则。
- 构建导入表时按需为被引用文件生成与图一致的声明 ID，复用模块和可见性限制。显式、分组、成员别名、通配绑定与本包自由函数在出边前按实参个数和条件一起校验。保留显式 0.85、通配 0.70 及来源，不逐调用扫描整图。语法树也会把成员别名标为包别名，需结合声明路径核对。包别名占位不能当成已绑定函数。缓存 schema 7，开发对照版本 4，需重建基线。
- 只剩必需一参时，保留 window.cj 第 8 行和 files.cj 第 4 行，无确定边。单个 Linux 条件和 Linux/Windows 两个条件分别保留 1、2 个原文候选，各有两个可能调用方。校验了 job、持久恢复、精确 ID、链缺口、快照 missingBindings、换序、跨文件重载、私有和默认参数、局部遮蔽及同名冲突。项目内无冲突的 editor.*、包别名和具体 ArrayList 导入允许两个本包调用。std.collection.* 没有完整导出证据时保留两处候选并明确 uncertainImports。未做完整类型推断、条件求值、包限定调用或重导出解析。只比较已确认边，有缺口时需要人工复核依赖删除。
- 当前二进制 target/dev-queries/codelattice。项目测试 15 组、规模回归 13 组、MCP/ABI/workspace smoke 通过。502 文件单次冷请求 9 ms，任务 2054 ms，热请求平均 11 ms。仓颉 261 通过、1 忽略，五特性 CLI 79 + 387 + 30 通过。未跑全工作区全特性、真实业务、编译器语义验证或长期驻留。
- 内存 smoke 通过。20 根三个入口各保留 16、淘汰 4。同根 30 次命中，32 和 50 次 job 后清图的活跃堆分别约 2152 和 2153 KiB。36000 函数超预算图命中后活跃堆 304.1 MiB，缩短空闲时间后无新请求时降至 107 KiB。footprint 峰值 423.0 MiB，命中后 212.0 MiB，空闲时 175.8 MiB，恢复与重启可查尾部函数。macOS vmmap 单次结果会受分配器保留和并行测试影响。
- 格式与差异检查通过，原生 precommit 默认 22 + 347、并发和 detect-changes 17 通过。工作区及限定任务文件临时索引均为 critical，关联项目清单有波动。全工作区 19 项含 tree-sitter-cangjie，临时索引首跑 19 项含 platform-save，补充报告后复跑 18 项。以 18 项公共集合及两份额外边界一并审查，数量差异未归因。两个 C# 样例为不支持边界。临时索引涵盖内存及四轮共 50 文件、136 个变更符号，33 个未映射变化块，排除预览文件，真实索引未改变。本轮只在冻结 MCP 文件调整缓存版本与注释。未安装、提交、推送或发布。

从仓库根复跑，保留开发工具链位置并隔离 HOME 与缓存。开发试用见 docs/guides/dev-queries.md。

```bash
(
  set -e
  tmp=$(mktemp -d)
  export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
  export GIT_AUTHOR_NAME=Fixture GIT_COMMITTER_NAME=Fixture GIT_AUTHOR_EMAIL=fixture@example.invalid GIT_COMMITTER_EMAIL=fixture@example.invalid
  export HOME="$tmp" CODELATTICE_CACHE_DIR="$tmp/cache" CODELATTICE_MCP_BIN="$PWD/target/debug/codelattice"
  export CODELATTICE_MCP_WRAPPER="$tmp/no-wrapper" CODELATTICE_PRECOMMIT_REPORT="$tmp/native.json"
  bash scripts/dev-query-build.sh
  python3 scripts/dev-query-project-tests.py Imports
  python3 scripts/dev-query-project-tests.py
  python3 scripts/dev-query-regression.py
  python3 scripts/dev-query-smoke.py
  python3 scripts/codelattice-mcp-memory-smoke.py target/dev-queries/codelattice
  cargo test -p gitnexus-cangjie --features tree-sitter-cangjie --no-fail-fast
  cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie,tree-sitter-c,tree-sitter-cpp,tree-sitter-objc,tree-sitter-arkts --lib --test mcp_server --test productization_commands
  cargo fmt --check
  git diff --check
  bash scripts/codelattice-precommit-check.sh
)
```
