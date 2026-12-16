# 未归属调用点本机生产同步

预检及执行卡。用户授权本机生产同步，旧版 8a70a83a，开发版 f0981ba3，核对 1a53e3d0 加隔离 31 文件。原生 critical，107 符号，4 直接 13 间接，13026 未映射。CodeGraph 与本仓晋级脚本核对后沿用全语言 release 和独立查询。写入限本记录、临时构建和备份、正式主程序、dev_bindings 及来源清单。校验不一致停线，先演练回退，切换后自检失败恢复。保留现有进程、配置、缓存、索引、预览，不访问业务仓，不提交或远端推送。

## 结果与回退

正式入口 /Users/jiangxuanyang/Desktop/CodeLattice-Tool/codelattice-mcp.sh。0.17.0-beta.3 全语言 release，SHA256 c4f5d568fb16c211923cf04bb0351963f63686d6286786402fcd25ee6bb5ba77。来源 1a53e3d012ac1840fb9797a5f743545b3f0ed2ea 加 31 文件，隔离树 b9a6659cdfebc66ad98ca13a100148ac176e62f5，sourceDirty=true。使用锁文件全语言 --bins --example dev_bindings 和 promote-to-local-tool.sh --skip-build --install-dir 隔离暂存。原子替换，主程序 inode 495751011 → 495879853。保留原 wrapper、别名和独立查询。既有进程未重启，新进程生效。

正式与暂存均通过自检、握手默认 6、关闭精简 6、full 50、AI、多语言、归属、未归属位置、改源重启、独立 ask --chains、ABI、snapshot/compare 和语法正反例。首次临时测试预期行号早一行，更正后新隔离旧版缓存升级成功，第 12 行两列、第 14 行模式位置及第 11 行跳读正确，原候选 1，确认 0。33 个运行文件哈希、别名及源码清单核实。release 原生复核与开发版 107 个符号身份和行号一致，累计风险仍 critical。未验证实际业务项目或长时间运行。日志 /private/tmp/cl-langs.o1KA3g2d/pay/release。

独立备份已校验，隔离回退演练通过。需要恢复 8a70a83a 时运行以下命令，再重新连接 MCP。

```sh
K=/Users/jiangxuanyang/Desktop/.CodeLattice-backups/20261216-f0981ba3
python3 "$K/switch.py" rollback
U=$(mktemp -d)
HOME="$U" CODELATTICE_CACHE_DIR="$U/cache" /Users/jiangxuanyang/Desktop/CodeLattice-Tool/codelattice-mcp.sh --self-test
```
