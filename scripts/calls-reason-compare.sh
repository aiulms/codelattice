#!/usr/bin/env bash
# calls-reason-compare.sh — CALLS reason 计数对账脚本
#
# 对比两次 `project-model inspect --include calls` 的 JSON，
# 报告 total / per-reason 增量、同键翻转、真正新增 call sites，
# 并按显式 allow-list 判定 verdict（默认任何变化即 FAIL）。
#
# 用法：
#   target/debug/codelattice project-model inspect --root . --include calls \
#     --format json 2>/dev/null | sed -n '/^{/,$p' > /tmp/before.json
#   # ... 改代码 ...
#   target/debug/codelattice project-model inspect --root . --include calls \
#     --format json 2>/dev/null | sed -n '/^{/,$p' > /tmp/after.json
#   bash scripts/calls-reason-compare.sh /tmp/before.json /tmp/after.json \
#     --allow-gain call-same-file-preferred-resolved \
#     --allow-loss call-target-ambiguous
#
# 注意：行号位移会产生“gone+new”配对（纯搬运的正常现象），
# 真正要看的是 §2 同键翻转与 §3 多重集新增；新规则自身代码被自测索引时，
# 其新增 call sites 会出现在 §3（属预期内，需人工认领）。
#
# 来源：2026-10-06 Slice A1 验证手工对账固化。

set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "Usage: $0 <before.json> <after.json> [--allow-gain REASON]... [--allow-loss REASON]..." >&2
  exit 2
fi

BEFORE="$1"
AFTER="$2"
shift 2

ALLOW_GAIN=""
ALLOW_LOSS=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --allow-gain)
      ALLOW_GAIN="$ALLOW_GAIN $2"
      shift 2
      ;;
    --allow-loss)
      ALLOW_LOSS="$ALLOW_LOSS $2"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

export COMPARE_BEFORE="$BEFORE"
export COMPARE_AFTER="$AFTER"
export COMPARE_ALLOW_GAIN="$ALLOW_GAIN"
export COMPARE_ALLOW_LOSS="$ALLOW_LOSS"

python3 - <<'PY'
import json
import os
from collections import Counter

before = json.load(open(os.environ["COMPARE_BEFORE"]))
after = json.load(open(os.environ["COMPARE_AFTER"]))
allow_gain = set(os.environ["COMPARE_ALLOW_GAIN"].split())
allow_loss = set(os.environ["COMPARE_ALLOW_LOSS"].split())

cb = before.get("calls", [])
ca = after.get("calls", [])
print(f"§1 total: {len(cb)} -> {len(ca)} (delta {len(ca) - len(cb):+d})")

rb, ra = Counter(c.get("reason") for c in cb), Counter(c.get("reason") for c in ca)
print("§1 per-reason deltas:")
violations = []
for r in sorted(set(list(rb) + list(ra))):
    d = ra.get(r, 0) - rb.get(r, 0)
    if d == 0:
        continue
    flag = ""
    if d > 0 and r not in allow_gain:
        flag = "  <-- UNEXPECTED GAIN"
        violations.append(f"unexpected gain: {r} (+{d})")
    if d < 0 and r not in allow_loss:
        flag = "  <-- UNEXPECTED LOSS"
        violations.append(f"unexpected loss: {r} ({d})")
    print(f"  {d:+6d} {r} ({rb.get(r, 0)}->{ra.get(r, 0)}){flag}")

print("§2 same-key flips (sourcePath, line, callee, kind):")
kb = {(c.get("sourcePath"), (c.get("span") or {}).get("lineStart"), c.get("calleeName"), c.get("callKind")): c for c in cb}
flips = Counter()
for c in ca:
    k = (c.get("sourcePath"), (c.get("span") or {}).get("lineStart"), c.get("calleeName"), c.get("callKind"))
    if k in kb and c.get("reason") != kb[k].get("reason"):
        flips[(kb[k].get("reason"), c.get("reason"))] += 1
        if len(flips) <= 10:
            print(f"  {k[0]}:{k[1]} {k[2]} {kb[k].get('reason')} -> {c.get('reason')}")
for (o, n), v in sorted(flips.items()):
    print(f"  flip total: {o} -> {n}: {v}")

print("§3 multiset-new keys (ignoring line numbers; line-shift churn collapses here):")
def ms(calls):
    c = Counter()
    for x in calls:
        c[(x.get("sourcePath"), x.get("calleeName"), x.get("callKind"), x.get("reason"))] += 1
    return c
mb, ma = ms(cb), ms(ca)
shown = 0
for k in sorted(set(mb) | set(ma)):
    d = ma.get(k, 0) - mb.get(k, 0)
    if d > 0 and shown < 15:
        print(f"  +{d} {k}")
        shown += 1

if violations:
    print("VERDICT: FAIL")
    for v in violations:
        print(f"  - {v}")
    raise SystemExit(1)
print("VERDICT: PASS (all deltas within allow-list)")
PY
