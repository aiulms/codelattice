#!/usr/bin/env python3
"""可复现的调用证据规模/预算压力测试。

默认生成 10,000 个 Cangjie 文件级的项目，并覆盖：
- 大量同名/重载方法 + 高密度调用点/候选；
- 超过默认单文件阈值的巨大单文件（读取前准入跳过）；
- 大型 changedSymbols 分页遍历与展开一致性 + cursor 失效；
- 多进程重启后的缓存复用；
- 分析过程取消与文件变化；
- 预算耗尽时 indexLimited/coverage partial 的诚实诊断。

不编造绝对性能 SLA；输出原始延迟、RSS、预算触发和完整性状态。
"""
from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import statistics
import subprocess as sp
import sys
import tempfile
import threading
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]


class Mcp:
    def __init__(self, binary: Path, home: Path, extra_env: dict[str, str] | None = None):
        env = dict(
            os.environ,
            HOME=str(home),
            CODELATTICE_CACHE_DIR=str(home / "cache"),
            CODELATTICE_MCP_DAILY="1",
            PYTHONDONTWRITEBYTECODE="1",
        )
        env.pop("CODELATTICE_MCP_TOOLSET", None)
        if extra_env:
            env.update(extra_env)
        self.proc = sp.Popen(
            [str(binary), "mcp"],
            stdin=sp.PIPE,
            stdout=sp.PIPE,
            stderr=sp.DEVNULL,
            text=True,
            env=env,
        )
        self.pid = self.proc.pid
        self.rpc(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "scale-call-evidence", "version": "1"},
            },
        )
        print(
            json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}),
            file=self.proc.stdin,
            flush=True,
        )

    def rpc(self, method: str, params: dict) -> dict:
        print(
            json.dumps({"jsonrpc": "2.0", "method": method, "params": params, "id": 1}),
            file=self.proc.stdin,
            flush=True,
        )
        return json.loads(self.proc.stdout.readline())["result"]

    def call(self, tool: str, arguments: dict) -> tuple[dict, int, bool, float]:
        start = time.monotonic()
        resp = self.rpc(
            "tools/call",
            {"name": f"codelattice_{tool}", "arguments": arguments},
        )
        elapsed_ms = (time.monotonic() - start) * 1000.0
        text = resp["content"][0]["text"]
        return (
            json.loads(text),
            len(text.encode("utf-8")),
            bool(resp.get("isError")),
            elapsed_ms,
        )

    def close(self) -> None:
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=20)
        except Exception:
            self.proc.kill()
            self.proc.wait(timeout=5)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def unwrap(value):
    cur = value
    for _ in range(4):
        if isinstance(cur, dict) and isinstance(cur.get("result"), dict):
            cur = cur["result"]
        else:
            break
    return cur


def wait_project_job(mcp: "Mcp", root: str, lang: str, timeout_s: float = 600.0) -> tuple[dict, float]:
    """提交 job 并轮询到终态；返回最终状态与总墙钟毫秒。"""
    start = time.monotonic()
    job, _, err, _ = mcp.call(
        "project",
        {
            "root": root,
            "language": lang,
            "mode": "job",
            "wait": False,
            "timeoutMs": int(timeout_s * 1000),
            "compact": True,
        },
    )
    job_u = unwrap(job)
    job_id = job_u.get("jobId")
    deadline = time.monotonic() + timeout_s
    while job_u.get("status") in ("queued", "running") and job_id:
        if time.monotonic() > deadline:
            break
        time.sleep(0.1)
        st, _, _, _ = mcp.call(
            "project",
            {"mode": "job_status", "jobId": job_id, "compact": True},
        )
        job_u = unwrap(st)
    if job_u.get("status") not in ("succeeded", "failed", "cancelled"):
        raise AssertionError(f"job did not finish: {job_u}")
    return job_u, (time.monotonic() - start) * 1000


class RSSSampler:
    def __init__(self, pid: int):
        self.pid = pid
        self.peak_kib = 0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _run(self):
        while not self._stop.is_set():
            try:
                out = sp.check_output(
                    ["ps", "-o", "rss=", "-p", str(self.pid)],
                    text=True,
                    stderr=sp.DEVNULL,
                ).strip()
                if out:
                    self.peak_kib = max(self.peak_kib, int(out))
            except Exception:
                pass
            self._stop.wait(0.05)

    def stop(self) -> float:
        self._stop.set()
        self._thread.join(timeout=2)
        return self.peak_kib / 1024.0


def percentile(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = max(0, min(len(ordered) - 1, math.ceil(p * len(ordered)) - 1))
    return ordered[idx]


def generate_project(root: Path, files: int, overloads: int = 64, call_sites: int = 200, giant_bytes: int = 9 * 1024 * 1024) -> dict:
    src = root / "src"
    src.mkdir(parents=True)
    (root / "cjpm.toml").write_text(
        "[package]\nname = \"scale_demo\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n"
    )
    core = [
        "package scale_demo",
        "public class Session {",
        "    public func bindRangeTextSession(start: Int64): Unit {}",
        "}",
        "public func makeSession(): Session { Session() }",
        "public class Heavy {",
    ]
    for i in range(overloads):
        core.append(f"    public func overloaded(x: T{i}): Unit {{}}")
    core.append("    public func trigger(): Unit {")
    for i in range(call_sites):
        core.append(f"        this.overloaded({i})")
    core.append("    }")
    core.append("}")
    (src / "core.cj").write_text("\n".join(core) + "\n")

    confirmed_files = max(0, files - 50)
    for i in range(files):
        if i < confirmed_files:
            body = (
                "package scale_demo\n"
                f"public func caller{i}(s: Session): Unit {{ s.bindRangeTextSession(1) }}\n"
            )
        else:
            # 未知 receiver：应保持 unattributed 而不是 confirmed/假空。
            body = (
                "package scale_demo\n"
                f"public func caller{i}(): Unit {{ let s = makeSession()\n s.bindRangeTextSession(1) }}\n"
            )
        (src / f"f{i:05d}.cj").write_text(body)
    # 巨大单文件 + 超长行（默认阈值 8 MiB 前跳过，不复制源码内容）。
    giant = "package scale_demo\npublic func giantSkipped(): Unit {}\n// " + ("x" * giant_bytes) + "\n"
    (src / "giant.cj").write_text(giant)
    # 超长行但未超单文件阈值，用于验证行索引/snippet 截断不会 OOM。
    long_line = "package scale_demo\npublic func wideLine(): Unit { // " + ("汉" * 4000) + "\n}\n"
    (src / "wide.cj").write_text(long_line)
    return {
        "files": files,
        "overloads": overloads,
        "call_sites": call_sites,
        "giant_bytes": len(giant),
        "wide_line_chars": 4000,
        "confirmed_expected": confirmed_files,
        "unattributed_expected": files - confirmed_files,
    }


def git(root: Path, *args: str):
    sp.check_call(["git", "-C", str(root), *args], stdout=sp.DEVNULL, stderr=sp.DEVNULL)


def run(args) -> dict:
    binary = Path(args.bin).resolve()
    if not binary.is_file():
        raise SystemExit(f"binary not found: {binary}")
    work = Path(args.keep_dir).resolve() if args.keep_dir else Path(tempfile.mkdtemp(prefix="cl-scale-"))
    project = work / "project"
    home = work / "home"
    home.mkdir(parents=True, exist_ok=True)
    result: dict = {
        "config": {
            "binary": str(binary),
            "workdir": str(work),
            "files": args.files,
        },
        "phases": {},
        "notes": [
            "static analysis only; no compiler/runtime/test execution proof",
            "latencies are raw wall-clock milliseconds in this environment; no absolute SLA claimed",
            "token counts were not measured; report budget records UTF-8 bytes only",
        ],
    }

    setup_start = time.monotonic()
    project.mkdir()
    gen = generate_project(project, args.files)
    result["config"].update(gen)
    git(project, "init", "-q")
    git(project, "add", ".")
    git(project, "-c", "user.email=scale@x", "-c", "user.name=scale", "commit", "-qm", "baseline")
    result["phases"]["setup_ms"] = round((time.monotonic() - setup_start) * 1000, 1)

    root = str(project)
    lang = "cangjie"

    # ── Phase 1: cold analysis + hot evidence queries + RSS ──
    with Mcp(binary, home) as mcp:
        sampler = RSSSampler(mcp.pid)
        # 首次同步分析：触发完整分析并写入持久缓存（不使用自动 job 掩盖冷启动）。
        cold_start = time.monotonic()
        search, _, err, _ = mcp.call(
            "symbol",
            {
                "root": root,
                "language": lang,
                "mode": "search",
                "query": "bindRangeTextSession",
                "compact": False,
                "pageSize": 10,
                "forceSync": True,
            },
        )
        cold_ms = (time.monotonic() - cold_start) * 1000
        assert not err, search
        matches = unwrap(search).get("matches", [])
        target = next(m for m in matches if m.get("name") == "Session.bindRangeTextSession")
        target_id = target["id"]
        result["phases"]["cold_analysis"] = {
            "latency_ms": round(cold_ms, 1),
            "matches": len(matches),
        }
        result["phases"]["target"] = {"id": target_id, "file": target.get("file"), "line": target.get("line")}
        quick, _, quick_err, quick_ms = mcp.call(
            "project",
            {
                "root": root,
                "language": lang,
                "mode": "quick",
                "compact": True,
                "forceSync": True,
            },
        )
        quick_u = unwrap(quick)
        qsum = quick_u.get("answerSummary", {}) if isinstance(quick_u, dict) else {}
        result["phases"]["graph_counts"] = {
            "error": quick_err,
            "latency_ms": round(quick_ms, 1),
            "sourceFileCount": quick_u.get("sourceFileCount", qsum.get("sourceFileCount")),
            "symbolCount": quick_u.get("symbolCount", qsum.get("symbolCount")),
            "configuredCallSites": gen["confirmed_expected"] + gen["unattributed_expected"] + gen["call_sites"],
            "configuredOverloads": gen["overloads"],
        }

        impact_first, first_bytes, imp_err, first_ms = mcp.call(
            "change_review",
            {"root": root, "language": lang, "mode": "impact", "symbol": target_id, "compact": True},
        )
        report = impact_first["impactReport"]
        hot_ms = []
        for _ in range(9):
            _, _, _, ms = mcp.call(
                "change_review",
                {"root": root, "language": lang, "mode": "impact", "symbol": target_id, "compact": True},
            )
            hot_ms.append(ms)
        result["phases"]["impact"] = {
            "error": imp_err,
            "cold_first_ms": round(first_ms, 1),
            "hot_p50_ms": round(statistics.median(hot_ms), 1),
            "hot_p95_ms": round(percentile(hot_ms, 0.95), 1),
            "report_bytes": report["reportBudget"]["utf8Bytes"],
            "report_limit_bytes": report["reportBudget"]["limitBytes"],
            "report_tokenizer": report["reportBudget"]["tokenizer"],
            "confirmed_total": report["impact"]["confirmed"]["total"],
            "candidate_total": report["impact"]["candidate"]["total"],
            "unattributed_total": report["impact"]["unattributed"]["total"],
            "excluded_total": report["impact"]["excluded"]["total"],
            "groups": report["impact"]["groups"],
            "by_platform": report["impact"]["byPlatform"],
            "coverage_status": report["coverageStatus"],
            "review_required": report["reviewRequired"],
            "gap_kinds": [g.get("kind") for g in report.get("gaps", [])],
            "truncated": impact_first.get("truncated"),
            "next_call_present": isinstance(impact_first.get("nextCall"), dict),
        }
        assert report["impact"]["confirmed"]["total"] == gen["confirmed_expected"], report["impact"]
        assert report["impact"]["unattributed"]["total"] == gen["unattributed_expected"], report["impact"]
        assert impact_first.get("fanInBasis") == "confirmed_edges_only"
        assert report["coverageStatus"] == "partial"  # giant skipped file must make coverage partial
        assert report["reviewRequired"] is True
        assert "failedFiles" in [g.get("kind") for g in report.get("gaps", [])]
        assert report["reportBudget"]["tokenizer"] == "not-measured"
        assert report["reportBudget"]["utf8Bytes"] <= report["reportBudget"]["limitBytes"]

        # 超长行文件的符号应可查询且无源码泄漏到错误。
        wide_search, _, err, _ = mcp.call(
            "symbol",
            {"root": root, "language": lang, "mode": "search", "query": "wideLine", "compact": False, "pageSize": 5},
        )
        wide_matches = unwrap(wide_search).get("matches", [])
        result["phases"]["wide_line"] = {
            "error": err,
            "found": any(m.get("name") == "wideLine" for m in wide_matches),
        }
        assert result["phases"]["wide_line"]["found"]

        # 候选爆炸：64 重载 × 200 调用点。
        heavy_search, _, err, _ = mcp.call(
            "symbol",
            {"root": root, "language": lang, "mode": "search", "query": "overloaded", "compact": False, "pageSize": 100},
        )
        heavy_matches = unwrap(heavy_search).get("matches", [])
        heavy = next((m for m in heavy_matches if m.get("name") == "Heavy.overloaded"), None)
        assert heavy is not None, "missing Heavy.overloaded"
        heavy_imp, heavy_bytes, err, _ = mcp.call(
            "change_review",
            {"root": root, "language": lang, "mode": "impact", "symbol": heavy["id"], "compact": True},
        )
        hrep = heavy_imp["impactReport"]
        result["phases"]["candidate_explosion"] = {
            "error": err,
            "candidate_total": hrep["impact"]["candidate"]["total"],
            "confirmed_total": hrep["impact"]["confirmed"]["total"],
            "truncated": heavy_imp.get("truncated"),
            "report_bytes": hrep.get("reportBudget", {}).get("utf8Bytes"),
            "bytes": heavy_bytes,
        }
        assert hrep["impact"]["candidate"]["total"] >= gen["call_sites"]
        assert heavy_imp.get("truncated") is True

        # ── Phase 3: multi-process restart / cache reuse ──
        with Mcp(binary, home) as mcp2:
            sampler2 = RSSSampler(mcp2.pid)
            # 首个请求强制同步：用于验证持久缓存命中（避免被自动 job 化掩盖）。
            restart_start = time.monotonic()
            full2, _, err2, _ = mcp2.call(
                "change_review",
                {
                    "root": root,
                    "language": lang,
                    "mode": "impact",
                    "symbol": target_id,
                    "compact": False,
                    "forceSync": True,
                },
            )
            restart_ms = (time.monotonic() - restart_start) * 1000
            full2_u = unwrap(full2)
            rep2 = full2_u["impactReport"]
            assert not err2
            assert rep2["impact"]["confirmed"]["total"] == gen["confirmed_expected"]
            result["phases"]["restart_cache"] = {
                "elapsed_ms": round(restart_ms, 1),
                "confirmed_total": rep2["impact"]["confirmed"]["total"],
                "cache_hit": full2_u.get("cacheHit"),
                "cache_layer": full2_u.get("cacheLayer"),
                "freshness": rep2["snapshot"]["freshness"],
                "peak_rss_mib": round(sampler2.stop(), 1),
            }
            assert full2_u.get("cacheHit") is True, f"restart did not reuse cache: {full2_u}"
            assert full2_u.get("cacheLayer") in ("persistent", "memory"), full2_u.get("cacheLayer")

        # ── Phase 2: changedSymbols 多页遍历 + 展开一致性 + stale cursor ──
        edited = 0
        for i in range(min(300, args.files - 50)):
            path = project / "src" / f"f{i:05d}.cj"
            text = path.read_text().replace("bindRangeTextSession(1)", "bindRangeTextSession(2)")
            path.write_text(text)
            edited += 1
        git(project, "add", "src")
        page_args = {
            "root": root,
            "language": lang,
            "mode": "changed_symbols",
            "diffMode": "staged",
            "compact": True,
            "page": 0,
            "pageSize": 25,
            "section": "changedSymbols",
        }
        page_ids = []
        page_sizes = []
        page_count = 0
        next_call = page_args
        stale_check = None
        while True:
            page, size, err, _ = mcp.call("change_review", next_call)
            assert not err, page
            page_sizes.append(size)
            page_count += 1
            rows = page.get("changedSymbols", [])
            page_ids.extend(r["id"] for r in rows)
            assert len(rows) <= 25
            if page.get("truncated") and page.get("nextCall"):
                if stale_check is None and edited > 1:
                    # 修改暂存文件后旧 cursor 必须拒绝混用。
                    victim = project / "src" / "f00001.cj"
                    victim.write_text(victim.read_text() + "\n// drift\n")
                    git(project, "add", "src/f00001.cj")
                    stale_res, _, stale_err, _ = mcp.call("change_review", page["nextCall"])
                    stale_check = {
                        "is_error": stale_err,
                        "error": stale_res.get("error"),
                        "stale_cursor": stale_res.get("staleCursor"),
                        "restart_page": stale_res.get("restartCall", {}).get("page"),
                    }
                    # 恢复 staged 内容以便继续翻页？cursor 已失效，直接从当前快照重启遍历。
                    victim.write_text(victim.read_text().replace("\n// drift\n", ""))
                    git(project, "add", "src/f00001.cj")
                    page_ids = []
                    page_sizes = []
                    page_count = 0
                    restart = dict(page_args)
                    page_ids.extend([])
                    next_call = restart
                    stale_check["restarted"] = True
                    continue
                next_call = page["nextCall"]
                continue
            break
        assert stale_check is not None and stale_check["is_error"] and stale_check["error"] == "stale_cursor"
        expanded, exp_bytes, exp_err, _ = mcp.call(
            "change_review",
            {
                "root": root,
                "language": lang,
                "mode": "changed_symbols",
                "diffMode": "staged",
                "compact": False,
                "limit": 5000,
            },
        )
        expanded_u = unwrap(expanded)
        expanded_ids = [r["id"] for r in expanded_u.get("changedSymbols", [])]
        result["phases"]["changed_pagination"] = {
            "edited_files": edited,
            "page_count": page_count,
            "page_size": 25,
            "max_page_bytes": max(page_sizes) if page_sizes else 0,
            "paged_count": len(page_ids),
            "expanded_count": len(expanded_ids),
            "consistent": page_ids == expanded_ids,
            "unique": len(set(page_ids)) == len(page_ids),
            "stale_cursor": stale_check,
        }
        assert page_ids == expanded_ids, "pagination order/content differs from expansion"
        assert len(set(page_ids)) == len(page_ids)
        assert stale_check and stale_check["is_error"]

        rss_peak = sampler.stop()
        result["phases"]["resources_process1"] = {
            "peak_rss_mib": round(rss_peak, 1),
            "cache_dir": str(home / "cache"),
        }

    # ── Phase 4: budgets on a small reproducible project ──
    budget_root = work / "budget"
    budget_root.mkdir()
    bsrc = budget_root / "src"
    bsrc.mkdir()
    (budget_root / "cjpm.toml").write_text(
        "[package]\nname='budget'\nversion='0.1.0'\nsrc-dir='src'\n"
    )
    lines = ["package budget", "public class Layer {"]
    for i in range(20):
        lines.append(f" public func draw(x: Int{i}): Unit {{}}")
    lines.append(" public func trigger(): Unit {")
    for _ in range(10):
        lines.append("  this.draw(1)")
    lines.append(" }")
    lines.append("}")
    lines.append("public func isolated(): Unit {}")
    (bsrc / "main.cj").write_text("\n".join(lines) + "\n")
    bfiles = bsrc
    for i in range(40):
        (bfiles / f"call{i}.cj").write_text(
            "package budget\n"
            f"public func c{i}(layer: Layer): Unit {{ layer.draw(1) }}\n"
        )
    b_expected = 40
    budget_home = work / "budget-home"
    budget_home.mkdir()
    with Mcp(
        binary,
        budget_home,
        {
            "CODELATTICE_CJ_CANDIDATE_SCAN_BUDGET": "100",
            "CODELATTICE_CJ_CANDIDATE_BUDGET_BYTES": "16",
            "CODELATTICE_GRAPH_MAX_VISITED": "1",
        },
    ) as mcp3:
        s3, _, err, _ = mcp3.call(
            "symbol",
            {"root": str(budget_root), "language": lang, "mode": "search", "query": "isolated", "compact": False, "pageSize": 5, "forceSync": True},
        )
        m3 = next(m for m in unwrap(s3).get("matches", []) if m.get("name") == "isolated")
        imp3, _, err3, _ = mcp3.call(
            "change_review",
            {"root": str(budget_root), "language": lang, "mode": "impact", "symbol": m3["id"], "compact": True, "forceSync": True},
        )
        rep3 = imp3["impactReport"]
        gap_kinds = [g.get("kind") for g in rep3.get("gaps", [])]
        result["phases"]["budgets"] = {
            "error": err3,
            "gap_kinds": gap_kinds,
            "coverage_status": rep3["coverageStatus"],
            "review_required": rep3["reviewRequired"],
            "traversal_truncated": imp3.get("traversalTruncated"),
            "risk": imp3.get("risk"),
        }
        assert "candidateIndexIncomplete" in gap_kinds
        assert "traversalTruncated" in gap_kinds
        assert rep3["reviewRequired"] is True
        assert rep3["coverageStatus"] == "partial"

    # ── Phase 5: cancellation + source change during job ──
    cancel_root = work / "cancel"
    cancel_root.mkdir()
    (cancel_root / "src").mkdir()
    (cancel_root / "cjpm.toml").write_text(
        "[package]\nname='cancel'\nversion='0.1.0'\nsrc-dir='src'\n"
    )
    for i in range(300):
        (cancel_root / "src" / f"c{i}.cj").write_text(
            f"package cancel\npublic func f{i}(): Unit {{}}\n"
        )
    cancel_home = work / "cancel-home"
    cancel_home.mkdir()
    with Mcp(
        binary,
        cancel_home,
        {"CODELATTICE_MCP_TEST_JOB_DELAY_MS": "250"},
    ) as mcp4:
        job, _, _, _ = mcp4.call(
            "project",
            {"root": str(cancel_root), "language": lang, "mode": "job", "wait": False, "compact": True},
        )
        job_u = unwrap(job)
        job_id = job_u.get("jobId")
        assert job_id, job_u
        cancelled, _, _, _ = mcp4.call(
            "project",
            {"mode": "job_cancel", "jobId": job_id, "compact": True},
        )
        cancelled_u = unwrap(cancelled)
        status, _, _, _ = mcp4.call(
            "project",
            {"mode": "job_status", "jobId": job_id, "compact": True},
        )
        status_u = unwrap(status)
        # 源文件在分析过程中变化：旧图不得被当作新快照预热。
        job2, _, _, _ = mcp4.call(
            "project",
            {"root": str(cancel_root), "language": lang, "mode": "job", "wait": False, "compact": True},
        )
        job2_u = unwrap(job2)
        job2_id = job2_u.get("jobId")
        # 等待分析开始写入文件事实缓存后再改源，确保变化发生在分析过程中。
        wait_until = time.monotonic() + 30
        while time.monotonic() < wait_until:
            if any((cancel_home / "cache" / "cj-files").glob("*/*.json")):
                break
            time.sleep(0.002)
        victim = cancel_root / "src" / "c0.cj"
        victim.write_text(victim.read_text().replace("f0", "f0Changed"))
        deadline = time.monotonic() + 60
        final = None
        while time.monotonic() < deadline:
            st, _, _, _ = mcp4.call(
                "project",
                {"mode": "job_status", "jobId": job2_id, "compact": True},
            )
            st_u = unwrap(st)
            if st_u.get("status") in ("succeeded", "failed", "cancelled"):
                final = st_u
                break
            time.sleep(0.05)
        summary = (final or {}).get("summary", {})
        result["phases"]["cancel_and_drift"] = {
            "cancel_accepted": bool(cancelled_u.get("cancelled")),
            "cancelled_status": status_u.get("status"),
            "second_job_status": (final or {}).get("status"),
            "facade_cache_ready": summary.get("facadeCacheReady"),
            "facade_warm_error": summary.get("facadeCacheWarmError"),
        }
        assert result["phases"]["cancel_and_drift"]["cancel_accepted"]
        assert status_u.get("status") == "cancelled"
        assert summary.get("facadeCacheReady") is not True or "changed" in str(
            summary.get("facadeCacheWarmError", "")
        )

    result["completed"] = True
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", type=int, default=10000, help="generated Cangjie source files (default 10000)")
    parser.add_argument(
        "--bin",
        default=os.environ.get(
            "CODELATTICE_MCP_BIN", str(REPO_ROOT / "target/debug/codelattice")
        ),
    )
    parser.add_argument("--output", help="write JSON report to this path")
    parser.add_argument("--keep-dir", help="generate under this directory and keep artifacts")
    args = parser.parse_args()
    result = run(args)
    text = json.dumps(result, ensure_ascii=False, indent=2)
    if args.output:
        Path(args.output).write_text(text + "\n")
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
