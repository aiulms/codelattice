"""隔离开发版默认 MCP 六工具验收。"""
import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
FIX = ROOT / "fixtures/dev-queries"
BIN = ROOT / "target/dev-queries/codelattice"


class Evidence(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()

    @contextlib.contextmanager
    def client(self, root, profile="daily"):
        env = dict(os.environ, HOME=str(self.home), CODELATTICE_CACHE_DIR=str(self.home/"cache"),
                   CODELATTICE_MCP_DAILY="1")
        env.pop("CODELATTICE_MCP_TOOLSET", None)
        if profile != "daily":
            env.pop("CODELATTICE_MCP_DAILY",None)
        if profile == "full":
            env["CODELATTICE_MCP_TOOLSET"]="full"
        env.pop("CODELATTICE_CACHE", None)
        with subprocess.Popen([BIN, "mcp"], env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, text=True, stderr=subprocess.DEVNULL) as proc:
            def rpc(method, params):
                print(json.dumps(dict(jsonrpc="2.0", method=method, params=params, id=1)), file=proc.stdin, flush=True)
                return json.loads(proc.stdout.readline())["result"]

            rpc("initialize", dict(protocolVersion="2024-11-05", capabilities={}, clientInfo={"name":"evidence","version":"1"}))
            print('{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}', file=proc.stdin, flush=True)
            tools = rpc("tools/list", {})["tools"]
            if profile == "full":
                self.assertGreater(len(tools),6)
            else:
                self.assertEqual(len(tools), 6)
            self.schema = next(t for t in tools if t["name"] == "codelattice_symbol")["inputSchema"]["properties"]

            def call(name, mode="search", **params):
                args = dict(root=str(root), language="cangjie", mode=mode, compact=True, **params)
                tool = "symbol"
                if mode != "job":
                    args["query" if mode == "search" else "name"] = name
                start = time.monotonic()
                response = rpc("tools/call", dict(name="codelattice_"+tool, arguments=args))
                raw = response["content"][0]["text"]
                self.assertFalse(response.get("isError"), raw[:320])
                if mode == "evidence":
                    print(name, len(raw.encode()), round((time.monotonic()-start)*1000, 1), flush=True)
                return json.loads(raw)

            yield call
            proc.stdin.close()

    def test_roots(self):
        for i, directory in enumerate((".sources", "target/generated", "out/.cb/src", "src", "build", "out", "generated/src")):
            with self.subTest(directory=directory):
                root = shutil.copytree(FIX/"baseline", self.home/str(i))
                dest = root/directory
                if directory != "src":
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    (root/"src").rename(dest)
                    cjpm = root/"cjpm.toml"
                    cjpm.write_text(cjpm.read_text().replace('"src"', json.dumps(directory)))
                file = dest/"ui/window.cj"
                def names(q):
                    return [x["name"] for x in call(q)["matches"]]
                with self.client(root) as call:
                    self.assertIn("draw", names("draw"))
                    stamp = file.stat()
                    file.write_text(file.read_text().replace("draw","show"))
                    os.utime(file, ns=(stamp.st_atime_ns,stamp.st_mtime_ns))
                    self.assertIn("show",names("show"))
                    self.assertNotIn("draw",names("draw"))
                    self.assertEqual(call("", "job", wait=True,timeoutMs=30000)["status"], "succeeded")
                file.write_text(file.read_text().replace("show","showLong"))
                with self.client(root) as call:
                    self.assertIn("showLong", names("showLong"))
                    other = dest/"new.cj"
                    other.write_text("package ui\npublic func extraVisible(): Unit {}\n")
                    self.assertIn("extraVisible",names("extraVisible"))
                    other.unlink()
                    self.assertNotIn("extraVisible",names("extraVisible"))

    def test_members(self):
        root = shutil.copytree(FIX/"packages", self.home/"members")
        beta = root/"beta"
        (beta/"src").rename(beta/".src")
        m = beta/"cjpm.toml"
        m.write_text(m.read_text().replace('"src"','".src"'))
        file = beta/".src/main.cj"
        # 多成员门面要求先选项目，全根新鲜度用已有 full 精确搜索，另测单项目范围。
        import runpy
        session=runpy.run_path(str(ROOT/"scripts/codelattice-mcp-memory-smoke.py"))["session"]
        with session(BIN,self.home) as (call,_,_):
            def names(q):
                return [m["name"] for m in call("symbol_search",query=q,root=str(root),language="cangjie")["matches"]]
            self.assertIn("betaEntry",names("betaEntry"))
            stamp=file.stat()
            file.write_text(file.read_text().replace("betaEntry","nextEntry"))
            os.utime(file,ns=(stamp.st_atime_ns,stamp.st_mtime_ns))
            self.assertIn("nextEntry",names("nextEntry"))
            self.assertNotIn("betaEntry",names("betaEntry"))

    def test_scope(self):
        root=shutil.copytree(FIX/"baseline",self.home/"scope")
        with self.client(root) as call:
            def version():
                return call("", "job",wait=True,timeoutMs=30000)["summary"]["analysisTrace"]["sourceFingerprint"]
            initial=version()
            for folder in ["target/lib",".data","node_modules","vendor"]:
                directory=root/folder
                directory.mkdir(parents=True)
                for i in range(250):
                    (directory/f"{i}.cj").write_text("invalid")
            self.assertEqual(version(),initial)
            import runpy
            session=runpy.run_path(str(ROOT/"scripts/codelattice-mcp-memory-smoke.py"))["session"]
            with session(BIN,self.home) as (search,_,_):
                def hit():
                    return search("symbol_search",root=str(root),language="cangjie",query="draw")["cacheLayer"]
                hit()
                (root/"vendor/1.cj").write_text("updated unrelated")
                self.assertEqual(hit(),"memory")

    def test_hidden_large(self):
        root=shutil.copytree(FIX/"gui",self.home/"large")
        target=root/"target/generated"
        target.parent.mkdir()
        (root/"src").rename(target)
        m=root/"cjpm.toml"
        m.write_text(m.read_text().replace('"src"','"target/generated"'))
        for i in range(501):
            (target/f"{i}.cj").write_text(f"package reader\nfunc item{i}(): Unit {{}}\n")
        with self.client(root) as call:
            first=call("render","call_chains")
            self.assertIn("large_project_deferred",str(first))
            job=call("", "job",wait=True,timeoutMs=30000)
            self.assertEqual(job["status"],"succeeded")
            self.assertEqual(job["summary"]["analysisTrace"]["stages"]["fileReuse"]["sourceReads"],502)
            self.assertIn("measure",str(call("render","call_chains")))
            self.assertEqual(call("measure","evidence")["status"],"static_binding")

    def test_platform(self):
        root=shutil.copytree(FIX/"gui",self.home/"gui")
        with self.client(root) as call:
            self.assertIn("evidence",self.schema["mode"]["enum"])
            r=call("Writer","evidence")
            self.assertEqual([row["status"] for row in r["implementations"]],["signature_match","signature_mismatch"])
            self.assertIn("Windows",str(r["implementations"][1]))
            path=root/"src/main.cj"
            path.write_text(path.read_text().replace("flush(x: Int32)","other(x: Int32)"))
            self.assertEqual(call("Writer","evidence")["implementations"][1]["status"],"missing_declared_method")
            path.write_text(path.read_text()+"\npublic interface Writer { func flush(): Unit }\n")
            self.assertEqual(call("Writer","evidence")["status"],"unknown")

    def test_profiles(self):
        root=shutil.copytree(FIX/"gui",self.home/"gui")
        for profile in ["default","daily","full"]:
            with self.client(root,profile) as call:
                self.assertIn("evidence",self.schema["mode"]["enum"])
                self.assertEqual(call("measure","evidence")["callers"][0]["name"],"render")
                self.assertEqual(call("onSave","evidence")["status"],"static_argument")
                self.assertEqual(call("Writer","evidence")["total"],2)

    def test_declarator_list(self):
        root=shutil.copytree(FIX/"gui",self.home/"lists")
        h=root/"native/gui.h"
        target="gui_width(int32_t v)"
        other="other(int32_t v)"
        proto="int32_t "+target+";"
        cases=[
            (f"int32_t {target}, {other};",1),
            (f"int32_t {other},\n {target}, end(int32_t v);",2),
            (f"int32_t {other}, {target};",1),
            (f"int32_t {other}, {target}, {target};",0),
            (proto+f"\nint32_t {other}, {target};",0),
            (proto+f"\nint32_t {other}, gui_width(int64_t v);",0),
            (proto+f"\n#if FLAG\nint32_t {other}, {target};\n#endif\n",0),
            (proto+f'\nconst char *msg="{target}"; // {target}',1),
            (f'const char *msg="{target}";',0),
            (proto+"\nint32_t x, (gui_width)(int64_t v);",0),
            (proto+"\nint32_t x, *gui_width(int32_t v);",0),
            (proto+"\nint32_t other(int32_t v), end(int64_t v);",1),
        ]
        with self.client(root) as call:
            for text,line in cases:
                with self.subTest(text=text):
                    h.write_text(text+"\n")
                    cli=json.loads(subprocess.check_output([BIN.with_name("dev_bindings"),root/"bindings.json","measure"],
                        env=dict(os.environ,HOME=str(self.home),CODELATTICE_CACHE_DIR=str(self.home/"cache"))))
                    for result in [cli,call("measure","evidence")]:
                        self.assertEqual(result["status"],"static_binding" if line else "unknown")
                        if line:
                            self.assertEqual(next(r["line"] for r in result["native"] if r["role"]=="declaration"),line)

    def test_abi(self):
        root=shutil.copytree(FIX/"gui",self.home/"gui")
        with self.client(root) as call:
            for name,external,file in [("measure","gui_width","display.c"),("cursor","gui_cursor","view.m")]:
                r=call(name,"evidence")
                self.assertEqual(r["status"],"static_binding")
                self.assertEqual(r["externalName"],external)
                self.assertIn(file,str(r["native"]))
                self.assertFalse(r["runtimeVerified"])
            src=root/"native/display.c"
            original=src.read_text()
            for text in [original*2,original.replace("int32_t","int64_t"),'const char* msg="gui_width";']:
                src.write_text(text)
                self.assertEqual(call("measure","evidence")["status"],"unknown")
            src.write_text(original)
            (root/"bindings.json").unlink()
            self.assertEqual(call("measure","evidence")["status"],"unknown")

    def test_split_platform(self):
        root=shutil.copytree(FIX/"gui",self.home/"gui")
        src=root/"src/main.cj"
        text=src.read_text()
        start=text.index('@When[os == "Windows"]')
        end=text.index('foreign {')
        src.write_text(text[:start]+text[end:])
        other=root/"src/win.cj"
        other.write_text("package reader\n"+text[start:end])
        with self.client(root) as call:
            r=call("Writer","evidence")
            self.assertEqual([row["status"] for row in r["implementations"]],["signature_match","signature_mismatch"])
            self.assertEqual(r["implementations"][1]["type"]["file"],"src/win.cj")
            other.write_text(other.read_text().replace("package reader","package unrelated"))
            self.assertEqual(len(call("Writer","evidence")["implementations"]),1)

    def test_callback(self):
        root=shutil.copytree(FIX/"gui",self.home/"gui")
        with self.client(root) as call:
            for name in ["mount","onSave","registerClick"]:
                r=call(name,"evidence")
                self.assertEqual(len(r["registrations"]),1)
                row=r["registrations"][0]
                self.assertEqual([row[k]["name"] for k in ["site","registrar","callback"]],["mount","registerClick","onSave"])
                self.assertEqual(row["line"],24)
                self.assertEqual(call(row["callback"]["id"],"evidence")["registrations"],[row])
            self.assertEqual(call("shadow","evidence")["status"],"unknown")
            self.assertNotIn("onSave",str(call("mount","callees")["callees"]))
            src=root/"src/main.cj"
            text=src.read_text()
            src.write_text(text+"\npublic func onSave(x: Int32): Unit {}\n")
            self.assertEqual(call("mount","evidence")["status"],"unknown")
            src.write_text(text.replace("registerClick(onSave)",'let s = "registerClick(onSave)"'))
            self.assertEqual(call("onSave","evidence")["status"],"unknown")


if __name__ == "__main__":
    unittest.main()
