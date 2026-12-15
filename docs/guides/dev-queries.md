# CodeLattice 本地开发版试用

从仓库根运行。需要本仓 Rust 构建环境，以下命令统一使用 Python 3.11+ 标准库。开发产物在 `target/dev-queries/`。试用脚本每次使用独立的临时 HOME 和缓存，不依赖已安装的 CodeLattice 服务。

## 构建和查询

```bash
bash scripts/dev-query-build.sh
python3 scripts/dev-query.py --help
python3 scripts/dev-query.py ask runSave
python3 scripts/dev-query.py ask saveFile --chains
python3 scripts/dev-query.py ask 'sym:src/main.cj:Function:saveFile#0@L8.1' --chains
python3 scripts/dev-query.py ask methodOnly fixtures/cangjie/editor-analysis-regression
python3 scripts/dev-query.py ask MultiInitClass.init fixtures/cangjie/portable-smoke --page 0
python3 scripts/dev-query.py ask draw fixtures/dev-queries/baseline
python3 scripts/dev-query.py ask 'sym:src/editor/text.cj:Function:size#0' fixtures/dev-queries/baseline --chains
python3 scripts/dev-query.py abi measure
```

- `ask 名称或ID 项目根` 默认显示定位、双向直接调用和风险。省略根时使用 platform-save。候选用 `--page 0` 起翻页，选定后复制完整 ID。编辑或移动声明后重新查 ID。
- `--chains --direction downstream --depth 3` 看下游，upstream 看上游，both 看两边。默认深度 4，上限 6。超过 500 个文件且没有新鲜快照时，脚本在同一会话预热一次并自动续查。一次性命令之间不保留缓存，连续查询请用下方 stdio 会话。
- `coverage.status` 中 resolved 表示发现静态直接调用，no_direct_calls 表示在可分析的函数体中没有发现，unresolved 和 unknown 要核对 sites 或 missingEvidence。重载只用已知位置参数个数、模块和可见性等证据，不推断参数类型或平台。单个带条件的实现也可能不可用。
- `abi 名称 [绑定清单]` 默认读 fixtures/dev-queries/bindings.json。static_binding 仅代表指定文件中的声明、定义与签名相符，运行时链接仍需确认。

### 排查导入的函数

在 baseline 中，draw 和 persist 都应指向 editor 的零参 size。为 size 加一个必需参数的重载，比较结果应只新增一个公开接口。可运行 `python3 scripts/dev-query-project-tests.py Imports`，它会在临时副本内改写样本。

- `no_matching_visible_signature` 表示未找到参数个数匹配的可见定义。先看调用位置，再核对接口。
- `binding_not_proven` 和 `ambiguous_definition` 表示不能确认唯一适用的实现。按候选 ID 反查，`possibleCallerIds` 只列可能的调用方。检查条件、默认参数与导入来源。
- 若 `uncertainImports` 出现 `std.collection.*`，说明分析范围没有完整导出表。可在样本副本改用具体成员导入再查。包别名只影响该别名，限定调用和重导出不做完整解析。
- 比较结果只统计已确认的静态调用。若有 `missingBindings`，先复核相应调用点，再判断依赖或环是否真的消失。

## 比较两个副本

```bash
d=$(mktemp -d)
cp -R fixtures/dev-queries/baseline "$d/left"
cp -R fixtures/dev-queries/baseline "$d/right"
python3 scripts/dev-query.py snapshot fixtures/dev-queries/baseline "$d/base.json"
# 可在两个临时副本中分别修改 src/editor/text.cj 的 size 返回类型
python3 scripts/dev-query.py snapshot "$d/left" "$d/left.json" --base "$d/base.json"
python3 scripts/dev-query.py snapshot "$d/right" "$d/right.json" --base "$d/base.json"
python3 scripts/dev-query.py compare "$d/base.json" "$d/left.json" "$d/right.json"
```

只看一边时省略最后一个差量文件。重点看 publicChanges、platforms、missingBindings 和 possibleConflicts。suggestedTests 是按调用关系推荐的待跑测试。脚本拒绝覆盖已有输出。每个副本完整分析一次，按共同基线存储差量。

### 只对照 CJPM 声明的仓颉源码

默认 strict 会拒绝额外的仓颉样例和常见混合工程。需要隔离示例、脚本或原生代码时，基线和每个差量都加 `--scope cjpm`。

```bash
d=$(mktemp -d)
cp -R fixtures/cangjie/editor-analysis-regression "$d/copy"
python3 scripts/dev-query.py snapshot fixtures/cangjie/editor-analysis-regression "$d/base.json" --scope cjpm
python3 scripts/dev-query.py snapshot "$d/copy" "$d/change.json" --scope cjpm --base "$d/base.json"
python3 scripts/dev-query.py compare "$d/base.json" "$d/change.json"
```

此范围仅比对根包和活动成员的 src-dir 下 .cj 源码，优先使用非空 build-members。查看 sourceDirs 和 excluded，折叠的目录以 / 结尾。范围外变化不计入删除，也不提供全仓 Git 风险摘要。解析失败、缺少已选文件、目录重叠、符号链接、范围或模块身份改变均需先核对。确实要比较文件删除时，请在完整的严格范围内对照。快照版本为 4，旧版需要用修改前后两份源码重建。

## 独立 MCP 会话

在临时客户端中用以下命令启动 stdio，保持同一子进程，不修改全局配置。

```bash
python3 "$PWD/scripts/dev-query.py" mcp
```

握手后调用 codelattice_symbol。传绝对 root、language=cangjie、mode=callers / callees / call_chains 和 name 或 symbol。call_chains 也支持 query、direction、maxDepth。compact=false 可展开。收到 large_project_deferred 时，用同根同语言调用 codelattice_project，传 mode=job、wait=true、timeoutMs=2000。若仍在运行，用 mode=job_status 和 jobId 续查，完成后重发原查询。源码有变化时重新预热。

## 复跑开发版验证

```bash
python3 scripts/dev-query-workspace-tests.py -v
python3 scripts/dev-query-cache-tests.py -v
python3 scripts/dev-query-project-tests.py -v
python3 scripts/dev-query-regression.py -v
python3 scripts/dev-query-smoke.py
python3 scripts/codelattice-mcp-memory-smoke.py target/dev-queries/codelattice
```

工作区测试对比多个独立进程的项目归属和弱边。缓存测试在临时 Git 副本中同时增删改源码，用关闭缓存的结果核对声明、行号和调用。日常查询的单类变化仍可能返回带 freshness 标记的增量。混合变化触发完整重建，较大的异步查询请根据 jobId 续查。detect-changes 使用当前工作目录的源码图映射 Git 差异，暂存后又编辑同一文件时请核对两者的行号。

最后一项会生成较大临时样本，macOS 上用 vmmap 记录测试子进程内存。
