"""从仓库 fixture 复制到临时目录，验证声明、缓存、跨语言和工作区持续可查。"""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/dev-queries/codelattice"
CMD = [sys.executable, str(ROOT / "scripts/dev-query.py")]


def cli(*args):
    return json.loads(sp.check_output([*CMD, *args], text=True))


def edit(path, before, after):
    source = path.read_text()
    assert before in source
    path.write_text(source.replace(before, after, 1))


def mcp(home, fixture):
    def start():
        return sp.Popen([BIN, "mcp"], stdin=sp.PIPE, stdout=sp.PIPE, text=True,
                    stderr=sp.DEVNULL, env=dict(os.environ, HOME=str(home),
                    CODELATTICE_MCP_DAILY="1", CODELATTICE_MCP_TOOLSET="ai",
                    CODELATTICE_CACHE_DIR=str(home / "cache")))

    proc = start()

    def call(name, mode, tool="symbol", root=fixture, **kwargs):
        args = dict(mode=mode, root=str(root), language="cangjie", **kwargs)
        if name:
            args["symbol"] = name
        params = dict(name="codelattice_" + tool, arguments=args)
        print(json.dumps(dict(jsonrpc="2.0", id=1, method="tools/call", params=params)),
              file=proc.stdin, flush=True)
        result = json.loads(proc.stdout.readline())["result"]
        body = json.loads(result["content"][0]["text"])
        assert not result.get("isError"), str(body)[:300]
        return body

    try:
        assert call(None, "job", "project", wait=True)["status"] == "succeeded"
        saves = call("saveFile", "callees")["candidates"]
        assert len(saves) == len({s["id"] for s in saves}) == 2
        for candidate in saves:
            result = call(candidate["id"], "callees")
            platform = "Linux" if "Linux" in candidate["condition"] else "Windows"
            assert [item["name"] for item in result["callees"]] == ["save" + platform]
            assert result["risk"] == "UNKNOWN" and not result["callers"]
        assert len(call("runSave", "callees")["coverage"]["sites"][0]["candidates"]) == 2
        full = call("saveFile", "impact", "change_review", compact=False)
        assert full["summary"]["riskLevel"] == full["result"]["risk"].lower() == "unknown"
        raw = call("saveFile", "callees", compact=False)["result"]
        assert not raw["edges"] and len(raw["sourceCandidates"]) == 2
        tiny = ROOT / "fixtures/cangjie/editor-analysis-regression"
        assert call("target", "callees", root=tiny)["coverage"]["status"] == "no_direct_calls"
        method = call("methodOnly", "callees", root=tiny)
        site = method["coverage"]["sites"][0]
        assert not method["callees"] and method["risk"] == "UNKNOWN"
        assert site["line"] == 12 and site["reason"] == "receiver_unknown"
        assert site["candidates"][0]["name"] == "Value.method"
        proc.stdin.close()
        assert proc.wait(timeout=10) == 0
        proc = start()
        assert len(call("runSave", "callees")["coverage"]["sites"][0]["candidates"]) == 2
        proc.stdin.close()
        assert proc.wait(timeout=10) == 0
        time.sleep(.05)
        edit(fixture / "src/main.cj", '"Windows"', '"Solaris"')
        proc = start()
        assert any("Solaris" in row["condition"] for row in call("saveFile", "callees")["candidates"])
        assert call("FileWriter", "callers", root=home / "cj")["symbol"]["declaredBases"] == ["Writer"]
        assert call("Writer.flush", "callees", root=home / "cj")["symbol"]["declarationOnly"]
        packages = home / "packages"
        shared = call("shared", "callers", root=packages)
        choices = shared["ambiguity"]["candidates"]
        assert {item["project"]["relativePath"] for item in choices} == {"alpha", "beta"}
        for item in choices:
            member = item["project"]["relativePath"]
            actual = call(item["evidence"][0]["symbolId"], "callers", root=packages / member)["callers"]
            assert [c["package"] for c in actual] == [member]
        for old, new in [("Solaris", "Darwin"), ("Darwin", "FreeBSD")]:
            time.sleep(.05)
            edit(fixture / "src/main.cj", '"' + old + '"', '"' + new + '"')
            if new == "FreeBSD":
                assert call(None, "job", "project", wait=True)["status"] == "succeeded"
            assert any(new in row["condition"] for row in call("saveFile", "callees")["candidates"])
        writer = call("Writer", "callers", root=home / "cj")
        assert [item["name"] for item in writer["coverage"]["declaredBaseCandidates"]] == ["FileWriter"]
        search = call(None, "search", query="saveFile")
        assert {item["line"] for item in search["matches"]} == {6, 8}
        assert not call("sym:src/main.cj:Function:saveFile#0@L6", "callees").get("symbol")
        assert search["staticOnly"] and search["analysisStatus"] == "complete"
    finally:
        proc.stdin.close()
        assert proc.wait(timeout=10) == 0


def bindings(home):
    path = home / "bindings.json"
    for name in ("measure", "activeTab", "layout", "cursor", "tabCount"):
        result = cli("abi", name, path)
        assert result["status"] == "static_binding" and result["runtimeVerified"] is False, result
        if name == "measure":
            assert result["callers"][0]["line"] == 9
            assert result["callerIds"][0].endswith("width#0")
            assert [f["line"] for f in result["native"]] == [2, 2]
    cj = home / "cj/src/main.cj"
    code = home / "native/display.c"
    for name, file, before, after in [
        ("activeTab", cj, "@C", "// @C"),
        ("layout", home / "native/bridge.cpp", 'extern "C"', ""),
        ("tabCount", home / "native/reader.ets", "libreader.so", "unrelated.so"),
    ]:
        saved = file.read_bytes()
        edit(file, before, after)
        assert cli("abi", name, path)["status"] == "unknown"
        file.write_bytes(saved)
    cases = [(path, '"measure"', '"different"'),
             (cj, "foreign {", "class Unrelated {"),
             (code, "int32_t measure", "int64_t measure"),
             (code, "int32_t measure", "int32_t measure(int32_t x) { return x; }\nint32_t measure"),
             (code, "int32_t measure(int32_t value) { return value + 1; }",
              'char *note = "int32_t measure(int32_t value)";')]
    for file, before, after in cases:
        saved = file.read_bytes()
        edit(file, before, after)
        assert cli("abi", "measure", path)["status"] == "unknown"
        file.write_bytes(saved)


def branches(home):
    base = home / "base.json"
    src = home / "baseline"
    cli("snapshot", src, base)
    base.chmod(0o444)
    digest = hashlib.sha256(base.read_bytes()).hexdigest()
    left, right, split = [shutil.copytree(src, home / side) for side in ("left", "right", "split")]
    edit(left / "src/editor/text.cj", "size(): Int32", "size(): Int64")
    edit(left / "src/editor/text.cj", "length(): Int32", "length(): Int64")
    edit(right / "src/ui/window.cj", "return size()", "return size() + 1")
    edit(right / "src/ui/window.cj", "saveFile(): Int32", "saveFile(): Int64")
    (split / "src/metrics").mkdir()
    (split / "src/metrics/base.cj").write_text("package metrics\npublic func size(): Int32 { return 1 }\n")
    edit(split / "src/editor/text.cj", "public func size(): Int32 { return 1 }\n", "")
    edit(split / "src/storage/files.cj", "editor.text", "metrics.base")
    edit(split / "src/ui/window.cj", "editor.text.{save, size}", "editor.text.{save}\nimport metrics.base.{size}")

    def snapshot(root):
        delta = root.with_suffix(".json")
        cli("snapshot", root, delta, "--base", base)
        return delta

    with ThreadPoolExecutor(2) as pool:
        a, b = pool.map(snapshot, (left, right))
    result = cli("compare", base, a, b)
    assert result["possibleConflicts"][0]["api"] == "editor::size", result
    assert "editor::Document.length" in result["left"]["publicChanges"]
    assert "Windows" in result["right"]["platforms"][0]["unchanged"][0]
    assert result["right"]["suggestedTests"][0]["test"] == "ui::testDraw"
    delta = snapshot(split)
    review = cli("compare", base, delta)["left"]
    assert ["editor", "storage"] in review["cycles"]["removed"], review
    assert ["storage", "metrics"] in review["direct"]["added"]
    assert ["editor", "metrics"] in review["indirect"]["added"]
    assert hashlib.sha256(base.read_bytes()).hexdigest() == digest
    assert cli("compare", base, a)["left"] == result["left"]
    right_bytes = b.stat().st_size
    bad = json.loads(b.read_bytes())
    bad["base"] = "wrong"
    b.write_text(json.dumps(bad))
    assert sp.run([*CMD, "compare", base, b], capture_output=True).returncode != 0
    print(json.dumps(dict(baseBytes=base.stat().st_size, leftBytes=a.stat().st_size,
                          rightBytes=right_bytes, split=review,
                          conflicts=result["possibleConflicts"], platforms=result["right"]["platforms"])))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        home = shutil.copytree(ROOT / "fixtures/dev-queries", Path(work) / "fixture")
        os.environ.pop("CODELATTICE_CACHE", None)
        fixture = shutil.copytree(ROOT / "fixtures/cangjie/platform-save", home / "platform")
        mcp(home, fixture)
        print("MCP OK", flush=True)
        bindings(home)
        print("ABI OK", flush=True)
        branches(home)
        print("workspace OK")
