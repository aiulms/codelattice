# 仓颉编辑器分析回归

`src/` 是可独立分析的包：两个源文件、八个符号、两个唯一直接调用，包含一个无符号文件。
`typed` 仅使用类型，`methodOnly` 的 receiver dispatch 保持 no-edge；不得计入 CALLS。

`syntax/` 是逐文件编译的独立语法最小例，刻意放在 manifest 的 `src-dir` 范围外，
验证 job 摘要使用实际分析文件数而非粗扫文件数。每个例已由仓颉 1.1.3 编译成
临时静态库；未运行目标程序。字节字符除了无 ERROR，还必须是单个 literal token。

相关测试：`editor_syntax`、`call_edges`、CLI `cangjie_editor_regressions`。
