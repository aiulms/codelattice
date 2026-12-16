# 接收者及审查分页本机晋级

## 预检和执行卡

用户复核通过并授权同步生产版。CodeGraph 已定位本仓晋级脚本。基线 1a53e3d0，已验构建 49afb7f7，隔离源码 27 个文件与开发树逐一比对一致。静态 critical，4 个直接项目及 13 个下游，86 个符号，13024 个未映射块中 12999 个来自生成表。只用既有隔离克隆构建全语言优化 release、dev_bindings，保留现有 wrapper、查询入口及别名。限本记录、隔离产物、独立备份、正式二进制和来源清单。先核备份、自检、正式握手及样例，按文件原子替换，失败回退。禁止触碰现有进程、用户缓存、真实业务仓、真实索引、其他工作区改动、提交及推送。

## 验收及回退

正式入口 /Users/jiangxuanyang/Desktop/CodeLattice-Tool/codelattice-mcp.sh，0.17.0-beta.3，正式主程序及两个别名 SHA256 8a70a83afc13cf9ab40a7bc87259795516a0e45f3da1ea22e0cec139f72bda5b。来源 1a53e3d012ac1840fb9797a5f743545b3f0ed2ea 与 27 文件改动，隔离树 465c6c1c78eda1b2f9cdaea5b89113ba1b89dde3。manifest 记录 sourceDirty=true，复核源码逐项摘要及二进制补丁摘要。按锁文件 cargo build --release --locked 全语言 --bins --example dev_bindings，经 promote-to-local-tool.sh --skip-build --install-dir 隔离暂存，保留当前正式 wrapper、独立查询入口和别名。原子替换主程序、dev_bindings、清单。已有进程保留，新进程生效。

隔离旧备份自检及新旧切换演练通过。暂存和正式入口均在独立 HOME/cache 跑过自检、默认与关闭精简各 6、full 50、dev-query-owner、multilang、ai、独立 ask --chains、ABI、snapshot/compare。旧缓存测试首次查询的 tail 不在样例中，已作废；补齐后验证旧版漏报，新版重建找到第 15 行，再启动及正式入口均命中磁盘。有效语法解析通过，残缺条件报告第 2 行字节列 42。正式入口独立 recheck 失败 0。release 原生 staged --limit 1500 结果仍 critical，86 项文件、ID 及行范围与复核版一致。格式、diff 通过。未复测实际 925 文件现场、长期运行或全部工作区。日志 /private/tmp/cl-langs.o1KA3g2d/owner/release。未修改客户端设置、真实索引或用户缓存。

旧程序 SHA256 a9e61c2bd5f0de5575fb21c8f5224b1edf1727cbddea92dcbc93456b3d40a1f4。独立备份及带校验回退命令如下。

```sh
K=/Users/jiangxuanyang/Desktop/.CodeLattice-backups/20261216-49afb7f7
python3 "$K/switch.py" rollback
U=$(mktemp -d)
HOME="$U" CODELATTICE_CACHE_DIR="$U/cache" /Users/jiangxuanyang/Desktop/CodeLattice-Tool/codelattice-mcp.sh --self-test
```
