# 本机生产晋级 · 2026-12-15

## 预检与执行卡

用户授权本机升级，基于 f0e3c0d309f564e171d6102fdde41c21d91ffd58 和第六轮 57 文件，排除两份 desktop 预览。CodeGraph 定位 promote-to-local-tool.sh、dev-query.py。原生临时索引检查 critical，179 个符号、37 个未映射块、11 个直接项目。旧版 0.17.0-beta.2 全语言自检通过，ditto 备份并 diff 核对。旧版 72f36399 本地补丁记录随备份保留。
写集限定隔离构建、备份、本报告、正式目录主程序及 wrapper、manifest 和新增独立查询目录与入口。先隔离 promote 和 release 验证，保持别名和旧 inode，逐文件原子切换，异常按备份还原。禁止客户端配置变更、终止已有服务、访问用户缓存、业务仓分析、改真实索引、提交和对外发布。

## 实装结论

已切换 $HOME/Desktop/CodeLattice-Tool。正式全语言 release 0.17.0-beta.3，来源 f0e3c0d3-dirty。主程序与两个原有别名 SHA256 均为 `422f8310ddb951eaedafb3ce968f582041b6ad614029c7e889df81948b53bfcd`，manifest.json SHA256 为 `7afbdb391750884b94206f98a264d542d6de99d37c6e482f154e6a32898daafc`。已复算 manifest 的 57 个源文件与 27 个运行文件校验值。主程序 inode 434408166 → 493488174，旧 inode 留在隔离目录 tmp7kjtxolm/old-live-inode。未终止现有进程，新启动的 MCP 生效，旧客户端需重新连接并启动新进程。

使用 scripts/promote-to-local-tool.sh --install-dir "$D/stage" 构建全语言包，同 feature 集构建 release example dev_bindings。隔离目录 package.py 给本机 wrapper 增加默认 AI 精简模式，适配独立 Python 查询入口和随包样例，补齐 manifest。switch.py 逐文件原子替换，保留现有别名及定制。上游 promote 脚本未改，以后直接重新 promote 可能覆盖本机默认值和来源记录，需重新核对辅助包版本。

## 使用与复验

```bash
T=$HOME/Desktop/CodeLattice-Tool
D=$HOME/Desktop/.codelattice-local-20261215
H=$(mktemp -d)
HOME="$H" CODELATTICE_CACHE_DIR="$H/cache" "$T/codelattice-mcp.sh" --self-test
"$T/bin/codelattice-query" ask runSave --chains
"$T/bin/codelattice-query" abi measure
"$T/bin/codelattice-query" snapshot "$T/query/fixtures/dev-queries/baseline" "$H/base.json"
"$T/bin/codelattice-query" snapshot "$T/query/fixtures/dev-queries/baseline" "$H/left.json" --base "$H/base.json"
"$T/bin/codelattice-query" compare "$H/base.json" "$H/left.json"
```

正式 MCP 入口仍为 $T/codelattice-mcp.sh。CODELATTICE_MCP_DAILY=0 可关闭精简，CODELATTICE_MCP_TOOLSET=full 保留 50 工具。辅助命令独立使用临时 HOME/cache，建议 Python 3.11+。未新增 MCP 工具，ABI 仅提供静态证据。

暂存、正式各跑一遍。$D 下 pretest/posttest、premem/postmem 为原始日志。tests.sh 将仓库测试的 BIN、CMD、dev_review 指向对应 release 包。初次标准输入执行缺少 Python 模块搜索路径，修正测试加载路径后全部复跑。

- 正式握手、初始化通知、工具名单对旧版一致，默认与关闭各 6 个，full 50 个。默认工具声明 JSON 重编码 9992 字节，关闭为 15840 字节，未测 token。默认入口核对平台候选、按 ID 分支和跨包链。
- 缓存 9、工作区 7、项目 15、综合 13 项通过，MCP、ABI 和工作区 smoke 通过。覆盖混合变更和恢复、重载、双包归属和快照。502 文件正式版预热 412 ms，热查平均 8 ms。
- 正式 wrapper 运行 scripts/codelattice-mcp-memory-smoke.py。20 根三路径各留 16 淘汰 4，磁盘命中 20，同根命中 30。单大图允许超出 256 MiB 估算预算。footprint 峰值 526.7 MiB，查询后 323.9 MiB，缩短至 4 秒空闲阈值并等待 6 秒，无请求时降至 119.9 MiB，缓存归零，重启命中磁盘。未做真实业务长跑或旧进程堆归因。
- 临时索引 detect-changes --root . --language rust --scope staged --limit 1500 的 179 个符号按文件、ID、起止行与开发版一致，仍 critical，11 个直接项目，37 块未映射。cargo fmt --check、git diff --check、临时索引 diff --cached --check 通过。未重新跑整个 Cargo 工作区。

## 回退

完整备份 $D/backup，旧主程序 SHA256 为 `7e0d57da7088215440a705ac67122fe83433544bbfb6ce9d7a4ce2b6f53b5efc`。保留整个 D 目录。需要恢复本次安装时沿用上面的变量，运行 `python3 "$D/switch.py" rollback`，再运行上述隔离自检。脚本校验原有文件，恢复旧主程序、wrapper、manifest，移出新增辅助包。后续若再升级或定制，先核对版本。已在独立副本演练回退，比对三个原文件并通过旧版自检。
