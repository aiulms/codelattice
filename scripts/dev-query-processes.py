"""开发版多 MCP 对照。只创建临时副本和子进程，vmmap 各列按进程记录。"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import tempfile
import time

ROOT=Path(__file__).resolve().parents[1]
BIN=ROOT/"target/dev-queries/codelattice"


def project(home,tag,count=720):
    path=home/tag
    (path/"src").mkdir(parents=True)
    (path/"cjpm.toml").write_text('[package]\nname="demo"\nversion="0.1.0"\n')
    for i in range(6):
        body="package demo\n"
        if not i:
            body+=f"public func entry(): Unit {{ {tag}() }}\npublic func {tag}(): Unit {{}}\n"
        (path/f"src/f{i}.cj").write_text(body+"".join(f"func work{k}(): Unit {{}}\n" for k in range(i,count,6)))
    return path


def sample(pid):
    if not shutil.which("vmmap"):
        return {}
    out=sp.check_output(["vmmap","-summary",str(pid)],text=True)
    def mb(pattern):
        m=re.search(pattern+r"([0-9.]+)([KMGT])",out)
        return round(float(m[1])*1024**("KMGT".index(m[2])-1),2) if m else None
    return dict(foot=mb(r"Physical footprint:\s+"),peak=mb(r"Physical footprint \(peak\):\s+"),
        live=mb(r"DefaultMallocZone_\S+\s+(?:\S+\s+){5}"),
        libraryResident=mb(r"ReadOnly portion of Libraries:.*?resident="))


@contextmanager
def client(binary,home,i,**options):
    log=home/f"client{i}.log"
    env=dict(os.environ,HOME=str(home),CODELATTICE_CACHE_DIR=str(home/"cache"),
             CODELATTICE_MCP_DAILY="1",CODELATTICE_MCP_IDLE_SECONDS="4",
             CODELATTICE_CJ_REUSE_TRACE="1",RAYON_NUM_THREADS="1")
    for key in ["CODELATTICE_MCP_TOOLSET","CODELATTICE_CACHE","CODELATTICE_MCP_WRAPPER","CODELATTICE_ROOT"]:
        env.pop(key,None)
    env.update(options)
    with log.open("w") as err, sp.Popen([binary,"mcp"],env=env,stdin=sp.PIPE,stdout=sp.PIPE,stderr=err,text=True) as proc:
        def rpc(method,params):
            print(json.dumps(dict(jsonrpc="2.0",method=method,id=1,params=params)),file=proc.stdin,flush=True)
            return json.loads(proc.stdout.readline())["result"]
        try:
            rpc("initialize",dict(protocolVersion="2024-11-05",capabilities={},clientInfo={"name":"parallel","version":"1"}))
            print('{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}',file=proc.stdin,flush=True)
            assert len(rpc("tools/list",{})["tools"])==6

            def query(root,name):
                before=log.stat().st_size
                start=time.monotonic()
                args=dict(root=str(root),language="cangjie",mode="callees",name="entry",compact=True)
                response=rpc("tools/call",dict(name="codelattice_symbol",arguments=args))
                ms=round((time.monotonic()-start)*1000,1)
                data=json.loads(response["content"][0]["text"])
                assert [v["name"] for v in data["callees"]]==[name], str(data)[:300]
                trace=log.read_bytes()[before:].decode().splitlines()
                reuse=[json.loads(x[9:]) for x in trace if x.startswith("cj-reuse ")]
                return dict(ms=ms,decode=trace.count("cj-decode"),builds=len(reuse),
                            parsed=sum(v["parsedFiles"] for v in reuse))
            yield query,proc.pid
        finally:
            proc.stdin.close()


def bench(binary,n,mode):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        home=Path(tmp).resolve()
        roots=[project(home,f"marker{i}") for i in range(n if mode=="distinct" else 1)]
        clients=[stack.enter_context(client(binary,home,i)) for i in range(n)]
        def run(i):
            root=roots[i%len(roots)]
            return clients[i][0](root,root.name)
        def log(stage,results=None):
            mem=[sample(pid) for _,pid in clients]
            print(json.dumps(dict(n=n,mode=mode,stage=stage,results=results,memory=mem)),flush=True)
        log("start")
        with ThreadPoolExecutor(max_workers=n) as pool:
            def batch():
                return list(map(run,range(n))) if mode=="serial" else list(pool.map(run,range(n)))
            log("cold",batch())
            log("hot",batch())
            time.sleep(5.5)
            log("idle")
            log("resume",batch())


def verify(binary):
    with tempfile.TemporaryDirectory() as tmp:
        home=Path(tmp).resolve()
        alpha=project(home,"alpha",30)
        beta=project(home,"bravo",30)
        cache=home/"cache"
        with client(binary,home,0) as (a,_), client(binary,home,1) as (b,_):
            assert a(alpha,"alpha")["builds"]==1
            slot=next(cache.glob("cl-cache-*.json"))
            assert b(alpha,"alpha")["decode"]==1
            assert b(beta,"bravo")["builds"]==1
            other=next(p for p in cache.glob("cl-cache-*.json") if p!=slot)
            for old,new in [("alpha","delta"),("delta","alpha")]:
                path=alpha/"src/f0.cj"
                st=path.stat()
                path.write_text(path.read_text().replace(old,new))
                os.utime(path,ns=(st.st_atime_ns,st.st_mtime_ns))
                assert a(alpha,new)["parsed"]==1
                assert b(alpha,new)["builds"]==0
                b(beta,"bravo")
        print("same-size edits, rollback and separate roots OK")
        original=slot.read_bytes()
        for key,value in [("version","old"),("schema_version",0),("language","rust"),
                          ("cangjie_semantics_version",0),("root",str(beta))]:
            data=json.loads(original)
            data[key]=value
            slot.write_text(json.dumps(data,separators=(",",":")))
            with client(binary,home,2) as (query,_):
                assert query(alpha,"alpha")["builds"]==1,key
        for content in [other.read_bytes(),original[:len(original)//2]]:
            slot.write_bytes(content)
            with client(binary,home,2) as (query,_):
                assert query(alpha,"alpha")["builds"]==1
        print("version, schema, semantics, language, replaced root and truncated payload OK")
        with client(binary,home,2,CODELATTICE_CACHE="off") as (query,_):
            assert query(alpha,"alpha")["parsed"]==6
        with client(binary,home,2,CODELATTICE_CJ_COORDINATE="off") as (query,_):
            assert query(alpha,"alpha")["decode"]==2
        print("cache disabled and coordination disabled OK")
        if os.name=="posix":
            import fcntl
            import sys
            lock=slot.with_suffix(".lock")
            slot.unlink()
            # 独立临时写者持有同槽系统锁，落半份临时文件后直接退出，绝不触碰生产进程。
            code="""import fcntl,sys,os
with open(sys.argv[1],"a") as lock:
 fcntl.flock(lock,fcntl.LOCK_EX)
 with open(sys.argv[2],"wb") as f:
  f.write(b'{"schema_version":')
 os._exit(17)
"""
            temp=slot.with_name("."+slot.name+".interrupted.tmp")
            assert sp.run([sys.executable,"-c",code,lock,temp]).returncode==17
            with client(binary,home,3) as (query,_):
                assert query(alpha,"alpha")["builds"]==1
            slot.unlink()
            with lock.open("a") as f, client(binary,home,4) as (query,_):
                fcntl.flock(f,fcntl.LOCK_EX)
                blocked=query(alpha,"alpha")
                assert blocked["builds"]==1 and 480<=blocked["ms"]<4000,blocked
            with client(binary,home,5) as (query,_):
                assert query(alpha,"alpha")["decode"]==1
            print("aborted temporary writer, bounded wait and recovery OK",blocked)
        slot.unlink()
        with ExitStack() as stack:
            clients=[stack.enter_context(client(binary,home,i))[0] for i in range(4)]
            with ThreadPoolExecutor(max_workers=4) as pool:
                results=list(pool.map(lambda q:q(alpha,"alpha"),clients))
            assert sum(v["builds"] for v in results)==1,results
            assert sum(v["decode"] for v in results)==3,results
            print("cold race OK",results)
        def slots():
            return len(list((cache/"cj-files").glob("*/*.json")))
        before=slots()
        with client(binary,home,6) as (query,_):
            file=alpha/"src/f1.cj"
            for n in range(3):
                file=file.rename(file.with_name(f"moved{n}.cj"))
                assert query(alpha,"alpha")["parsed"]==1
            file.write_text(file.read_text()+"\nfunc lastEdit(): Unit {}\n")
            assert query(alpha,"alpha")["parsed"]==1
        print("file slots before/after three renames and one edit",before,slots())
        assert slots()==before+3


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,default=BIN)
    parser.add_argument("--counts",nargs="+",type=int,choices=[1,2,4],default=[1,2,4])
    parser.add_argument("--verify",action="store_true")
    args=parser.parse_args()
    if args.verify:
        verify(args.binary.resolve())
        raise SystemExit
    for count in args.counts:
        for mode in (["serial"] if count==1 else ["serial","parallel","distinct"]):
            bench(args.binary.resolve(),count,mode)
