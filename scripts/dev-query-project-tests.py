"""移动调用点、缓存预热和 CJPM 声明范围。只改临时 fixture。"""
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess as sp
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
FIX = ROOT / "fixtures/cangjie"
BIN = ROOT / "target/dev-queries/codelattice"
CMD = [sys.executable, ROOT / "scripts/dev-query.py"]
harness = runpy.run_path(str(ROOT / "scripts/codelattice-mcp-memory-smoke.py"))
ONE = "public func pick(x: Int64): Int64 { return x }"
TWO = "public func pick(x: Int64, y: Int64): Int64 { return y }"
CALL = "public func startCall(): Int64 { return pick(1) }"


def cli(*args):
    return json.loads(sp.check_output([*CMD, *args], text=True, stderr=sp.PIPE, timeout=100))


class Project(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.root = shutil.copytree(FIX / "platform-save", self.home / "project")
        self.src = self.root / "src"
        self.main = self.src / "main.cj"
        self.other = self.src / "worker.cj"
        self.args = dict(language="cangjie", root=str(self.root))
        self.env = dict(os.environ, HOME=str(self.home), CODELATTICE_CACHE_DIR=str(self.home / "cache"))
        self.env.pop("CODELATTICE_CACHE", None)

    def pair(self, a, b):
        self.main.write_text("package sample\n" + a + "\n")
        self.other.write_text("package sample\n" + b + "\n")

    def test_move(self):
        for index, (a, b) in enumerate([(TWO+"\n"+CALL, ONE), (TWO, CALL+"\n"+ONE),
                                         (CALL+"\n"+ONE, TWO), (ONE, TWO+"\n"+CALL),
                                         (TWO+"\n"+ONE+"\n"+CALL, "")]):
            with self.subTest(index=index):
                self.pair(a, b)
                result = cli("ask", "startCall", self.root)
                self.assertEqual([x["signature"] for x in result["callees"]], ["(x: Int64): Int64"])
                target = result["callees"][0]["id"]
                graph = json.loads(sp.check_output([BIN, "analyze", "--root", self.root, "--language", "cangjie"],
                                                   env=self.env, stderr=sp.PIPE))["graph"]
                self.assertEqual([e["targetId"] for e in graph["edges"] if e["kind"] == "calls"], [target])
                self.assertEqual(cli("ask", "startCall", self.root, "--chains")["callChains"][0]["ids"][-1], target)
                self.assertEqual(cli("ask", target, self.root)["fanIn"], 1)
        self.pair(TWO+"\n"+CALL, ONE)
        with harness["session"](BIN, self.home) as (call, _, _):
            harness["job"](call, self.args)
            self.assertTrue(call("symbol", mode="call_chains", name="startCall", **self.args)
                            ["callChains"][0]["ids"][-1].endswith("#1"))
        with harness["session"](BIN, self.home) as (call, _, _):
            result = call("calls_from", symbol="startCall", **self.args)
            self.assertEqual(result["cacheLayer"], "persistent")
            self.assertTrue(result["edges"][0]["target"].endswith("#1"))

    def test_uncertain(self):
        for decl in [ONE.replace("Int64", "Int32"), '@When[os == "Linux"]\n'+ONE,
                     "public func pick(x: Int64, y!: Int64 = 2): Int64 { return x }"]:
            for swap in (False, True):
                with self.subTest(decl=decl, swap=swap):
                    self.pair(ONE + ("" if swap else "\n"+CALL), decl + ("\n"+CALL if swap else ""))
                    result = cli("ask", "startCall", self.root)
                    self.assertFalse(result["callees"])
                    self.assertEqual(result["risk"], "UNKNOWN")
                    self.assertEqual(result["coverage"]["sites"][0]["candidateCount"], 2)
                    self.assertFalse(cli("ask", "startCall", self.root, "--chains")["callChains"])
        self.pair("public func pick(x!: Int64 = 1): Int64 { return x }\n"+CALL.replace("pick(1)", "pick(x: 1)"), "")
        named = cli("ask", "startCall", self.root)
        self.assertFalse(named["callees"])
        self.assertEqual(named["coverage"]["sites"][0]["candidateCount"], 1)
        self.pair(TWO+"\n"+CALL, ONE.replace("public", "private"))
        self.assertFalse(cli("ask", "startCall", self.root)["callees"])

    def generate(self, count):
        self.main.write_text("package sample\nfunc rootEntry(): Unit { doWork() }\n"
                             "func doWork(): Unit { doLeaf() }\nfunc doLeaf(): Unit {}\n")
        for i in range(1, count):
            (self.src / f"extra{i}.cj").write_text(f"package sample\nfunc f{i}(): Unit {{}}\n")

    def test_threshold(self):
        self.generate(500)
        with harness["session"](BIN, self.home) as (call, _, _):
            result = call("symbol", mode="call_chains", name="rootEntry", **self.args)
            self.assertEqual(result["callChains"][0]["depth"], 2)

    def test_large(self):
        self.generate(502)
        def chain(call, name="rootEntry", **kwargs):
            return call("symbol", mode="call_chains", name=name, **self.args, **kwargs)
        with harness["session"](BIN, self.home) as (call, _, _):
            start = time.monotonic()
            self.assertEqual(chain(call)["missingEvidence"][0]["kind"], "large_project_deferred")
            cold = time.monotonic()
            job = harness["job"](call, self.args)
            self.assertEqual(call("project", mode="job_status", jobId=job)["status"], "succeeded")
            before = call("cache_status")["memory"]
            warm = time.monotonic()
            for _ in range(2):
                result = chain(call, "sym:src/main.cj:Function:rootEntry#0")
                self.assertEqual([c["chain"] for c in result["callChains"]], [["rootEntry", "doWork", "doLeaf"]])
                self.assertEqual(result["cacheLayer"], "memory")
                self.assertEqual(result["freshness"], "fresh_snapshot")
            end = time.monotonic()
            stats = call("cache_status")["memory"]
            self.assertEqual(stats["totalHits"] - before["totalHits"], 2)
            print(f"502 files: cold {(cold-start)*1000:.0f} ms, job {(warm-cold)*1000:.0f} ms, "
                  f"warm mean {(end-warm)*500:.0f} ms, {stats['entryCount']} cached, {stats['totalMisses']} misses")
            self.assertFalse(chain(call, sourceBoundaryExcludedPrefixes=["src"])["callChains"])
            time.sleep(.05)
            self.main.write_text(self.main.read_text().replace("doLeaf", "newLeaf"))
            self.assertEqual(chain(call)["missingEvidence"][0]["kind"], "large_project_deferred")
            self.assertEqual(call("cache_status")["memory"]["totalMisses"], before["totalMisses"])
            harness["job"](call, self.args)
            self.assertEqual(chain(call)["callChains"][0]["chain"][-1], "newLeaf")
        with harness["session"](BIN, self.home) as (call, _, _):
            self.assertEqual(chain(call)["callChains"][0]["chain"][-1], "newLeaf")
            stats = call("cache_status")["memory"]
            self.assertEqual((stats["persistentHits"], stats["totalMisses"]), (1, 0))
        time.sleep(.05)
        self.main.write_text(self.main.read_text().replace("newLeaf", "otherLeaf"))
        with harness["session"](BIN, self.home) as (call, _, _):
            self.assertEqual(chain(call)["missingEvidence"][0]["kind"], "large_project_deferred")
            self.assertEqual(call("cache_status")["memory"]["totalMisses"], 0)

    def test_command(self):
        self.generate(501)
        self.assertEqual(cli("ask", "rootEntry", self.root, "--chains")["callChains"][0]["depth"], 2)

    def test_members(self):
        app = shutil.copytree(ROOT / "fixtures/dev-queries/packages", self.home / "modules")
        with (app / "cjpm.toml").open("a") as out:
            out.write('\nbuild-members = ["alpha"]\n')
        base = self.home / "members-base"
        extra = app / "alpha/src/second.cj"
        extra.write_text("package alpha\nfunc extra(): Unit {}\n")
        s = cli("snapshot", app, base, "--scope", "cjpm")
        self.assertEqual(s["sourceDirs"], ["alpha/src"])
        self.assertIn("beta/src/main.cj", s["excluded"])
        extra.unlink()
        r = sp.run([*CMD, "snapshot", app, self.home / "missing", "--scope", "cjpm", "--base", base],
                   capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("second.cj", r.stderr)

    def test_scope(self):
        root = shutil.copytree(FIX / "editor-analysis-regression", self.home / "editor")
        (root / "example.py").write_text("pass")
        (root / "native.c").write_text("void f() {}")
        base, side = self.home / "base", self.home / "delta"
        def reject(*args):
            r = sp.run([*CMD, "snapshot", root, side, *args], capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)
            self.assertFalse(side.exists())
            self.assertNotIn("Traceback", r.stderr)
        reject()
        result = cli("snapshot", root, base, "--scope", "cjpm")
        self.assertIn("native.c", result["excluded"])
        self.assertIn("example.py", result["excluded"])
        self.assertTrue(any(p.startswith("syntax/") for p in result["excluded"]))
        (root / "native.c").unlink()
        cli("snapshot", root, side, "--scope", "cjpm", "--base", base)
        report = cli("compare", base, side)
        self.assertFalse(report["left"]["publicChanges"])
        self.assertEqual(report["scope"], "cjpm")
        side.unlink()
        shutil.rmtree(root / "syntax")
        (root / "example.py").unlink()
        reject("--base", base)
        (root / "src/bad.cj").write_text("func broken(")
        reject("--scope", "cjpm", "--base", base)
        (root / "src/bad.cj").unlink()
        (root / "src").rename(root / "different")
        reject("--scope", "cjpm")
        manifest = root / "cjpm.toml"
        manifest.write_text(manifest.read_text().replace('"src"', '"different"'))
        reject("--scope", "cjpm", "--base", base)



class Imports(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.root = shutil.copytree(ROOT / "fixtures/dev-queries/baseline", self.home / "reader")
        self.editor = self.root / "src/editor/text.cj"
        self.window = self.root / "src/ui/window.cj"
        self.original = self.editor.read_text()
        self.zero = "public func size(): Int32 { return 1 }"
        self.one = "public func size(x: Int32): Int32 { return x }"
        self.args = dict(language="cangjie", root=str(self.root))

    def change(self, *defs):
        self.editor.write_text(self.original.replace(self.zero, "\n".join(defs)))

    def test_overload(self):
        base = self.home / "base"
        cli("snapshot", self.root, base)
        for index, decls in enumerate([(self.one, self.zero), (self.zero, self.one)]):
            delta = self.home / f"delta{index}"
            self.change(*decls)
            for name in ["draw", "persist"]:
                hit = cli("ask", name, self.root)["callees"]
                self.assertEqual([x["signature"] for x in hit], ["(): Int32"])
                self.assertEqual(hit[0]["confidence"], 0.85)
                target = hit[0]["id"]
                self.assertTrue(any(target in c["ids"] for c in cli("ask", name, self.root, "--chains")["callChains"]))
            self.assertEqual(cli("ask", target, self.root)["fanIn"], 2)
            cli("snapshot", self.root, delta, "--base", base)
            diff = cli("compare", base, delta)["left"]
            for key in ["calls", "direct", "cycles"]:
                self.assertEqual(diff[key], {"added": [], "removed": []})
            self.assertFalse(diff["missingBindings"])
            self.assertEqual(len(diff["publicChanges"]), 1)
            self.assertIsNone(next(iter(diff["publicChanges"].values()))[0])

    def test_cache(self):
        self.change(self.zero, self.one)
        for layer in ["memory", "persistent"]:
            with harness["session"](BIN, self.home) as (call, _, _):
                if layer == "memory":
                    harness["job"](call, self.args)
                result = call("calls_from", symbol="draw", **self.args)
                self.assertEqual(result["cacheLayer"], layer)
                self.assertEqual([e["target"] for e in result["edges"]], ["sym:src/editor/text.cj:Function:size#0"])
                self.assertTrue(call("symbol", mode="call_chains", name=result["edges"][0]["target"],
                                     **self.args)["callChains"])

    def test_unknown_imports(self):
        linux = '@When[os == "Linux"]\n' + self.zero
        for defs, count in [([self.one], 0), ([linux], 1), ([linux, linux.replace("Linux","Windows")], 2)]:
            with self.subTest(count=count):
                self.change(*defs)
                for name in ["draw", "persist"]:
                    answer = cli("ask", name, self.root)
                    self.assertFalse(answer["callees"])
                    site, = answer["coverage"]["sites"]
                    self.assertEqual(site["candidateCount"], count)
                    self.assertEqual(site["line"], 8 if name == "draw" else 4)
                    self.assertTrue(cli("ask", name, self.root, "--chains")["missingEvidence"])
                    for card in site["candidates"]:
                        self.assertIn("@When", str(card["condition"]))
                        reverse = cli("ask", card["id"], self.root)
                        self.assertEqual(reverse["fanIn"], 0)
                        self.assertEqual(len(reverse["coverage"]["possibleCallerIds"]), 2)

    def test_import_forms(self):
        self.change(self.one, self.zero)
        for clause, name, confidence in [("editor.text.size", "size", .85),
                                         ("editor.text.{size as readSize}", "readSize", .85),
                                         ("editor.text.size as readSize", "readSize", .85),
                                         ("editor.size as readSize", "readSize", .85),
                                         ("editor.*", "size", .70)]:
            with self.subTest(clause=clause):
                self.window.write_text(f"package ui\nimport {clause}\npublic func draw(): Int32 {{ return {name}() }}\n")
                self.assertEqual([(x["name"], x["confidence"]) for x in cli("ask", "draw", self.root)["callees"]],
                                 [("size", confidence)])

    def test_conflict_and_shadow(self):
        for clause in ["editor.*", "editor.text.{size}", "editor.text.{size as localSize}"]:
            name = "localSize" if " as " in clause else "size"
            self.window.write_text(f"package ui\nimport {clause}\npublic func draw(): Int32 {{ return {name}() }}\n"
                                   f"public func {name}(): Int32 {{ return 9 }}\n")
            self.change(self.zero)
            answer = cli("ask", "draw", self.root)
            self.assertFalse(answer["callees"])
            self.assertEqual(answer["coverage"]["sites"][0]["candidateCount"], 2)
            self.change(self.one)
            self.assertEqual(cli("ask", "draw", self.root)["callees"][0]["package"], "ui")
        self.change(self.zero)
        self.window.write_text("package ui\nimport editor.text.{size}\n"
                               "public func draw(size: () -> Int32): Int32 { return size() }\n")
        answer = cli("ask", "draw", self.root)
        self.assertFalse(answer["callees"])
        self.assertEqual(answer["coverage"]["sites"][0]["reason"], "local_binding_unknown")

    def test_split_and_visibility(self):
        self.window.write_text("package ui\nimport editor.size\npublic func draw(): Int32 { return size() }\n")
        self.change(self.one)
        extra = self.editor.with_name("other.cj")
        for decl, count in [(self.zero, 1), (self.zero.replace("public", "private"), 0),
                            ("public func size(x!: Int32 = 1): Int32 { return x }", 0)]:
            extra.write_text("package editor\n" + decl + "\n")
            result = cli("ask", "draw", self.root)
            self.assertEqual(len(result["callees"]), count)
            if count:
                self.assertEqual(result["callees"][0]["file"], "src/editor/other.cj")
            else:
                self.assertEqual(result["coverage"]["status"], "unresolved")

    def test_missing_across_layers(self):
        base = self.home / "base"
        cli("snapshot", self.root, base)
        for idx, defs in enumerate([[self.one], ['@When[os == "Linux"]\n' + self.zero]]):
            self.change(*defs)
            delta = self.home / f"delta{idx}"
            cli("snapshot", self.root, delta, "--base", base)
            self.assertEqual(cli("compare", base, delta)["left"]["missingBindings"],
                             {"storage::persist": 1, "ui::draw": 1})
            for layer in ["memory", "persistent"]:
                with harness["session"](BIN, self.home) as (call, _, _):
                    if layer == "memory":
                        harness["job"](call, self.args)
                    result = call("calls_from", symbol="draw", **self.args)
                    self.assertEqual(result["cacheLayer"], layer)
                    self.assertFalse(result["edges"])
                    chains = call("symbol", mode="call_chains", name="draw", **self.args)
                    self.assertTrue(chains["missingEvidence"])
                    answer = call("symbol", mode="callees", name="draw", **self.args)
                    self.assertEqual(answer["coverage"]["sites"][0]["candidateCount"], idx)

    def test_local_imports(self):
        self.window.with_name("other.cj").write_text("package ui\npublic func splitWorker(): Int32 { return 2 }\n")
        for clause in ["editor.*", "editor as e", "std.collection.ArrayList", "std.collection.*"]:
            with self.subTest(clause=clause):
                self.window.write_text(f"package ui\nimport {clause}\npublic func localWorker(): Int32 {{ return 1 }}\n"
                                       "public func runEditor(): Int32 { return localWorker() + splitWorker() }\n")
                answer = cli("ask", "runEditor", self.root)
                if clause == "std.collection.*":
                    self.assertFalse(answer["callees"])
                    self.assertEqual(len(answer["coverage"]["sites"]), 2)
                    for site in answer["coverage"]["sites"]:
                        self.assertIn(clause, site["uncertainImports"])
                        self.assertEqual(site["candidateCount"], 1)
                else:
                    self.assertEqual({c["name"] for c in answer["callees"]}, {"localWorker", "splitWorker"})


if __name__ == "__main__":
    os.environ["CODELATTICE_MCP_DAILY"] = "1"
    unittest.main()
