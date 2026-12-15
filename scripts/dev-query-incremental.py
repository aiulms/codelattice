"""逐步变更后，与关闭缓存的新进程逐节点、边、条件、完整性对照。"""
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess as sp
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/dev-queries/codelattice"
SESSION = runpy.run_path(str(ROOT/"scripts/codelattice-mcp-memory-smoke.py"))["session"]


class Reuse(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.repo = shutil.copytree(ROOT/"fixtures/dev-queries/baseline",self.home/"sample")
        self.editor = self.repo/"src/editor/text.cj"
        self.ui = self.repo/"src/ui/window.cj"
        self.args = dict(root=str(self.repo),language="cangjie")
        self.env = dict(os.environ, HOME=str(self.home),CODELATTICE_CACHE_DIR=str(self.home/"cache"),
                        CODELATTICE_CJ_REUSE_TRACE="1")
        self.env.pop("CODELATTICE_CACHE",None)

    def rewrite(self, path, old, new):
        original = path.read_text()
        self.assertIn(old,original)
        stat = path.stat()
        path.write_text(original.replace(old,new))
        os.utime(path,ns=(stat.st_atime_ns,stat.st_mtime_ns))

    def test_same_time(self):
        with SESSION(BIN,self.home) as (call,_,_):
            r=call("symbol",mode="callees",name="draw",**self.args)
            self.assertIn("size",str(r))
            self.rewrite(self.ui,"draw","show")
            result=call("symbol_search",query="show",**self.args)
            self.assertIn("show",[x["name"] for x in result["matches"]])
            self.assertNotIn("draw",[m["name"] for m in call("symbol_search",query="draw",**self.args)["matches"]])
        self.rewrite(self.ui,"show","draw")
        with SESSION(BIN,self.home) as (call,_,_):
            self.assertIn("draw",[m["name"] for m in call("symbol_search",query="draw",**self.args)["matches"]])

    def test_default(self):
        env=dict(self.env,CODELATTICE_MCP_DAILY="1")
        env.pop("CODELATTICE_MCP_TOOLSET",None)
        for attempt in range(2):
            with sp.Popen([BIN,"mcp"],env=env,stdin=sp.PIPE,stdout=sp.PIPE,text=True,stderr=sp.DEVNULL) as proc:
                def rpc(method,params):
                    print(json.dumps(dict(jsonrpc="2.0",method=method,params=params,id=1)),file=proc.stdin,flush=True)
                    return json.loads(proc.stdout.readline())["result"]
                def call(tool,mode,**kw):
                    start=time.monotonic()
                    r=rpc("tools/call",dict(name="codelattice_"+tool,arguments=dict(**self.args,compact=True,mode=mode,**kw)))
                    raw=r["content"][0]["text"]
                    print("daily",attempt,mode,len(raw.encode()),round((time.monotonic()-start)*1000,1),flush=True)
                    self.assertFalse(r.get("isError"),raw[:300])
                    return json.loads(raw)
                rpc("initialize",dict(protocolVersion="2024-11-05",capabilities={},clientInfo={"name":"incremental","version":"1"}))
                print('{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}',file=proc.stdin,flush=True)
                self.assertEqual(len(rpc("tools/list",{})["tools"]),6)
                if not attempt:
                    initial=call("symbol","callees",name="draw")
                    self.assertEqual(initial["callees"][0]["name"],"size")
                    self.rewrite(self.editor,"size():","size(x: Int32):")
                    job=call("project","job",wait=True,timeoutMs=30000)
                    self.assertEqual(job["status"],"succeeded")
                    reuse=job["summary"]["analysisTrace"]["stages"]["fileReuse"]
                    self.assertEqual((reuse["reusedFiles"],reuse["parsedFiles"]),(2,1))
                changed=call("symbol","callees",name="draw")
                self.assertIn("no_matching",str(changed))
                if attempt:
                    self.assertEqual(changed,prev)
                    self.rewrite(self.editor,"size(x: Int32):","size():")
                    self.assertEqual(call("symbol","callees",name="draw"),initial)
                prev=changed
                proc.stdin.close()

    def test_corruption(self):
        self.check("prime",0)
        paths=list((self.home/"cache"/"cj-files").rglob("*.json"))
        self.assertEqual(len(paths),3)
        for i,key in enumerate(["data","cacheKey"]):
            data=json.loads(paths[i].read_text())
            data[key]+=" "
            paths[i].write_text(json.dumps(data))
        paths[2].write_text("incomplete")
        self.check("corrupt",0)
        self.check("repair",3)

    def test_job_drift(self):
        # 文件槽写入发生在项目所有源码读取后。此时编辑，旧图必须拒绝预热。
        for i in range(200):
            (self.repo/f"src/editor/f{i}.cj").write_text(f"package editor\npublic func func{i}(): Int32 {{ return {i} }}\n")
        with SESSION(BIN,self.home) as (call,_,_):
            job=call("project",mode="job",wait=False,**self.args)
            end=time.monotonic()+30
            while not any((self.home/"cache"/"cj-files").glob("*/*.json")):
                self.assertLess(time.monotonic(),end)
                time.sleep(.002)
            self.rewrite(self.ui,"draw","show")
            while job["status"] in ("queued","running"):
                self.assertLess(time.monotonic(),end)
                time.sleep(.05)
                job=call("project",mode="job_status",jobId=job["jobId"])
            self.assertFalse(job["summary"]["facadeCacheReady"])
            self.assertIn("source changed",job["summary"]["facadeCacheWarmError"])
            retry=call("project",mode="job",wait=True,timeoutMs=30000,**self.args)
            self.assertEqual(retry["status"],"succeeded")
            result=call("symbol_search",query="show",**self.args)
            self.assertIn("show",[x["name"] for x in result["matches"]])

    def test_members_and_limits(self):
        root=shutil.copytree(ROOT/"fixtures/dev-queries/packages",self.home/"members")
        self.check("workspace",0,root)
        self.check("workspace hit",2,root)
        member=root/"beta"
        (member/"src").rename(member/"out")
        self.rewrite(member/"cjpm.toml",'"src"','"out"')
        graph,_=self.check("member src-dir",0,root)
        self.assertIn("beta/out/main.cj",graph["analysis"]["discoveredFiles"])
        self.check("member hit",2,root)
        large=member/"out/main.cj"
        large.write_text(large.read_text()+"\n//"+"x"*262144+"\n")
        self.check("oversized",1,root)
        self.check("oversized retry",1,root)

    def test_scale(self):
        for i in range(499):
            (self.repo/f"src/editor/f{i}.cj").write_text(f"package editor\npublic func func{i}(): Int32 {{ return {i} }}\n")
        self.check("large cold",0)
        for i in range(1,4):
            self.rewrite(self.editor,f"return {i}",f"return {i+1}")
            _,trace=self.check("large edit",501)
            self.assertEqual(trace["parsedFiles"],1)
        print("disk bytes",sum(p.stat().st_size for p in (self.home/"cache").rglob("*.json")))

    def graph(self,clean=False,root=None):
        env = dict(self.env)
        if clean:
            env["CODELATTICE_CACHE"]="off"
        start=time.monotonic()
        p=sp.run([BIN,"analyze","--root",root or self.repo,"--language","cangjie"],
                 env=env,capture_output=True,text=True,check=True)
        ms=round((time.monotonic()-start)*1000,1)
        trace=next((json.loads(line[9:]) for line in p.stderr.splitlines() if line.startswith("cj-reuse ")),None)
        self.assertIsNotNone(trace,p.stderr[:240])
        return json.loads(p.stdout)["graph"], trace, ms

    def check(self,label,reused=None,root=None):
        graph,trace,ms=self.graph(root=root)
        expected,full,base=self.graph(True,root=root)
        self.assertEqual(graph,expected,label)
        self.assertEqual(full["reusedFiles"],0)
        self.assertEqual(trace["sourceReads"],full["sourceReads"])
        if reused is not None:
            self.assertEqual(trace["reusedFiles"],reused,label)
        print(label,trace,"ms",ms,base,flush=True)
        return graph,trace

    def test_mutations(self):
        self.check("cold",0)
        self.check("unchanged",3)
        self.rewrite(self.editor,"return 1","return 2")
        self.check("body",2)
        self.rewrite(self.editor,"public func size","private func size")
        self.check("visibility",2)
        self.rewrite(self.editor,"private func size",'@When[os == "Linux"]\npublic func size')
        g,_=self.check("conditional target",2)
        self.assertIn("Linux",str(g))
        self.rewrite(self.editor,'@When[os == "Linux"]\npublic func size():',"public func size(x: Int32):")
        g,_=self.check("signature",2)
        self.assertIn("no_matching",str(g))
        self.rewrite(self.ui,"Linux","Other")
        self.check("platform",2)
        self.rewrite(self.ui,"save, size","save")
        self.check("import",2)
        self.rewrite(self.editor,"size(x: Int32):","length2():")
        _,t=self.check("target",2)
        self.assertGreater(t["reboundFiles"],0)
        self.rewrite(self.repo/"cjpm.toml","0.1.0","0.2.0")
        self.check("manifest",0)
        new=self.repo/"src/editor/next.cj"
        new.write_text("package editor\npublic func size(): Int32 { return 1 }\n")
        self.check("added",3)
        new=new.rename(new.with_name("moved.cj"))
        self.check("renamed",3)
        new.write_text("package editor\nfunc bad( {")
        g,_=self.check("invalid",3)
        self.assertFalse(g["analysis"]["complete"])
        new.write_text("package editor\nfunc valid(): Unit {}\n")
        self.check("recovered",3)
        new.unlink()
        self.check("removed",3)
        new.write_text("package editor\nfunc again(): Unit {}\n")
        self.check("readded",3)
        new.unlink()
        self.rewrite(self.editor,"return 2","return 3")
        self.check("mixed",2)
        twin=shutil.copytree(self.repo,self.home/"twin")
        self.check("twin",0,twin)

if __name__=="__main__":
    unittest.main()
