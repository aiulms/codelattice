"""隔离 stdio 查询回归。可用 --root 与 --query 对只读样本做单次定向回放。"""
import argparse
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import time
from contextlib import contextmanager

helpers = runpy.run_path(str(Path(__file__).with_name("dev-query-processes.py")))
binary = Path(os.environ.get("CODELATTICE_MCP_BIN", helpers["BIN"])).resolve()


@contextmanager
def session(home, cwd, **options):
    env = dict(os.environ, HOME=str(home), CODELATTICE_CACHE_DIR=str(home / "cache"))
    for k in ("MCP_DAILY", "MCP_TOOLSET", "ROOT", "CACHE", "MCP_TEST_JOB_DELAY_MS"):
        env.pop("CODELATTICE_" + k, None)
    env.update(options)
    with subprocess.Popen([binary, "mcp"], cwd=cwd, env=env, text=True, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        metrics = []
        def rpc(method, params):
            start = time.monotonic()
            print(json.dumps(dict(jsonrpc="2.0", method=method, id=1, params=params)), file=proc.stdin, flush=True)
            line = proc.stdout.readline()
            metrics.append((len(line.encode()), round(1000 * (time.monotonic() - start), 1)))
            return json.loads(line)["result"]
        rpc("initialize", dict(protocolVersion="2024-11-05", capabilities={}, clientInfo=dict(name="ai", version="1")))
        print('{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}', file=proc.stdin, flush=True)
        assert len(rpc("tools/list", {})["tools"]) == 6
        def call(**params):
            r = rpc("tools/call", dict(name="codelattice_symbol", arguments=params))
            return json.loads(r["content"][0]["text"])
        yield call, metrics, proc.pid


def test():
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        root = helpers["project"](home, "alpha", 12)
        other = helpers["project"](home, "bravo", 12)
        query = dict(mode="callees", name="entry")
        with session(home, root) as (call, _, _):
            a = call(**query)
            assert a.get("root") == str(root) and a["callees"][0]["name"] == "alpha", str(a)[:240]
            assert call(**query, root=str(other))["callees"][0]["name"] == "bravo"
            assert call(**query)["callees"][0]["name"] == "alpha"
            assert call(**query, root=str(home / "bad"))["error"] == "path_not_found"
            assert "error" in call(**query, root="")
            found = call(mode="search", query="entry")["matches"][0]
            assert found["endLine"] >= found["line"]
            assert call(mode="context", name=found["id"])["symbol"]["id"] == found["id"]
            assert "result" in call(**query, compact=False)
        for cwd in (home, root / "src"):
            with session(home, cwd) as (call, _, _):
                assert call(**query)["error"] == "missing_parameter"
        (root / "Cargo.toml").write_text('[package]\nname="ambiguous"\n')
        with session(home, root) as (call, _, _):
            assert call(**query)["error"] == "missing_parameter"
        rust = home / "rust"
        (rust / "src").mkdir(parents=True)
        (rust / "src/lib.rs").write_text("pub fn entry() {}")
        manifest = rust / "Cargo.toml"
        manifest.write_text("[package]\nname=broken")
        with session(home, rust) as (call, _, _):
            assert call(mode="search", query="entry").get("error") == "missing_parameter"
            manifest.write_text('[package]\nname="demo"\nversion="0.1.0"\n')
            assert call(mode="search", query="entry")["root"] == str(rust)
        for n in (11, 12):
            large = helpers["project"](home, f"trial{n}", 18)
            for i in range(6, n):
                (large / f"src/m{i}.cj").write_text(f"package demo\nfunc more{i}(): Unit {{}}\n")
            with session(home, large, CODELATTICE_MCP_TEST_JOB_DELAY_MS="250") as (call, metrics, _):
                if n == 11:
                    assert call(**query)["callees"][0]["name"] == large.name
                else:
                    a = call(**query, waitMs=0)
                    assert a["status"] == "analyzing" and metrics[-1][0] < 1500
                    assert call(mode="job_status", jobId=a["jobId"])["status"] in ("queued", "running")
                    assert metrics[-1][0] < 1200
                    assert call(**a["resume"])["callees"][0]["name"] == large.name
                    assert call(mode="job_detail", jobId=a["jobId"])["status"] == "succeeded"
                    assert call(mode="job_status", jobId=a["jobId"])["summary"]["facadeCacheReady"]
                    assert metrics[-1][0] < 1200
                    path = large / "src/f0.cj"
                    path.write_text(path.read_text().replace(large.name, "updated"))
                    assert call(**a["resume"])["callees"][0]["name"] == "updated"
    print("root, context, wait, resume, edit OK")


def source_test():
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        root = helpers["project"](home, "alpha", 12)
        native = root / "native"
        native.mkdir()
        (native / "entry.inc").write_text("int verifyOne(int x) {\n" + " x += 1;\n" * 94 +
                                           " if (!x) return -7;\n return releaseNext(x);\n}\n")
        (native / "host.m").write_text("- (void)sendItem:(id)x {\n if (active) return;\n verifyOne(1);\n}\n")
        (native / "other.inc").write_text("- (void)sendItem:(id)x {\n if (empty) return;\n retryPath();\n}\n")
        (native / "noise.c").write_text('/* verifyOne(2) */ int verifyOneExtra() { puts("verifyOne(9)"); }')
        (root / "src/bridge.cj").write_text("package demo\nforeign { func verifyOne(x: Int32): Int32 }\n")
        (native / "guard.c").write_text("int dispatch(int x) {\n if (x &&\n verifyOne(x)) { return x; }\n return 0;\n}")
        (home / "outside.c").write_text("void verifyOne() {}")
        (native / "link.c").symlink_to(home / "outside.c")
        with session(home, root) as (call, metrics, _):
            a = call(mode="source", query="verifyOne")
            assert a.get("basis") == "lexical_only", str(a)[:200]
            assert {row["file"] for row in a["sites"]} == {"native/entry.inc", "native/host.m", "src/bridge.cj", "native/guard.c"}
            assert next(row for row in a["sites"] if row["file"].endswith("guard.c"))["kind"] == "mention"
            r = next(row for row in a["sites"] if row["file"].endswith("entry.inc"))
            assert "return -7" in str(r) and "releaseNext" in str(r) and r["omitted"]
            assert metrics[-1][0] < 6500
            page = call(mode="source", query="verifyOne", file=r["file"], line=48)
            assert 48 in [n for n, _ in page["sites"][0]["lines"]]
            assert not page["sites"][0]["omitted"]
            rows = call(mode="source", query="sendItem")["sites"]
            assert len(rows) == 2 and any("retryPath" in str(r) for r in rows)
            assert not call(mode="source", query="verif")["sites"]
            assert call(mode="source", query="verifyOne", file="../outside.c").get("error")
            (native / "entry.inc").write_text("int verifyOne(int x) { return 4; }")
            assert "releaseNext" not in str(call(mode="source", query="verifyOne"))
            result = call(mode="context", name="entry")
            assert "alpha()" in str(result["source"]) and result["callees"][0]["name"] == "alpha"
    print("late guards, native alternatives, non-code, path and edits OK")


def isolation():
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        roots = [helpers["project"](home, tag, 30) for tag in ("first", "second")]
        for root in roots:
            for n in range(6, 12):
                (root / f"src/z{n}.cj").write_text(f"package demo\nfunc z{n}(): Unit {{}}\n")
        with session(home, roots[0], CODELATTICE_MCP_TEST_JOB_DELAY_MS="350") as (left, _, _), \
                session(home, roots[1], CODELATTICE_MCP_TEST_JOB_DELAY_MS="350") as (right, _, _):
            args = dict(mode="callees", name="entry", waitMs=0)
            a, b = left(**args), right(**args)
            assert a["resume"]["root"] != b["resume"]["root"]
            assert left(mode="job_cancel", jobId=a["jobId"])["cancelled"]
            assert right(**b["resume"])["callees"][0]["name"] == "second"
            assert left(mode="job_status", jobId=a["jobId"])["status"] == "cancelled"
            # 续查参数固定原根，换进程也不能取当前 cwd 的同名入口。
            assert right(**a["resume"])["callees"][0]["name"] == "first"
            assert right(mode="callees", name="entry")["callees"][0]["name"] == "second"
    print("independent stdio, cancel, cross-session resume OK")


def snippet_test():
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        root = helpers["project"](home, "alpha", 12)
        path = root / "src/classes.cj"
        path.write_text("""package demo
public class Tray {
 public func acceptRow(x: Int64): Int64 {
  // func acceptRow and acceptRowLater
  if (x < 0) { return -5 }
  return keepValue(x)
 }
 public func acceptRowLater(): Unit {}
}
public class Grid {
 public func acceptRow(x: Int64): Int64 { return x + 42 }
}
""")
        (root / "src/other.cj").write_text("package demo\npublic func keepValue(x: Int64): Int64 { return x }\n")
        for i in range(6, 10):
            (root / f"src/z{i}.cj").write_text(f"package demo\nfunc z{i}(): Unit {{}}\n")
        with session(home, root, CODELATTICE_MCP_TEST_JOB_DELAY_MS="1450") as (call, metrics, _):
            params = dict(mode="context", name="Tray.acceptRow", includeSnippet=True)
            first = call(**params)
            assert first["status"] == "analyzing" and metrics[-1][0] < 1200
            resume = first["resume"]
            assert all(resume[k] == v for k, v in params.items()) and resume["root"] == str(root)
            actual = call(**resume)
            assert "return -5" in str(actual["source"]) and "42" not in str(actual["source"]["lines"])
            reverse = call(mode="context", name="keepValue")
            assert reverse["callers"][0]["source"]["file"] == "src/classes.cj"
            assert "return -5" in str(reverse["callers"][0]["source"])
            assert call(**dict(params, includeSnippet=False)).get("source") is None
            exact = actual["symbol"]["id"]
            assert call(mode="context", name=exact)["source"]["range"] == [3, 7]
            choices = call(mode="context", name="acceptRow")
            assert not choices.get("symbol")
            grid = next(c for c in choices["candidates"] if c["name"] == "Grid.acceptRow")
            assert "42" in str(call(**grid["select"])["source"]["lines"])
            assert "精确 ID" not in call(mode="search", query="zzz_no_match")["next"]
            assert "精确 ID" not in call(mode="context", name="zzz_no_match")["next"]
            assert "result" in call(**params, compact=False)
            path.write_text(path.read_text().replace("func acceptRow(x", "func acceptRows(x"))
            assert not call(mode="context", name=exact).get("source")
    print("method, overload, includeSnippet, stale ID OK")


def groups_test():
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        root = helpers["project"](home, "alpha", 12)
        for i, ext in enumerate(("m", "inc")):
            branches = [
                " if (phase == 8 &&\n     invalidTransaction)\n     return -37;\n",
                " if (phase == 3 &&\n     ready &&\n     validCount) {\n     return grantNext();\n }\n"]
            if i:
                branches.reverse()
            text = f"int admit{i}(int phase) {{\n" + " int local = phase;\n" * 7
            text += " if (!phase) return 0;\n" * 20
            text += (" x++;\n" * (10+i)).join(branches) + " x++;\n" * 42 + " return done();\n}\n"
            (root / f"check{i}.{ext}").write_text(text)
        with session(home, root) as (call, metrics, _):
            for i in range(2):
                r = call(mode="source", query=f"admit{i}")
                assert metrics[-1][0] < 6800
                row = r["sites"][0]
                text = str(row["lines"])
                assert all(s in text for s in ("phase == 8", "invalidTransaction", "return -37",
                                               "phase == 3", "validCount", "return grantNext"))
                args = row["read"]
                assert args["line"] in [n for n, _ in call(**args)["sites"][0]["lines"]]
            assert call(mode="source", file="../bad.m", line=3).get("error")
    print("grouped branches in both orders and direct follow-up OK")


def replay(root, query, sources):
    # 不落盘任何片段。统计完整 JSON-RPC 响应行，包括换行。
    with tempfile.TemporaryDirectory() as tmp, session(Path(tmp), root) as (call, metrics, pid):
        print("tools/list", metrics[1])
        if sources:
            for term in sources:
                r = call(mode="source", query=term)
                print("source", metrics[-1], r.get("basis"), r.get("matchedLines"),
                      len(r.get("sites", [])), r.get("truncated"))
            print("MiB", helpers["sample"](pid))
            return
        args = dict(mode="search", query=query, language="cangjie")
        start = time.monotonic()
        a = call(**args)
        if a.get("error") == "missing_parameter":
            args["root"] = str(root)
            a = call(**args)
        for _ in range(60):
            if a.get("status") not in ("running", "queued", "analyzing"):
                break
            if "resume" in a:
                a = call(**a["resume"])
            else:
                time.sleep(1)
                a = call(mode="job_status", jobId=a["jobId"])
                if a.get("status") == "succeeded":
                    a = call(**args)
            if time.monotonic() - start > 120:
                break
        data = a.get("result", a)
        assert "matches" in data, a.get("status", a.get("error"))
        print("calls/bytes/ms/matches", len(metrics)-2, sum(n for n, _ in metrics[2:]),
              round(1000*(time.monotonic()-start)), len(data["matches"]))
        print("MiB", helpers["sample"](pid))
        call(**args)
        for mode in ("context", "callers"):
            call(mode=mode, language="cangjie", root=str(root), name=query)
        print("warm search/context/callers", metrics[-3:])


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path)
    parser.add_argument("--query")
    parser.add_argument("--source", action="append")
    params = parser.parse_args()
    if params.root and (params.query or params.source):
        replay(params.root.resolve(), params.query, params.source)
    elif params.root or params.query or params.source:
        parser.error("--root requires --query or --source")
    else:
        test()
        source_test()
        isolation()
        snippet_test()
        groups_test()
