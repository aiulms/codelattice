#!/usr/bin/env python3
"""同一冻结输入上对照旧版/新版调用证据输出。

用法：
  python3 scripts/compare-call-evidence-baseline.py \
      --old-bin /path/to/old/codelattice \
      --new-bin target/debug/codelattice \
      --root fixtures/cangjie/call-evidence-oracle \
      [--output /tmp/diff.json]

只运行静态 analyze；记录输入文件哈希、CALLS 数、method CALLS、平台边、
候选站点数与 dangling 端点；不把差异当作编译/运行时证明。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import subprocess as sp
import sys
from pathlib import Path


def frozen_hashes(root: Path) -> dict[str, str]:
    files = sorted(
        p for p in root.rglob("*") if p.is_file() and p.suffix in {".cj", ".json", ".toml"}
    )
    out = {}
    for p in files:
        rel = p.relative_to(root).as_posix()
        out[rel] = hashlib.sha256(p.read_bytes()).hexdigest()
    return out


def analyze(binary: Path, root: Path, lang: str) -> dict:
    proc = sp.run(
        [str(binary), "analyze", "--root", str(root), "--language", lang],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"{binary} analyze failed ({proc.returncode}): {proc.stderr[-500:]}"
        )
    return json.loads(proc.stdout)


def summarize(data: dict) -> dict:
    graph = data.get("graph", {})
    nodes = {n["id"]: n for n in graph.get("nodes", [])}
    edges = graph.get("edges", [])
    calls = [e for e in edges if e.get("kind") == "calls" or e.get("type") == "CALLS"]
    dangling = [
        e
        for e in edges
        if e.get("sourceId", e.get("source"))
        not in nodes
        or e.get("targetId", e.get("target"))
        not in nodes
    ]
    reasons: dict[str, int] = {}
    platform_edges: list[dict] = []
    for e in calls:
        props = e.get("properties") or {}
        reason = props.get("reason", ".")
        reasons[reason] = reasons.get(reason, 0) + 1
        if props.get("platforms"):
            platform_edges.append(
                {
                    "source": nodes.get(e.get("sourceId", e.get("source")), {}).get("label"),
                    "target": nodes.get(e.get("targetId", e.get("target")), {}).get("label"),
                    "platforms": props.get("platforms"),
                    "reason": reason,
                }
            )
    candidate_sites = 0
    candidate_count_sum = 0
    candidate_ids: set[str] = set()
    platform_partition_sites = 0
    for n in graph.get("nodes", []):
        for site in (n.get("properties") or {}).get("unresolvedCalls") or []:
            candidate_sites += 1
            candidate_count_sum += int(site.get("candidateCount") or 0)
            candidate_ids.update(site.get("candidateIds") or [])
            if site.get("platformPartitions"):
                platform_partition_sites += 1
    call_sets = sorted(
        (
            nodes.get(e.get("sourceId", e.get("source")), {}).get("label", "?"),
            nodes.get(e.get("targetId", e.get("target")), {}).get("label", "?"),
            (e.get("properties") or {}).get("reason", "?"),
            tuple((e.get("properties") or {}).get("platforms") or []),
        )
        for e in calls
    )
    return {
        "nodeCount": len(graph.get("nodes", [])),
        "edgeCount": len(edges),
        "callEdgeCount": len(calls),
        "callReasons": reasons,
        "platformCallEdges": platform_edges,
        "candidateSiteCount": candidate_sites,
        "candidateCountSum": candidate_count_sum,
        "uniqueCandidateIdCount": len(candidate_ids),
        "platformPartitionSiteCount": platform_partition_sites,
        "danglingEdgeCount": len(dangling),
        "analysisComplete": (graph.get("analysis") or {}).get("complete"),
        "_callSets": call_sets,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--old-bin", required=True, type=Path)
    parser.add_argument("--new-bin", required=True, type=Path)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[1]
        / "fixtures/cangjie/call-evidence-oracle",
    )
    parser.add_argument("--language", default="cangjie")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()

    root = args.root.resolve()
    hashes = frozen_hashes(root)
    old_data = analyze(args.old_bin.resolve(), root, args.language)
    new_data = analyze(args.new_bin.resolve(), root, args.language)
    old_sum = summarize(old_data)
    new_sum = summarize(new_data)
    old_calls = set(map(tuple, old_sum.pop("_callSets")))
    new_calls = set(map(tuple, new_sum.pop("_callSets")))
    result = {
        "schemaVersion": "callEvidenceBaselineDiff.v1",
        "frozenInputRoot": str(root),
        "frozenInputHashes": hashes,
        "oldBinary": str(args.old_bin.resolve()),
        "newBinary": str(args.new_bin.resolve()),
        "old": old_sum,
        "new": new_sum,
        "onlyOldCalls": sorted(old_calls - new_calls),
        "onlyNewCalls": sorted(new_calls - old_calls),
        "note": "Static graph comparison on identical frozen input; not compiler/runtime/test proof.",
    }
    text = json.dumps(result, ensure_ascii=False, indent=2)
    if args.output:
        args.output.write_text(text + "\n")
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
