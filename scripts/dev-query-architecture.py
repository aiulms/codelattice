"""本机隔离开发验收，传可执行文件路径可对比旧版。"""
import json
import os
import runpy
import shutil
import subprocess as sp
import sys
import tempfile
import time
import unittest
from pathlib import Path
ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("P0_BIN", ROOT/"target/dev-queries/codelattice"))
session = runpy.run_path(str(ROOT/"scripts/codelattice-mcp-memory-smoke.py"))["session"]

class P0(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name).resolve()
        self.root = self.home/"repo"
        self.root.mkdir()
        self.env = dict(os.environ, HOME=str(self.home), CODELATTICE_CACHE_DIR=str(self.home/"cache"))
        for k in ("GIT_INDEX_FILE","GIT_DIR","GIT_WORK_TREE"):
            self.env.pop(k,None)
        self.git("init","-q")

    def git(self,*args):
        sp.check_call(["git","-C",self.root,*args],env=self.env)

    def review(self,lang,mode="staged",root=None):
        return json.loads(sp.check_output([BIN,"detect-changes","--root",root or self.root,"--language",lang,
                                           "--scope",mode,"--include-snippet"],env=self.env))

    def check_index(self,cj):
        lang="cangjie" if cj else "rust"
        (self.root/"src").mkdir()
        if cj:
            (self.root/"cjpm.toml").write_bytes((ROOT/"fixtures/cangjie/platform-save/cjpm.toml").read_bytes())
            path=self.root/"src/entry.cj"
            body="package platform_save\npublic func inIndex(): Int64 { return 3 }\nfunc user(): Int64 { return inIndex() }\n"
        else:
            (self.root/"Cargo.toml").write_text('[package]\nname="demo"\nversion="0.1.0"\n')
            path=self.root/"src/lib.rs"
            body="\npub fn inIndex()->u64 { 3 }\nfn user()->u64 { inIndex() }\n"
        path.write_text(body)
        self.git("add",".")
        path.write_text(body.replace("inIndex","localEdit"))
        index=(self.root/".git/index").read_bytes()
        for mode in ("staged","unstaged","staged"):
            r=self.review(lang,mode)
            expected="inIndex" if mode=="staged" else "localEdit"
            s=next(x for x in r["changedSymbols"] if x["name"]!="user")
            self.assertNotIn("/cache/index-",str(r))
            self.assertIn(expected,str(s["snippet"]))
            self.assertEqual((s["name"],s["line"],s["callerCount"]),(expected,2,1))
            self.assertNotIn("localEdit" if mode=="staged" else "inIndex",str(r["changedSymbols"]))
        args=dict(root=str(self.root),language=lang,compact=False)
        for _ in range(2):
            with session(BIN,self.home) as (call,_,_):
                for tool,extra in [("changed_symbols",{}),("production_assist",{}),("change_review",dict(mode="changed_symbols"))]:
                    r=call(tool,diffMode="staged",**extra,**args)
                    self.assertIn("inIndex",str(r),tool)
                    self.assertEqual(r["sourceView"]["kind"],"index")
                    self.assertNotIn("localEdit",str(r))
                self.assertIn("localEdit",str(call("changed_symbols",diffMode="unstaged",**args)))
        self.assertEqual(index,(self.root/".git/index").read_bytes())

    def test_rust(self): self.check_index(False)
    def test_cj(self): self.check_index(True)

    def test_ai(self):
        shutil.copytree(ROOT/"fixtures/cangjie/platform-save",self.root,dirs_exist_ok=True)
        self.git("add",".")
        path=self.root/"src/main.cj"
        path.write_text(path.read_text().replace("runSave","localEdit"))
        marker=self.home/"sdk/bin/cjc"
        marker.parent.mkdir(parents=True)
        marker.write_text('#!/bin/sh\necho sdk >>"$HOME/sdk-ran"\n')
        marker.chmod(0o700)
        env=dict(self.env,CANGJIE_HOME=str(marker.parents[1]),CODELATTICE_MCP_DAILY="1")
        env.pop("CODELATTICE_MCP_TOOLSET",None)
        args=dict(root=str(self.root),language="cangjie",compact=True)
        baseline=None
        for attempt in range(2):
            with sp.Popen([BIN,"mcp"],env=env,stdin=sp.PIPE,stdout=sp.PIPE,text=True,stderr=sp.DEVNULL) as proc:
                def rpc(method,params):
                    msg=dict(jsonrpc="2.0",method=method,params=params,id=1)
                    print(json.dumps(msg),file=proc.stdin,flush=True)
                    return json.loads(proc.stdout.readline())["result"]
                def call(tool,mode,**kw):
                    start=time.monotonic()
                    r=rpc("tools/call",dict(name="codelattice_"+tool,arguments=dict(**args,mode=mode,**kw)))
                    raw=r["content"][0]["text"]
                    print(attempt,mode,len(raw.encode()),round((time.monotonic()-start)*1000,1),flush=True)
                    self.assertFalse(r.get("isError"),raw[:300])
                    return json.loads(raw)
                rpc("initialize",dict(protocolVersion="2024-11-05",capabilities={},clientInfo={"name":"trial","version":"1"}))
                print('{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}',file=proc.stdin,flush=True)
                tools=rpc("tools/list",{})["tools"]
                self.assertEqual(len(tools),6)
                spec=next(t for t in tools if t["name"]=="codelattice_change_review")
                self.assertIn("staged",spec["inputSchema"]["properties"]["diffMode"]["enum"])
                live=call("symbol","callees",name="localEdit")
                candidates=live["coverage"]["sites"][0]["candidates"]
                self.assertEqual([x["line"] for x in candidates],[6,8])
                if baseline is None:
                    baseline=live
                    for c in candidates:
                        target=call("symbol","callees",name=c["id"])
                        self.assertEqual(target["callees"][0]["name"],"saveLinux" if "Linux" in c["condition"] else "saveWindows")
                    job=call("project","job",wait=True,timeoutMs=30000)
                    self.assertEqual(job["status"],"succeeded")
                    self.assertFalse(job["summary"]["analysisTrace"]["generatedFrom"]["diagnosticsExecuted"])
                    self.assertEqual(call("symbol","callees",name="localEdit"),baseline)
                self.assertEqual(live,baseline)
                data=call("change_review","changed_symbols",diffMode="staged")
                self.assertEqual(data["sourceView"]["kind"],"index")
                if attempt:
                    self.assertEqual(data["cacheLayer"],"persistent")
                self.assertIn("runSave",str(data))
                self.assertNotIn("localEdit",str(data))
                self.assertIn("project:",str(data.get("fileOwners")),str(data)[:380])
                self.assertIn("localEdit",str(call("change_review","changed_symbols",diffMode="unstaged")))
                proc.stdin.close()
        self.assertFalse((self.home/"sdk-ran").exists())

    def test_subdir(self):
        sub=shutil.copytree(ROOT/"fixtures/cangjie/platform-save",self.root/"sub")
        path=sub/"src/main.cj"
        self.git("add",".")
        self.git("-c","user.name=Fixture","-c","user.email=test@example.invalid","commit","-qm","base")
        self.git("mv","sub/src/main.cj","sub/src/moved file.cj")
        path=sub/"src/moved file.cj"
        path.write_text(path.read_text()+"\npublic func added(): Unit {}\n")
        self.git("add",".")
        (sub/"cjpm.toml").rename(sub/"hidden")
        path.unlink()
        r=self.review("auto","staged",sub)
        self.assertEqual(r["language"],"cangjie")
        self.assertIn("added",str(r["changedSymbols"]))
        self.assertEqual(r["fileOwners"][0]["ownerKind"],"project")
        self.assertIn("src/moved file.cj",str(r["changedFiles"]))
        self.git("add","-u","--","sub/src")
        self.assertIn("src/main.cj",str(self.review("cangjie","staged",sub)["deletedFiles"]))

    def test_mixed_graph(self):
        shutil.copytree(ROOT/"fixtures/workspace/multi-project",self.root,dirs_exist_ok=True)
        (self.root/"Cargo.toml").write_text('[workspace]\nmembers=["rust-core"]\n')
        raw=sp.check_output([BIN,"workspace","--root",self.root],env=self.env)
        g=json.loads(raw)
        kinds=[e["kind"] for e in g["edges"]]
        self.assertNotIn("adjacent_to",kinds)
        self.assertIn("config_refs",kinds)
        self.assertIn("depends_on",kinds)
        self.assertIn("unsupported_boundary",kinds)
        print("mixed",len(raw),len(kinds),set(kinds))

    def test_filters_and_worktrees(self):
        root=self.root
        (root/"src").mkdir()
        (root/"Cargo.toml").write_text('[package]\nname="demo"\nversion="0.1.0"\n')
        p=root/"src/lib.rs"
        p.write_text("pub fn initial() {}\n")
        self.git("add",".")
        self.git("-c","user.name=Fixture","-c","user.email=test@example.invalid","commit","-qm","base")
        p.write_text("pub fn inIndex() {}\n")
        self.git("add","src")
        p.write_text("pub fn localEdit() {}\n")
        (root/".gitattributes").write_text("*.rs filter=mark diff=mark\n")
        for setting in ("filter.mark.clean","diff.mark.textconv","diff.external"):
            self.git("config",setting,'echo invoked >>"$HOME/marker"; cat')
        for mode,name in [("staged","inIndex"),("head","localEdit"),("unstaged","localEdit")]:
            report=self.review("rust",mode)
            self.assertIn(name,str(report["changedSymbols"]))
            self.assertFalse((self.home/"marker").exists())
        self.assertNotIn("localEdit",str(self.review("rust")))
        self.git("config","--unset","diff.external")
        self.git("config","--unset","filter.mark.clean")
        self.git("config","--unset","diff.mark.textconv")
        # 另一个根拥有相同相对路径与符号，缓存身份不能相同。
        other=self.home/"twin"
        other.mkdir()
        sp.check_call(["git","init","-q",other],env=self.env)
        (other/"src").mkdir()
        (other/"Cargo.toml").write_bytes((root/"Cargo.toml").read_bytes())
        (other/"src/lib.rs").write_text("pub fn inIndex() {}\n")
        sp.check_call(["git","-C",other,"add","."],env=self.env)
        self.assertNotEqual(self.review("rust")["sourceView"]["fingerprint"],
                            self.review("rust",root=other)["sourceView"]["fingerprint"])

    def test_conflict(self):
        # 索引冲突时不借工作树生成貌似完整的审查。
        p=self.root/"file.rs"
        p.write_text("fn sample() {}\n")
        self.git("add","file.rs")
        oid=sp.check_output(["git","-C",self.root,"rev-parse",":file.rs"],env=self.env,text=True).strip()
        sp.run(["git","-C",self.root,"update-index","--index-info"],env=self.env,text=True,check=True,
               input=f"0 {'0'*40}\tfile.rs\n100644 {oid} 2\tfile.rs\n100644 {oid} 3\tfile.rs\n")
        r=sp.run([BIN,"detect-changes","--root",self.root,"--scope","staged","--language","rust"],
                 env=self.env,capture_output=True,text=True)
        self.assertNotEqual(r.returncode,0)
        self.assertIn("index_snapshot_unavailable",r.stderr)

    def test_large_staged(self):
        shutil.copytree(ROOT/"fixtures/cangjie/platform-save",self.root,dirs_exist_ok=True)
        for i in range(501):
            (self.root/f"src/file{i}.cj").write_text(f"package platform_save\nfunc item{i}(): Unit {{}}\n")
        self.git("add",".")
        (self.root/"src/file500.cj").write_text("package platform_save\nfunc changed(): Unit {}\n")
        for repeat in range(2):
            start=time.monotonic()
            r=json.loads(sp.check_output([BIN,"detect-changes","--root",self.root,"--scope","staged",
                                          "--language","cangjie","--limit","1500"],env=self.env))
            print("502 staged",repeat,round((time.monotonic()-start)*1000),"ms",flush=True)
            names=[s["name"] for s in r["changedSymbols"]]
            self.assertIn("item500",names)
            self.assertNotIn("changed",names)
            self.assertFalse(r["possiblyTruncated"])

    def test_graph(self):
        for i in range(1,145):
            p=self.root/f"p{i}"
            (p/"src").mkdir(parents=True)
            (p/"cjpm.toml").write_text(f'[package]\nname="p{i}"\nversion="0.1.0"\n')
            (p/"src/main.cj").write_text(f"package p{i}\nfunc x(): Unit {{}}")
            if i in (10,50,144):
                with self.subTest(n=i):
                    start=time.monotonic()
                    cmd=[BIN,"workspace","--root",self.root]
                    if sys.platform=="darwin":
                        cmd=["/usr/bin/time","-l",*cmd]
                    proc=sp.run(cmd,env=self.env,capture_output=True,check=True)
                    raw=proc.stdout
                    rss=next((int(line.split()[0]) for line in proc.stderr.splitlines()
                              if b"maximum resident set size" in line),None)
                    ms=round((time.monotonic()-start)*1000,1)
                    g=json.loads(raw)
                    edges=g["edges"]
                    weak=sum(x["kind"]=="adjacent_to" for x in edges)
                    print(i,len(edges),weak,len(raw),ms,rss,flush=True)
                    ids={n["id"] for n in g["nodes"]}
                    self.assertTrue(all({e["source"],e["target"]}<=ids for e in edges))
                    self.assertEqual(weak,0)

if __name__=="__main__": unittest.main()
