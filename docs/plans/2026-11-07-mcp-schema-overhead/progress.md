# 2026-11-07

- 从实际 desktop profile 发现 CodeLattice env 被设为 full，CodeGraph 使用默认单入口服务。
- 临时 stdio MCP 实测 full/core/ai=50/25/6 工具，CodeGraph=1；只清理这些临时进程组，没有重启用户服务。
- 统一函数声明 JSON：61,080 / 30,723 / 11,198 / 1,623 bytes。full 参数 Schema 占约四分之三。
- 在真实请求 header 中确认 CodeLattice 50 工具、60,430 bytes，CodeGraph 1 工具、1,622 bytes；同格式 ai 子集预测为 11,120 bytes。
- 四个 usage 样本中 uncached input=17,522、cache read=735,360；只作样本说明。官方 DeepSeek 缓存字段已核对，不混同为实际账单。
- 30 天总账与精确 tokenizer 未复算；保留统计范围和失败选择记录。结论见 findings.md。
