"""第二轮工程规模和证据边界回归。仅在临时副本写入。"""
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/dev-queries/codelattice"
CMD = [sys.executable, ROOT / "scripts/dev-query.py"]
FIX = ROOT / "fixtures"


def command(*args):
    return json.loads(sp.check_output([*CMD, *args], text=True, stderr=sp.PIPE))


class Trial(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.root = shutil.copytree(FIX / "cangjie/platform-save", self.home / "app")
        self.file = self.root / "src/main.cj"
        self.env = dict(os.environ, HOME=tmp.name, CODELATTICE_CACHE_DIR=tmp.name + "/cache")
        self.env.pop("CODELATTICE_CACHE", None)

    def snap(self, name, base=None, root=None):
        out = self.home / (name + ".json")
        report = command("snapshot", root or self.root, out, *(["--base", base] if base else []))
        return out, report["symbols"]

    def test_size(self):
        for n in (89, 90, 91, 145, 149, 150, 151, 3500):
            with self.subTest(n=n):
                body = "package sample\n" + "".join(
                    f"public func f{i}(): Int32 {{ return 1 }}\n" for i in range(n))
                self.file.write_text(body)
                base, total = self.snap(str(n))
                self.assertEqual(total, n)
                self.file.write_text(body.replace(f"f{n-1}(): Int32", f"f{n-1}(): Int64"))
                delta, _ = self.snap(str(n)+"tail", base)
                report = command("compare", base, delta)["left"]
                self.assertEqual(list(report["publicChanges"]), [f"sample::f{n-1}"])

    def test_preview(self):
        for n in (90, 91, 145):
            with self.subTest(n=n):
                self.file.write_text("package sample\n"+"".join(f"func f{i}(): Unit {{}}\n" for i in range(n)))
                data = json.loads(sp.check_output([BIN, "analyze-workspace", "--root", self.root],
                                                 env=self.env, stderr=sp.PIPE))
                g = data["graph"]
                self.assertEqual(g["summary"]["symbolNodeCount"], min(n, 90))
                self.assertEqual(g["truncated"], n > 90)

    def test_integrity(self):
        sys.dont_write_bytecode = True
        import dev_review
        scope = dev_review.inventory(self.root)
        graph = json.loads(sp.check_output([BIN, "analyze", "--root", self.root, "--language", "cangjie"],
                                          env=self.env, stderr=sp.PIPE))
        graph["graph"]["edges"][-1]["targetId"] = "absent"
        with self.assertRaises(ValueError):
            dev_review.index(graph, self.root, scope)
        base, _ = self.snap("first")
        (self.root / "cjpm.toml").write_text('[package]\nname="other"\nversion="0.1.0"\nsrc-dir="src"\n')
        mismatch = sp.run([*CMD, "snapshot", self.root, self.home / "other", "--base", base],
                          capture_output=True, text=True)
        self.assertNotEqual(mismatch.returncode, 0)
        self.assertNotIn("Traceback", mismatch.stderr)

    def test_reject(self):
        for filename, source in [("src/broken.cj", "package sample\nfunc broken( {"),
                                 ("src/extra.py", "pass"), ("outside.cj", "package wrong"),
                                 ("src/duplicate.cj", "package sample\nfunc run(): Unit {}\nfunc run(): Unit {}")]:
            with self.subTest(filename=filename):
                file = self.root / filename
                file.write_text(source)
                out = self.home / (file.name+".json")
                r = sp.run([*CMD, "snapshot", self.root, out], capture_output=True, text=True)
                self.assertNotEqual(r.returncode, 0)
                self.assertFalse(out.exists())
                self.assertNotIn("Traceback", r.stderr)
                file.unlink()

    def test_overload(self):
        app = shutil.copytree(FIX / "cangjie/portable-smoke", self.home / "port")
        base, n = self.snap("portBase", root=app)
        self.assertEqual(n, 22)
        src = app / "src/lib/types.cj"
        src.write_text("\n\n" + src.read_text())
        moved, _ = self.snap("moved", base, app)
        self.assertFalse(command("compare", base, moved)["left"]["publicChanges"])
        self.assertEqual(json.loads(moved.read_bytes())["delta"], {})
        src.write_text(src.read_text().replace("init(x: Int64, y: Int64)", "init(x: Int64, y: Int32)"))
        changed, _ = self.snap("changed", base, app)
        changes = command("compare", base, changed)["left"]["publicChanges"]
        self.assertEqual(len(changes), 1)
        self.assertTrue(all(next(iter(changes.values()))))
        self.assertEqual(self.snap("packages", root=FIX / "dev-queries/packages")[1], 4)

    def test_conflicts(self):
        src = "package sample\nfunc keep(): Unit {}\n"
        for name, ty in [("base","Int32"), ("left","Int64"), ("right","UInt32"), ("deleted","")]:
            self.file.write_text(src + (f"public func size(): {ty} {{ return 1 }}\n" if ty else ""))
            if name == "base":
                base, _ = self.snap(name)
            else:
                self.snap(name, base)
        for name in ("left", "deleted", "right"):
            with self.subTest(name=name):
                result = command("compare", base, self.home / "left.json", self.home / (name+".json"))
                self.assertEqual(len(result["possibleConflicts"]), int(name != "left"))

    def test_abi(self):
        demo = shutil.copytree(FIX / "dev-queries", self.home / "abi")
        for name, file, before, after in [
            ("measure", "cj/src/main.cj", "foreign {", '@When[os == "Linux"]\nforeign {'),
            ("tabCount", "native/reader.ets", "import {", "import type {")]:
            with self.subTest(name=name):
                path = demo / file
                saved = path.read_text()
                self.assertEqual(command("abi", name, demo / "bindings.json")["status"], "static_binding")
                path.write_text(saved.replace(before, after))
                try:
                    self.assertEqual(command("abi", name, demo / "bindings.json")["status"], "unknown")
                finally:
                    path.write_text(saved)

    def test_package(self):
        self.file.write_text("package sample\nfunc bar(): Unit { foo() }\n")
        other = self.root / "src/B.cj"
        other.write_text("package sample\npublic func foo(): Unit {}\n")
        self.assertEqual(command("ask", "bar", self.root)["fanOut"], 1)
        self.assertEqual(command("ask", "foo", self.root)["fanIn"], 1)
        for declaration in ["private func foo(): Unit {}", '@When[os == "Linux"]\npublic func foo(): Unit {}',
                            "public func foo(): Unit {}\npublic func foo(): Int64 { return 1 }"]:
            other.write_text("package sample\n"+declaration+"\n")
            self.assertEqual(command("ask", "bar", self.root)["coverage"]["status"], "unresolved")

        # 两个固定位置签名仅有一个符合零实参时，可确定目标。
        other.write_text("package sample\npublic func foo(): Unit {}\npublic func foo(a: Int64): Unit {}\n")
        self.assertEqual(command("ask", "bar", self.root)["callees"][0]["signature"], "(): Unit")

    def test_class(self):
        self.file.write_text('package sample\n@When[os == "Linux"]\npublic class Writer {\n'
                             ' public func writeData(): Unit {}\n}\n')
        for name in ("Writer", "Writer.writeData"):
            with self.subTest(name=name):
                data = command("ask", name, self.root)
                self.assertIn("Linux", data["symbol"]["condition"])
                self.assertNotEqual(data["risk"], "LOW")

    def test_shadow_and_modules(self):
        self.file.write_text("package sample\nfunc bar(foo: () -> Unit): Unit { foo() }\n")
        (self.root / "src/B.cj").write_text("package sample\npublic func foo(): Unit {}\n")
        self.assertFalse(command("ask", "bar", self.root)["callees"])
        app = shutil.copytree(FIX / "dev-queries/packages", self.home / "modules")
        (app / "alpha/src/main.cj").write_text("package same\nfunc bar(): Unit { foo() }\n")
        (app / "beta/src/main.cj").write_text("package same\npublic func foo(): Unit {}\n")
        base, n = self.snap("module", root=app)
        self.assertEqual(n, 2)
        self.assertFalse(any(row["calls"] for row in json.loads(base.read_bytes())["records"].values()))

    def test_overload_alignment(self):
        def write(types):
            self.file.write_text("package sample\n" + "".join(
                f"public func write(a: {ty}): Unit {{}}\n" for ty in types))
        write(["Int64", "UInt32"])
        base, _ = self.snap("over")
        for i, (types, count, uncertain) in enumerate([
            (["Int64"], 1, False), (["UInt32", "Int64"], 0, False),
            (["Int64", "UInt32", "Int32"], 1, False),
            (["Int64", "Int32"], 1, False), (["Int8", "Int32"], 4, True)]):
            write(types)
            delta, _ = self.snap(f"over{i}", base)
            result = command("compare", base, delta)["left"]
            self.assertEqual(len(result["publicChanges"]), count)
            self.assertEqual(bool(result["ambiguousGroups"]), uncertain)

    def test_chains(self):
        def query(root, **params):
            args = dict(mode="call_chains", language="cangjie", root=str(root), compact=False, **params)
            request = dict(jsonrpc="2.0", id=1, method="tools/call",
                           params=dict(name="codelattice_symbol", arguments=args))
            data = sp.check_output([*CMD, "mcp"], input=json.dumps(request)+"\n", text=True, stderr=sp.PIPE)
            return json.loads(json.loads(data)["result"]["content"][0]["text"])
        sample = FIX / "cangjie/platform-save"
        with self.subTest(platform=True):
            both = query(sample, name="saveFile")
            self.assertTrue(both["ambiguity"])
            self.assertEqual(len(both["candidates"]), 2)
            self.assertFalse(both["callChains"])
            win = query(sample, query="sym:src/main.cj:Function:saveFile#0@L8.1")
            self.assertEqual([c["chain"] for c in win["callChains"]], [["saveFile", "saveWindows"]])
            self.assertIn("Windows", win["candidates"][0]["condition"])
            self.assertTrue(query(sample, name="runSave")["missingEvidence"])
        funcs = ["func alphaA(): Unit { betaB() }", "func betaB(): Unit { gammaC() }", "func gammaC(): Unit {}"]
        for split in (False, True):
            with self.subTest(split=split):
                self.file.write_text("package sample\n"+"\n".join(funcs[:1] if split else funcs)+"\n")
                if split:
                    (self.root / "src/other.cj").write_text("package sample\n"+"\n".join(funcs[1:])+"\n")
                for selector in [dict(name="alphaA"), dict(query="gammaC")]:
                    result = query(self.root, **selector)
                    self.assertEqual(result["callChains"][0]["chain"], ["alphaA", "betaB", "gammaC"])
                middle = query(self.root, name="betaB")
                self.assertEqual({c["direction"] for c in middle["callChains"]}, {"upstream","downstream"})
                one = query(self.root, name="alphaA", maxDepth=1)
                self.assertEqual(one["callChains"][0]["depth"], 1)
                self.assertTrue(one["truncated"])

    def test_handshake(self):
        self.file.write_text("package sample\n" + "".join(
            f"public func write(a: Type{i}): Unit {{}}\n" for i in range(15)))
        with sp.Popen([*CMD, "mcp"], stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL, text=True) as p:
            def rpc(i, method, **args):
                msg = dict(jsonrpc="2.0", method=method, params=args)
                if i:
                    msg["id"] = i
                print(json.dumps(msg), file=p.stdin, flush=True)
                if i:
                    return json.loads(p.stdout.readline())["result"]

            rpc(1, "initialize", protocolVersion="2024-11-05", capabilities={}, clientInfo=dict(name="trial", version="1"))
            rpc(None, "notifications/initialized")
            tool = next(t for t in rpc(2, "tools/list")["tools"] if t["name"] == "codelattice_symbol")
            with self.subTest(schema=True):
                self.assertTrue({"name","symbol"} <= tool["inputSchema"]["properties"].keys())
            def ask(i, **args):
                result = rpc(i, "tools/call", name=tool["name"],
                             arguments=dict(root=str(self.root), language="cangjie", mode="callees", **args))
                return json.loads(result["content"][0]["text"])
            first = ask(3, name="write")
            self.assertEqual(first["candidateCount"], 15)
            self.assertTrue(first["truncated"])
            all_ids = {v["id"] for v in first["candidates"]}
            for page in (1, 2):
                rows = ask(page+3, symbol="write", page=page, pageSize=5)
                all_ids.update(v["id"] for v in rows["candidates"])
            self.assertEqual(len(all_ids), 15)
            self.assertIn(ask(6, name=sorted(all_ids)[-1])["symbol"]["id"], all_ids)
            p.stdin.close()


if __name__ == "__main__":
    unittest.main()
