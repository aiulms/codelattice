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

### 给 AI 的仓颉取证入口

用仓库下 `fixtures/dev-queries/gui` 的绝对路径作为 root，调用 `codelattice_symbol`，传 `language="cangjie"`、`mode="evidence"` 和以下任意 name。原有 callers、callees 和 call_chains 不会额外附带这些信息。

| name | 要核对的问题 | 证据范围 |
|---|---|---|
| Writer | 哪个平台可能漏改了 flush | Linux 类型签名相同，Windows 多一个参数。只列显式基类和声明，不推断继承、条件真假或编译结果 |
| measure、cursor | 仓颉声明对应哪份原生定义 | 根下 bindings.json 的 project 为点号，externalName 显式映射到 C 或 Objective-C 文件中的 C ABI 函数，核对头文件和定义。仍需核实链接参数 |
| mount、registerClick、onSave | 从注册点找回调，或反向查来源 | 同文件简单 register*(callback) 的静态传参，实际保存和触发未知。shadow 有形参遮蔽，不关联同名函数 |

若名称歧义，先看候选和具体位置。准确 ID 不能消除绑定本身的歧义。unknown 时核对 missing 提示，避免把回调当成直接调用。

## 复跑开发版验证

```bash
python3 scripts/dev-query-architecture.py
python3 scripts/dev-query-deletions.py
python3 scripts/dev-query-incremental.py
python3 scripts/dev-query-evidence.py
python3 scripts/dev-query-workspace-tests.py -v
python3 scripts/dev-query-cache-tests.py -v
python3 scripts/dev-query-project-tests.py -v
python3 scripts/dev-query-regression.py -v
python3 scripts/dev-query-smoke.py
python3 scripts/codelattice-mcp-memory-smoke.py target/dev-queries/codelattice
```

工作区测试对比多个独立进程的项目归属和弱边。缓存测试在临时 Git 副本中同时增删改源码，用关闭缓存的结果核对声明、行号和调用。日常查询的单类变化仍可能返回带 freshness 标记的增量。混合变化触发完整重建，较大的异步查询请根据 jobId 续查。detect-changes 的 staged 模式只分析 Git 暂存视图，核对 sourceView.kind=index。仓颉复用以 CJPM 活动源码范围、内容和清单为准，显式隐藏目录和 target 下的源码根也参与校验。

最后一项会生成较大临时样本，macOS 上用 vmmap 记录测试子进程内存。

## 多个 AI 客户端同时使用

同一版本使用相同的临时 CODELATTICE_CACHE_DIR，能复用已发布的磁盘快照。每个 MCP 进程仍有自己的图和空闲计时。仓颉同步冷查询第一次建图时，同槽竞争者最多等待约 500 ms，随后走正常校验或独立分析。单次查询要优先降低等待时，可只给该临时进程设 CODELATTICE_CJ_COORDINATE=off。停用持久缓存用 CODELATTICE_CACHE=off。不需要运行新服务。

从本仓根执行。第一条只测隔离和回退，第二条顺序跑 1、2、4 进程组，含缩短的空闲回收。macOS 用 vmmap 查看单个进程占用，库驻留页可能共享，不能作为系统独占量相加。

```bash
python3 scripts/dev-query-processes.py --verify
python3 scripts/dev-query-processes.py
```

聚合图的清理不会回收已弃用路径的 cj-files 槽和空锁文件。试用使用临时目录，脚本退出后由临时目录生命周期统一清理。不要在其他客户端使用中删除锁文件。

默认六工具查询较大仓颉工程时，冷查询仍立即给出 jobId。自动任务在 checking_shared_snapshot 阶段最多等同槽写者 5 秒。用原工具的 job_status 看 summary.snapshotSource（local_analysis 或 persistent），成功且 facadeCacheReady=true 时照发 resumeCall，详情可用 job_detail，取消可用 job_cancel。恢复任务只校验来源并构建本进程索引，parsedFiles=0 不表示没有读文件。超时、来源不符或缓存不可用会独立分析。若改源导致发布失败，请重新发原查询。显式 job 仍走分析流程。

用 `python3 scripts/dev-query-job-sharing.py` 复测两个本地开发实例。脚本只会终止自己创建的临时写者来模拟异常退出。先取消 CODELATTICE_MCP_BIN 环境覆盖，或将它指定为本仓 target/dev-queries/codelattice。

## 默认 AI 工具的最短路径

开发版使用本仓构建，stdio 直接启动即可。以下流程自行隔离 HOME 和磁盘缓存，测试完成自动清理创建的临时目录。

```bash
bash scripts/dev-query-build.sh
export CODELATTICE_MCP_BIN="$PWD/target/dev-queries/codelattice"
python3 scripts/dev-query-ai.py
python3 scripts/dev-query-ai.py --root fixtures/cangjie/editor-analysis-regression --query methodOnly
python3 scripts/dev-query-ai.py --root fixtures/cangjie/editor-analysis-regression --source methodOnly
```

默认六工具中使用 codelattice_symbol。优先传项目绝对路径 root。服务由可识别的单包 CJPM 或 Cargo 目录启动时可省略，检查返回的 root。多清单、工作区、HOME、子目录不向上猜。显式 root 无效会报错，job_status、job_detail、job_cancel 仍只需 jobId。

- 只有入口名且要找关键判断，先用 `{"mode":"source","query":"methodOnly"}`。按完整标识符找候选，区分同名文件。每个 sites 项的 lines 是行号与文本，omitted 是未展示区间，clipped 是裁短行。有 read 对象时直接把它作为下一次同工具参数，可补读最大省略段中部。也可以只传 mode=source、项目相对 file 与 line 补读附近 14 行，不需要保留 query。跨项目时请明确传 root。跨文件继续查可见的下一处标识符。源码为即时读取，不能证明链接、调用、控件身份或运行行为。
- 要符号身份时用 `{"mode":"search","query":"methodOnly"}`，把返回的精确 id 传给 `{"mode":"context","name":"精确 ID"}`。查静态边可用 callers 或 callees。留意 analysisStatus、analysisComplete、freshness、coverage、truncated 和候选；没有解析出来的边不能当作没有调用。需要完整列表时传 compact=false。短方法名仅有一个候选时可先看候选源码，按 candidates 中的 select 对象续查精确声明，多个候选要先选定。
- 以上四个图查询省略 compact 时，冷启动自动任务默认等约 1.2 秒。收到 analyzing 时把 resume 对象直接作为下一次同工具的 arguments，不用先查状态。它重新核实原根和查询，不依赖另一进程的任务号。waitMs 可设 0 到 30000，仅控制等后台任务的时间。超时仍可继续。context 加 includeSnippet=true 也支持等待和直接续查，false 可省略节选。显式 compact、分页、深度和 snippetContext 走原路径，显式 job、full 工具集保持可用。CODELATTICE_MCP_DAILY=0 可在独立进程停用新默认策略。
