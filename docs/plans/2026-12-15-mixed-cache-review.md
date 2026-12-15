# 第六轮 · 混合文件变更与审查快照

## 预检与执行卡

CodeGraph 定位 check_stale、lookup_analysis。实际调用从 CLI 的 changed_symbols 和 production_assist 进入同一 MCP 缓存。原生 impact_preview 对 check_stale、lookup_analysis、get_or_analyze、try_load_persistent、probe_analysis_cache、两处审查 handler 均报 HIGH，get_or_analyze 涉及 32 个直接调用方。原生治理上轮为 critical。
已冻结第五轮开发二进制、隔离 native 缓存与 54 文件临时索引。修前只在副本运行，重现旧缓存 158、空缓存 157，map_files_to_owners 终点 2148 / 2137。先锁定红例，再调整。
选择完整判断变更类别。混合变更不能用一种 overlay 覆盖，回到已有全量分析；变更审查只接受新鲜结果。单类普通查询仍允许显式增量，仓颉保留重建，大项目沿用预热与限流。非目标包含完整内容寻址、全量重写缓存或图解析器。
写集限定 MCP 冻结文件小接线及缓存 helper、隔离回归、指南、第五轮勘误及本报告。不得访问用户缓存、安装、预览或现有服务，不提交发布。以符号身份、位置、调用和跨进程复核为准，无法重建不能静默提供旧结果。

### 执行中修正

第 8、9 组补测发现 503 文件项目自动 job 已 succeeded，续查却为 cacheLayer=none。warm_from_result 对非仓颉只要同键存在就直接返回旧统计，最终写入也跳过已有键。原生评估 warm_from_result HIGH，跨 4 文件，build_warm_cache_entry_from_result HIGH，跨 3 文件。本轮补两处最小接线，已有条目须通过原有缓存探测才可复用，重建后按原预算准入。

## 结果

- 修前脚本 7 组，9 个断言失败。完整与 compact 审查都保留已删除的 before，内存中 add_new 仍调用 before，重启重命名只返回增量，已有单类增量也能进入审查。补测 503 文件任务预热后再查，修前还需要一次同步重建。修后共 9 组通过。
- 过期扫描不再遇到新增即返回。只含一类文件变化时，普通查询仍走原有带标记的增量逻辑。多类变化、重命名或旧叠加层无法被当前变化覆盖时按 mixed_file_changes 重建，磁盘分支复用同一次分类，调度指纹不得遮掉文件变更。仓颉过期仍重建。CLI 的 changed_symbols、production_assist 两个入口只用新鲜基线，重建失败返回错误。已有大项目查询保留异步 job 和仅缓存查链限制，预算、空闲回收与持久格式不变。没有清理既有缓存或用换版本规避旧缓存测试。
- 同一 MCP 进程反复改动模块，验证 add_new 的唯一出边为 after_update，旧 before 不再可查。重启后验证新图持久命中，额外覆盖仅改文件名未改模块声明的场景。503 文件混合变化的 facade 查询返回 analyzing，未增加同步 miss，job 后从 memory 得到正确调用。审查与禁用缓存对照按文件、ID、起止行和 callerCount 核验。
- Rust 图谱可能给不同文件的同名 impl 生成相同 ID。初版 helper 新增第二个 impl CacheEntry 影响原 memory.rs 的审查定位。本轮改成独立函数，保留原实现身份，不在本轮改通用 Rust 符号建模。

### 本地复跑

在仓库根先按 [第五轮命令](2026-12-15-workspace-review.md) 设置隔离 HOME、工具链及缓存目录。构建路径为 target/dev-queries/codelattice。以下测试只在临时 fixture 和合成项目中写入变更。工作区审查仍可按第五轮的 6 次独立进程命令运行，暂存范围需增加本报告，原来的脚本与 mcp_server 目录通配已经包含新测试和 helper。

```bash
bash scripts/dev-query-build.sh
python3 scripts/dev-query-cache-tests.py -v
python3 scripts/dev-query-workspace-tests.py -v
python3 scripts/dev-query-project-tests.py
python3 scripts/dev-query-regression.py
python3 scripts/dev-query-smoke.py
python3 scripts/codelattice-mcp-memory-smoke.py target/dev-queries/codelattice
cargo test -p gitnexus-workspace-model
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie
cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie,tree-sitter-c,tree-sitter-cpp,tree-sitter-objc,tree-sitter-arkts --lib --test mcp_server --test productization_commands --test detect_changes_regressions --test workspace_inspect --test analyze_workspace
cargo fmt --check
git diff --check
bash scripts/codelattice-precommit-check.sh
```

历史 A/B 仅对本次保留的隔离副本执行。FROZEN 指向本轮冻结的第五轮测试缓存目录，INDEX 指向待复核临时索引，均需显式指定。不要填用户默认缓存或真实索引。

```bash
(
  set -e
  tmp=$(mktemp -d)
  cp -R "${FROZEN:?}" "$tmp/old"
  for layer in old empty; do
    cp "${INDEX:?}" "$tmp/$layer.index"
    HOME="$tmp" CODELATTICE_CACHE_DIR="$tmp/$layer" GIT_INDEX_FILE="$tmp/$layer.index" \
      target/dev-queries/codelattice detect-changes --root . --language rust --scope staged --limit 1500 > "$tmp/$layer.json"
  done
  python3 - "$tmp" <<'PY'
import json, pathlib, sys
def read(layer):
    report = json.loads((pathlib.Path(sys.argv[1]) / (layer+".json")).read_text())
    print(layer, report["summary"])
    return sorted((s["file"], s["id"], s["line"], s["lineEnd"], s["callerCount"]) for s in report["changedSymbols"])
assert read("old") == read("empty")
PY
)
```

### 最终对照与限制

以下均使用 --scope staged --limit 1500。缓存副本和空目录各自独立。排序比较文件、ID、起止行、调用方数量，另对 impactedFiles 排序并核验完整变更符号记录。没有把响应数组的原始顺序当作符号身份。

| 源码和索引 | 第五轮缓存副本 | 空缓存 | 未映射块 | 身份及行号 |
|---|---:|---:|---:|---|
| 第五轮源码、第五轮二进制、原 54 文件 | 158 | 157 | 35 | 旧侧独有 23，干净侧独有 22 |
| 最终源码、最终二进制、原 54 文件 | 156 | 156 | 39 | 完全一致，排序摘要 b228861309ce |
| 最终源码、最终二进制、当前 57 文件 | 179 | 179 | 37 | 完全一致，排序摘要 7b52e3c80256 |

旧的 158 项结论已在第五轮报告勘误。Git 暂存区决定 diff 行段，图读取当前工作树，所以原索引在源码改变后不应机械要求仍为 157。比较两个版本的空缓存，原 54 文件索引对应的身份和位置差异仅涉及本轮改动的 mcp_server.rs。新结果均排除旧的 add_file_node、test_resolve_target_no_match，包含 workspace_node_id 28–35、sorted_asset_entries 2250–2254、direct_project_impact_is_invariant_to_file_order 7410–7442、weak_neighbor_cannot_hide_stronger_path_or_propagate 698–755。map_files_to_owners 为 2022–2137。memory.rs 的 _impl_CacheEntry 保留 26–110。

当前 57 文件临时索引排除 desktop 预览，两个模式各 6 次独立进程。沿用第五轮工作区字段口径，直接 11、原始 144，daily 展示 24、strict 展示 144，哈希前缀分别为 c150bd9522、b8d45269b7。原生风险 critical，两个不支持语言边界。全工作区 precommit 含已有预览，检查通过不代表允许发布。

9 组缓存、7 组工作区、15 组项目、13 组开发回归、MCP/ABI/workspace smoke 均通过。workspace-model 37、CLI 五特性 511、仓颉 261 通过另 1 忽略。cargo fmt --check、git diff --check、临时索引差异检查、原生 precommit 默认 22 + 347、并发与 17 项检测 smoke 通过。内存三个入口 20 根各保留 16、淘汰 4。超预算图命中时活跃堆约 304.1 MiB，缩短空闲超时后无请求时降至 107 KiB，footprint 峰值 426.0 MiB、命中后 213.9 MiB、空闲时 197.3 MiB。重启持久恢复可查尾部函数。

完整重建有额外耗时，尤其是大项目的同步 CLI 审查。仍使用已有毫秒级 mtime、调度和清单检查，未保证人为保留时间戳的同大小改写或扫描期间并发写入的原子一致性。未验证真实工程、生产环境、长时驻留或全工作区全特性。未修改生产安装、用户缓存、现有服务、真实暂存区或预览，未提交推送。
