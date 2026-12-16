# 多语言 AI 查询与证据
## 预检与执行卡
基线 1a53e3d0。CodeGraph 定位 package_calls，原生隔离 MCP callers 对搜索、changed、解析、问答、影响计算均 HIGH，静态入边 3/3/2/1/1，影响 CLI 与默认及展开门面。先保留红例再实施。冻结 Q1 按清单导出，只读分析，不等同用户工作区。
写集限定 crates/cli 的共用证据和查询 helper、必要的冻结区接线、crates/cangjie 解析与绑定、回归脚本及本报告。优先沿用图谱、候选反查和门面，禁止推断类型、跳过失败文件、改写输入、悬空边、猜测链接或运行时。禁止触碰预览、用户索引、安装及真实业务工作树，不提交。仅隔离构建与缓存。若坐标变化、实质错误被隐藏、候选升格或高风险降级则停线。验收同样问题跨语言、原样图、冷暖重启、原生治理及格式。

## 实施与边界

- 通用查询区分入边、低置信入边、待核实调用位置、向外未解析和分析覆盖。impact、callers、changed_symbols 和 production_assist 使用同一证据口径。风险阈值仍区分影响范围与直接调用数，不能把等级视作运行时概率。缺口压制 LOW 和小范围肯定句，保留 HIGH。混合快照内已有新入边时保留 MEDIUM 复核信号，覆盖仍不完整。CLI 同时给归属语言和后缀提示，头文件和包含片段可为 ambiguous。未映射块照列。
- 跨语言 search 按已有排序分页，page 从 0 开始，nextPage 为空即结束。同一快照上才可拼页。compact 省略长文件列表，标注总量及补读。默认变更短答按风险、ID 排前 16 条，未知优先于低风险，文件和归属各 12、未映射 8。展开用相同参数加 compact=false、limit=5000，仍受原工具最大条数限制。CLI 保持明细。quick 只调清单根导航分值和预览，不替用户选语言。explain_symbol 默认仍为可执行的计划，首步带片段，显式 execute=true 可执行。问答仅路由单标识符调用者句式。
- 仓颉换行同时属于空白和终结符。仅对单点号 ERROR 用同源 tree-sitter included ranges 重试，跳过点号前换行，逐个验证原字节位置为 fieldAccess，剩余 ERROR/MISSING 继续拒绝。无源码重写，原图和文件事实缓存版本更新。解析失败的源码只作排除同名的保守词表，不提取确定声明。不可读、发现失败或词表超限时拒绝唯一性，注释、导入及继承歧义可能造成漏报。成员仅在同文件、同属主按签名线索列候选，反查来自同一组位置，不发确定 CALLS。部分图 evidence 可定位局部声明，不能确认全局绑定或链接。无类型推断、宏展开或平台求值。
- MCP 冻结文件只改已有门面和投影接线，风险、查询、裁剪和解析逻辑使用 helper，未增加工具。未改 project-model CALLS 策略。

## 复跑

在仓库根运行。阶段产物位于 /private/tmp/cl-langs.o1KA3g2d/review-bin/codelattice，SHA256 5422e712955a7dcc48534e0d1a5ad28cd8f262c1c3ee55b1b37e9878453f41be。开发版全语言，旧 target/dev-queries、生产、用户索引、配置和运行中客户端均保留。

```bash
D=$(mktemp -d)
export RUSTUP_HOME="$HOME/.rustup" CARGO_HOME="$HOME/.cargo" HOME="$D" CODELATTICE_CACHE_DIR="$D/cache"
export CARGO_TARGET_DIR="$D/build" CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3
F=tree-sitter-cangjie,tree-sitter-arkts,tree-sitter-typescript,tree-sitter-javascript,tree-sitter-c,tree-sitter-cpp,tree-sitter-python,tree-sitter-objc
cargo build --locked -p gitnexus-rust-core-cli --features "$F" --bin codelattice
export CODELATTICE_MCP_BIN="$D/build/debug/codelattice"
python3 scripts/dev-query-multilang.py
python3 scripts/dev-query-ai.py
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie
cargo test -p gitnexus-rust-core-cli --features "$F" --lib
cargo fmt --check
git diff --check
```

## 验收记录

隔离目录 /private/tmp/cl-langs.o1KA3g2d 下保留 gatelog、native.json、verified.log、qcheck-final、budget-final、latest-* 与 memory。固定程序按 stdio 初始化和默认六入口调用。字节取 content[0].text UTF-8，不换算 token，不代表模型解题率。

- 冻结历史 Q1 的 804 项哈希复核一致，主包仍 633 文件。未访问用户反馈所指的 923 文件现场，不能外推。原始成功 366，修点号后和最终均 626，图节点 ID 集合两次无差，最终 12,493 符号。剩余 7 文件和原分组吻合，负号模式 3 处、组合 let 3 处、空参数闭包缺失绑定节点 2 处仍不支持。CALLS 882 → 1,659 → 4,726，其中自由函数 0 → 0 → 3,067，悬空 0。未以删除文件提高覆盖。目标方法入边 0，反查 673、798 两处候选，出向缺口 37，风险 UNKNOWN，部分图 evidence 返回声明和 7 文件缺口。分页 impact 6,091 字节，展开 19,481。
- 同一短名原两页重复 12 条，130,716 / 130,717 字节。新进程恢复命中 persistent 后三页 memory，3 条一页，4,774 / 4,876 / 5,233 / 4,628 字节，12 个不同 ID。限定名能定位目标，仍可能有多个匹配。Rust、TypeScript、仓颉合成同题各 12 条，第二页旧 9,742 / 10,084 / 10,625 字节，重复 12 条，新 2,368 / 2,504 / 2,535，重复 0。三语言中英文 3 种问法、双标识符反例、计划首步均通过。
- 306 源文件加清单，317 符号，显式 limit=1500。紧凑 162,357 → 14,661 字节并标截断，展开 213,380 → 288,997 字节，完整返回 317 条，额外成本来自证据。19 清单根 quick 12,832 → 11,412，首选从名称带 server 的子目录改为传入清单根。真实主工程和用户延迟未实测。
- CLI 和 MCP 暂存混合 .m/.inc/.h 归属和未知块一致。八个额外适配器图烟测 ArkTS/TS/JS/Python/Shell/C/C++/ObjC 的 CALLS 分别 1/6/11/12/20/0/0/3，均无悬空。C/C++ 样本只验证节点和图输出。未把静态关联当作运行时验证。
- 本地克隆精确复制写集并暂存，预提交脚本仅适配隔离路径和报告输出，产品化 22、MCP 347、并发及变更烟测通过。原生 critical，16 文件、52 符号、4 未映射、3 直接和 13 静态高置信下游。仓颉 261、CLI lib 83 通过。架构 9、增量 7、证据 10、原有 44、纯删除 48、AI、并发 job、smoke 通过。首轮 Rust 增量和条件目标风险反例均已调整复测。预算补修前内存回归单大图 footprint 峰值 436.4 MiB，缩短阈值后空闲 74.1 MiB、缓存归零，恢复命中。未测长期驻留、全仓所有测试或模型。仅开发，不提交、不部署。

## 第二次预检与执行卡
独立复核反例在 5422e712 新目录重现 20 条失败，不能用通过的四页去重替代翻页终止校验。CodeGraph 已定位，隔离原生 callers 评估搜索与影响 HIGH，仓颉事实汇合 MEDIUM，重名 resolve 未唯一定位，前批累计 critical。写集沿用上节。修复从全部候选建反查并限制额外存储、同源语法树 this、共用调用位置与覆盖、分页终止。禁止靠提高展示常数、跨文件猜属主、捏造解析诊断或从文件边猜函数。超出预算必须保留不确定，验收冷暖、旧缓存失效、原样 Q1 和通用回归。

追加预检。Python 暂存 CLI 对含 seen/source 的完整新增文件返回 0 符号，原因是文件仅经 DEFINES 关联。原生 map_hunks_to_symbols HIGH。限在既有变更映射入口接入唯一文件来源 helper，明确路径优先，冲突或无文件证据保持未映射。复测 CLI、MCP 与现有变更范围。
更正。映射入口补空路径的实验仍失败，投影已把不为空的文件节点 ID 当路径。改在 graph_projection.rs 复用统一文件节点路径，回撤映射层实验。隔离原生 build_file_ownership HIGH，extract_symbols_from_result 重名。显式路径优先，标签须由 ID 末段佐证，冲突属主不猜。

## 第二次收尾

本轮以 1a53e3d0 加未提交写集为准。隔离全语言开发二进制 /private/tmp/cl-langs.o1KA3g2d/final-review/codelattice，SHA256 836c12a8db989282e4227b750441d088cdd5912c561d3fda31a53e07617f2d4f。上轮 5422e712 留作对照。复核脚本从 20 条失败变为 0，最终副本 /private/tmp/cl-retest.9hDXaOMz/recheck.log。仓库根可独立复跑：

```sh
U=$(mktemp -d)
export HOME="$U" CODELATTICE_CACHE_DIR="$U/cache" PYTHONDONTWRITEBYTECODE=1
export CODELATTICE_MCP_BIN=/private/tmp/cl-langs.o1KA3g2d/final-review/codelattice
python3 scripts/dev-query-multilang.py
python3 scripts/codelattice-mcp-memory-smoke.py "$CODELATTICE_MCP_BIN"
```

- 正向仍仅预览 12 个 ID。先按调用者 ID 稳定排序，额外目标在反向索引记调用位置。13/18 个重载先前丢失 1/6 个，现均保留，无假 LOW。覆盖显式、隐式、跨文件自由函数、CRLF、参数不符和遮蔽。每图额外关联以 ID 字节加 64 估算，预算 8 MiB，不是堆上限。64 候选 × 1000 调用超预算时明确 candidateIndexIncomplete，整个图按不完整处理，代价是无关符号也保守。语法树识别 this，原始位置不变。图版本 6、文件事实 3。旧缓存错候选 1，新版首次不命中为 0，再重启持久命中仍为 0。
- 未报告完整性即保留未知。Python 文件入边第 4 行保留来源和文件粒度，无法识别具体调用函数或保证语法诊断。单入边不报 LOW，同文件重复调用可能合并，5/14 个文件入边保留 MEDIUM/HIGH。正常完整仓颉样本仍有 LOW。定义路径从图投影共用，CLI 和 MCP 暂存命中同一文件。
- Rust、TS、JS、Python、仓颉四页各 3 条共 12 个独立 ID，末页和空页均无截断，默认首答 nextCall 可直接照传。第二页分别 2503、2651、2651、2596、2677 字节。五语言问法、歧义与计划通过。冻结 Q1 804 哈希一致，626/633 文件、12493 符号、4726 CALLS、0 悬空、7 失败保留。0 确定入边，673 和 798 行候选，37 向外缺口。重启首个持久命中后 3 次内存命中，4922/5024/5381/4555 字节。仅静态回放。
- 仓颉 261、CLI lib 83、隔离原生产品化 22、MCP 347、并发和变更 smoke 通过。原有 11 个 dev-query 脚本通过，502 文件双进程解析 502+0。内存大图 footprint 峰值 436.2 MiB，缩短阈值空闲降至 74.7 MiB，缓存归零，再启动持久命中。未测长期运行、模型及全部工作区测试。原生累计 critical，17 文件、60 符号、4 未映射块，3 直接及 13 静态下游。隔离报告在同一临时目录的 gatelog、native.json、multi7、qcheck3、memory3、v3-*。未提交、推送、安装。
