# 多语言补修本机晋级

## 预检与执行卡
用户授权同步本机生产。基线 1a53e3d0，隔离克隆的 17 个已审文件与开发树逐个一致，排除预览和杂项。原生 critical，60 符号、4 未映射、3 直接和 13 静态下游。CodeGraph 定位 promote-to-local-tool.sh。按锁文件构建全语言 release 和 dev_bindings。保留本地入口与定制、旧进程及用户缓存，隔离 HOME 先测候选再逐文件原子切换。只写临时构建、独立备份、本记录及本机正式运行时和来源清单。备份不一致或自检失败停止，切换后失败回退。不提交推送、改真实索引、重启客户端或访问业务仓。

## 验收
本机正式入口 /Users/jiangxuanyang/Desktop/CodeLattice-Tool/codelattice-mcp.sh。版本 0.17.0-beta.3，保持原版本号。基线 1a53e3d012ac1840fb9797a5f743545b3f0ed2ea 加 17 文件，manifest 标记 sourceDirty=true，保存各文件和补丁摘要，隔离源码树 6b9f68fafbdf7b9740ef781cf1281bdddb0c3e41。正式主程序与两个原别名 SHA256 a9e61c2bd5f0de5575fb21c8f5224b1edf1727cbddea92dcbc93456b3d40a1f4。使用 cargo build --release --locked 全语言 --bins --example dev_bindings，仓库脚本 --skip-build --install-dir 指向隔离包。保留原入口、定制及链接，原子替换两个可执行文件与清单。

候选与正式 wrapper 均通过自检、初始化、默认 6、关闭精简 6、full 50、AI 根选择和续查、片段、多语言专项、独立查询链路、ABI 及快照对比。正式入口另跑独立 recheck，failures 0。release 原生暂存审查与开发版逐项符号 ID、文件及范围一致，仍 critical。日志 /private/tmp/cl-langs.o1KA3g2d/local-release 下 pre、post、native.json，独立复核 /private/tmp/cl-retest.RKnyCu3G/recheck.log。未做业务仓长跑、全工作区测试或模型复测。已启动进程继续使用原版本，下次启动 MCP 生效。

## 回退
旧主程序 SHA256 d217fb36258d1563649c5d724f825c308048ef32242938fbca42b3a015006cad。独立备份含原清单、其列出的运行文件和别名，旧版自检已通过。切换前核对原安装，回退脚本校验哈希并拒绝覆盖其他新版本。未在正式目录反复切换。

```sh
K=/Users/jiangxuanyang/Desktop/.CodeLattice-backups/20261216-836c12a8
python3 "$K/switch.py" rollback
U=$(mktemp -d)
HOME="$U" CODELATTICE_CACHE_DIR="$U/cache" /Users/jiangxuanyang/Desktop/CodeLattice-Tool/codelattice-mcp.sh --self-test
```
