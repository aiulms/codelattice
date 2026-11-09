# 修复 preflight 与 execution card

## 目标
修复已确证的仓颉合法语法误报、直接调用无法查询及符号统计归零。

## 影响与风险
原生 impact 对 emit_cangjie_reference_edges 报 HIGH（20 callers/4 files），对 normalize_edge_for_graphview 报 HIGH（18 callers/3 files）。使用的是带 stale baseline 的静态结果，作为范围提示；不当作完整依赖或运行证明。

- 图边变化会影响 CLI/MCP/bridge/snapshot 消费者，需保持 uses 与 calls 语义可区分，做正反例和 endpoint gate。
- parser 变更直接影响所有仓颉文件；恢复上游可生成 grammar 后做最小修补，不隐藏错误节点或凭文本猜测补图。
- MCP 单文件冻结：仅改现有小型统计/归一化 helper；不新增顶层工具，不做大拆分。
- 当前仓库已有大量其他任务的未提交修改；先保存将触及文件的原始快照与 hash，只做增量修复。

## 冻结 execution card
write set：
- crates/cangjie/src/{graph.rs,extractors/references.rs}（按最小可行方案选用），vendor/tree-sitter-cangjie 的可再生 grammar/parser 与来源记录；必要时仅调整 AST shape 兼容 helper。
- crates/cli/src/{mcp_server.rs,lib.rs,cangjie_bridge.rs} 中现有统计/归一化 helper；必要时修正缓存语义版本。
- crates/cangjie/tests/ 与 crates/cli/tests/ 的本问题回归；fixtures/cangjie/editor-analysis-regression/。
- 本调查目录中的证据、计划和最终 closure。

forbidden set：编辑器核心生产文件、无关并发改动、根 Cargo 清单/依赖、GitNexus-RC、SDK、全局 MCP 配置和安装目录。

stop-line：不做类型推断/trait solving/宏展开/full cfg evaluator；未知调用继续 no-edge；不把所有 Uses 当 Calls；坏语法仍须 incomplete；不允许 dangling CALLS；不部署或替换其他任务的运行实例。

测试：先记录 RED，再各项 GREEN；全量 Cangjie adapter、CLI/MCP 契约、静态冻结真实案例及 cargo fmt --check、git diff --check、native detect-changes。测试范围按改动与失败证据扩展。提交动作需严格隔离现有修改，不在此次修复中顺带提交其他工作。

## 有证据支持的范围补充
- CLI/WebUI 输出也曾把 Uses 当 Calls，新增 webui_snapshot.rs::edge_kind 的最小修正及端到端回归。原生 impact MEDIUM，3 个受影响文件。
- 新 RED 发现 engineDigest 把 manifest 外 syntax 文件也计入统计；mcp_job.rs::spawn_project_job_worker 仅改实际文件数来源，不改调度。原生 impact HIGH（25 callers/4 files），已告知用户相关范围扩展。
- 为仓颉持久图增加 adapter 语义标记，旧缓存只在仓颉路径失效，不清其他语言缓存。
- 上游 GitCode README 指针返回 403；从同作者 GitHub 镜像 cangjielanguage-sig/tree-sitter-cangjie 提取可再生 grammar，固定 commit 2fac636da4191550463a456396cb2680121acf6b。没有替换上游 scanner。
- npm 默认阻止安装脚本；不修改该设置，改用官方 tree-sitter v0.22.6 release 二进制作为临时生成工具。临时工具与编译产物均不加入应用依赖。

- 语法修改后测试仍链接旧 parser：build.rs 缺少 vendor 输入的 rerun-if-changed。新增仅监视 vendor/src 的构建声明，不增加构建期下载/自动语法生成。
- 生成器附带的默认 package.json 与本库 vendoring 不符，已移除本次新建的模板；保留原 Mulan 许可证和明确的 regeneration 文档。
- 真实 MCP job 发现 engineDigest 调用数仍为 0，而 facade/trace 为 728；新增 job 回归已 RED（0 != 2）。将 engine_bridge.rs::graph_counts 的边格式识别纳入 write set；保持已有 CALLS/callKind 支持，仅补仓颉显式 kind=calls，不把 Uses 计作调用。原生 impact HIGH（29 callers/4 files，含 stale baseline），已告知用户；先保存现有并发文件快照，再做小型 helper 修正和共享格式正反例测试。
