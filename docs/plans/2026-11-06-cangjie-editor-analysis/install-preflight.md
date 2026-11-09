# 安装更新与 MCP 重载执行卡

用户明确授权：把安装版更新，重启 MCP，让其他聊天使用修复。这覆盖前一轮“不写安装目录、不重启其他实例”的任务边界；不需要再次确认。

write set：本调查目录；CodeLattice-Tool 的现有 binary/alias/wrapper/manifest 与同目录旧版本备份；仓库正常 release 构建产物。

forbidden set：编辑器核心源码、SDK、GitNexus-RC、其他语言修复、其他客户端运行实例、Codex 整体进程与用户凭据。

步骤：验证已测源码和二进制身份；全语言 release 构建；以 native promotion 脚本备份并安装；记录实际 dirty source 与 hash，不能把 HEAD 当成精确干净发布；通过现有 Codex app-server 的 reload 接口刷新已加载聊天；验证实际聊天的调用查询和统计。

风险：运行实例映射旧 inode；只能原子替换并保留旧文件，不原地覆盖。MCP 配置重载可能排队至线程下一次安全边界；以连接验证和进程观察报告实际结果，不以“已发重载请求”替代重启完成。

官方参考：https://learn.chatgpt.com/docs/app-server#api-overview，config/mcpServer/reload 会读取磁盘配置并为 loaded threads 排队刷新。没有可用的专门 MCP 重载 connector 工具；原生 ChatGPT 窗口 AX 仅暴露窗口按钮，改用已安装 CLI 提供的 app-server proxy，而不重启整个应用。
