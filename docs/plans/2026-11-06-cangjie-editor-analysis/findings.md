# 已确认事实

- 关联聊天：01a1ae8b-d52f-7523-8029-9457429e62da《梳理编辑器核心的目的》。
- 旧 job 证据：document_core 62 文件，53 parsed，9 parse errors，856 symbols，920 nodes，1553 edges，0 CALLS。
- 同一 job facade：901 nodes，但 sourceFileCount=0、symbolCount=0、facadeCacheReady=false、warm_ok_empty_graph；和 engine 统计矛盾。
- 当前 CodeLattice 既有未提交仓颉改动已经存在 material-error 判定：忽略仅包含空白的 ERROR；后续须确认 MCP 是否运行此版本。
- 编辑器根目录现有 .codegraph；其聊天说明当次仅索引 4 个 Swift 工具，未覆盖仓颉。不是本轮判断 CodeLattice 的证据。

## 复现与源码归因

- 安装分析器 0.17.0-beta.2，SHA256 d8e1c26823e3e60298ba95373446acfa878bba240cf83584d026f377260d8d91；与当前 target/debug、target/release 均不同。
- 默认 CLI analyze（子进程移除 SDK 环境并限制 PATH，确保不启动 cjc/cjlint）复现当前 62 文件、53 analyzed、9 parse failures、856 符号、653 uses 边。
- 冻结 baseline-source 61 文件、8 parse failures；新增 store_compaction_reclamation_test.cj 是当前第 9 个失败文件。源码仍在并发变化，当前快照不代表之后状态。
- 最小干净输入 caller() -> target()：原始图为 uses 边；CLI summary.callEdgeCount=1；MCP callees(caller) 成功定位 caller，却返回 edges=[]、totalEdges=0，同时能力声明 supportsCallEdges=true。不是复杂类型解析才会出现的问题。
- mcp_server.rs normalize_edge_kind 明确将 uses/accesses/modifies 全部转 REFERENCES（防止类型引用污染 CALLS）；callee 查询只查 CALLS。不能直接把所有 uses 改成 CALLS，需上游保留引用类别再区分调用。
- GraphView::stats / build_facade_digest 仍以 label=="symbol" 统计；仓颉 label 是符号名称，kind 才是 symbol。因此 symbolCount/sourceFileCount/暖缓存就绪判定错误；不代表所有符号搜索都失效（最小例已能定位 caller）。
- CLI build_cangjie_summary 将 Uses/Accesses/Modifies 全计为 callEdgeCount；653 不是可保证的真实调用数，与 MCP 的严格 CALLS 口径不一致。
- parser probe 对 9 个文件确认为实质 ERROR/MISSING，不是空白 ERROR：包括调用参数/数组中的 b'a' 等 byte character、open 函数名、sealed 局部名、限定名 enum match，详细位置见 parse-errors.log。
- 原图还有 19 组重复符号 ID（856 个 symbol 节点只有 837 个唯一 ID），主要要核对条件编译双分支，不能直接声称 19 个有效定义被误删；未展开修复。
- 初次 --engine serial 输出只含 stage summary，没有原始 graph；它不能替代 MCP 的 project-once 图链路，已保留失败诊断尝试。

## 编译确认与最终状态
- 实测 `cjc --version`：Cangjie Compiler: 1.1.3 (cjnative)，Target: aarch64-apple-darwin。
- 6 个最小语法例均以静态库模式编译成功；直接返回 b'x' 正常，调用参数与数组中的 b'x' 各产生 ERROR。因此不能泛称 byte character 完全不支持。
- 从原 baseline-tests.log 实读最终统计：TOTAL 758，PASSED 758，FAILED 0；作为先前证据记录，不声称本轮复跑编辑器测试。
- 相关 CodeLattice adapter tests 12/12 通过；最终报告明确生产缺陷尚未修复。
