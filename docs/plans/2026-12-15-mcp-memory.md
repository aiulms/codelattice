# MCP 常驻内存预检与执行卡

2026-12-15，修改前冻结。CodeGraph 定位到 job/worker，超大 server 文件用源码补齐。隔离原生 impact_preview 在 crates/cli 评估 get_or_analyze、warm_from_result、build_warm_cache_entry_from_result、insert_memory_entry、run_mcp_server 均 HIGH，静态范围 2–4 文件。类型有同名歧义。重点防止预热和持久恢复绕过限制、增量基线污染、查询中失去当前条目和取消后迟到写入。

- 写集限 crates/cli/src/mcp_server.rs、其私有辅助模块、mcp_job.rs、隔离验证脚本和本计划。保留两个 desktop preview 文件。禁止真实业务仓、现有进程与缓存、安装和发布。
- 复用现有 HashMap 与 LRU，最多 16 项，扫描成本小，无需新增缓存库。按堆结构估算 256 MiB，允许单个超大热点独占。复用服务循环超时，保护活动查询及后台任务。共享初始 Arc，增量后重计。终态按完成顺序保留最近 32 项，连带清理详情与取消标记。
- 先跑旧版失败用例。隔离 HOME/cache，fixture 比较三入口、同根、job、超大图、无请求回收，检查符号与持久恢复。跑 fmt、diff、相关测试及原生治理。若查询语义、活动任务或持久层受损则停止交付。

## 收尾复核

基线 f0e3c0d3。本机 macOS，前后使用相同 debug 配置。旧版三项回归分别失败在恢复后 20 项、基线指针不同、注册表 53 项。修复后 5 项通过，另覆盖预算、活动查询和锁竞争。没有新增工具或更改持久格式。

- 普通写入、磁盘恢复、项目和工作区预热统一经 admit，替换不计淘汰。增量更新后重新计量。按条目现存权重求和，清除无需维护第二份总数。默认 16 项和 256 MiB，保护当前键，单项超限可以独占。访问下一张图会重新参与淘汰。
- 统计 JSON 树、去重后的 Arc、查询索引、文档和文件元数据等。按 BTreeMap 填充率和字符串对齐估算，3.6 万函数样本初估 247 MiB，实测进程活跃堆约 301 MiB，故增加 25% 余量，最终估计约 309 MiB。分配器、对象形状和容器容量会影响误差。普通命中不重扫整图，调度元数据小幅变化可有偏差。cache_status 的 processEstimatedBytes 为全进程图谱估值，即使使用过滤条件也如此。任务历史、在途快照、临时解析、序列化及释放后分配器留存的页不受该预算约束。
- 默认 600 秒无工具活动，由现有事件循环处理超时，跳过活动工具、分析任务与锁竞争。仅释放内存图谱。终态历史按完成顺序全局保留 32 项，按数量限制，无单任务字节上限。过期查询沿用 job_not_found。

复测命令（旧版另存二进制并加 --baseline）

```sh
cargo build --bin codelattice --features tree-sitter-cangjie
python3 scripts/codelattice-mcp-memory-smoke.py target/debug/codelattice
```

每版独立临时 HOME、缓存与 portable-smoke 副本。vmmap -summary 读取 DefaultMallocZone 的 BYTES ALLOCATED 及进程 Physical footprint 和峰值。以下为同一轮对照，数值会随系统压力浮动。

| 场景 | 旧版 | 修复后 |
|---|---|---|
| 同根 31 次 | 1 miss、30 hit，298 KiB | 相同 |
| 20 根普通分析 | 留 16 淘汰 4，4343 KiB | 相同 |
| 新进程恢复 20 根 | 磁盘命中 20，留 20 淘汰 0，5418 KiB | 命中 20，留 16 淘汰 4，4343 KiB |
| 20 根预热 | 留 20 淘汰 0，8830 KiB | 留 16 淘汰 4，5494 KiB |
| 同根 job 第 32 / 50 次清图后 | 1933 / 2988 KiB | 1935 / 1929 KiB |
| 先载小图，再预热 36000 函数 | 两项，440.4 MiB | 独占，300.8 MiB |
| 大图进程 footprint 峰值 / job 后 / 无请求 6 秒 | 574.5 / 473.4 / 474.8 MiB | 457.5 / 289.5 / 44.2 MiB |
| 无请求 6 秒，下一次请求前活跃堆 | 440.4 MiB | 107 KiB |
| 新进程恢复大图，活跃堆 / footprint 峰值 | 302.5 / 408.0 MiB | 302.5 / 408.0 MiB |

空闲实测将 CODELATTICE_MCP_IDLE_SECONDS 缩至 4 秒。两次 demo35999 查询均命中内存，空闲后和重启后均从持久缓存准确找回。第 19、50 个任务状态及详情可查，第 18 个已回收。另以三个各 12000 函数的根依次访问 1、2、1、3、2，两个条目约 205 MiB，第三根挤掉第二根，第二根再查走持久恢复，未触发重新分析。

cargo fmt --check、git diff --check、CLI 库 76 项、Cangjie MCP 6 项、原生 precommit（产品化 22、MCP 347、并发及 detect-changes smoke）通过。全工作区治理 critical，19 个项目。用临时 Git 索引只纳入本次六个文件仍为 critical，18 个项目，未映射块为计划和 Python 脚本。静态扇出不能代替运行验证。未跑全工作区全部特性、真实业务仓和 46 小时驻留，未对旧进程做堆归因。未提交、推送、安装或重启用户服务。
