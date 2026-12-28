#!/usr/bin/env python3
"""CodeLattice Web Observatory — 轻量解耦本地服务（observatory-v1）。

- 仅使用 Python 3 标准库，仅绑定 127.0.0.1。
- 100% 解耦 `codelattice mcp`：只以低优先级 (`nice -n 10`) 一次性子进程调用
  `analyze` / `analyze-workspace` / `detect-changes`，从不启动或触碰 MCP / 旧 webui-runner。
- 快照原子发布（`.tmp.<pid>.<uuid>` -> 校验 JSON -> `os.replace` -> 原子更新 `index.json`），
  所有产物只写入服务自身 snapshot_dir，绝不写入被分析目标仓库（除被分析仓库恰好是本仓默认快照目录外）。
"""

import argparse
from collections import deque
from concurrent.futures import ThreadPoolExecutor, as_completed
import http.server
import json
import math
import os
import re
import shutil
import signal
import socketserver
import subprocess
import sys
import threading
import time
import urllib.parse
import uuid
import webbrowser
from datetime import datetime, timezone
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
HOST = "127.0.0.1"
DEFAULT_PORT = 8787
VERSION = "observatory-v1"
DEFAULT_ANALYZE_TIMEOUT = 300.0
DETECT_CHANGES_TIMEOUT = 90
MAX_BODY_BYTES = 2 * 1024 * 1024
MAX_SOURCE_BYTES = 2 * 1024 * 1024

SAFE_ID_RE = re.compile(r"^[a-zA-Z0-9._-]+$")
SUPPORTED_LANGUAGES = [
    "auto", "rust", "cangjie", "typescript", "javascript",
    "arkts", "c", "cpp", "python", "shell", "objc",
]
ANALYZE_LANGUAGES = set(SUPPORTED_LANGUAGES)
DETECT_SCOPES = {"all", "staged", "unstaged", "working-tree", "head"}

# 语言探测 marker 顺序即优先级：避免 package.json 抢先于 tsconfig / Cargo 等更明确标记
LANG_MARKERS = [
    ("Cargo.toml", "rust"),
    ("cjpm.toml", "cangjie"),
    ("oh-package.json5", "arkts"),
    ("build-profile.json5", "arkts"),
    ("tsconfig.json", "typescript"),
    ("pyproject.toml", "python"),
    ("setup.py", "python"),
    ("requirements.txt", "python"),
    ("CMakeLists.txt", "cpp"),
    ("compile_commands.json", "cpp"),
    ("Makefile", "cpp"),
    ("package.json", "javascript"),
]
EXT_LANG = {
    ".rs": "rust",
    ".cj": "cangjie",
    ".ets": "arkts",
    ".ts": "typescript", ".tsx": "typescript",
    ".js": "javascript", ".jsx": "javascript", ".mjs": "javascript", ".cjs": "javascript",
    ".py": "python",
    ".sh": "shell", ".bash": "shell", ".zsh": "shell",
    ".c": "c",
    ".cpp": "cpp", ".cc": "cpp", ".cxx": "cpp", ".hpp": "cpp", ".hh": "cpp",
    ".m": "objc",
}
FS_SKIP_DIRS = {"node_modules", "target", "vendor", "dist", "build", "__pycache__", ".venv", "venv"}

# 全图蒸馏配额：主星环 <= 3,200 节点 / 18,000 关系边；搜索目录在 3,200–5,000 区间
MAX_GRAPH_NODES = 3200
MAX_GRAPH_EDGES = 18000
EXPLORE_SYMBOLS_LIMIT = 4000
ADJ_TOP_PER_DIR = 40
FLAT_PREFIX_MIN_FILES = 5
SRC_CONTAINER_DIRS = {"src", "lib", "include"}
TOP_PKG_DIRS = {
    "crates", "packages", "apps", "modules", "libs",
    "runtime", "labs", "examples", "services", "plugins", "projects", "repos", "components",
}
ID_PATH_EXTS = (
    ".rs", ".cj", ".py", ".ts", ".tsx", ".ets", ".js", ".jsx",
    ".c", ".cpp", ".h", ".hpp", ".m", ".mm", ".sh",
)
NEIGHBORS_MAX_HOP2_NODES = 300
NEIGHBORS_MAX_HOP2_EDGES = 1200

MIME_TYPES = {
    ".html": "text/html; charset=utf-8",
    ".htm": "text/html; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".mjs": "text/javascript; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".map": "application/json; charset=utf-8",
    ".svg": "image/svg+xml",
    ".png": "image/png",
    ".jpg": "image/jpeg",
    ".jpeg": "image/jpeg",
    ".gif": "image/gif",
    ".webp": "image/webp",
    ".ico": "image/x-icon",
    ".woff": "font/woff",
    ".woff2": "font/woff2",
    ".ttf": "font/ttf",
    ".wasm": "application/wasm",
    ".txt": "text/plain; charset=utf-8",
}


def ok(data=None):
    return {"success": True, "data": {} if data is None else data, "error": None}


def err(msg, hint=""):
    return {"success": False, "data": None, "error": str(msg), "hint": hint or ""}


def now_iso():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def parse_iso_epoch(value, fallback=0.0):
    """把 ISO-8601 时间解析为 epoch 秒；失败时返回 fallback。"""
    if not isinstance(value, str) or not value.strip():
        return fallback
    s = value.strip()
    try:
        if s.endswith("Z"):
            s = s[:-1] + "+00:00"
        dt = datetime.fromisoformat(s)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt.timestamp()
    except Exception:
        return fallback


def is_valid_id(value):
    """严格校验快照/任务 ID：字符白名单 + 禁止 `..` 路径穿越。"""
    if not isinstance(value, str) or not value:
        return False
    if value in (".", "..") or ".." in value or "/" in value or "\\" in value:
        return False
    return bool(SAFE_ID_RE.match(value))


def is_executable_file(path):
    return bool(path) and os.path.isfile(path) and os.access(path, os.X_OK)


def find_codelattice_bin(explicit=None, repo_root=REPO_ROOT):
    """按冻结顺序解析 codelattice 二进制；显式 `--bin` 可执行时优先。"""
    candidates = []
    if explicit:
        candidates.append(os.path.abspath(os.path.expanduser(str(explicit))))
    env_bin = os.environ.get("CODELATTICE_BIN")
    if env_bin:
        candidates.append(os.path.abspath(os.path.expanduser(env_bin)))
    repo = Path(repo_root)
    candidates.append(str(repo / "target" / "release" / "codelattice"))
    candidates.append(str(repo / "target" / "debug" / "codelattice"))
    candidates.append(str(Path.home() / "Desktop" / "CodeLattice-Tool" / "bin" / "codelattice"))
    which_bin = shutil.which("codelattice")
    if which_bin:
        candidates.append(which_bin)

    if explicit and not is_executable_file(candidates[0]):
        sys.stderr.write(f"[observatory] 警告：--bin 指定的路径不可执行，继续自动探测: {candidates[0]}\n")
    for p in candidates:
        if is_executable_file(p):
            return str(Path(p).absolute())
    return None


def nice_prefix():
    """POSIX 下用 nice -n 10 降低优先级，避免抢占后台 Agent MCP 进程 CPU。"""
    if os.name == "posix" and shutil.which("nice"):
        return ["nice", "-n", "10"]
    return []


def safe_unlink(path):
    if not path:
        return
    try:
        if os.path.isfile(path) or os.path.islink(path):
            os.unlink(path)
    except OSError:
        pass


def _atomic_write_json(directory, payload):
    """在目标目录内写 `.tmp.<pid>.<uuid>` 后 os.replace，避免半写 JSON。"""
    os.makedirs(directory, exist_ok=True)
    tmp_path = os.path.join(directory, f".tmp.{os.getpid()}.{uuid.uuid4().hex}")
    try:
        with open(tmp_path, "w", encoding="utf-8") as f:
            json.dump(payload, f, ensure_ascii=False, indent=2)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_path, os.path.join(directory, "index.json"))
    finally:
        safe_unlink(tmp_path)


def detect_languages_in_dir(path, max_entries=400):
    """通过清单 marker 与文件扩展名给出语言提示（只读文件名，不读源码内容）。"""
    try:
        names = os.listdir(path)[:max_entries]
    except OSError:
        return []
    name_set = set(names)
    langs = []
    has_tsconfig = "tsconfig.json" in name_set
    for marker, lang in LANG_MARKERS:
        if marker in name_set:
            if marker == "package.json" and has_tsconfig:
                continue  # tsconfig 已给出 typescript
            if lang not in langs:
                langs.append(lang)
    if not langs:
        for name in names:
            ext = os.path.splitext(name)[1].lower()
            lang = EXT_LANG.get(ext)
            if lang and lang not in langs:
                langs.append(lang)
    return langs


def detect_primary_language(root):
    """为 `language == auto` 解析具体语言；多语言无明显主语言时回退 CLI 原生 `auto`。"""
    root_langs = detect_languages_in_dir(root)
    if root_langs:
        return root_langs[0]
    found = []
    try:
        children = sorted(os.listdir(root))
    except OSError:
        return "auto"
    for name in children:
        if name.startswith(".") or name in FS_SKIP_DIRS:
            continue
        sub = os.path.join(root, name)
        if not os.path.isdir(sub):
            continue
        for lang in detect_languages_in_dir(sub):
            if lang not in found:
                found.append(lang)
    if len(found) == 1:
        return found[0]
    # 已实测当前 codelattice CLI `detect-changes --language` 原生支持 `auto`（默认即 auto）
    return "auto"


def is_git_repo_dir(root):
    """向上查找 .git（目录或 worktree 文件），避免为目标子目录误判。"""
    cur = os.path.abspath(root)
    while True:
        if os.path.exists(os.path.join(cur, ".git")):
            return True
        parent = os.path.dirname(cur)
        if parent == cur:
            return False
        cur = parent


def terminate_process(proc, grace_sec=5.0):
    """先 terminate（必要时升级为 kill），确保子进程被回收不遗留后台孤儿进程。"""
    if proc is None:
        return
    try:
        if proc.poll() is not None:
            return
    except Exception:
        return
    try:
        proc.terminate()
    except (ProcessLookupError, PermissionError, OSError):
        pass
    if os.name == "posix":
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except (ProcessLookupError, PermissionError, OSError):
            pass
    try:
        proc.wait(timeout=grace_sec)
        return
    except Exception:
        pass
    try:
        proc.kill()
    except (ProcessLookupError, PermissionError, OSError):
        pass
    if os.name == "posix":
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError, OSError):
            pass
    try:
        proc.wait(timeout=5)
    except Exception:
        pass


def extract_embedded_json(text):
    """从 `错误：... {json}` 形式 stderr 中提取结构化错误 JSON。"""
    if not text:
        return None
    start = text.find("{")
    while start != -1:
        try:
            obj, _ = json.JSONDecoder().raw_decode(text[start:])
            if isinstance(obj, dict):
                return obj
        except Exception:
            pass
        start = text.find("{", start + 1)
    return None


# ── 全图蒸馏（raw analyze --format json -> webui.snapshot.v1）─────────────────

def _round_conf(value):
    """置信度规整到 4 位小数，避免 f32 序列化噪声（0.64999997）撑大 JSON。"""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    return round(float(value), 4)


def normalize_edge_kind(raw_kind):
    """统一 Rust (`type: CALLS/...`) 与仓颉等 (`kind: calls/...`) 边类型为 webui.snapshot.v1 词表。"""
    k = str(raw_kind or "")
    if k in ("CALLS", "calls"):
        return "calls"
    if k in ("IMPORTS", "imports"):
        return "imports"
    if k in ("DEFINES", "defines"):
        return "defines"
    if k in ("ownsSource", "OWNS_SOURCE", "containsPackage", "CONTAINS_PACKAGE", "owns"):
        return "owns"
    # ACCESSES / uses / HAS_PARENT / DESIGNATION 等全部归入 related（前端 RELATION_KINDS 可识别）
    return "related"


def _raw_rel_node_kind(n):
    """原始节点分类：symbol / file / package / diagnostic（主星环跳过诊断）/ other。"""
    raw_kind = str(n.get("kind") or "")
    label = str(n.get("label") or "")
    nid = str(n.get("id") or "")
    props = n.get("properties") if isinstance(n.get("properties"), dict) else {}
    if raw_kind in ("sourceFile", "source-file", "file") or label == "source-file":
        return "file"
    if raw_kind in ("diagnostic", "diagnostics", "risk") or label == "diagnostic":
        return "diagnostic"
    if raw_kind == "symbol" or label == "symbol":
        return "symbol"
    if nid.startswith(("sym:", "symbol:", "py:sym:")) and props:
        return "symbol"
    if raw_kind in ("package", "target", "module", "repository", "repo") or label in (
        "package", "target", "module", "repository",
    ):
        return "package"
    return "other"


def _flatten_raw_edges(graph_raw):
    """edges 正常为 list；少数 schema 按类型分桶成 dict 时拍平。"""
    edges = graph_raw.get("edges")
    if isinstance(edges, list):
        return edges
    if isinstance(edges, dict):
        out = []
        for bucket in edges.values():
            if isinstance(bucket, list):
                out.extend(bucket)
        return out
    return []


def _norm_rel_path(fp, root=""):
    if not isinstance(fp, str):
        return ""
    fp = fp.strip().replace("\\", "/")
    r = (root or "").rstrip("/")
    if r and fp.startswith(r + "/"):
        fp = fp[len(r) + 1:]
    while fp.startswith("./"):
        fp = fp[2:]
    return "" if fp in (".", "?") else fp


def _path_from_node_id(nid):
    """从 `sym:<file>:...` / `py:sym:<file>:...` / `c:src:...` 等 id 中还原内嵌文件路径。"""
    if nid.startswith("sym:"):
        parts = nid[4:].split(":")
        if len(parts) >= 3:
            cand = ":".join(parts[:-2])
            if "/" in cand or cand.endswith(ID_PATH_EXTS):
                return cand
    if ":" in nid:
        for part in nid.split(":"):
            if part.endswith(ID_PATH_EXTS) and ("/" in part or "." in part):
                return part
    return ""


def _file_path_of(cat, n, props, root):
    for key in ("sourcePath", "path", "file"):
        v = props.get(key)
        if isinstance(v, str) and v.strip():
            return _norm_rel_path(v, root)
    label = n.get("label")
    if cat == "file" and isinstance(label, str) and label and label != "source-file":
        if "/" in label or "." in label:
            return _norm_rel_path(label, root)
    nid = str(n.get("id") or "")
    if nid.startswith("file:"):
        return _norm_rel_path(nid[5:], root)
    if nid.startswith("py:src:"):
        return _norm_rel_path(nid[7:], root)
    # 符号兜底：properties 缺失 sourcePath（如部分 Python / C）时从 id 还原
    if cat == "symbol":
        return _norm_rel_path(_path_from_node_id(nid), root)
    return ""


def _line_of(props, keys):
    for k in keys:
        v = props.get(k)
        if isinstance(v, (int, float)) and not isinstance(v, bool) and v > 0:
            return int(v)
    return None


def _is_ffi_symbol(props, sym_kind, fp):
    if props.get("abiMarker"):
        return True
    mods = props.get("declaredModifiers")
    if isinstance(mods, list):
        for m in mods:
            if isinstance(m, str) and ("@C" in m or "foreign" in m.lower() or "extern" in m.lower()):
                return True
    elif isinstance(mods, str) and ("@C" in mods or "extern" in mods.lower()):
        return True
    if str(sym_kind).lower() in ("ffi", "extern"):
        return True
    return fp.endswith((".h", ".hpp")) if fp else False


def _build_module_resolver(file_paths):
    """真实架构模块归属：子目录优先；扁平 src/ 按 >=5 文件共享的词干前缀聚类。"""
    two_counts = {}
    one_counts = {}
    flat_prefixes = {}
    for fp in file_paths:
        segs = [s for s in str(fp).split("/") if s]
        if len(segs) == 2 and segs[0] in SRC_CONTAINER_DIRS:
            stem = os.path.splitext(segs[1])[0]
            toks = [t for t in stem.split("_") if t]
            p2 = "_".join(toks[:2]) if len(toks) >= 2 else None
            p1 = toks[0] if len(toks) >= 2 else None
            flat_prefixes[segs[1]] = (p2, p1)
            if p2:
                two_counts[p2] = two_counts.get(p2, 0) + 1
    strong_two = {k for k, c in two_counts.items() if c >= FLAT_PREFIX_MIN_FILES}
    for name, (p2, p1) in flat_prefixes.items():
        if p2 in strong_two or not p1:
            continue
        one_counts[p1] = one_counts.get(p1, 0) + 1
    strong_one = {k for k, c in one_counts.items() if c >= FLAT_PREFIX_MIN_FILES}

    def resolve(fp):
        if not fp:
            return None
        segs = [s for s in fp.split("/") if s and s != "."]
        dirs = segs[:-1]
        if not dirs:
            return "(root)"
        top = dirs[0]
        if top in TOP_PKG_DIRS and len(dirs) >= 2:
            return dirs[1]
        if top in SRC_CONTAINER_DIRS:
            if len(dirs) >= 2:
                return dirs[1]
            toks = [t for t in os.path.splitext(segs[-1])[0].split("_") if t]
            if len(toks) >= 2:
                p2 = "_".join(toks[:2])
                if p2 in strong_two:
                    return p2
                if toks[0] in strong_one:
                    return toks[0]
            return top
        # shared_operation_core/src/... -> shared_operation_core；tests/... -> tests
        return top

    return resolve


def _waterfill_quotas(items, total, floor_fn, weight_fn):
    """带模块保底与容量上限的水位配额分配；严格保证 sum(quota) <= total。"""
    keys = sorted(items.keys())
    quota = {k: min(len(items[k]), floor_fn(k, items[k])) for k in keys}
    assigned = sum(quota.values())
    if assigned > total:
        # 多项目大工作区模块极多时按比例缩放保底配额，而不是直接归零
        scale = total / float(assigned) if assigned > 0 else 0.0
        quota = {k: min(len(items[k]), max(1, int(quota[k] * scale))) for k in keys}
        assigned = sum(quota.values())
        if assigned > total:
            quota = {k: 0 for k in keys}
            assigned = 0
    while assigned < total:
        open_keys = [k for k in keys if quota[k] < len(items[k])]
        if not open_keys:
            break
        w_sum = sum(max(weight_fn(k, items[k]), 1e-6) for k in open_keys)
        rem = total - assigned
        gave = 0
        for k in open_keys:
            if assigned + gave >= total:
                break
            cap_left = len(items[k]) - quota[k]
            add = min(cap_left, int(rem * max(weight_fn(k, items[k]), 1e-6) / w_sum))
            if add > 0:
                quota[k] += add
                gave += add
        assigned += gave
        if gave == 0:
            for k in open_keys:
                if assigned >= total:
                    break
                quota[k] += 1
                assigned += 1
    return quota


def is_raw_full_graph(data):
    """判定 CLI stdout 是否为未截断的原始全图 JSON（而非 webui-snapshot 或错误负载）。"""
    if not isinstance(data, dict) or data.get("schemaVersion") == "webui.snapshot.v1":
        return False
    g = data.get("graph")
    if not isinstance(g, dict):
        return False
    nodes = g.get("nodes")
    edges = g.get("edges")
    if not isinstance(nodes, (list, dict)) or not isinstance(edges, (list, dict)):
        return False
    node_list = nodes if isinstance(nodes, list) else []
    edge_list = _flatten_raw_edges(g)
    for n in node_list[:20]:
        if isinstance(n, dict) and "properties" in n:
            return True
    for e in edge_list[:20]:
        if isinstance(e, dict) and ("type" in e or "sourceId" in e):
            return True
    return not node_list


def _distilled_graph_node(nid, info, default_lang):
    """构造兼容 webui.snapshot.v1 的精简节点（剥离 AST 大字段，控制单节点体积）。"""
    gn = {
        "id": nid,
        "kind": info["kind"],
        "label": info["name"] if info["kind"] == "symbol" else (info["file"] or info["name"]),
        "file": info["file"],
    }
    if info.get("line"):
        gn["line"] = info["line"]
    if info.get("vis"):
        gn["visibility"] = info["vis"]
    mp = info.get("modulePathProp") or ""
    if not mp and info.get("m") and not info["m"].startswith("("):
        f = info["file"] or ""
        m = info["m"]
        # 扁平 src/ 文件补充 src::<arch_module>，使前端 deriveRawBucket 也能切出真实语义扇区
        if f.startswith("src/") and f.count("/") == 1 and m != "src":
            mp = f"src::{m}"
    if mp:
        gn["modulePath"] = mp
    if info.get("lang") and (info["lang"] != default_lang or info.get("kind") == "symbol"):
        gn["language"] = info["lang"]
    if info.get("kind") == "symbol":
        gn["ffi"] = bool(info.get("ffi"))
        dw = info.get("depWeight")
        if isinstance(dw, (int, float)) and dw > 0:
            # B4 传递反向依赖权重：同步透出到所属模块的核心符号节点并抬升 importance
            gn["depWeight"] = dw
            gn["transitiveDependents"] = int(info.get("transitiveDependents") or 0)
            gn["importance"] = round(info.get("callIn", 0) * 2 + info.get("callOut", 0) + dw * 100, 2)
    return gn


def _scan_workspace_manifest_deps(root):
    """只读扫描工作区兄弟子项目的 cjpm.toml / Cargo.toml / package.json 依赖名与 path 依赖（不执行任何命令）。"""
    if not root or not isinstance(root, str) or root.startswith("<"):
        return []
    root_real = os.path.realpath(root)
    if not os.path.isdir(root_real):
        return []
    cand_dirs = []
    try:
        lvl1 = sorted(os.listdir(root_real))[:160]
    except OSError:
        return []
    for name in lvl1:
        if name.startswith(".") or name in FS_SKIP_DIRS:
            continue
        p = os.path.join(root_real, name)
        if not os.path.isdir(p):
            continue
        cand_dirs.append(p)
        if name in TOP_PKG_DIRS:
            try:
                for sub in sorted(os.listdir(p))[:80]:
                    if sub.startswith(".") or sub in FS_SKIP_DIRS:
                        continue
                    sp = os.path.join(p, sub)
                    if os.path.isdir(sp):
                        cand_dirs.append(sp)
            except OSError:
                pass

    out = []
    for pdir in cand_dirs[:200]:
        pdir_real = os.path.realpath(pdir)
        base = os.path.basename(pdir.rstrip("/\\")) or "root"
        name, deps, dep_paths = "", set(), set()

        def read_toml_simple(fp):
            nonlocal name
            section = ""
            try:
                with open(fp, "r", encoding="utf-8") as f:
                    for raw_ln in f:
                        ln = raw_ln.strip()
                        if not ln or ln.startswith("#"):
                            continue
                        if ln.startswith("["):
                            section = ln.strip("[]").strip().lower()
                            continue
                        m = re.match(r"^([A-Za-z0-9_.-]+|\"[^\"]+\"|'[^']+')\s*=\s*(.+)$", ln)
                        if not m:
                            continue
                        key = m.group(1).strip("\"'")
                        val = m.group(2)
                        if key == "name" and not name and (section in ("", "package") or section.endswith(".package")):
                            sm = re.search(r'"([^"]+)"', val) or re.search(r"'([^']+)'", val)
                            if sm:
                                name = sm.group(1)
                        if "dependenc" in section or section == "deps":
                            deps.add(key)
                            pm = re.search(r"\bpackage\s*=\s*[\"']([^\"']+)[\"']", val)
                            if pm:
                                deps.add(pm.group(1))
                            rm = re.search(r"\bpath\s*=\s*[\"']([^\"']+)[\"']", val)
                            if rm:
                                dep_paths.add(os.path.realpath(os.path.join(pdir_real, rm.group(1))))
            except (OSError, UnicodeDecodeError):
                pass

        has_manifest = False
        for mf in ("cjpm.toml", "Cargo.toml"):
            fp = os.path.join(pdir, mf)
            if os.path.isfile(fp):
                has_manifest = True
                read_toml_simple(fp)
        pj_path = os.path.join(pdir, "package.json")
        if os.path.isfile(pj_path):
            has_manifest = True
            try:
                with open(pj_path, "r", encoding="utf-8") as f:
                    pj = json.load(f)
                if isinstance(pj, dict):
                    if isinstance(pj.get("name"), str) and pj["name"]:
                        name = name or pj["name"]
                    for dk in ("dependencies", "devDependencies", "peerDependencies"):
                        sub = pj.get(dk)
                        if isinstance(sub, dict):
                            deps.update(str(k) for k in sub.keys() if k)
            except (OSError, ValueError):
                pass
        if has_manifest:
            out.append({
                "dir": pdir_real,
                "relDir": os.path.relpath(pdir_real, root_real).replace(os.sep, "/"),
                "base": base, "name": name or base,
                "deps": sorted(deps), "depPaths": sorted(dep_paths),
            })
    return out


def _compute_module_dep_stats(mod_keys, dep_adj):
    """对每个模块沿反向依赖图（谁依赖了它）BFS，算直接/传递依赖数并用 log1p(trans) 归一化 depWeight。"""
    rev = {m: set() for m in mod_keys}
    for src, dsts in dep_adj.items():
        for dst in dsts:
            if src != dst and dst in rev:
                rev[dst].add(src)
    raw = {}
    max_trans = 0
    for m in mod_keys:
        seen = {m}
        dq = deque([m])
        while dq:
            u = dq.popleft()
            for dep in rev.get(u, ()):
                if dep not in seen:
                    seen.add(dep)
                    dq.append(dep)
        direct = len(rev.get(m, ()))
        trans = max(0, len(seen) - 1)
        raw[m] = (direct, trans)
        if trans > max_trans:
            max_trans = trans
    denom = math.log1p(max_trans) if max_trans > 0 else 0.0
    stats = {}
    for m in mod_keys:
        direct, trans = raw[m]
        w = round(math.log1p(trans) / denom, 4) if denom > 0 else 0.0
        stats[m] = {"direct": direct, "trans": trans, "weight": w}
    return stats


def distill_full_graph(raw, root="", language="auto", redact_root=False,
                       languages=None, workspace_mode=False, extra_limitations=None):
    """将 `analyze --format json --profile full` 的完整未截断图蒸馏为标准 webui.snapshot.v1。

    返回 `(snapshot_dict, adj_dict_or_None)`；snapshot 内 graph 做模块分层抽样（<=3200 节点），
    而 summary / moduleGraph / insights / explore 计数均基于全量未截断仓库实算。
    多项目工作区模式下按项目/模块公平分配配额，并强制产出全量 `.adj.json` 索引支撑全仓搜索。
    """
    graph_raw = raw.get("graph") if isinstance(raw.get("graph"), dict) else {}
    raw_nodes = graph_raw.get("nodes") if isinstance(graph_raw.get("nodes"), list) else []
    raw_edges = _flatten_raw_edges(graph_raw)
    raw_summary = raw.get("summary") if isinstance(raw.get("summary"), dict) else {}
    raw_lang = raw.get("language") if isinstance(raw.get("language"), str) and raw.get("language") != "auto" else ""
    default_lang = raw_lang or (language if language != "auto" else "")

    # 1. 收集真实节点（按 id 去重；诊断与其他非代码节点不进主图）
    collected = {}
    for n in raw_nodes:
        if not isinstance(n, dict):
            continue
        nid = n.get("id")
        if not isinstance(nid, str) or not nid or nid in collected:
            continue
        cat = _raw_rel_node_kind(n)
        if cat in ("diagnostic", "other"):
            continue
        props = n.get("properties") if isinstance(n.get("properties"), dict) else {}
        collected[nid] = (cat, n, props)

    file_path_by_id = {}
    for nid, (cat, n, props) in collected.items():
        if cat == "file":
            file_path_by_id[nid] = _file_path_of(cat, n, props, root)

    # defines 边（file -> sym）用于补全未写 sourcePath 的语言（Python / C / 部分 FFI 符号）
    defined_file = {}
    for e in raw_edges:
        if not isinstance(e, dict):
            continue
        raw_t = e.get("type") if e.get("type") is not None else e.get("kind")
        if normalize_edge_kind(raw_t) != "defines":
            continue
        s = e.get("source") if e.get("source") is not None else e.get("sourceId")
        t = e.get("target") if e.get("target") is not None else e.get("targetId")
        if s in file_path_by_id and collected.get(t, (None,))[0] == "symbol":
            defined_file.setdefault(t, file_path_by_id[s])
        elif t in file_path_by_id and collected.get(s, (None,))[0] == "symbol":
            defined_file.setdefault(s, file_path_by_id[t])

    sym_recs = {}
    file_recs = {}
    pkg_recs = {}
    for nid, (cat, n, props) in collected.items():
        if cat == "symbol":
            fp = (
                _file_path_of("symbol", n, props, root)
                or _norm_rel_path(defined_file.get(nid, ""), root)
                or _norm_rel_path(_path_from_node_id(nid), root)
            )
            label = str(n.get("label") or "")
            name = props.get("name") if isinstance(props.get("name"), str) and props.get("name") else ""
            if not name and label and label != "symbol":
                name = label
            if not name:
                name = nid.split("::")[-1].split(":")[-1]
            skind = props.get("symbolKind")
            if not (isinstance(skind, str) and skind):
                pk = props.get("kind")
                skind = pk if isinstance(pk, str) and pk not in ("symbol", "sourceFile") else "symbol"
            vis = props.get("visibility") if isinstance(props.get("visibility"), str) else ""
            if not vis and props.get("isPub") is True:
                vis = "public"
            line = _line_of(props, ("lineStart", "line", "startLine"))
            end_line = _line_of(props, ("lineEnd", "endLine")) or line
            sym_recs[nid] = {
                "id": nid, "kind": "symbol", "name": name, "file": fp,
                "line": line, "endLine": end_line, "vis": vis, "skind": skind,
                "lang": _lang_for_path(fp, default_lang),
                "modulePathProp": props.get("modulePath") if isinstance(props.get("modulePath"), str) else "",
                "ffi": _is_ffi_symbol(props, skind, fp),
                "exported": vis in ("public", "pub") or props.get("isPub") is True,
            }
        elif cat == "file":
            fp = file_path_by_id.get(nid, "")
            file_recs[nid] = {
                "id": nid, "kind": "file", "name": fp.split("/")[-1] if fp else nid,
                "file": fp, "line": None, "lang": _lang_for_path(fp, default_lang), "m": None,
            }
        elif cat == "package":
            label = props.get("name") if isinstance(props.get("name"), str) and props.get("name") else str(n.get("label") or nid)
            pkg_recs[nid] = {"id": nid, "kind": "package", "name": label, "file": "", "line": None, "lang": ""}

    resolve_mod = _build_module_resolver(
        {r["file"] for r in file_recs.values() if r["file"]}
        | {r["file"] for r in sym_recs.values() if r["file"]}
    )
    for r in sym_recs.values():
        r["m"] = resolve_mod(r["file"]) if r["file"] else None
    for r in file_recs.values():
        r["m"] = resolve_mod(r["file"]) if r["file"] else None

    # 2. 归一化边：跳过诊断/悬空端点与自环；同源同目标同关系按 relationKey 口径合并保留最高置信度
    unique_edges = {}
    for e in raw_edges:
        if not isinstance(e, dict):
            continue
        s = e.get("source") if e.get("source") is not None else e.get("sourceId")
        t = e.get("target") if e.get("target") is not None else e.get("targetId")
        if not isinstance(s, str) or not isinstance(t, str) or s == t:
            continue
        if s not in collected or t not in collected:
            continue
        raw_t = e.get("type") if e.get("type") is not None else e.get("kind")
        ek = normalize_edge_kind(raw_t)
        pr = e.get("properties") if isinstance(e.get("properties"), dict) else {}
        conf = _round_conf(pr.get("confidence"))
        reason = str(pr.get("reason") or "")[:100]
        key = (s, t, ek)
        prev = unique_edges.get(key)
        if prev is None or (conf if conf is not None else -1.0) > (prev[0] if prev[0] is not None else -1.0):
            unique_edges[key] = (conf, reason)

    # 3. 全量图（22,689 符号级）真实度数、跨模块桥接、邻接表
    call_in = {}
    call_out = {}
    cross_call = {}
    rel_deg = {}
    file_def_count = {}
    out_calls = {}
    in_calls = {}
    for (s, t, ek), _ in unique_edges.items():
        if ek == "defines":
            file_def_count[s] = file_def_count.get(s, 0) + 1
        if ek not in ("calls", "imports", "related"):
            continue
        rel_deg[s] = rel_deg.get(s, 0) + 1
        rel_deg[t] = rel_deg.get(t, 0) + 1
        if ek == "calls":
            call_out[s] = call_out.get(s, 0) + 1
            call_in[t] = call_in.get(t, 0) + 1
            if s in sym_recs and t in sym_recs:
                out_calls.setdefault(s, []).append(t)
                in_calls.setdefault(t, []).append(s)
                ms, mt = sym_recs[s]["m"], sym_recs[t]["m"]
                if ms and mt and ms != mt:
                    cross_call[s] = cross_call.get(s, 0) + 1
                    cross_call[t] = cross_call.get(t, 0) + 1

    def _counter_get(d, k):
        return d.get(k, 0)

    true_symbol_count = raw_summary["symbolCount"] if isinstance(raw_summary.get("symbolCount"), int) else len(sym_recs)
    true_file_count = raw_summary["sourceFileCount"] if isinstance(raw_summary.get("sourceFileCount"), int) else len(file_recs)
    true_edge_count = raw_summary["edgeCount"] if isinstance(raw_summary.get("edgeCount"), int) else len(unique_edges)
    true_call_edge_count = (
        raw_summary["callEdgeCount"] if isinstance(raw_summary.get("callEdgeCount"), int)
        else sum(call_out.values())
    )
    true_node_count = (
        raw_summary["nodeCount"] if isinstance(raw_summary.get("nodeCount"), int)
        else (len(sym_recs) + len(file_recs) + len(pkg_recs))
    )
    true_pkg_count = raw_summary["packageCount"] if isinstance(raw_summary.get("packageCount"), int) else len(pkg_recs)

    total_sf = len(sym_recs) + len(file_recs)
    is_truncated = total_sf > MAX_GRAPH_NODES

    def node_m(nid):
        r = sym_recs.get(nid) or file_recs.get(nid) or {}
        return r.get("m")

    # B4 模块/项目传递反向依赖：基于全量跨模块 calls/imports 边（A -> B 表示 A 依赖 B）+ 工作区 manifest 依赖
    mod_keys = {r["m"] for r in sym_recs.values() if r.get("m")} | {r["m"] for r in file_recs.values() if r.get("m")}
    dep_adj = {m: set() for m in mod_keys}
    nm_all = {r["id"]: r["m"] for r in list(sym_recs.values()) + list(file_recs.values()) if r.get("m")}
    for (s, t, ek) in unique_edges.keys():
        if ek not in ("calls", "imports"):
            continue
        ms, mt = nm_all.get(s), nm_all.get(t)
        if ms and mt and ms != mt and ms in dep_adj and mt in dep_adj:
            dep_adj[ms].add(mt)

    manifest_dep_pairs = set()
    extra_proj_mods = {}
    if workspace_mode and root:
        projs = _scan_workspace_manifest_deps(root)
        by_dir = {p["dir"]: p for p in projs}
        name_map = {}
        for p in projs:
            for nm in {p["name"], p["base"]}:
                for k in (nm.lower(), nm.lower().replace("-", "_")):
                    name_map.setdefault(k, {})[p["dir"]] = p
        proj_mid = {}
        for p in projs:
            mid = None
            for cand in (p["base"], p["name"], p["relDir"]):
                if cand and cand in mod_keys:
                    mid = cand
                    break
            if mid is None:
                for mk in sorted(mod_keys):
                    if p["relDir"].endswith("/" + mk):
                        mid = mk
                        break
            if mid is None:
                mid = p["base"]
                extra_proj_mods[mid] = p
            if mid not in dep_adj:
                dep_adj[mid] = set()
            proj_mid[p["dir"]] = mid

        for p in projs:
            targets = {}
            for d in p["deps"]:
                cands = name_map.get(d.lower()) or name_map.get(d.lower().replace("-", "_")) or {}
                if len(cands) == 1:
                    q = next(iter(cands.values()))
                    if q["dir"] != p["dir"]:
                        targets[q["dir"]] = q
            for dp in p["depPaths"]:
                q = by_dir.get(dp)
                if q is not None and q["dir"] != p["dir"]:
                    targets[q["dir"]] = q
            sm = proj_mid.get(p["dir"])
            for q in targets.values():
                tm = proj_mid.get(q["dir"])
                if sm and tm and sm != tm:
                    dep_adj[sm].add(tm)
                    manifest_dep_pairs.add((sm, tm))

    mod_dep_stats = _compute_module_dep_stats(mod_keys, dep_adj)
    for r in sym_recs.values():
        ds = mod_dep_stats.get(r.get("m"))
        if ds:
            r["depWeight"] = ds["weight"]
            r["transitiveDependents"] = ds["trans"]
            r["callIn"] = call_in.get(r["id"], 0)
            r["callOut"] = call_out.get(r["id"], 0)

    def edge_priority(item):
        (s, t, ek), (conf, _reason) = item
        ms, mt = node_m(s), node_m(t)
        cross = 1 if (ms and mt and ms != mt) else 0
        kind_score = 300 if ek == "calls" else 120 if ek == "imports" else 0
        # 低置信候选边（<0.75）优先保留，方便前端审查边界
        low_conf = 150 if (conf is not None and conf < 0.75) else 0
        deg_score = min(rel_deg.get(s, 0) + rel_deg.get(t, 0), 200) * 2
        return cross * 1000 + kind_score + low_conf + deg_score

    def mk_edge(s, t, ek, conf, reason):
        d = {"source": s, "target": t, "kind": ek}
        if conf is not None:
            d["confidence"] = conf
        if reason:
            d["reason"] = reason
        return d

    if not is_truncated:
        # 小仓库：100% 保留真实符号/文件/包容器节点与全部非悬空真实边
        all_sel_ids = set(sym_recs.keys()) | set(file_recs.keys()) | set(pkg_recs.keys())
        graph_edges_out = [
            mk_edge(s, t, ek, conf, reason)
            for (s, t, ek), (conf, reason) in sorted(unique_edges.items())
            if s in all_sel_ids and t in all_sel_ids
        ]
    else:
        file_budget = min(len(file_recs), 200)
        sym_budget = MAX_GRAPH_NODES - file_budget
        mod_syms = {}
        for sid, r in sym_recs.items():
            mod_syms.setdefault(r["m"] or "(unknown)", []).append(sid)
        # 多项目工作区模块较多时自动下调单模块保底上限，保证几十个子库每个都能公平分到星环配额
        mod_floor_cap = min(40, max(2, sym_budget // max(1, len(mod_syms))))
        quotas = _waterfill_quotas(
            mod_syms, sym_budget,
            floor_fn=lambda m, lst: min(len(lst), mod_floor_cap),
            weight_fn=lambda m, lst: math.sqrt(len(lst)),
        )

        def sym_prio(sid):
            r = sym_recs[sid]
            return (
                _counter_get(call_in, sid) + _counter_get(call_out, sid) * 2
                + _counter_get(cross_call, sid) * 2
                + (30 if r["ffi"] else 0) + (10 if r["exported"] else 0)
                + int((r.get("depWeight") or 0.0) * 120)
            )

        selected_sym_ids = set()
        top_global_hot = sorted(
            sym_recs.keys(), key=lambda s: (-(_counter_get(call_in, s) + _counter_get(call_out, s)), s)
        )[:20]
        hot_set = set(top_global_hot)

        for m in sorted(mod_syms.keys()):
            q = quotas[m]
            if q <= 0:
                continue
            ranked = sorted(mod_syms[m], key=lambda s: (-sym_prio(s), s))
            seed_n = min(q, int(q * 0.65))
            sel_m = set(ranked[:seed_n])
            # 邻居强化：在种子节点邻域中按模块内已连接数扩充，避免选到彼此孤立的纯明星点导致零内边
            if len(sel_m) < q:
                scores = {}
                frontier = set()
                for s in sel_m:
                    for nb in out_calls.get(s, []) + in_calls.get(s, []):
                        if nb not in sel_m and sym_recs.get(nb, {}).get("m") == m:
                            scores[nb] = scores.get(nb, 0) + 1
                            frontier.add(nb)
                while len(sel_m) < q and frontier:
                    batch_n = min(len(frontier), q - len(sel_m), max(10, (q - len(sel_m)) // 2))
                    batch = sorted(
                        frontier,
                        key=lambda x: (-(scores.get(x, 0) * 4 + sym_prio(x) * 0.05), -sym_prio(x), x),
                    )[:batch_n]
                    for b in batch:
                        if len(sel_m) >= q:
                            break
                        if b in sel_m:
                            frontier.discard(b)
                            continue
                        sel_m.add(b)
                        frontier.discard(b)
                        for nb in out_calls.get(b, []) + in_calls.get(b, []):
                            if nb not in sel_m and sym_recs.get(nb, {}).get("m") == m:
                                scores[nb] = scores.get(nb, 0) + 1
                                frontier.add(nb)
            if len(sel_m) < q:
                for s in ranked:
                    if s not in sel_m:
                        sel_m.add(s)
                        if len(sel_m) >= q:
                            break
            selected_sym_ids.update(sel_m)

        # 全仓真实调用度 top-20 热点强制入图，与 insights.hotspots 对齐
        for h in top_global_hot:
            if h not in selected_sym_ids:
                victim = min(
                    (s for s in selected_sym_ids if s not in hot_set),
                    key=lambda s: (sym_prio(s), s), default=None,
                )
                if victim is not None:
                    selected_sym_ids.discard(victim)
                selected_sym_ids.add(h)

        if len(selected_sym_ids) < sym_budget:
            rest = sorted(
                (s for s in sym_recs if s not in selected_sym_ids),
                key=lambda s: (-sym_prio(s), s),
            )
            selected_sym_ids.update(rest[:sym_budget - len(selected_sym_ids)])
        elif len(selected_sym_ids) > sym_budget:
            for v in sorted((s for s in selected_sym_ids if s not in hot_set), key=lambda s: (sym_prio(s), s)):
                if len(selected_sym_ids) <= sym_budget:
                    break
                selected_sym_ids.discard(v)

        # 文件锚点按模块配额挑选代表文件
        mod_files = {}
        for fid, r in file_recs.items():
            mod_files.setdefault(r["m"] or "(unknown)", []).append(fid)
        f_quotas = (
            _waterfill_quotas(
                mod_files, file_budget,
                floor_fn=lambda m, lst: min(len(lst), 1),
                weight_fn=lambda m, lst: math.sqrt(len(lst)),
            )
            if file_budget > 0 else {}
        )
        selected_file_ids = set()
        for m in sorted(mod_files.keys()):
            f_rank = sorted(
                mod_files[m],
                key=lambda f: (-(_counter_get(file_def_count, f) + _counter_get(rel_deg, f)), f),
            )
            selected_file_ids.update(f_rank[:f_quotas.get(m, 0)])
        selected_file_ids = set(sorted(selected_file_ids)[:file_budget])

        all_sel_ids = selected_sym_ids | selected_file_ids
        rel_items = [
            (k, v) for k, v in unique_edges.items()
            if k[2] in ("calls", "imports", "related") and k[0] in all_sel_ids and k[1] in all_sel_ids
        ]
        rel_items.sort(key=lambda kv: (-edge_priority(kv), kv[0][0], kv[0][1], kv[0][2]))
        graph_edges_out = [
            mk_edge(k[0], k[1], k[2], v[0], v[1]) for k, v in rel_items[:MAX_GRAPH_EDGES]
        ]

    def sort_key_sel(nid):
        r = sym_recs.get(nid) or file_recs.get(nid) or pkg_recs.get(nid)
        rk = 0 if r["kind"] == "symbol" else 1 if r["kind"] == "file" else 2
        return (rk, r.get("m") or "", r["file"], r.get("line") or 0, nid)

    graph_nodes = [
        _distilled_graph_node(nid, sym_recs.get(nid) or file_recs.get(nid) or pkg_recs.get(nid), default_lang)
        for nid in sorted(all_sel_ids, key=sort_key_sel)
    ]
    file_node_count = sum(1 for n in graph_nodes if n["kind"] == "file")
    symbol_node_count = sum(1 for n in graph_nodes if n["kind"] == "symbol")
    emitted_call_edges = sum(1 for e in graph_edges_out if e["kind"] == "calls")

    graph_section = {
        "status": "collected" if graph_nodes else "not_collected",
        "stability": "preview",
        "nodes": graph_nodes,
        "edges": graph_edges_out,
        "summary": {
            "nodeCount": len(graph_nodes),
            "edgeCount": len(graph_edges_out),
            "fileNodeCount": file_node_count,
            "symbolNodeCount": symbol_node_count,
            "callEdgeCount": emitted_call_edges,
        },
        "truncated": bool(is_truncated),
        "cautions": [
            "Static analysis snapshot — calls are heuristic with confidence scores, not compiler-verified.",
            (
                "Main ring is stratified across all architectural modules; query /neighbors for full-repo 1/2-hop context."
                if is_truncated else
                "Full repository symbol/file graph included without node truncation."
            ),
        ],
    }

    # 4. moduleGraph：全量未截断仓库口径（不受 3,200 抽样影响）
    mod_rec = {}
    for r in list(sym_recs.values()) + list(file_recs.values()):
        m = r.get("m")
        if not m:
            continue
        rec = mod_rec.setdefault(m, {"files": set(), "symbols": 0, "langs": set()})
        if r["kind"] == "symbol":
            rec["symbols"] += 1
        elif r["file"]:
            rec["files"].add(r["file"])
        if r.get("lang"):
            rec["langs"].add(r["lang"])
    modules_list = []
    for p in extra_proj_mods.values():
        if p["base"] not in mod_rec:
            mod_rec[p["base"]] = {"files": set(), "symbols": 0, "langs": set()}
    for m in sorted(mod_rec.keys(), key=lambda m: (-mod_rec[m]["symbols"], m)):
        rec = mod_rec[m]
        item = {"id": m, "files": len(rec["files"]), "symbols": rec["symbols"]}
        if rec["langs"]:
            item["languages"] = sorted(rec["langs"])
        ds = mod_dep_stats.get(m, {"direct": 0, "trans": 0, "weight": 0.0})
        item["directDependents"] = ds["direct"]
        item["transitiveDependents"] = ds["trans"]
        item["depWeight"] = ds["weight"]
        modules_list.append(item)

    node_m_all = {
        r["id"]: r["m"]
        for r in list(sym_recs.values()) + list(file_recs.values()) if r.get("m")
    }
    mg_agg = {}
    for (s, t, ek), (conf, reason) in unique_edges.items():
        ms, mt = node_m_all.get(s), node_m_all.get(t)
        if not ms or not mt or ms == mt:
            continue
        rec = mg_agg.setdefault((ms, mt), {"count": 0, "kinds": set(), "min_conf": None, "reasons": []})
        rec["count"] += 1
        rec["kinds"].add(ek)
        if conf is not None:
            rec["min_conf"] = conf if rec["min_conf"] is None else min(rec["min_conf"], conf)
        if reason and reason not in rec["reasons"] and len(rec["reasons"]) < 2:
            rec["reasons"].append(reason)
    mg_edges_sorted = sorted(mg_agg.items(), key=lambda kv: (-kv[1]["count"], kv[0][0], kv[0][1]))
    mg_edges = []
    for (ms, mt), rec in mg_edges_sorted[:600]:
        item = {
            "source": ms, "target": mt, "count": rec["count"],
            "kinds": sorted(rec["kinds"]), "reasons": rec["reasons"],
        }
        if rec["min_conf"] is not None:
            item["minConfidence"] = rec["min_conf"]
        mg_edges.append(item)
    depends_mg_edges = [
        {
            "source": s, "target": t, "kind": "depends", "count": 1,
            "kinds": ["depends"], "reasons": ["manifest-dependency"],
        }
        for (s, t) in sorted(manifest_dep_pairs)
    ]
    mg_final_edges = (depends_mg_edges + mg_edges)[:600]
    module_graph = {
        "modules": modules_list,
        "edges": mg_final_edges,
        "truncated": len(mg_edges_sorted) > 600 or (len(depends_mg_edges) + len(mg_edges)) > 600,
    }

    # 5. insights：全仓调用度 top-20 真实符号热点（排除 file / diagnostic）
    ranked_syms = sorted(
        sym_recs.keys(),
        key=lambda s: (-(_counter_get(call_in, s) + _counter_get(call_out, s)), -_counter_get(call_out, s), s),
    )
    hotspots = [
        {
            "id": s, "name": sym_recs[s]["name"], "file": sym_recs[s]["file"],
            "kind": "symbol", "fanIn": _counter_get(call_in, s), "fanOut": _counter_get(call_out, s),
        }
        for s in ranked_syms[:20]
    ]
    entry_points = [
        {"id": s, "name": sym_recs[s]["name"], "file": sym_recs[s]["file"]}
        for s in sorted(sym_recs.keys()) if sym_recs[s]["name"] == "main"
    ][:10]
    low_conf_calls = sorted(
        ((k, v) for k, v in unique_edges.items() if k[2] == "calls" and v[0] is not None and v[0] < 0.75),
        key=lambda kv: (kv[1][0], kv[0][0]),
    )
    review_first = [
        {
            "id": k[0], "file": sym_recs[k[0]]["file"] if k[0] in sym_recs else "",
            "reason": v[1] or "low-confidence-call",
        }
        for k, v in low_conf_calls[:5]
    ]
    insights = {
        "status": "collected",
        "hotspots": hotspots,
        "entryPoints": entry_points,
        "reviewFirst": review_first,
        "cautions": [
            "Fan-in/out counts are computed across the full untruncated static call graph.",
            "Call edges are heuristic with confidence scores — not compiler-verified.",
        ],
    }

    # 6. explore：主图符号优先，再补全仓高调用度符号，支撑 `/` 即时搜索
    selected_sym_id_list = [s for s in sym_recs if s in all_sel_ids]
    selected_ranked = sorted(
        selected_sym_id_list, key=lambda s: (-(_counter_get(call_in, s) + _counter_get(call_out, s)), s)
    )
    unselected_ranked = sorted(
        (s for s in sym_recs if s not in all_sel_ids),
        key=lambda s: (-(_counter_get(call_in, s) + _counter_get(call_out, s)), -_counter_get(rel_deg, s), s),
    )
    explore_sym_ids = (selected_ranked + unselected_ranked)[:EXPLORE_SYMBOLS_LIMIT]
    explore_symbols = []
    for s in explore_sym_ids:
        r = sym_recs[s]
        item = {"id": s, "name": r["name"], "kind": r["skind"], "file": r["file"]}
        if r["line"]:
            item["line"] = r["line"]
        if r["endLine"]:
            item["endLine"] = r["endLine"]
        if r["vis"]:
            item["visibility"] = r["vis"]
        item["exported"] = bool(r["exported"])
        explore_symbols.append(item)

    sym_count_by_file = {}
    for r in sym_recs.values():
        if r["file"]:
            sym_count_by_file[r["file"]] = sym_count_by_file.get(r["file"], 0) + 1
    all_files_sorted = sorted(
        file_recs.values(), key=lambda r: (-sym_count_by_file.get(r["file"], 0), r["file"])
    )
    explore_files = []
    for r in all_files_sorted[:5000]:
        item = {"path": r["file"], "symbolCount": sym_count_by_file.get(r["file"], 0)}
        if r["lang"]:
            item["language"] = r["lang"]
        explore_files.append(item)
    explore = {
        "status": "collected",
        "symbols": explore_symbols,
        "sourceFiles": explore_files,
        "topFiles": [
            {"path": f["path"], "symbolCount": f["symbolCount"], "reason": "highest-symbol-count"}
            for f in explore_files[:10]
        ],
        "totalSourceFiles": true_file_count,
        "totalSymbols": true_symbol_count,
        "truncated": len(explore_symbols) < len(sym_recs) or len(explore_files) < len(file_recs),
    }

    generated_at = raw.get("analyzedAt") or raw.get("generatedAt") or now_iso()
    out_lang = default_lang or "auto"
    summary = {
        "schemaVersion": "webui.snapshot.v1",
        "language": out_lang,
        "sourceFileCount": true_file_count,
        "symbolCount": true_symbol_count,
        "nodeCount": true_node_count,
        "edgeCount": true_edge_count,
        "callEdgeCount": true_call_edge_count,
        "packageCount": true_pkg_count,
        "moduleCount": len(modules_list),
        "generatedAt": generated_at,
        "toolVersion": "observatory-distill-full",
        "distilledNodeCount": len(graph_nodes),
        "distilledSymbolCount": symbol_node_count,
        "distilledEdgeCount": len(graph_edges_out),
    }

    gates = raw.get("qualityGates") if isinstance(raw.get("qualityGates"), list) else []
    gates = [g for g in gates if isinstance(g, dict)]
    passed_gates = sum(1 for g in gates if g.get("passed") is True)
    diag_summary = {"error": 0, "warning": 0, "info": 0, "total": 0}
    for n in raw_nodes:
        if isinstance(n, dict) and _raw_rel_node_kind(n) == "diagnostic":
            sev = str((n.get("properties") or {}).get("severity") or "info").lower()
            diag_summary[sev] = diag_summary.get(sev, 0) + 1
            diag_summary["total"] += 1
    quality = {
        "overall": "pass" if len(gates) - passed_gates == 0 else "fail",
        "gates": gates,
        "passedGateCount": passed_gates,
        "failedGateCount": len(gates) - passed_gates,
        "diagnosticsSummary": diag_summary,
        "cautions": ["Quality gates are based on static analysis only."],
    }

    root_out = "<redacted-root>" if redact_root else (root or raw.get("root") or "")
    out_langs = []
    if isinstance(languages, (list, tuple, set)):
        out_langs = [str(x) for x in languages if x and str(x) != "auto"]
    if not out_langs and out_lang and out_lang not in ("auto", "workspace"):
        out_langs = [out_lang]
    lim_notes = [
        "All results derived from static source analysis via CodeLattice CLI (--format json full graph distilled).",
        "Call edges are heuristic; not compiler/runtime proof.",
    ]
    if extra_limitations:
        lim_notes.extend([str(x) for x in extra_limitations if x])
    snapshot = {
        "schemaVersion": "webui.snapshot.v1",
        "generatedAt": generated_at,
        "language": out_lang,
        "languages": out_langs,
        "workspaceMode": bool(workspace_mode),
        "root": root_out,
        "rootLabel": (os.path.basename(root.rstrip("/\\")) or root) if root else (raw.get("rootLabel") or ""),
        "summary": summary,
        "graph": graph_section,
        "moduleGraph": module_graph,
        "insights": insights,
        "explore": explore,
        "quality": quality,
        "cleanup": {
            "status": "partial",
            "cautions": ["Dead-code detection is heuristic; use CLI cleanup tools for full candidates."],
        },
        "releaseReview": {
            "status": "partial",
            "cautions": ["Release review is based on static analysis only."],
        },
        "workflowPresets": {"status": "not_collected", "presets": []},
        "limitations": {
            "coverageVerified": False,
            "deletionSafetyVerified": False,
            "externalUsageVerified": False,
            "projectCodeExecuted": False,
            "runtimeVerified": False,
            "notes": lim_notes,
        },
        "generatedFrom": {
            "tool": "CodeLattice",
            "snapshotSchema": "webui.snapshot.v1",
            "generationMethod": "cli-workspace-json-full-distilled" if workspace_mode else "cli-format-json-full-distilled",
            "staticAnalysis": True,
            "runtimeVerified": False,
        },
    }
    if redact_root and root:
        snapshot = json.loads(json.dumps(snapshot, ensure_ascii=False).replace(root, "<redacted-root>"))

    # 7. 大型截断仓库或工作区模式：全量邻接与搜索 sidecar（覆盖全部真实符号与文件节点，含未进 3,200 主图的节点）
    adj = None
    if workspace_mode or true_symbol_count > MAX_GRAPH_NODES or is_truncated:
        in_lists = {}
        out_lists = {}
        for (s, t, ek), (conf, reason) in unique_edges.items():
            if ek not in ("calls", "imports", "related"):
                continue
            if (s not in sym_recs and s not in file_recs) or (t not in sym_recs and t not in file_recs):
                continue
            in_lists.setdefault(t, []).append((s, ek, conf, reason))
            out_lists.setdefault(s, []).append((t, ek, conf, reason))

        def top_neighbors(items):
            # 优先 calls 与高置信链路，去重邻居 id 后截断 top 40
            ranked_items = sorted(
                items,
                key=lambda it: (
                    0 if it[1] == "calls" else 1,
                    -(it[2] if it[2] is not None else 0.0),
                    it[0],
                ),
            )
            seen = set()
            out = []
            for other_id, ek, conf, reason in ranked_items:
                if other_id in seen:
                    continue
                seen.add(other_id)
                out.append([other_id, ek, conf, reason])
                if len(out) >= ADJ_TOP_PER_DIR:
                    break
            return out

        def calls_tail_for(nid, out_top):
            # 仅保存 out 未收录的真实 CALLS 出边；空数组保留作全量完整性标记
            out_ids = {it[0] for it in out_top}
            rest = [
                it for it in out_lists.get(nid, [])
                if it[1] == "calls" and it[0] not in out_ids
            ]
            rest.sort(key=lambda it: (-(it[2] if it[2] is not None else 0.0), it[0]))
            return [[t, "calls", conf, reason] for (t, _ek, conf, reason) in rest]

        adj = {}
        for nid, r in sym_recs.items():
            out_top = top_neighbors(out_lists.get(nid, []))
            adj[nid] = {
                "label": r["name"], "file": r["file"], "line": r["line"] or 0, "kind": "symbol",
                "lang": r.get("lang") or "", "ffi": bool(r.get("ffi")),
                "in": top_neighbors(in_lists.get(nid, [])),
                "out": out_top,
                "callsTail": calls_tail_for(nid, out_top),
            }
        for nid, r in file_recs.items():
            out_top = top_neighbors(out_lists.get(nid, []))
            adj[nid] = {
                "label": r["name"], "file": r["file"], "line": 1, "kind": "file",
                "lang": r.get("lang") or "", "ffi": False,
                "in": top_neighbors(in_lists.get(nid, [])),
                "out": out_top,
                "callsTail": calls_tail_for(nid, out_top),
            }

    return snapshot, adj


def _lang_for_path(fp, default_lang=""):
    ext = os.path.splitext(str(fp or ""))[1].lower()
    return EXT_LANG.get(ext) or default_lang or ""


def _namespace_workspace_project_graph(proj_raw, rel_path, proj_root, ws_root="", known_rel_paths=None):
    """按 workspace_analyze.rs 同口径给单项目原始图加项目命名空间与仓库相对路径，避免多项目节点 id/路径冲突。

    同时处理跨目录 path-dep（`../...`）：
    - 若真实路径仍在工作区 `ws_root` 内，归化为工作区相对路径并匹配所属子项目命名空间，消除 `..` 幽灵模块与重复计数；
    - 若真实路径在工作区外部（如 `../cangjie/runtime/cjgui`），统一收口到共享 `ext` 命名空间，避免被多个子项目重复计数 10 次。
    """
    rel_clean = "" if rel_path in ("", ".") else str(rel_path).strip().strip("/")
    ns = rel_clean or "root"
    graph_raw = proj_raw.get("graph") if isinstance(proj_raw.get("graph"), dict) else {}
    raw_nodes = graph_raw.get("nodes") if isinstance(graph_raw.get("nodes"), list) else []
    raw_edges = _flatten_raw_edges(graph_raw)
    proj_root_norm = os.path.abspath(str(proj_root))
    ws_root_real = os.path.realpath(str(ws_root)) if ws_root else ""
    sorted_known = sorted(
        {str(p).strip().strip("/") for p in (known_rel_paths or ()) if p and p != "."},
        key=len, reverse=True,
    )

    def resolve_repo_rel_and_ns(orig_fp):
        if not orig_fp:
            return "", ns
        if orig_fp == ".":
            return rel_clean or ".", ns
        if orig_fp.startswith("../") or orig_fp == "..":
            abs_fp = os.path.realpath(os.path.join(proj_root_norm, orig_fp))
            if ws_root_real and (abs_fp == ws_root_real or abs_fp.startswith(ws_root_real + os.sep)):
                rel_ws = os.path.relpath(abs_fp, ws_root_real).replace("\\", "/")
                matched_ns = None
                for kp in sorted_known:
                    if rel_ws == kp or rel_ws.startswith(kp + "/"):
                        matched_ns = kp
                        break
                if matched_ns is None:
                    matched_ns = rel_ws.split("/", 1)[0] if "/" in rel_ws else "root"
                return rel_ws, matched_ns
            # 工作区外部路径依赖：收口到共享 external/<repo>/... 与统一 ext 命名空间，彻底去重
            parts = [p for p in abs_fp.replace("\\", "/").split("/") if p]
            tail = "/".join(parts[-4:]) if len(parts) > 4 else "/".join(parts)
            return f"external/{tail}" if tail else "external", "ext"
        repo_rel = f"{rel_clean}/{orig_fp}" if rel_clean else orig_fp
        return repo_rel, ns

    node_ns_map = {}
    out_nodes = []
    for n in raw_nodes:
        if not isinstance(n, dict):
            continue
        nid = n.get("id")
        if not isinstance(nid, str) or not nid:
            continue
        nn = dict(n)
        props = dict(n.get("properties")) if isinstance(n.get("properties"), dict) else {}
        cat = _raw_rel_node_kind(n)
        orig_fp = _file_path_of(cat, n, props, proj_root_norm)
        if not orig_fp and proj_root_norm and proj_root_norm in nid:
            orig_fp = "."
        repo_rel, eff_ns = resolve_repo_rel_and_ns(orig_fp)
        node_ns_map[nid] = eff_ns
        nn["id"] = f"{eff_ns}::{nid}"
        if repo_rel:
            props["sourcePath"] = repo_rel
            if "file" in nn and isinstance(nn["file"], str):
                nn["file"] = repo_rel
        # 命名空间化候选列表，保持和端点 id 一致
        if isinstance(props.get("possibleCallerIds"), list):
            props["possibleCallerIds"] = [
                f"{node_ns_map.get(x, ns)}::{x}" if isinstance(x, str) else x for x in props["possibleCallerIds"]
            ]
        if isinstance(props.get("unresolvedCalls"), list):
            new_gaps = []
            for g in props["unresolvedCalls"]:
                if isinstance(g, dict):
                    gg = dict(g)
                    if isinstance(gg.get("candidateIds"), list):
                        gg["candidateIds"] = [
                            f"{node_ns_map.get(x, ns)}::{x}" if isinstance(x, str) else x for x in gg["candidateIds"]
                        ]
                    new_gaps.append(gg)
                else:
                    new_gaps.append(g)
            props["unresolvedCalls"] = new_gaps
        nn["properties"] = props
        out_nodes.append(nn)

    out_edges = []
    for e in raw_edges:
        if not isinstance(e, dict):
            continue
        ee = dict(e)
        for key in ("source", "target", "sourceId", "targetId", "from", "to"):
            val = ee.get(key)
            if isinstance(val, str) and val:
                ee[key] = f"{node_ns_map.get(val, ns)}::{val}"
        out_edges.append(ee)

    return out_nodes, out_edges


def _search_full_index(adj, data, raw_query, limit=24):
    """在全量 `.adj.json` sidecar（回退快照 explore+graph）上做即时子串检索，覆盖多项目工作区全部符号与文件。"""
    q = str(raw_query or "").strip().lower()
    if not q:
        return {"items": [], "totalIndexed": len(adj) if isinstance(adj, dict) else 0, "source": "sidecar" if isinstance(adj, dict) else "snapshot"}

    scored = []
    total_indexed = 0
    source = "snapshot"

    if isinstance(adj, dict) and adj:
        source = "sidecar"
        total_indexed = len(adj)
        for nid, r in adj.items():
            if not isinstance(r, dict):
                continue
            label = str(r.get("label") or nid)
            fp = str(r.get("file") or "")
            kind = "file" if r.get("kind") == "file" else "symbol"
            name_lc = label.lower()
            file_lc = fp.lower()
            score = -1
            if name_lc == q:
                score = 120
            elif name_lc.startswith(q):
                score = 84
            elif q in name_lc:
                score = 56
            elif q in file_lc:
                score = 30
            if score >= 0:
                in_deg = len(r.get("in") or ())
                out_deg = len(r.get("out") or ())
                deg_bonus = min(in_deg + out_deg, 25) * 0.4
                kind_bonus = 4 if kind == "symbol" else 0
                scored.append((-(score + deg_bonus + kind_bonus), len(label), nid, {
                    "id": nid,
                    "name": label,
                    "file": fp,
                    "line": int(r.get("line") or 0),
                    "type": kind,
                    "inDegree": in_deg,
                    "outDegree": out_deg,
                }))
    else:
        seen = set()
        g_nodes = ((data.get("graph") or {}).get("nodes") or []) if isinstance(data, dict) else []
        e_syms = ((data.get("explore") or {}).get("symbols") or []) if isinstance(data, dict) else []
        candidates = []
        for n in g_nodes:
            if not isinstance(n, dict) or not n.get("id"):
                continue
            nid = str(n["id"])
            if nid in seen:
                continue
            seen.add(nid)
            candidates.append((nid, str(n.get("label") or n.get("name") or nid), str(n.get("file") or ""), int(n.get("line") or 0), "file" if n.get("kind") == "file" else "symbol"))
        for s in e_syms:
            if not isinstance(s, dict) or not s.get("id"):
                continue
            nid = str(s["id"])
            if nid in seen:
                continue
            seen.add(nid)
            candidates.append((nid, str(s.get("name") or nid), str(s.get("file") or ""), int(s.get("line") or 0), "symbol"))
        total_indexed = len(candidates)
        for nid, label, fp, line, kind in candidates:
            name_lc = label.lower()
            file_lc = fp.lower()
            score = -1
            if name_lc == q:
                score = 120
            elif name_lc.startswith(q):
                score = 84
            elif q in name_lc:
                score = 56
            elif q in file_lc:
                score = 30
            if score >= 0:
                scored.append((-score, len(label), nid, {
                    "id": nid,
                    "name": label,
                    "file": fp,
                    "line": line,
                    "type": kind,
                    "inDegree": 0,
                    "outDegree": 0,
                }))

    scored.sort(key=lambda x: (x[0], x[1], x[2]))
    items = []
    dedup = set()
    for _, _, _, item in scored:
        dk = (item["type"], item["name"], item["file"], item["line"])
        if dk in dedup:
            continue
        dedup.add(dk)
        items.append(item)
        if len(items) >= limit:
            break
    return {"items": items, "totalIndexed": total_indexed, "source": source}


def _neighbors_from_adj(adj, node_id):
    """从全量邻接 sidecar 实算 1-hop 与 2-hop 邻居（2-hop 排除 focal 与 hop1 节点）。"""
    def mk_node(nid):
        r = adj.get(nid) or {}
        item = {
            "id": nid, "label": r.get("label") or nid,
            "kind": r.get("kind") or "symbol", "file": r.get("file") or "",
        }
        if r.get("line"):
            item["line"] = r["line"]
        return item

    def mk_edge(src, dst, kind, conf, reason):
        d = {"source": src, "target": dst, "kind": kind or "related"}
        if conf is not None:
            d["confidence"] = conf
        if reason:
            d["reason"] = reason
        return d

    rec = adj.get(node_id)
    hop1_ids = set()
    hop1_edges = []
    seen_e1 = set()
    if isinstance(rec, dict):
        for entry in rec.get("in") or []:
            if isinstance(entry, list) and len(entry) >= 1 and isinstance(entry[0], str):
                src = entry[0]
                if src in adj and src != node_id:
                    kind = entry[1] if len(entry) > 1 else "related"
                    conf = entry[2] if len(entry) > 2 else None
                    reason = entry[3] if len(entry) > 3 else ""
                    hop1_ids.add(src)
                    key = (src, node_id, kind)
                    if key not in seen_e1:
                        seen_e1.add(key)
                        hop1_edges.append(mk_edge(src, node_id, kind, conf, reason))
        for entry in rec.get("out") or []:
            if isinstance(entry, list) and len(entry) >= 1 and isinstance(entry[0], str):
                dst = entry[0]
                if dst in adj and dst != node_id:
                    kind = entry[1] if len(entry) > 1 else "related"
                    conf = entry[2] if len(entry) > 2 else None
                    reason = entry[3] if len(entry) > 3 else ""
                    hop1_ids.add(dst)
                    key = (node_id, dst, kind)
                    if key not in seen_e1:
                        seen_e1.add(key)
                        hop1_edges.append(mk_edge(node_id, dst, kind, conf, reason))

    visited = {node_id} | hop1_ids
    h2_score = {}
    cand_edges = []
    seen_e2 = set()
    for h in sorted(hop1_ids):
        hr = adj.get(h)
        if not isinstance(hr, dict):
            continue
        for entry in hr.get("in") or []:
            if isinstance(entry, list) and entry and isinstance(entry[0], str):
                src = entry[0]
                if src not in visited and src in adj:
                    kind = entry[1] if len(entry) > 1 else "related"
                    conf = entry[2] if len(entry) > 2 else None
                    reason = entry[3] if len(entry) > 3 else ""
                    key = (src, h, kind)
                    if key not in seen_e2:
                        seen_e2.add(key)
                        cand_edges.append((src, mk_edge(src, h, kind, conf, reason)))
                    h2_score[src] = h2_score.get(src, 0) + 1
        for entry in hr.get("out") or []:
            if isinstance(entry, list) and entry and isinstance(entry[0], str):
                dst = entry[0]
                if dst not in visited and dst in adj:
                    kind = entry[1] if len(entry) > 1 else "related"
                    conf = entry[2] if len(entry) > 2 else None
                    reason = entry[3] if len(entry) > 3 else ""
                    key = (h, dst, kind)
                    if key not in seen_e2:
                        seen_e2.add(key)
                        cand_edges.append((dst, mk_edge(h, dst, kind, conf, reason)))
                    h2_score[dst] = h2_score.get(dst, 0) + 1

    h2_ids = {
        nid for nid, _ in sorted(h2_score.items(), key=lambda kv: (-kv[1], kv[0]))[:NEIGHBORS_MAX_HOP2_NODES]
    }
    hop2_edges = []
    for other_id, e in cand_edges:
        if other_id in h2_ids and len(hop2_edges) < NEIGHBORS_MAX_HOP2_EDGES:
            hop2_edges.append(e)

    return {
        "hop1": {"nodes": [mk_node(nid) for nid in sorted(hop1_ids)], "edges": hop1_edges},
        "hop2": {"nodes": [mk_node(nid) for nid in sorted(h2_ids)], "edges": hop2_edges},
    }


def _neighbors_from_snapshot_graph(data, node_id):
    """无 sidecar 的小仓库/legacy 快照：直接扫描快照内 graph.nodes / graph.edges 计算邻居。"""
    g = data.get("graph") if isinstance(data.get("graph"), dict) else {}
    raw_nodes = g.get("nodes") if isinstance(g.get("nodes"), list) else []
    raw_edges = g.get("edges") if isinstance(g.get("edges"), list) else []
    by_id = {}
    for n in raw_nodes:
        if isinstance(n, dict) and isinstance(n.get("id"), str):
            by_id.setdefault(n["id"], n)

    adj_lists = {nid: ([], []) for nid in by_id}  # nid -> (in_edges, out_edges)
    for e in raw_edges:
        if not isinstance(e, dict):
            continue
        s, t = e.get("source"), e.get("target")
        if not isinstance(s, str) or not isinstance(t, str) or s == t or s not in by_id or t not in by_id:
            continue
        norm = {"source": s, "target": t, "kind": e.get("kind") or "related"}
        if isinstance(e.get("confidence"), (int, float)):
            norm["confidence"] = e["confidence"]
        if e.get("reason"):
            norm["reason"] = str(e["reason"])
        adj_lists[t][0].append((s, norm))
        adj_lists[s][1].append((t, norm))

    def mk_node(nid):
        n = by_id.get(nid) or {}
        item = {
            "id": nid, "label": n.get("label") or nid,
            "kind": n.get("kind") or "symbol", "file": n.get("file") or "",
        }
        if isinstance(n.get("line"), int) and n["line"] > 0:
            item["line"] = n["line"]
        return item

    hop1_ids = set()
    hop1_edges = []
    seen1 = set()
    if node_id in adj_lists:
        for other, _edge in adj_lists[node_id][0] + adj_lists[node_id][1]:
            if other != node_id:
                hop1_ids.add(other)
        # 收集所有以 node_id 为端点的边（保持方向）
        incident = list(adj_lists[node_id][0]) + list(adj_lists[node_id][1])
        for _other, edge in incident:
            key = (edge["source"], edge["target"], edge["kind"])
            if key not in seen1:
                seen1.add(key)
                hop1_edges.append(edge)

    visited = {node_id} | hop1_ids
    h2_score = {}
    cand_edges = []
    seen2 = set()
    for h in sorted(hop1_ids):
        for other, edge in adj_lists.get(h, ([], []))[0] + adj_lists.get(h, ([], []))[1]:
            if other not in visited and other in by_id:
                key = (edge["source"], edge["target"], edge["kind"])
                if key not in seen2:
                    seen2.add(key)
                    cand_edges.append((other, edge))
                h2_score[other] = h2_score.get(other, 0) + 1

    h2_ids = {
        nid for nid, _ in sorted(h2_score.items(), key=lambda kv: (-kv[1], kv[0]))[:NEIGHBORS_MAX_HOP2_NODES]
    }
    hop2_edges = [e for other, e in cand_edges if other in h2_ids][:NEIGHBORS_MAX_HOP2_EDGES]

    return {
        "hop1": {"nodes": [mk_node(nid) for nid in sorted(hop1_ids)], "edges": hop1_edges},
        "hop2": {"nodes": [mk_node(nid) for nid in sorted(h2_ids)], "edges": hop2_edges},
    }


# 与前端 snapshot-adapter.js BAD_REASON_KEYWORDS / LOW_CONF_THRESHOLD 同口径的待核对判定
REVIEW_REASON_KEYWORDS = (
    "heuristic", "ambiguous", "blind", "dynamic", "unresolved",
    "fallback", "candidate", "unknown",
)


def _call_graph_node(nid, label, kind, fp, line, lang, ffi):
    """统一 N 契约节点；未知行号补 0，不补造数据。"""
    valid_line = isinstance(line, int) and not isinstance(line, bool) and line > 0
    return {
        "id": nid,
        "label": str(label or nid),
        "kind": kind or "symbol",
        "file": fp or "",
        "line": line if valid_line else 0,
        "language": lang or _lang_for_path(fp, ""),
        "ffi": bool(ffi),
    }


def _call_graph_edge(src, dst, conf, reason):
    """统一 E 契约边；未知置信度保留 None（JSON null）。"""
    valid_conf = isinstance(conf, (int, float)) and not isinstance(conf, bool)
    return {
        "source": src, "target": dst, "kind": "calls",
        "confidence": conf if valid_conf else None,
        "reason": str(reason or ""),
    }


def _full_call_graph_from_snapshot(adj, data):
    """读取全量真实 CALLS 图（供架构体检及后续路径 / 冲击波复用）。

    - 有 sidecar：必须每条记录都含 `callsTail` 键（空数组也是完整性标记）；出边 = `out` 中 calls + `callsTail`。
    - 旧截断 sidecar 缺 `callsTail`，或无 sidecar 但 `graph.truncated=True`：返回 409 提示重新分析。
    - 未截断小图无 sidecar：直接读取快照内联 `graph.nodes` / `graph.edges`。
    反向邻接完全由完整出边推导，保证 in/out 一致。返回 `(nodes_by_id, out_adj, in_adj, err_payload, status)`。
    """
    g = data.get("graph") if isinstance(data.get("graph"), dict) else {}
    lang_raw = data.get("language")
    default_lang = lang_raw if isinstance(lang_raw, str) and lang_raw != "auto" else ""
    out_adj, in_adj = {}, {}
    nodes_by_id = {}

    if adj is not None:
        dict_vals = [r for r in adj.values() if isinstance(r, dict)]
        if len(dict_vals) != len(adj) or not dict_vals or any("callsTail" not in r for r in dict_vals):
            return None, None, None, err(
                "邻接索引缺少 callsTail 完整调用边标记（旧版截断索引）",
                "请重新分析该项目以生成带 callsTail 的完整索引后再使用架构体检",
            ), 409
        for nid, r in adj.items():
            lang = r.get("lang") or r.get("language") or _lang_for_path(r.get("file"), default_lang)
            nodes_by_id[nid] = _call_graph_node(
                nid, r.get("label"), r.get("kind"), r.get("file"), r.get("line"), lang, r.get("ffi"),
            )
        for s, r in adj.items():
            items = [
                e for e in (r.get("out") or [])
                if isinstance(e, list) and len(e) >= 2 and e[1] == "calls"
            ] + [
                e for e in (r.get("callsTail") or []) if isinstance(e, list) and e
            ]
            seen_t = set()
            for e in items:
                t = e[0]
                if not isinstance(t, str) or t in seen_t or t == s or t not in nodes_by_id:
                    continue
                seen_t.add(t)
                edge = _call_graph_edge(s, t, e[2] if len(e) > 2 else None, e[3] if len(e) > 3 else "")
                out_adj.setdefault(s, []).append(edge)
                in_adj.setdefault(t, []).append(edge)
        return nodes_by_id, out_adj, in_adj, None, 200

    if g.get("truncated") is True:
        return None, None, None, err(
            "快照图谱已截断且缺少全量调用索引（.adj.json）",
            "请重新分析该项目以生成全量调用索引后再使用架构体检",
        ), 409

    for n in g.get("nodes") or []:
        if not isinstance(n, dict) or not isinstance(n.get("id"), str) or not n["id"]:
            continue
        nid = n["id"]
        fp = n.get("file") or ""
        ffi = n.get("ffi") if isinstance(n.get("ffi"), bool) else _is_ffi_symbol({}, n.get("kind"), fp)
        nodes_by_id[nid] = _call_graph_node(
            nid, n.get("label") or n.get("name") or nid, n.get("kind"), fp, n.get("line"),
            n.get("language") or _lang_for_path(fp, default_lang), ffi,
        )
    seen_e = set()
    for e in g.get("edges") or []:
        if not isinstance(e, dict) or e.get("kind") != "calls":
            continue
        s, t = e.get("source"), e.get("target")
        if not isinstance(s, str) or not isinstance(t, str) or s == t or (s, t) in seen_e:
            continue
        if s not in nodes_by_id or t not in nodes_by_id:
            continue
        seen_e.add((s, t))
        edge = _call_graph_edge(s, t, e.get("confidence"), e.get("reason"))
        out_adj.setdefault(s, []).append(edge)
        in_adj.setdefault(t, []).append(edge)
    return nodes_by_id, out_adj, in_adj, None, 200


def _compute_architecture_audit(nodes_by_id, out_adj, in_adj):
    """在全量真实 CALLS 边上计算 4 类架构线索；统计始终来自完整边集，证据每项最多 8 条。

    边界与孤岛均为静态启发式线索：疑似孤岛绝不等同于死代码证明。
    """
    sym_ids = sorted(nid for nid, n in nodes_by_id.items() if n.get("kind") == "symbol")
    sym_set = set(sym_ids)
    resolve_mod = _build_module_resolver({n["file"] for n in nodes_by_id.values() if n.get("file")})
    node_mod = {}
    for nid, n in nodes_by_id.items():
        fp = n.get("file") or ""
        node_mod[nid] = resolve_mod(fp) if fp else None

    def evid_edges(items, limit=8):
        return [
            dict(e) for e in items[:max(0, limit)]
        ]

    # 1) 模块互调：跨模块 A->B 与 B->A 均 > 0（只统计 CALLS，imports/related 不产生假环）
    pair_buckets = {}
    for s in sym_ids:
        ms = node_mod.get(s)
        if not ms:
            continue
        for e in out_adj.get(s, []):
            t = e["target"]
            if t not in sym_set:
                continue
            mt = node_mod.get(t)
            if not mt or mt == ms:
                continue
            pair_buckets.setdefault((ms, mt), []).append(e)

    cycles = []
    for (ma, mb), lst_ab in pair_buckets.items():
        if ma >= mb:
            continue
        lst_ba = pair_buckets.get((mb, ma), [])
        ab, ba = len(lst_ab), len(lst_ba)
        if ab <= 0 or ba <= 0:
            continue
        ev = evid_edges(lst_ab, 4) + evid_edges(lst_ba, 4)
        if len(ev) < 8:
            ev += evid_edges(lst_ab[4:] + lst_ba[4:], 8 - len(ev))
        cycles.append({"a": ma, "b": mb, "ab": ab, "ba": ba, "edges": ev})
    cycles.sort(key=lambda c: (-(c["ab"] + c["ba"]), c["a"], c["b"]))

    # 2) 高扇入枢纽：去重外部调用模块数 >= 4（同模块多个调用方只算 1 个外部模块；模块内调用不算外部模块）
    hubs = []
    for s in sym_ids:
        ms = node_mod.get(s)
        ins = in_adj.get(s, [])
        if not ins:
            continue
        ext_mods = set()
        ext_ins, other_ins = [], []
        for e in ins:
            mt = node_mod.get(e["source"])
            if ms and mt and mt != ms:
                ext_mods.add(mt)
                ext_ins.append(e)
            else:
                other_ins.append(e)
        if len(ext_mods) >= 4:
            hubs.append({
                "id": s, "fanIn": len(ins), "callerModules": len(ext_mods),
                "edges": evid_edges(ext_ins + other_ins, 8),
            })
    hubs.sort(key=lambda h: (-h["fanIn"], -h["callerModules"], h["id"]))

    # 3) 边界聚集：按调用方模块统计 CALLS 中的 FFI 目标、已知跨语言、低置信(<0.8)或启发式调用
    risk_acc = {}
    for s in sym_ids:
        ms = node_mod.get(s)
        if not ms:
            continue
        s_node = nodes_by_id[s]
        s_lang = s_node.get("language") or _lang_for_path(s_node.get("file"), "")
        for e in out_adj.get(s, []):
            if e["target"] not in sym_set:
                continue
            t_node = nodes_by_id[e["target"]]
            is_ffi = bool(t_node.get("ffi"))
            t_lang = t_node.get("language") or _lang_for_path(t_node.get("file"), "")
            is_xlang = bool(s_lang and t_lang and s_lang != t_lang)
            conf = e.get("confidence")
            rlow = (e.get("reason") or "").lower()
            is_review = (isinstance(conf, (int, float)) and not isinstance(conf, bool) and conf < 0.8) or any(
                kw in rlow for kw in REVIEW_REASON_KEYWORDS
            )
            if not (is_ffi or is_xlang or is_review):
                continue
            acc = risk_acc.setdefault(ms, {"ffi": 0, "crossLang": 0, "review": 0, "pool": []})
            if is_ffi:
                acc["ffi"] += 1
            if is_xlang:
                acc["crossLang"] += 1
            if is_review:
                acc["review"] += 1
            pri = (0 if is_ffi else 1 if is_review else 2, s, e["target"])
            acc["pool"].append((pri, e))

    risks = []
    for ms, acc in risk_acc.items():
        acc["pool"].sort(key=lambda it: it[0])
        risks.append({
            "module": ms, "ffi": acc["ffi"], "crossLang": acc["crossLang"], "review": acc["review"],
            "edges": evid_edges([it[1] for it in acc["pool"]], 8),
        })
    risks.sort(key=lambda r: (-(r["ffi"] + r["crossLang"] + r["review"]), r["module"]))

    # 4) 疑似孤岛：含本地文件符号的模块，来自本模块之外的 CALLS 入边为 0（模块内自调用不算外部入边）
    mod_syms = {}
    for s in sym_ids:
        m = node_mod.get(s)
        if m and nodes_by_id[s].get("file"):
            mod_syms.setdefault(m, []).append(s)
    islands = []
    for m, sids in mod_syms.items():
        ext_in = 0
        for t in sids:
            for e in in_adj.get(t, []):
                if node_mod.get(e["source"]) != m:
                    ext_in += 1
        if ext_in > 0:
            continue
        ranked = sorted(sids, key=lambda s: (-len(in_adj.get(s, [])), s))
        islands.append({
            "module": m, "symbolCount": len(sids), "nodeId": ranked[0],
            # nodeIds 供星环按真实星点高亮整个模块（仅高亮星，不画任何虚构边）
            "nodeIds": ranked[:60],
        })
    islands.sort(key=lambda x: (-x["symbolCount"], x["module"]))

    needed = set()
    for group in (cycles, hubs, risks):
        for item in group:
            for e in item["edges"]:
                needed.add(e["source"])
                needed.add(e["target"])
    for it in islands:
        needed.add(it["nodeId"])
        needed.update(it["nodeIds"])
    out_nodes = [nodes_by_id[i] for i in sorted(needed) if i in nodes_by_id]
    return {"nodes": out_nodes, "cycles": cycles, "hubs": hubs, "risks": risks, "islands": islands}


def _norm_rel_fp(fp):
    s = str(fp or "").strip().replace("\\", "/")
    while s.startswith("./"):
        s = s[2:]
    return s


def _bfs_path_forward(out_adj, nodes_by_id, start, goal=None, max_depth=6, goal_set=None):
    """沿 CALLS 出边有界 BFS（deque + visited + parent），首次命中 goal / goal_set 即回溯真实调用方向链路。"""
    goals = set(goal_set or ())
    if goal is not None:
        goals.add(goal)
    parent = {start: None}
    depth = {start: 0}
    dq = deque([start])
    hit = start if start in goals else None
    while dq and hit is None:
        u = dq.popleft()
        d = depth[u]
        if d >= max_depth:
            continue
        for e in out_adj.get(u, ()):
            v = e["target"]
            if v in parent:
                continue
            parent[v] = (u, e)
            depth[v] = d + 1
            if v in goals:
                hit = v
                break
            dq.append(v)
    if hit is None:
        return None
    ids, eds = [], []
    cur = hit
    while cur is not None:
        ids.append(cur)
        pr = parent[cur]
        if pr is None:
            break
        eds.append(pr[1])
        cur = pr[0]
    ids.reverse()
    eds.reverse()
    return [nodes_by_id[i] for i in ids], eds


def _bfs_nearest_entry(in_adj, nodes_by_id, entry_ids, start, max_depth=6):
    """沿 CALLS 入边（调用方方向）反向有界 BFS 找最近入口；返回按真实调用方向排列的 (nodes, edges)。"""
    parent = {start: None}
    depth = {start: 0}
    dq = deque([start])
    hit = start if start in entry_ids else None
    while dq and hit is None:
        u = dq.popleft()
        d = depth[u]
        if d >= max_depth:
            continue
        for e in in_adj.get(u, ()):
            v = e["source"]
            if v in parent:
                continue
            parent[v] = (u, e)
            depth[v] = d + 1
            if v in entry_ids:
                hit = v
                break
            dq.append(v)
    if hit is None:
        return None
    # parent[v] = (u, e) 中 e 为 v -> u（v 是 u 的调用方）；从入口沿 parent 回到 start 时，ids 与 eds 已同为真实调用方向
    ids, eds = [], []
    cur = hit
    while cur is not None:
        ids.append(cur)
        pr = parent[cur]
        if pr is None:
            break
        eds.append(pr[1])
        cur = pr[0]
    return [nodes_by_id[i] for i in ids], eds


def _compute_call_impact(nodes_by_id, out_adj, in_adj, changed_symbols):
    """B2 提交前冲击波：changedSymbols 多起点沿 CALLS 入边走 2 层，按最短层级去重，边保持真实调用方向。"""
    changed = changed_symbols if isinstance(changed_symbols, list) else []
    by_label = {}
    for nid, n in nodes_by_id.items():
        by_label.setdefault(n.get("label") or "", []).append((_norm_rel_fp(n.get("file")), nid))

    matched_ids = []
    for cs in changed:
        cid = cs.get("id") if isinstance(cs, dict) else (cs if isinstance(cs, str) else None)
        cname = cs.get("name") if isinstance(cs, dict) else ""
        cfile = cs.get("file") if isinstance(cs, dict) else ""
        found = None
        if isinstance(cid, str) and cid in nodes_by_id:
            found = cid
        elif cname:
            nf = _norm_rel_fp(cfile)
            cands = set()
            for fp_n, nid_n in by_label.get(str(cname), ()):
                if nf and (fp_n == nf or fp_n.endswith("/" + nf)):
                    cands.add(nid_n)
            if len(cands) == 1:
                found = next(iter(cands))
        matched_ids.append(found)

    start_ids = []
    for mid in matched_ids:
        if mid is not None and mid not in start_ids:
            start_ids.append(mid)
    dist = {mid: 0 for mid in start_ids}
    dq = deque(start_ids)
    while dq:
        u = dq.popleft()
        d = dist[u]
        if d >= 2:
            continue
        for e in in_adj.get(u, ()):
            v = e["source"]
            if v not in dist:
                dist[v] = d + 1
                dq.append(v)
    hop1 = sorted(nid for nid, d in dist.items() if d == 1)
    hop2 = sorted(nid for nid, d in dist.items() if d == 2)
    ordered_ids = start_ids + hop1 + hop2
    inc_set = set(ordered_ids)
    out_edges = []
    for u in ordered_ids:
        for e in out_adj.get(u, ()):
            if e["target"] in inc_set:
                out_edges.append(dict(e))
    return {
        "matchedIds": matched_ids,
        "hop1": hop1,
        "hop2": hop2,
        "nodes": [dict(nodes_by_id[i]) for i in ordered_ids],
        "edges": out_edges,
    }


class ObservatoryApp:
    """服务共享状态：快照目录、二进制路径、单并发任务表与原子索引锁。"""

    def __init__(self, repo_root=REPO_ROOT, bin_path=None, snapshot_dir=None,
                 legacy_snapshot_dir=None, static_dir=None,
                 default_timeout=DEFAULT_ANALYZE_TIMEOUT):
        self.repo_root = Path(repo_root).resolve()
        self.static_dir = Path(static_dir).resolve() if static_dir else (self.repo_root / "webui" / "observatory")
        self.bin_path = bin_path
        default_snap = self.repo_root / ".codelattice-webui" / "observatory-snapshots"
        self.snapshot_dir = Path(snapshot_dir).resolve() if snapshot_dir else default_snap
        # 未显式指定 legacy 目录时取同级 snapshots/：
        # 默认解析为 <repo>/.codelattice-webui/snapshots，自定义临时目录时也天然保持测试隔离。
        self.legacy_snapshot_dir = (
            Path(legacy_snapshot_dir).resolve() if legacy_snapshot_dir
            else (self.snapshot_dir.parent / "snapshots")
        )
        self.default_timeout = default_timeout
        self.jobs = {}
        self.jobs_lock = threading.Lock()
        self.index_lock = threading.Lock()
        self._adj_cache = {}
        self._adj_cache_lock = threading.Lock()
        os.makedirs(str(self.snapshot_dir), exist_ok=True)
        self._cleanup_stale_tmp()

    # ── 清理与基础工具 ────────────────────────────────────────────

    def _cleanup_stale_tmp(self):
        """启动时清理上次异常退出遗留的 .tmp.*（仅限本服务快照目录）。"""
        try:
            for name in os.listdir(str(self.snapshot_dir)):
                if name.startswith(".tmp."):
                    safe_unlink(str(self.snapshot_dir / name))
        except OSError:
            pass

    def _snapshot_sources(self):
        sources = [(self.snapshot_dir, "observatory")]
        try:
            same = self.legacy_snapshot_dir.resolve() == self.snapshot_dir.resolve()
        except OSError:
            same = str(self.legacy_snapshot_dir) == str(self.snapshot_dir)
        if not same:
            sources.append((self.legacy_snapshot_dir, "legacy"))
        return sources

    def native_picker_available(self):
        return sys.platform == "darwin" and bool(shutil.which("osascript"))

    # ── 快照读取与索引 ────────────────────────────────────────────

    def _load_index_map(self, directory):
        by_filename, by_id = {}, {}
        idx_path = Path(directory) / "index.json"
        try:
            if idx_path.is_file() and idx_path.stat().st_size > 0:
                with open(idx_path, "r", encoding="utf-8") as f:
                    raw = json.load(f)
                entries = raw if isinstance(raw, list) else (
                    raw.get("snapshots") if isinstance(raw, dict) and isinstance(raw.get("snapshots"), list) else []
                )
                for e in entries:
                    if not isinstance(e, dict):
                        continue
                    fn = e.get("filename")
                    eid = e.get("id")
                    if isinstance(fn, str) and os.path.basename(fn) == fn:
                        by_filename.setdefault(fn, e)
                    if is_valid_id(eid):
                        by_id.setdefault(eid, e)
        except Exception:
            pass
        return by_filename, by_id

    @staticmethod
    def _read_valid_snapshot(path):
        """读取快照 JSON；0 字节、损坏 JSON、非 dict 一律返回 None 跳过。"""
        try:
            if not os.path.isfile(path) or os.path.getsize(path) == 0:
                return None
            with open(path, "rb") as f:
                raw = f.read()
            if not raw.strip():
                return None
            data = json.loads(raw.decode("utf-8"))
            return data if isinstance(data, dict) else None
        except Exception:
            return None

    def _build_summary_item(self, sid, filename, data, source, index_entry, mtime):
        index_entry = index_entry if isinstance(index_entry, dict) else {}
        s = data.get("summary") if isinstance(data.get("summary"), dict) else {}
        g = data.get("graph") if isinstance(data.get("graph"), dict) else {}
        gs = g.get("summary") if isinstance(g.get("summary"), dict) else {}
        explore = data.get("explore") if isinstance(data.get("explore"), dict) else {}
        meta = data.get("_meta") if isinstance(data.get("_meta"), dict) else {}
        nodes = g.get("nodes") if isinstance(g.get("nodes"), list) else []
        edges = g.get("edges") if isinstance(g.get("edges"), list) else []

        # summary 计数：优先真实 summary 字段，缺失时从 graph / explore 回退计算（绝不硬编码默认假值）
        source_files = s.get("sourceFileCount")
        if not isinstance(source_files, int):
            if isinstance(explore.get("totalSourceFiles"), int):
                source_files = explore["totalSourceFiles"]
            elif isinstance(explore.get("sourceFiles"), list):
                source_files = len(explore["sourceFiles"])
            else:
                source_files = len({n.get("file") for n in nodes if isinstance(n, dict) and n.get("file")})

        symbol_count = s.get("symbolCount")
        if not isinstance(symbol_count, int):
            symbol_count = explore.get("totalSymbols")
        if not isinstance(symbol_count, int):
            symbol_count = gs.get("symbolNodeCount")
        if not isinstance(symbol_count, int):
            symbol_count = sum(1 for n in nodes if isinstance(n, dict) and n.get("kind") == "symbol")

        node_count = s.get("nodeCount")
        if not isinstance(node_count, int):
            node_count = gs.get("nodeCount") if not nodes else len(nodes)
        if not isinstance(node_count, int):
            node_count = 0

        edge_count = s.get("edgeCount")
        if not isinstance(edge_count, int):
            edge_count = gs.get("edgeCount") if not edges else len(edges)
        if not isinstance(edge_count, int):
            edge_count = 0

        call_edge_count = gs.get("callEdgeCount")
        if not isinstance(call_edge_count, int):
            # graph.summary 缺失 callEdgeCount 时，有 edges 明细则按 kind 统计，否则回退 edgeCount
            if edges:
                call_edge_count = sum(1 for e in edges if isinstance(e, dict) and e.get("kind") == "calls")
            else:
                call_edge_count = edge_count

        raw_root = data.get("root") or meta.get("root") or ""
        if not isinstance(raw_root, str):
            raw_root = ""
        # 脱敏快照的 JSON 内 root 为占位符，但 index.json 保存了本地真实 root 供 _meta 使用
        idx_root = index_entry.get("root")
        if (not raw_root or raw_root.startswith("<")) and isinstance(idx_root, str) and idx_root:
            raw_root = idx_root
        root_label = index_entry.get("rootLabel") or data.get("rootLabel") or meta.get("rootLabel")
        if not root_label:
            if raw_root and not raw_root.startswith("<"):
                root_label = os.path.basename(raw_root.rstrip("/\\")) or raw_root
            else:
                root_label = index_entry.get("profileName") or sid

        langs_raw = data.get("languages")
        if not (isinstance(langs_raw, list) and langs_raw):
            langs_raw = s.get("languages")
        languages = []
        if isinstance(langs_raw, list):
            for l in langs_raw:
                if isinstance(l, str) and l and l not in languages:
                    languages.append(l)

        language = (
            (data.get("language") if isinstance(data.get("language"), str) else "")
            or (s.get("language") if isinstance(s.get("language"), str) else "")
            or (meta.get("language") if isinstance(meta.get("language"), str) else "")
            or (index_entry.get("language") if isinstance(index_entry.get("language"), str) else "")
        )
        if (not language or language == "auto") and languages:
            language = languages[0]
        if not language:
            language = "auto"
        if not languages and language != "auto":
            languages = [language]

        workspace_mode = bool(
            index_entry.get("workspaceMode")
            or data.get("workspaceMode")
            or (isinstance(data.get("languages"), list) and data.get("languages"))
            or (isinstance(s.get("languages"), list) and s.get("languages") and not s.get("language"))
            or data.get("inspectionSummary")
        )

        created_at = (
            data.get("generatedAt") or s.get("generatedAt")
            or meta.get("createdAt") or index_entry.get("createdAt")
        )
        if not isinstance(created_at, str) or not created_at:
            created_at = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(mtime))

        return {
            "id": sid,
            "filename": filename,
            "root": raw_root,
            "rootLabel": root_label,
            "language": language,
            "languages": languages,
            "workspaceMode": workspace_mode,
            "createdAt": created_at,
            "source": source,
            "schemaVersion": data.get("schemaVersion") or s.get("schemaVersion") or "webui.snapshot.v1",
            "summary": {
                "sourceFileCount": source_files,
                "symbolCount": symbol_count,
                "nodeCount": node_count,
                "edgeCount": edge_count,
                "callEdgeCount": call_edge_count,
            },
        }

    def list_snapshots(self):
        """合并 observatory 与 legacy 目录：跳过 0 字节/损坏文件、按 id 去重、最新在前。"""
        items = []
        seen_ids = set()
        for directory, source in self._snapshot_sources():
            d = Path(directory)
            if not d.is_dir():
                continue
            by_filename, _ = self._load_index_map(d)
            try:
                names = sorted(os.listdir(str(d)))
            except OSError:
                continue
            for fn in names:
                # `.adj.json` 是全量邻接索引 sidecar，不是独立快照，绝不混入快照列表
                if not fn.endswith(".json") or fn == "index.json" or fn.startswith(".") or fn.endswith(".adj.json"):
                    continue
                fp = str(d / fn)
                if not os.path.isfile(fp):
                    continue
                entry = by_filename.get(fn) or {}
                sid = entry.get("id")
                if not is_valid_id(sid):
                    if fn.startswith("snapshot-") and is_valid_id(fn[len("snapshot-"):-5]):
                        sid = fn[len("snapshot-"):-5]
                    elif is_valid_id(fn[:-5]):
                        sid = fn[:-5]
                    else:
                        continue  # 文件名无法映射为合法安全 id 时跳过
                if sid in seen_ids:
                    continue
                data = self._read_valid_snapshot(fp)
                if data is None:
                    continue  # 跳过 0 字节 / 损坏 / 非对象 JSON
                try:
                    mtime = os.path.getmtime(fp)
                except OSError:
                    mtime = 0.0
                item = self._build_summary_item(sid, fn, data, source, entry, mtime)
                seen_ids.add(sid)
                items.append(item)
        items.sort(key=lambda it: (parse_iso_epoch(it.get("createdAt"), 0.0), it.get("createdAt") or ""), reverse=True)
        return items

    def _safe_file_in_dir(self, directory, filename):
        if not isinstance(filename, str) or not filename or filename == "index.json":
            return None
        if os.path.basename(filename) != filename or "/" in filename or "\\" in filename:
            return None
        fp = os.path.join(str(directory), filename)
        try:
            parent_real = os.path.realpath(str(directory))
            fp_real = os.path.realpath(fp)
        except OSError:
            return None
        if os.path.dirname(fp_real) != parent_real:
            return None
        return fp

    def find_snapshot(self, sid):
        """先查 observatory，再查 legacy；返回 (data, meta_info, http_status)。"""
        if not is_valid_id(sid) or sid == "index":
            return None, {"error": "无效的 snapshot id / invalid snapshot id", "hint": "snapshot id 仅允许字母、数字、`.`、`_`、`-`"}, 400

        for directory, source in self._snapshot_sources():
            d = Path(directory)
            if not d.is_dir():
                continue
            by_filename, by_id = self._load_index_map(d)
            candidates = []
            entry_by_id = by_id.get(sid)
            if entry_by_id and entry_by_id.get("filename"):
                candidates.append(entry_by_id["filename"])
            candidates.append(f"{sid}.json")
            candidates.append(f"snapshot-{sid}.json")

            tried = set()
            for fn in candidates:
                if fn in tried:
                    continue
                tried.add(fn)
                fp = self._safe_file_in_dir(d, fn)
                if not fp or not os.path.isfile(fp):
                    continue
                data = self._read_valid_snapshot(fp)
                if data is None:
                    continue
                index_entry = by_filename.get(os.path.basename(fp)) or entry_by_id or {}
                mtime = os.path.getmtime(fp)
                summary_item = self._build_summary_item(sid, os.path.basename(fp), data, source, index_entry, mtime)
                return self._augment_snapshot_meta(data, sid, summary_item), summary_item, 200

            # 兜底扫描非标准文件名（匹配内部 id 字段，限制扫描数量避免大目录卡顿）
            try:
                names = sorted(os.listdir(str(d)))[:500]
            except OSError:
                names = []
            for fn in names:
                if fn in tried or not fn.endswith(".json") or fn == "index.json" or fn.startswith(".") or fn.endswith(".adj.json"):
                    continue
                fp = self._safe_file_in_dir(d, fn)
                if not fp or not os.path.isfile(fp):
                    continue
                try:
                    if os.path.getsize(fp) == 0:
                        continue
                    with open(fp, "r", encoding="utf-8") as f:
                        data = json.load(f)
                except Exception:
                    continue
                if isinstance(data, dict) and data.get("id") == sid and ("graph" in data or "summary" in data):
                    index_entry = by_filename.get(fn) or {}
                    mtime = os.path.getmtime(fp)
                    summary_item = self._build_summary_item(sid, fn, data, source, index_entry, mtime)
                    return self._augment_snapshot_meta(data, sid, summary_item), summary_item, 200

        return None, {"error": f"未找到快照 / snapshot not found: {sid}", "hint": "可先调用 GET /api/snapshots 查看可用快照"}, 404

    @staticmethod
    def _augment_snapshot_meta(data, sid, summary_item):
        out = dict(data)
        existing_meta = data.get("_meta") if isinstance(data.get("_meta"), dict) else {}
        meta = dict(existing_meta)
        meta.setdefault("id", sid)
        meta["id"] = meta.get("id") or sid
        meta.setdefault("root", summary_item.get("root", ""))
        if not meta.get("root") and summary_item.get("root"):
            meta["root"] = summary_item["root"]
        meta.setdefault("rootLabel", summary_item.get("rootLabel", ""))
        if not meta.get("rootLabel"):
            meta["rootLabel"] = summary_item.get("rootLabel", "")
        meta.setdefault("language", summary_item.get("language", "auto"))
        if not meta.get("language"):
            meta["language"] = summary_item.get("language", "auto")
        meta.setdefault("createdAt", summary_item.get("createdAt", ""))
        out["_meta"] = meta
        return out

    # ── 按需邻居查询（1-hop / 2-hop）──────────────────────────────────────

    def _load_adj_sidecar(self, sid, info):
        """按 find_snapshot 命中的目录与文件名定位 `<id>.adj.json`；带小规模 mtime 缓存。"""
        dirs = []
        sources = self._snapshot_sources()
        want_source = info.get("source")
        for directory, source in sources:
            if want_source and source == want_source:
                dirs.append((directory, source))
        for pair in sources:
            if pair not in dirs:
                dirs.append(pair)

        filenames = []
        fn_info = info.get("filename")
        if isinstance(fn_info, str) and fn_info.endswith(".json"):
            filenames.append(fn_info[:-5] + ".adj.json")
        filenames.append(f"{sid}.adj.json")
        filenames.append(f"snapshot-{sid}.adj.json")

        for directory, _source in dirs:
            for fn in filenames:
                fp = self._safe_file_in_dir(directory, fn)
                if not fp or not os.path.isfile(fp):
                    continue
                try:
                    st = os.stat(fp)
                    key = (fp, st.st_mtime_ns, st.st_size)
                except OSError:
                    continue
                with self._adj_cache_lock:
                    cached = self._adj_cache.get(key)
                    if isinstance(cached, dict):
                        return cached
                data = self._read_valid_snapshot(fp)
                if not isinstance(data, dict):
                    continue
                # 校验确实是邻接表而非损坏/错名 JSON（值应为含 in/out 的对象）
                sample_val = next(iter(data.values()), None)
                if not isinstance(sample_val, dict) or ("in" not in sample_val and "out" not in sample_val):
                    continue
                with self._adj_cache_lock:
                    # 只保留最近 4 份邻接表，避免大 sidecar 无限累积内存
                    if len(self._adj_cache) >= 4:
                        oldest_key = next(iter(self._adj_cache))
                        self._adj_cache.pop(oldest_key, None)
                    self._adj_cache[key] = data
                return data
        return None

    def get_neighbors(self, sid, query):
        """GET /api/snapshot/<id>/neighbors?nodeId=<id>：优先 sidecar，回退扫描快照 graph。"""
        if not is_valid_id(sid) or sid == "index":
            return err(
                "无效的 snapshot id / invalid snapshot id",
                "snapshot id 仅允许字母、数字、`.`、`_`、`-`",
            ), 400
        node_id = query.get("nodeId", [None])[0] if isinstance(query, dict) else None
        if (
            not isinstance(node_id, str)
            or not node_id
            or "\x00" in node_id
            or len(node_id) > 2048
        ):
            return err(
                "缺少或无效的 nodeId 参数 / valid nodeId query parameter is required",
                "示例：/api/snapshot/<id>/neighbors?nodeId=sym:...",
            ), 400

        data, info, status = self.find_snapshot(sid)
        if data is None:
            return err(info.get("error", "snapshot not found"), info.get("hint", "")), status

        adj = self._load_adj_sidecar(sid, info)
        result = _neighbors_from_adj(adj, node_id) if adj is not None else _neighbors_from_snapshot_graph(data, node_id)
        result["nodeId"] = node_id
        return ok(result), 200

    def search_snapshot(self, sid, query):
        """GET /api/snapshot/<id>/search?q=<query>&limit=24：搜索全量 `.adj.json` 索引（覆盖多项目工作区全部符号）。"""
        if not is_valid_id(sid) or sid == "index":
            return err(
                "无效的 snapshot id / invalid snapshot id",
                "snapshot id 仅允许字母、数字、`.`、`_`、`-`",
            ), 400
        q_raw = query.get("q", [""])[0] if isinstance(query, dict) else ""
        if not isinstance(q_raw, str) or "\x00" in q_raw or len(q_raw) > 256:
            return err("无效的搜索关键词 / invalid query parameter q", ""), 400
        limit_raw = query.get("limit", ["24"])[0] if isinstance(query, dict) else "24"
        try:
            limit = min(max(int(limit_raw), 1), 60)
        except (TypeError, ValueError):
            limit = 24

        data, info, status = self.find_snapshot(sid)
        if data is None:
            return err(info.get("error", "snapshot not found"), info.get("hint", "")), status

        adj = self._load_adj_sidecar(sid, info)
        result = _search_full_index(adj, data, q_raw, limit=limit)
        result["query"] = q_raw.strip()
        return ok(result), 200

    def get_source(self, sid, query):
        """GET /api/snapshot/<id>/source?file=...&line=...&context=0..7：读取快照根目录内真实源码片段。"""
        if not is_valid_id(sid) or sid == "index":
            return err("无效的 snapshot id / invalid snapshot id", ""), 400
        q = query if isinstance(query, dict) else {}
        fp_raw = q.get("file", [None])[0]
        if not isinstance(fp_raw, str) or not fp_raw.strip() or "\x00" in fp_raw:
            return err("缺少或无效的 file 参数", "请传相对根目录的文件路径，如 src/a.rs"), 400
        fp_clean = fp_raw.strip().replace("\\", "/")
        if fp_clean.startswith("/") or re.match(r"^[A-Za-z]:/", fp_clean):
            return err("拒绝绝对文件路径，仅允许快照根目录内的相对路径", "改用相对路径，如 src/a.rs"), 400
        try:
            line = int(q.get("line", ["1"])[0])
            context = int(q.get("context", ["7"])[0])
        except (TypeError, ValueError):
            return err("line / context 必须为整数", "line >= 1，context 取值 0..7"), 400
        if line < 1 or context < 0 or context > 7:
            return err("line 必须 >= 1 且 context 必须在 0..7 之间", ""), 400

        data, info, status = self.find_snapshot(sid)
        if data is None:
            return err(info.get("error", "snapshot not found"), info.get("hint", "")), status
        root = info.get("root") if isinstance(info, dict) else ""
        if not isinstance(root, str) or not root or root.startswith("<"):
            return err("快照缺少可用的本地根目录（可能已脱敏或离线导入）", "请重新分析本地目录且不要启用 root 脱敏"), 400
        root_real = os.path.realpath(root)
        if not os.path.isdir(root_real):
            return err("快照根目录不存在或不可用", ""), 404
        target_real = os.path.realpath(os.path.join(root_real, fp_clean))
        try:
            inside = os.path.commonpath([root_real, target_real]) == root_real
        except ValueError:
            inside = False
        if not inside:
            return err("拒绝访问快照根目录之外的文件（目录穿越或软链接越界）", ""), 403
        if not os.path.isfile(target_real):
            return err("目标文件不存在或不是普通文件", fp_clean), 404
        try:
            if os.path.getsize(target_real) > MAX_SOURCE_BYTES:
                return err("源文件超过 2 MiB 大小限制", ""), 413
            with open(target_real, "rb") as f:
                raw = f.read(MAX_SOURCE_BYTES + 1)
        except OSError:
            return err("读取源文件失败", ""), 404
        if len(raw) > MAX_SOURCE_BYTES:
            return err("源文件超过 2 MiB 大小限制", ""), 413
        if b"\x00" in raw:
            return err("拒绝二进制文件（包含 NUL 字节）", ""), 415
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            return err("文件不是有效的 UTF-8 文本", ""), 415

        # 目标行前后各 context 行，默认共 15 行；靠近首尾不足时从另一侧补齐
        all_lines = text.splitlines()
        total = len(all_lines)
        cur = min(line, total) if total > 0 else 1
        window = 2 * context + 1
        start = max(1, cur - context)
        if total >= window and start + window - 1 > total:
            start = total - window + 1
        end = min(total, start + window - 1)
        lines = all_lines[start - 1:end]
        rel_norm = os.path.relpath(target_real, root_real).replace(os.sep, "/")
        abs_posix = target_real.replace(os.sep, "/")
        editor_url = f"vscode://file{urllib.parse.quote(abs_posix, safe='/')}:{cur}"
        return ok({
            "file": rel_norm, "line": cur, "startLine": start,
            "lines": lines, "editorUrl": editor_url,
        }), 200

    def get_audit(self, sid):
        """GET /api/snapshot/<id>/audit：基于全量真实 CALLS 边计算模块互调 / 高扇入 / 边界聚集 / 疑似孤岛。"""
        if not is_valid_id(sid) or sid == "index":
            return err("无效的 snapshot id / invalid snapshot id", ""), 400
        data, info, status = self.find_snapshot(sid)
        if data is None:
            return err(info.get("error", "snapshot not found"), info.get("hint", "")), status
        adj = self._load_adj_sidecar(sid, info)
        nodes_by_id, out_adj, in_adj, err_payload, st = _full_call_graph_from_snapshot(adj, data)
        if err_payload is not None:
            return err_payload, st
        return ok(_compute_architecture_audit(nodes_by_id, out_adj, in_adj)), 200

    def get_path(self, sid, query):
        """GET /api/snapshot/<id>/path?from=<id>&to=<id>&maxDepth=6：最短真实调用链 / 追到入口 / 追到 FFI。"""
        if not is_valid_id(sid) or sid == "index":
            return err("无效的 snapshot id / invalid snapshot id", ""), 400
        q = query if isinstance(query, dict) else {}
        from_id = q.get("from", [None])[0]
        to_raw = q.get("to", [None])[0]
        to_id = to_raw if isinstance(to_raw, str) and to_raw != "" else None
        if not isinstance(from_id, str) or not from_id or "\x00" in from_id or len(from_id) > 2048:
            return err("缺少或无效的 from 参数", "示例：/api/snapshot/<id>/path?from=s1&to=s4&maxDepth=6"), 400
        md_raw = q.get("maxDepth", ["6"])[0]
        try:
            max_depth = min(6, max(0, int(md_raw)))
        except (TypeError, ValueError):
            return err("maxDepth 必须为整数", "默认与上限均为 6"), 400

        data, info, status = self.find_snapshot(sid)
        if data is None:
            return err(info.get("error", "snapshot not found"), info.get("hint", "")), status
        adj = self._load_adj_sidecar(sid, info)
        nodes_by_id, out_adj, in_adj, err_payload, st = _full_call_graph_from_snapshot(adj, data)
        if err_payload is not None:
            return err_payload, st
        if from_id not in nodes_by_id:
            return err(f"起点节点不在全量 CALLS 索引中: {from_id}", "请从搜索或星环中选择真实符号节点"), 404
        if to_id is not None and to_id not in nodes_by_id:
            return err(f"终点节点不在全量 CALLS 索引中: {to_id}", "请从搜索或星环中选择真实符号节点"), 404

        if to_id is not None:
            res = _bfs_path_forward(out_adj, nodes_by_id, from_id, goal=to_id, max_depth=max_depth)
            if res is None:
                return ok({"mode": None, "nodes": [], "edges": []}), 200
            nodes, edges = res
            return ok({"mode": "target", "nodes": nodes, "edges": edges}), 200

        # 仅传 from：反向寻最近入口（insights.entryPoints 与真实 main，绝不把零入边盲判入口），正向寻最近 FFI 边界
        insights = data.get("insights") if isinstance(data.get("insights"), dict) else {}
        entry_ids = set()
        for ep in (insights.get("entryPoints") or []):
            if isinstance(ep, str) and ep in nodes_by_id:
                entry_ids.add(ep)
            elif isinstance(ep, dict):
                eid = ep.get("id")
                if isinstance(eid, str) and eid in nodes_by_id:
                    entry_ids.add(eid)
                elif ep.get("name"):
                    for nid, n in nodes_by_id.items():
                        if n.get("label") == ep["name"] and (not ep.get("file") or n.get("file") == ep["file"]):
                            entry_ids.add(nid)
        for nid, n in nodes_by_id.items():
            lbl = str(n.get("label") or "")
            if lbl == "main" or lbl.endswith("::main") or nid.endswith("::main"):
                entry_ids.add(nid)
        ffi_ids = {nid for nid, n in nodes_by_id.items() if n.get("ffi")}

        entry_res = _bfs_nearest_entry(in_adj, nodes_by_id, entry_ids, from_id, max_depth=max_depth) if entry_ids else None
        ffi_res = _bfs_path_forward(out_adj, nodes_by_id, from_id, max_depth=max_depth, goal_set=ffi_ids) if ffi_ids else None
        if entry_res is not None and (ffi_res is None or len(entry_res[1]) <= len(ffi_res[1])):
            return ok({"mode": "entry", "nodes": entry_res[0], "edges": entry_res[1]}), 200
        if ffi_res is not None:
            return ok({"mode": "ffi", "nodes": ffi_res[0], "edges": ffi_res[1]}), 200
        return ok({"mode": None, "nodes": [], "edges": []}), 200

    def _update_index_entry(self, entry):
        """原子更新 observatory 目录下的 index.json（保持 legacy 兼容的 list 结构）。"""
        with self.index_lock:
            idx_path = self.snapshot_dir / "index.json"
            items = []
            try:
                if idx_path.is_file() and idx_path.stat().st_size > 0:
                    with open(idx_path, "r", encoding="utf-8") as f:
                        raw = json.load(f)
                    if isinstance(raw, list):
                        items = [x for x in raw if isinstance(x, dict) and x.get("id") != entry["id"]]
            except Exception:
                items = []
            items.append(entry)
            _atomic_write_json(str(self.snapshot_dir), items)

    # ── 异步分析任务 ──────────────────────────────────────────────

    def start_analyze_job(self, body):
        if not isinstance(body, dict):
            return err("请求体必须为 JSON 对象 / JSON body must be an object", "传入 JSON 请求体"), 400
        root_raw = body.get("root")
        if not isinstance(root_raw, str) or not root_raw.strip():
            return err("root 不能为空 / root is required", "请提供要分析项目的绝对路径"), 400
        if "\x00" in root_raw:
            return err("root 路径包含非法字符", ""), 400
        root = os.path.abspath(os.path.expanduser(root_raw.strip()))
        if not os.path.isdir(root):
            return err(f"目标目录不存在 / root directory not found: {root}", "请确认路径正确且为文件夹"), 400

        language = body.get("language", "auto")
        language = str(language or "auto").strip().lower()
        if language not in ANALYZE_LANGUAGES:
            return err(
                f"不支持的语言 / unsupported language: {language}",
                "可选：" + ", ".join(SUPPORTED_LANGUAGES),
            ), 400
        workspace = bool(body.get("workspace", False))
        redact_root = bool(body.get("redactRoot", False))

        timeout = body.get("timeout", self.default_timeout)
        try:
            timeout = float(timeout)
        except (TypeError, ValueError):
            timeout = self.default_timeout
        if timeout <= 0:
            timeout = self.default_timeout
        timeout = min(max(timeout, 1.0), 3600.0)

        bin_path = self.bin_path
        if not is_executable_file(bin_path):
            bin_path = find_codelattice_bin(None, self.repo_root)
            self.bin_path = bin_path
        if not is_executable_file(bin_path):
            return err(
                "未找到可执行的 codelattice 二进制 / codelattice binary not available",
                "使用 --bin <path> 或设置 CODELATTICE_BIN 环境变量后重试",
            ), 503

        root_label = os.path.basename(root.rstrip("/\\")) or root
        with self.jobs_lock:
            for jid, j in self.jobs.items():
                if j.get("status") == "running":
                    payload = err(
                        f"已有分析任务正在运行 / another analysis job is running: {jid}",
                        "请先轮询该任务或调用取消接口后再发起新分析",
                    )
                    payload["activeJobId"] = jid
                    return payload, 409

            job_id = "job-" + uuid.uuid4().hex[:8]
            while job_id in self.jobs:
                job_id = "job-" + uuid.uuid4().hex[:8]
            snap_id = time.strftime("obs-%Y%m%d-%H%M%S", time.gmtime()) + "-" + uuid.uuid4().hex[:6]
            while (self.snapshot_dir / f"{snap_id}.json").exists():
                snap_id = "obs-" + uuid.uuid4().hex[:12]

            tmp_path = str(self.snapshot_dir / f".tmp.{os.getpid()}.{uuid.uuid4().hex}")
            distill_tmp = str(self.snapshot_dir / f".tmp.{os.getpid()}.{uuid.uuid4().hex}.out")
            adj_tmp = str(self.snapshot_dir / f".tmp.{os.getpid()}.{uuid.uuid4().hex}.adj")
            final_path = str(self.snapshot_dir / f"{snap_id}.json")

            fallback_cmd = None
            if workspace:
                # workspace 模式优先走 inspect + 逐项目 analyze --format json 全量蒸馏（突破 webui-snapshot 150 节点截断）；
                # 仅在 inspect 不可用或全失败时回退原 analyze-workspace --format webui-snapshot 契约。
                cli_args = ["analyze-workspace", "--root", root, "--format", "webui-snapshot"]
                fallback_cmd = nice_prefix() + [bin_path] + cli_args
            else:
                # 主路径：未截断全图 --format json --profile full
                # 注意 --redact-root 仅 webui-snapshot 支持（json 下 CLI 会报错），脱敏改在蒸馏后 Python 侧完成
                cli_args = [
                    "analyze", "--root", root, "--language", language,
                    "--format", "json", "--profile", "full",
                ]
                fallback_args = [
                    "analyze", "--root", root, "--language", language,
                    "--format", "webui-snapshot", "--profile", "full",
                ]
                if redact_root:
                    fallback_args.append("--redact-root")
                fallback_cmd = nice_prefix() + [bin_path] + fallback_args
            full_cmd = nice_prefix() + [bin_path] + cli_args

            job = {
                "jobId": job_id,
                "status": "running",
                "progress": "",
                "snapshotId": None,
                "error": None,
                "root": root,
                "rootLabel": root_label,
                "language": language,
                "workspace": workspace,
                "redactRoot": redact_root,
                "startMonotonic": time.monotonic(),
                "finishedMonotonic": None,
                "done": False,
                "_cancel_event": threading.Event(),
                "_publish_lock": threading.Lock(),
                "_proc": None,
                "_procs": set(),
                "_reaped": False,
                "_stderr_tail": [],
                "_tmp_paths": [tmp_path, distill_tmp, adj_tmp],
                "_sid": snap_id,
                "_bin_path": bin_path,
            }
            self.jobs[job_id] = job

        t = threading.Thread(
            target=self._run_analyze_job,
            args=(job, full_cmd, tmp_path, final_path, timeout, fallback_cmd, distill_tmp, adj_tmp),
            name=f"observatory-analyze-{job_id}",
            daemon=True,
        )
        t.start()
        return ok({
            "jobId": job_id,
            "status": "running",
            "root": root,
            "rootLabel": root_label,
            "language": language,
            "workspace": workspace,
        }), 202

    def _append_progress_line(self, job, line):
        line = line.strip()
        if not line:
            return
        with self.jobs_lock:
            job["progress"] = line[-500:]
            tail = job["_stderr_tail"]
            tail.append(line)
            if len(tail) > 60:
                del tail[:-60]

    def _drain_stderr(self, job, stream):
        """持续读取 stderr（兼容 \n 与 \r 进度条），实时更新 job['progress']。"""
        buf = ""
        try:
            while True:
                try:
                    chunk = stream.read1(4096)
                except AttributeError:
                    chunk = stream.read(4096)
                if not chunk:
                    break
                buf += chunk.decode("utf-8", errors="replace")
                parts = re.split(r"[\r\n]+", buf)
                buf = parts.pop() if parts else ""
                for part in parts:
                    self._append_progress_line(job, part)
                if len(buf) > 4096:
                    self._append_progress_line(job, buf)
                    buf = ""
            if buf:
                self._append_progress_line(job, buf)
        except Exception:
            pass

    def _spawn_and_wait(self, job, cmd, out_path, deadline):
        """执行一次 CLI 子进程（stdout 落 out_path、stderr 实时进 progress），返回 (rc, timed_out)。

        子进程句柄挂到 job['_proc'] 以支持 cancel_job 即时 kill；本函数退出前必定回收子进程并关闭文件。
        """
        proc = None
        out_f = None
        reader = None
        timed_out = False
        try:
            out_f = open(out_path, "wb")
            with self.jobs_lock:
                if job["_cancel_event"].is_set():
                    return None, False
            proc = subprocess.Popen(
                cmd,
                stdout=out_f,
                stderr=subprocess.PIPE,
                stdin=subprocess.DEVNULL,
                cwd=str(self.repo_root),  # 不在目标仓库内运行或落盘
                start_new_session=(os.name == "posix"),
            )
            with self.jobs_lock:
                job["_proc"] = proc
                job.setdefault("_procs", set()).add(proc)
                job["_reaped"] = False
                already_cancelled = job["_cancel_event"].is_set()
            if already_cancelled:
                terminate_process(proc)

            reader = threading.Thread(
                target=self._drain_stderr, args=(job, proc.stderr),
                name=f"observatory-stderr-{job['jobId']}", daemon=True,
            )
            reader.start()

            while True:
                if proc.poll() is not None:
                    break
                if job["_cancel_event"].is_set():
                    terminate_process(proc)
                    break
                if time.monotonic() >= deadline:
                    timed_out = True
                    terminate_process(proc)
                    break
                time.sleep(0.1)

            try:
                proc.wait(timeout=10)
            except Exception:
                terminate_process(proc, grace_sec=2.0)
            job["_reaped"] = True
            return proc.returncode, timed_out
        finally:
            if out_f is not None:
                try:
                    out_f.close()
                except Exception:
                    pass
            if proc is not None:
                if proc.poll() is None:
                    terminate_process(proc, grace_sec=2.0)
                try:
                    proc.wait(timeout=2)
                except Exception:
                    pass
                if reader is not None:
                    reader.join(timeout=2.0)
                with self.jobs_lock:
                    if job.get("_proc") is proc:
                        job["_proc"] = None
                    if isinstance(job.get("_procs"), set):
                        job["_procs"].discard(proc)

    def _run_workspace_full_collect(self, job, bin_path, root, tmp_path, deadline):
        """工作区全量采集：inspect 发现全部可分析子项目 → 按层级并行 analyze --format json 合并未截断全图。

        - 浅层父项目优先运行，用其真实 analyzedFiles / 节点文件实路径标记已覆盖目录，自动跳过嵌套重复分析；
        - 同层级互不嵌套的兄弟子项目并发（最多 4 路），将几十个库的工作区耗时缩短 3–4 倍；
        - 返回 (merged_raw_dict, langs_list, extra_limitations, timed_out)；若 inspect 不可用或无有效项目返回 (None, [], [], False) 以便回退。
        """
        inspect_tmp = tmp_path + ".inspect"
        if inspect_tmp not in job["_tmp_paths"]:
            job["_tmp_paths"].append(inspect_tmp)

        job["progress"] = "正在盘点工作区全部子项目…"
        inspect_cmd = nice_prefix() + [bin_path, "inspect", "--root", root, "--format", "json"]
        rc, timed_out = self._spawn_and_wait(job, inspect_cmd, inspect_tmp, min(deadline, time.monotonic() + 45.0))
        if job["_cancel_event"].is_set() or timed_out:
            return None, [], [], timed_out
        if rc != 0:
            return None, [], [], False

        insp = self._read_valid_snapshot(inspect_tmp)
        if not isinstance(insp, dict):
            return None, [], [], False

        # 与 workspace_analyze.rs 保持一致：projects ∪ sourceOnlyAreas 中 analyzable == True 的候选行
        candidates = []
        seen_cand = set()
        for bucket in ("projects", "sourceOnlyAreas"):
            rows = insp.get(bucket)
            if not isinstance(rows, list):
                continue
            for row in rows:
                if not isinstance(row, dict) or not row.get("analyzable"):
                    continue
                lang = str(row.get("language") or "").strip().lower()
                if not lang or lang == "auto" or lang not in ANALYZE_LANGUAGES:
                    continue
                rel_path = str(row.get("relativePath") or ".").strip() or "."
                key = (rel_path, lang)
                if key in seen_cand:
                    continue
                seen_cand.add(key)
                sf_cnt = int(row.get("sourceFileCount") or 0)
                depth = 0 if rel_path in ("", ".") else len([s for s in rel_path.strip("/").split("/") if s])
                candidates.append((depth, rel_path, lang, sf_cnt))

        if not candidates:
            return None, [], [], False

        # 按目录深度分组：先跑浅层父项目，再跑深层子项目，既能精确去重嵌套成员，又能对同层兄弟仓库 4 路并发
        by_depth = {}
        for depth, rel_path, lang, sf_cnt in candidates:
            by_depth.setdefault(depth, []).append((rel_path, lang, sf_cnt))

        merged_nodes = []
        merged_edges = []
        seen_langs = set()
        failure_notes = []
        covered_dirs_by_lang = {}   # lang -> set of realpath dirs covered by parent analyzed files
        covered_files_by_lang = {}  # lang -> set of realpath source files already analyzed
        merged_count = 0
        total = len(candidates)
        done_cnt = 0
        progress_lock = threading.Lock()

        def is_already_covered(proj_real, lang):
            cdirs = covered_dirs_by_lang.get(lang)
            if cdirs and proj_real in cdirs:
                return True
            cfiles = covered_files_by_lang.get(lang)
            if cfiles:
                pref = proj_real + os.sep
                for fp in cfiles:
                    if fp.startswith(pref):
                        return True
            return False

        def record_coverage(proj_raw, proj_real, lang):
            cdirs = covered_dirs_by_lang.setdefault(lang, set())
            cfiles = covered_files_by_lang.setdefault(lang, set())
            cdirs.add(proj_real)
            analyzed_files = ((proj_raw.get("analysis") or {}).get("analyzedFiles") or [])
            file_paths = []
            if isinstance(analyzed_files, list) and analyzed_files:
                file_paths.extend(af for af in analyzed_files if isinstance(af, str) and af)
            else:
                g = proj_raw.get("graph") if isinstance(proj_raw.get("graph"), dict) else {}
                for n in (g.get("nodes") or []):
                    if isinstance(n, dict) and _raw_rel_node_kind(n) in ("file", "symbol"):
                        props = n.get("properties") if isinstance(n.get("properties"), dict) else {}
                        fp = _file_path_of(_raw_rel_node_kind(n), n, props, proj_real)
                        if fp and not fp.startswith(".."):
                            file_paths.append(fp)
            for af in file_paths:
                abs_af = os.path.realpath(af if os.path.isabs(af) else os.path.join(proj_real, af))
                cfiles.add(abs_af)
                cur = os.path.dirname(abs_af)
                while cur and cur.startswith(proj_real) and len(cur) >= len(proj_real):
                    cdirs.add(cur)
                    nxt = os.path.dirname(cur)
                    if nxt == cur:
                        break
                    cur = nxt

        def run_one(item_idx, rel_path, lang):
            if job["_cancel_event"].is_set():
                return ("cancelled", rel_path, lang, None, None)
            if time.monotonic() >= deadline:
                return ("timeout", rel_path, lang, None, None)
            proj_root = root if rel_path in ("", ".") else os.path.join(root, rel_path)
            if not os.path.isdir(proj_root):
                return ("skip", rel_path, lang, None, None)
            proj_real = os.path.realpath(proj_root)
            proj_tmp = f"{tmp_path}.p{item_idx}"
            with self.jobs_lock:
                job["_tmp_paths"].append(proj_tmp)
            proj_cmd = nice_prefix() + [
                bin_path, "analyze", "--root", proj_root, "--language", lang,
                "--format", "json", "--profile", "full",
            ]
            proj_deadline = min(deadline, time.monotonic() + 120.0)
            p_rc, p_to = self._spawn_and_wait(job, proj_cmd, proj_tmp, proj_deadline)
            if job["_cancel_event"].is_set():
                safe_unlink(proj_tmp)
                return ("cancelled", rel_path, lang, None, None)
            if p_to:
                safe_unlink(proj_tmp)
                return ("timeout_global" if time.monotonic() >= deadline else "timeout_one", rel_path, lang, None, None)
            proj_raw = self._read_valid_snapshot(proj_tmp) if p_rc == 0 else None
            safe_unlink(proj_tmp)
            if p_rc != 0 or not is_raw_full_graph(proj_raw):
                return ("fail", rel_path, lang, p_rc, None)
            return ("ok", rel_path, lang, proj_raw, proj_real)

        known_rel_paths = [rp for _d, rp, _lg, _sf in candidates]
        seq_id = 0
        for depth in sorted(by_depth.keys()):
            if job["_cancel_event"].is_set():
                return None, [], [], False
            if time.monotonic() >= deadline:
                return None, [], [], True

            level_items = []
            for rel_path, lang, _sf_cnt in by_depth[depth]:
                proj_root = root if rel_path in ("", ".") else os.path.join(root, rel_path)
                if not os.path.isdir(proj_root):
                    done_cnt += 1
                    continue
                proj_real = os.path.realpath(proj_root)
                if is_already_covered(proj_real, lang):
                    done_cnt += 1
                    continue
                seq_id += 1
                level_items.append((seq_id, rel_path, lang))

            if not level_items:
                continue

            workers = min(4, len(level_items))
            with ThreadPoolExecutor(max_workers=workers) as ex:
                futs = [ex.submit(run_one, sid_i, rp, lg) for sid_i, rp, lg in level_items]
                for fut in as_completed(futs):
                    status_tag, rel_path, lang, payload, proj_real = fut.result()
                    with progress_lock:
                        done_cnt += 1
                        job["progress"] = f"工作区分析 ({done_cnt}/{total}): {rel_path} ({lang})…"
                    if status_tag == "cancelled":
                        return None, [], [], False
                    if status_tag in ("timeout", "timeout_global"):
                        return None, [], [], True
                    if status_tag == "timeout_one":
                        failure_notes.append(f"跳过超时子项目 {lang} @ {rel_path}（>120s）")
                        continue
                    if status_tag == "fail":
                        failure_notes.append(f"跳过子项目 {lang} @ {rel_path}（rc={payload}）")
                        continue
                    if status_tag == "ok" and payload is not None:
                        record_coverage(payload, proj_real, lang)
                        proj_root = root if rel_path in ("", ".") else os.path.join(root, rel_path)
                        ns_nodes, ns_edges = _namespace_workspace_project_graph(
                            payload, rel_path, proj_root, ws_root=root, known_rel_paths=known_rel_paths
                        )
                        merged_nodes.extend(ns_nodes)
                        merged_edges.extend(ns_edges)
                        seen_langs.add(lang)
                        merged_count += 1

        if merged_count == 0:
            return None, [], failure_notes, False

        merged_raw = {
            "root": root,
            "rootLabel": os.path.basename(root.rstrip("/\\")) or root,
            "language": sorted(seen_langs)[0] if len(seen_langs) == 1 else "workspace",
            "analyzedAt": now_iso(),
            "graph": {"nodes": merged_nodes, "edges": merged_edges},
        }
        return merged_raw, sorted(seen_langs), failure_notes, False

    def _run_analyze_job(self, job, cmd, tmp_path, final_path, timeout_sec,
                         fallback_cmd=None, distill_tmp=None, adj_tmp=None):
        timed_out = False
        deadline = job["startMonotonic"] + timeout_sec
        try:
            use_distill = False
            raw_data = None
            ws_langs = None
            ws_limitations = None
            rc = 0

            if job.get("workspace"):
                # 工作区优先走 inspect + 逐项目全图蒸馏（覆盖全部子项目，突破 150 节点上限）
                bin_path = job.get("_bin_path") or self.bin_path
                ws_raw, ws_langs_found, ws_notes, timed_out = self._run_workspace_full_collect(
                    job, bin_path, job["root"], tmp_path, deadline
                )
                if job["_cancel_event"].is_set() and not timed_out:
                    with job["_publish_lock"]:
                        job["status"] = "cancelled"
                        job["error"] = None
                    return
                if timed_out:
                    with job["_publish_lock"]:
                        job["status"] = "failed"
                        job["error"] = f"分析超时（超过 {int(timeout_sec)} 秒未完成）/ analysis timed out"
                    return
                if ws_raw is not None:
                    use_distill = True
                    raw_data = ws_raw
                    ws_langs = ws_langs_found
                    ws_limitations = ws_notes
                else:
                    # inspect 不可用或未命中全图时自动回退原 analyze-workspace --format webui-snapshot
                    job["progress"] = "回退 analyze-workspace --format webui-snapshot…"
                    rc, timed_out = self._spawn_and_wait(job, cmd, tmp_path, deadline)
            else:
                rc, timed_out = self._spawn_and_wait(job, cmd, tmp_path, deadline)

            if job["_cancel_event"].is_set() and not timed_out:
                with job["_publish_lock"]:
                    job["status"] = "cancelled"
                    job["error"] = None
                return

            if timed_out:
                with job["_publish_lock"]:
                    job["status"] = "failed"
                    job["error"] = f"分析超时（超过 {int(timeout_sec)} 秒未完成）/ analysis timed out"
                return

            # 单仓优先走 --format json 全图蒸馏；若 --language auto 命中多语言工作区盘点包（无 graph 字段），自动升级为工作区全图蒸馏
            if not job.get("workspace"):
                peek = self._read_valid_snapshot(tmp_path) if rc == 0 else None
                is_auto_ws_inventory = (
                    isinstance(peek, dict)
                    and "analyzedProjects" in peek
                    and "graph" not in peek
                )
                if rc == 0 and is_raw_full_graph(peek):
                    use_distill = True
                    raw_data = peek
                elif rc == 0 and is_auto_ws_inventory:
                    job["progress"] = "检测到多语言工作区，自动切换全工作区分析…"
                    bin_path = job.get("_bin_path") or self.bin_path
                    ws_raw, ws_langs_found, ws_notes, timed_out = self._run_workspace_full_collect(
                        job, bin_path, job["root"], tmp_path, deadline
                    )
                    if job["_cancel_event"].is_set() and not timed_out:
                        with job["_publish_lock"]:
                            job["status"] = "cancelled"
                            job["error"] = None
                        return
                    if timed_out:
                        with job["_publish_lock"]:
                            job["status"] = "failed"
                            job["error"] = f"分析超时（超过 {int(timeout_sec)} 秒未完成）/ analysis timed out"
                        return
                    if ws_raw is not None:
                        job["workspace"] = True
                        use_distill = True
                        raw_data = ws_raw
                        ws_langs = ws_langs_found
                        ws_limitations = ws_notes
                    else:
                        with job["_publish_lock"]:
                            job["status"] = "failed"
                            job["error"] = "检测到多语言目录，但未找到可分析的子项目 / no analyzable subprojects found"
                        return
                elif fallback_cmd is not None:
                    # 二进制拒绝 --format json 或返回非全图格式时自动回退 webui-snapshot
                    sys.stderr.write(
                        f"[observatory] analyze --format json 不可用（rc={rc}），回退 --format webui-snapshot\n"
                    )
                    job["progress"] = "回退 analyze --format webui-snapshot 重试中…"
                    rc, timed_out = self._spawn_and_wait(job, fallback_cmd, tmp_path, deadline)
                    if job["_cancel_event"].is_set() and not timed_out:
                        with job["_publish_lock"]:
                            job["status"] = "cancelled"
                            job["error"] = None
                        return
                    if timed_out:
                        with job["_publish_lock"]:
                            job["status"] = "failed"
                            job["error"] = f"分析超时（超过 {int(timeout_sec)} 秒未完成）/ analysis timed out"
                        return

            if not use_distill and rc != 0:
                with job["_publish_lock"]:
                    tail_text = "\n".join(job["_stderr_tail"][-8:]).strip() or "(无 stderr 输出)"
                    job["status"] = "failed"
                    job["error"] = f"分析失败（退出码 {rc}）/ analysis failed:\n{tail_text[-1500:]}"
                return

            if not use_distill:
                # 原子发布前校验 JSON 非空、为 dict 且含 graph 或 summary
                data = self._read_valid_snapshot(tmp_path)
                if not data or ("graph" not in data and "summary" not in data):
                    with job["_publish_lock"]:
                        job["status"] = "failed"
                        job["error"] = "生成的快照不是有效 JSON 对象或缺少 graph/summary 字段 / invalid snapshot JSON"
                    return

            distill_tmp = distill_tmp or (tmp_path + ".distill")
            if distill_tmp not in job["_tmp_paths"]:
                job["_tmp_paths"].append(distill_tmp)

            with job["_publish_lock"]:
                if job["_cancel_event"].is_set():
                    job["status"] = "cancelled"
                    job["error"] = None
                    return

                if use_distill:
                    job["progress"] = "正在蒸馏全量调用图为 webui.snapshot.v1…"
                    distilled, adj = distill_full_graph(
                        raw_data, root=job["root"],
                        language=("workspace" if job.get("workspace") else job["language"]),
                        redact_root=bool(job.get("redactRoot")),
                        languages=ws_langs,
                        workspace_mode=bool(job.get("workspace")),
                        extra_limitations=ws_limitations,
                    )
                    raw_data = None
                    # 先原子落邻接 sidecar，再原子发布主快照，保证快照可见时 sidecar 已就绪
                    if adj is not None:
                        adj_final = final_path[:-5] + ".adj.json" if final_path.endswith(".json") else (final_path + ".adj.json")
                        adj_tmp = adj_tmp or (adj_final + f".tmp.{os.getpid()}.{uuid.uuid4().hex}")
                        if adj_tmp not in job["_tmp_paths"]:
                            job["_tmp_paths"].append(adj_tmp)
                        with open(adj_tmp, "w", encoding="utf-8") as af:
                            json.dump(adj, af, ensure_ascii=False, separators=(",", ":"))
                            af.flush()
                            os.fsync(af.fileno())
                        os.replace(adj_tmp, adj_final)
                    with open(distill_tmp, "w", encoding="utf-8") as wf:
                        json.dump(distilled, wf, ensure_ascii=False, separators=(",", ":"))
                        wf.flush()
                        os.fsync(wf.fileno())
                    data = distilled
                    os.replace(distill_tmp, final_path)
                else:
                    if job.get("redactRoot"):
                        # workspace 与回退路径统一在发布前做 Python 侧 root 脱敏（幂等）
                        try:
                            raw_txt = json.dumps(data, ensure_ascii=False).replace(job["root"], "<redacted-root>")
                            data = json.loads(raw_txt)
                            with open(tmp_path, "w", encoding="utf-8") as wf:
                                json.dump(data, wf, ensure_ascii=False)
                        except Exception:
                            pass
                    os.replace(tmp_path, final_path)

                # index.json 同步更新失败不阻断主流程（目录扫描仍可发现该快照）
                try:
                    s = data.get("summary") if isinstance(data.get("summary"), dict) else {}
                    gs = data.get("graph", {}).get("summary", {}) if isinstance(data.get("graph"), dict) else {}
                    langs = data.get("languages") or s.get("languages") or []
                    if not isinstance(langs, list):
                        langs = []
                    lang_out = data.get("language") or s.get("language") or (
                        langs[0] if len(langs) == 1 else ("workspace" if job.get("workspace") else job["language"])
                    )
                    entry = {
                        "id": job["_sid"],
                        "filename": os.path.basename(final_path),
                        "root": job["root"],
                        "rootLabel": job["rootLabel"],
                        "language": lang_out or job["language"],
                        "languages": langs or ([lang_out] if lang_out else []),
                        "workspaceMode": bool(job.get("workspace")),
                        "createdAt": data.get("generatedAt") or s.get("generatedAt") or now_iso(),
                        "source": "observatory",
                        "schemaVersion": data.get("schemaVersion") or "webui.snapshot.v1",
                        "summary": {
                            "sourceFileCount": s.get("sourceFileCount", 0),
                            "symbolCount": s.get("symbolCount", 0),
                            "nodeCount": s.get("nodeCount", 0),
                            "edgeCount": s.get("edgeCount", 0),
                            "callEdgeCount": gs.get("callEdgeCount", 0) if isinstance(gs, dict) else 0,
                        },
                    }
                    self._update_index_entry(entry)
                except Exception as exc:
                    sys.stderr.write(f"[observatory] index.json 更新警告: {exc}\n")

                job["snapshotId"] = job["_sid"]
                job["status"] = "completed"
                job["progress"] = "分析完成 / snapshot ready"

        except Exception as exc:
            with job.get("_publish_lock", threading.Lock()):
                if job["_cancel_event"].is_set() and not timed_out:
                    job["status"] = "cancelled"
                    job["error"] = None
                else:
                    job["status"] = "failed"
                    job["error"] = f"分析任务异常 / job error: {exc}"
        finally:
            for p in list(job.get("_tmp_paths", [])):
                safe_unlink(p)
            with self.jobs_lock:
                leftover_proc = job.get("_proc")
                job["_proc"] = None
                job["done"] = True
                job["finishedMonotonic"] = time.monotonic()
            if leftover_proc is not None and leftover_proc.poll() is None:
                terminate_process(leftover_proc, grace_sec=2.0)

    @staticmethod
    def job_public(job):
        end = job.get("finishedMonotonic") or time.monotonic()
        elapsed_ms = max(0, int((end - job["startMonotonic"]) * 1000))
        return {
            "jobId": job["jobId"],
            "status": job["status"],
            "progress": job.get("progress") or "",
            "elapsedMs": elapsed_ms,
            "snapshotId": job.get("snapshotId"),
            "error": job.get("error"),
            "root": job.get("root"),
            "rootLabel": job.get("rootLabel"),
            "language": job.get("language"),
            "workspace": bool(job.get("workspace")),
            "done": bool(job.get("done")),
        }

    def get_job(self, job_id):
        if not is_valid_id(job_id):
            return err("无效的 jobId / invalid jobId", ""), 400
        with self.jobs_lock:
            job = self.jobs.get(job_id)
            if job is None:
                return err(f"任务不存在 / job not found: {job_id}", ""), 404
            return ok(self.job_public(job)), 200

    def cancel_job(self, job_id):
        if not is_valid_id(job_id):
            return err("无效的 jobId / invalid jobId", ""), 400
        with self.jobs_lock:
            job = self.jobs.get(job_id)
            if job is None:
                return err(f"任务不存在 / job not found: {job_id}", ""), 404
            already_done = job["status"] in ("completed", "failed")
            if not already_done:
                job["_cancel_event"].set()
                job["status"] = "cancelled"
                job["error"] = None
            proc = job.get("_proc")
            procs = list(job.get("_procs") or ())
            if proc is not None and proc not in procs:
                procs.append(proc)

        if not already_done:
            for p in procs:
                if p is not None:
                    terminate_process(p)
                    job["_reaped"] = True
            # 同步清理临时文件，保证 cancel 响应返回时无 .tmp.* 残留
            for p in list(job.get("_tmp_paths", [])):
                safe_unlink(p)
            # 若子进程已退出，主动等 worker 完成最后清理（最多 3 秒，避免与测试竞态）
            deadline = time.monotonic() + 3.0
            while not job.get("done") and time.monotonic() < deadline:
                time.sleep(0.05)
            for p in list(job.get("_tmp_paths", [])):
                safe_unlink(p)
            return ok({"jobId": job_id, "status": "cancelled"}), 200

        return ok({"jobId": job_id, "status": job["status"]}), 200

    def shutdown_running_jobs(self):
        """服务退出（Ctrl+C / SIGTERM）时终止所有仍在运行的子进程并清理 .tmp。"""
        with self.jobs_lock:
            jobs = list(self.jobs.values())
        for job in jobs:
            job["_cancel_event"].set()
            proc = job.get("_proc")
            if proc is not None:
                terminate_process(proc, grace_sec=2.0)
            for p in list(job.get("_tmp_paths", [])):
                safe_unlink(p)

    # ── detect-changes ────────────────────────────────────────────

    def detect_changes(self, body):
        if not isinstance(body, dict):
            return err("请求体必须为 JSON 对象 / JSON body must be an object", ""), 400
        root_raw = body.get("root")
        if not isinstance(root_raw, str) or not root_raw.strip():
            return err("root 不能为空 / root is required", "请提供 Git 仓库的绝对路径"), 400
        root = os.path.abspath(os.path.expanduser(root_raw.strip()))
        if not os.path.isdir(root):
            return err(f"目标目录不存在 / directory not found: {root}", ""), 400

        language = str(body.get("language") or "auto").strip().lower()
        if language not in ANALYZE_LANGUAGES and language != "workspace":
            return err(f"不支持的语言 / unsupported language: {language}", "可选：" + ", ".join(SUPPORTED_LANGUAGES)), 400
        scope = str(body.get("scope") or "all").strip()
        if scope not in DETECT_SCOPES:
            return err(
                f"不支持的 scope / unsupported scope: {scope}",
                "可选：all / staged / unstaged / working-tree / head",
            ), 400

        if not is_git_repo_dir(root):
            return err(
                "目标目录不是 Git 仓库，无法审查本地改动 / not a git repository",
                "请在 Git 仓库或其子目录中执行检查，或先运行 git init",
            ), 400

        bin_path = self.bin_path
        if not is_executable_file(bin_path):
            bin_path = find_codelattice_bin(None, self.repo_root)
            self.bin_path = bin_path
        if not is_executable_file(bin_path):
            return err("未找到 codelattice 二进制 / binary not available", "请通过 --bin 或 CODELATTICE_BIN 指定"), 503

        snapshot_id = body.get("snapshotId")
        has_snapshot = snapshot_id is not None and snapshot_id != ""
        if has_snapshot and (not isinstance(snapshot_id, str) or not is_valid_id(snapshot_id) or snapshot_id == "index"):
            return err("无效的 snapshotId", "snapshotId 仅允许字母、数字、`.`、`_`、`-`"), 400

        # 工作区语言 workspace 在发送 CLI 前转为 auto（detect-changes 原生支持 auto）
        resolved_lang = "auto" if language == "workspace" else (detect_primary_language(root) if language == "auto" else language)
        cmd = nice_prefix() + [
            bin_path, "detect-changes",
            "--root", root, "--language", resolved_lang, "--scope", scope,
        ]
        try:
            r = subprocess.run(
                cmd, capture_output=True, text=True, timeout=DETECT_CHANGES_TIMEOUT,
                cwd=str(self.repo_root), stdin=subprocess.DEVNULL,
            )
        except subprocess.TimeoutExpired:
            return err(
                f"本地改动审查超时（{DETECT_CHANGES_TIMEOUT} 秒）/ detect-changes timed out",
                "可先运行代码分析生成快照，或缩小 scope（如 unstaged）",
            ), 504
        except OSError as exc:
            return err(f"无法启动 detect-changes / failed to spawn CLI: {exc}", ""), 500

        parsed = None
        try:
            parsed = json.loads(r.stdout)
        except Exception:
            embedded = extract_embedded_json(r.stdout)
            if embedded and ("risk" in embedded or "changedFiles" in embedded):
                parsed = embedded

        if r.returncode == 0 and isinstance(parsed, dict):
            if parsed.get("error") == "not_a_git_repo":
                return err("目标目录不是 Git 仓库 / not a git repository", "请在 Git 仓库内运行检查"), 400
            if has_snapshot:
                sdata, sinfo, sst = self.find_snapshot(snapshot_id)
                if sdata is None:
                    return err(sinfo.get("error", "snapshot not found"), sinfo.get("hint", "")), sst
                snap_root = sinfo.get("root") or sdata.get("root") or (sdata.get("_meta") or {}).get("root") or ""
                req_real = os.path.realpath(root)
                cli_real = os.path.realpath(str(parsed["root"])) if isinstance(parsed.get("root"), str) and parsed.get("root") else req_real
                root_ok = False
                if isinstance(snap_root, str) and snap_root and not snap_root.startswith("<"):
                    sr = os.path.realpath(snap_root)
                    root_ok = sr == req_real or sr == cli_real
                if not root_ok:
                    return err("快照根目录与当前 Git 根目录不一致，无法叠加冲击波", "请传入与 snapshotId 所属仓库一致的 root"), 400
                adj = self._load_adj_sidecar(snapshot_id, sinfo)
                nodes_by_id, _out_adj, in_adj, err_payload, _st = _full_call_graph_from_snapshot(adj, sdata)
                if err_payload is not None or nodes_by_id is None:
                    # 缺少完整调用索引时 impact 置 null，仍如实返回真实 CLI 审查结果
                    parsed["impact"] = None
                else:
                    parsed["impact"] = _compute_call_impact(nodes_by_id, _out_adj, in_adj, parsed.get("changedSymbols"))
            return ok(parsed), 200

        combined = (r.stderr or "") + "\n" + (r.stdout or "")
        embedded_err = extract_embedded_json(combined)
        msg_from_json = ""
        hint_from_json = ""
        if embedded_err:
            msg_from_json = str(embedded_err.get("message") or embedded_err.get("error") or "")
            hint_from_json = str(embedded_err.get("hint") or "")

        low = combined.lower()
        if "not_a_git_repo" in low or "not a git repository" in low or "不是 git 仓库" in low:
            return err("目标目录不是 Git 仓库 / Root directory is not a git repository",
                       "请在 Git 仓库工作树内运行检查（git init 可初始化仓库）"), 400

        if "语言检测失败" in combined or "无法自动检测语言" in combined:
            return err("未能自动识别项目语言 / could not auto-detect project language",
                       "请在请求中显式传入 language（如 rust、cangjie、typescript、python）"), 400

        stderr_lines = [ln.strip() for ln in (r.stderr or "").splitlines() if ln.strip()]
        fallback_msg = stderr_lines[-1] if stderr_lines else (r.stdout or "").strip()[:300]
        detail = msg_from_json or fallback_msg or f"exit code {r.returncode}"
        detail = detail[:500]
        if "分析" in detail or "失败" in detail or "错误" in detail:
            friendly = f"本地改动审查未通过：{detail}"
        else:
            friendly = f"本地改动审查失败 / detect-changes failed: {detail}"
        return err(friendly, hint_from_json or "请确认目标为 Git 仓库，且语言与 scope 参数正确"), 400

    # ── 目录选择与浏览 ────────────────────────────────────────────

    def pick_directory(self, body):
        body = body if isinstance(body, dict) else {}
        supported = self.native_picker_available()
        dry_run = bool(body.get("dryRun", False))
        if dry_run:
            return ok({
                "dryRun": True,
                "supported": supported,
                "nativePicker": supported,
                "platform": sys.platform,
                "path": body.get("path") if isinstance(body.get("path"), str) else None,
            }), 200
        if not supported:
            return ok({
                "path": None, "supported": False, "nativePicker": False,
                "platform": sys.platform,
                "hint": "当前平台不支持原生目录选择器，请使用 GET /api/fs/list 浏览目录",
            }), 200

        prompt = body.get("prompt") if isinstance(body.get("prompt"), str) and body.get("prompt").strip() else "选择要分析的项目文件夹"
        prompt = prompt.strip()[:200].replace("\\", "\\\\").replace('"', '\\"')
        script = f'POSIX path of (choose folder with prompt "{prompt}")'
        try:
            r = subprocess.run(["osascript", "-e", script], capture_output=True, text=True, timeout=180)
        except subprocess.TimeoutExpired:
            return err("目录选择超时 / folder picker timed out", ""), 504
        except OSError as exc:
            return err(f"无法调用 osascript / osascript failed: {exc}", ""), 500

        if r.returncode != 0:
            se = r.stderr or ""
            if "-128" in se or "User canceled" in se or "用户已取消" in se:
                return ok({"path": None, "cancelled": True, "supported": True}), 200
            return err(f"系统目录选择器失败 / folder picker error: {se.strip()[:300]}", ""), 500

        chosen = (r.stdout or "").strip()
        if not chosen:
            return ok({"path": None, "cancelled": True, "supported": True}), 200
        chosen = os.path.abspath(os.path.expanduser(chosen))
        if not os.path.isdir(chosen):
            return err(f"所选目录无效 / selected path is not a directory: {chosen}", ""), 400
        return ok({"path": chosen, "supported": True}), 200

    def fs_list(self, query):
        raw = (query.get("path", [None])[0] if query else None)
        if raw is None or not str(raw).strip():
            desktop = Path.home() / "Desktop"
            p = desktop if desktop.is_dir() else Path.home()
            target = str(p)
        else:
            raw_s = str(raw).strip()
            if "\x00" in raw_s:
                return err("path 包含非法字符", ""), 400
            target = os.path.abspath(os.path.expanduser(raw_s))

        if not os.path.exists(target):
            return err(f"目录不存在 / directory not found: {target}", ""), 404
        if not os.path.isdir(target):
            return err(f"路径不是目录 / not a directory: {target}", ""), 400
        try:
            names = sorted(os.listdir(target), key=lambda s: (s.startswith("."), s.lower()))
        except PermissionError:
            return err(f"无权限读取目录 / permission denied: {target}", "请检查目录访问权限"), 403
        except OSError as exc:
            return err(f"读取目录失败 / failed to list directory: {exc}", ""), 400

        entries = []
        for name in names:
            if name.startswith("."):
                continue
            sub = os.path.join(target, name)
            if not os.path.isdir(sub):
                continue
            langs = detect_languages_in_dir(sub) if len(entries) < 300 else []
            entries.append({
                "name": name,
                "path": sub,
                "isDir": True,
                "type": "directory",
                "language": langs[0] if langs else None,
                "languages": langs,
                "isGitRepo": os.path.exists(os.path.join(sub, ".git")),
            })

        # 带明确语言标记的项目目录排在前面，方便快速挑选
        entries.sort(key=lambda e: (0 if e["language"] else 1, e["name"].lower()))
        dir_langs = detect_languages_in_dir(target)
        parent = os.path.dirname(target.rstrip(os.sep)) or os.sep
        if parent == target:
            parent = None
        payload = {
            "path": target,
            "parent": parent,
            "name": os.path.basename(target) or target,
            "exists": True,
            "language": dir_langs[0] if dir_langs else None,
            "languages": dir_langs,
            "isGitRepo": is_git_repo_dir(target),
            "entries": entries,
            "directories": entries,
            "items": entries,
            "count": len(entries),
            "home": str(Path.home()),
            "desktop": str(Path.home() / "Desktop"),
        }
        return ok(payload), 200

    def health(self):
        bin_path = self.bin_path
        if not is_executable_file(bin_path):
            bin_path = find_codelattice_bin(None, self.repo_root) or bin_path
            self.bin_path = bin_path
        return ok({
            "status": "ok",
            "version": VERSION,
            "repoRoot": str(self.repo_root),
            "binaryPath": bin_path or "",
            "binaryAvailable": is_executable_file(bin_path),
            "snapshotDir": str(self.snapshot_dir),
            "legacySnapshotDir": str(self.legacy_snapshot_dir),
            "staticDir": str(self.static_dir),
            "supportedLanguages": list(SUPPORTED_LANGUAGES),
            "nativePicker": self.native_picker_available(),
            "staticOnly": True,
        })


class ObservatoryHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    request_queue_size = 64


class ObservatoryHandler(http.server.SimpleHTTPRequestHandler):
    server_version = "CodeLatticeObservatory/1.0"
    protocol_version = "HTTP/1.1"

    def __init__(self, request, client_address, server):
        self.app = server.app
        super().__init__(request, client_address, server, directory=str(server.app.static_dir))

    def log_message(self, fmt, *args):
        # 仅在 stderr 打印简洁访问日志，忽略断连噪音
        try:
            msg = fmt % args
        except Exception:
            msg = str(fmt)
        if "/api/health" in msg or "/api/jobs/" in msg:
            return  # 高频轮询接口不打日志，避免刷屏
        sys.stderr.write(f"[observatory] {self.address_string()} {msg}\n")

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        origin = self.headers.get("Origin", "")
        # 仅允许本机回环来源跨端口调试，拒绝任意外部网页跨域调用本地服务
        if origin and re.match(r"^https?://(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$", origin):
            self.send_header("Access-Control-Allow-Origin", origin)
            self.send_header("Vary", "Origin")
        super().end_headers()

    def guess_type(self, path):
        ext = os.path.splitext(str(path))[1].lower()
        if ext in MIME_TYPES:
            return MIME_TYPES[ext]
        return super().guess_type(path)

    def translate_path(self, path):
        candidate = super().translate_path(path)
        try:
            base = os.path.realpath(str(self.app.static_dir))
            real = os.path.realpath(candidate)
            if real != base and not real.startswith(base + os.sep):
                return os.path.join(base, "__outside_static_root__")
        except OSError:
            pass
        return candidate

    # ── 响应工具 ──────────────────────────────────────────────────

    def _send_json(self, payload, status=200, extra_headers=None):
        body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def _read_json_body(self):
        raw_len = self.headers.get("Content-Length", "0")
        try:
            length = int(raw_len or "0")
        except ValueError:
            return None, (err("无效的 Content-Length", ""), 400)
        if length < 0 or length > MAX_BODY_BYTES:
            return None, (err("请求体过大 / request body too large", ""), 413)
        if length == 0:
            return {}, None
        raw = self.rfile.read(length)
        try:
            data = json.loads(raw.decode("utf-8"))
        except Exception:
            return None, (err("请求体不是合法 JSON / invalid JSON body", "请以 JSON 格式发送请求体"), 400)
        return data, None

    @staticmethod
    def _raw_has_traversal(raw_path):
        if "\\" in raw_path or "\x00" in raw_path:
            return True
        decoded = urllib.parse.unquote(raw_path)
        for p in (raw_path, decoded):
            parts = re.split(r"[/\\]+", p)
            if ".." in parts:
                return True
        return False

    # ── 路由 ──────────────────────────────────────────────────────

    def do_OPTIONS(self):
        self.send_response(204)
        self.send_header("Allow", "GET, POST, HEAD, OPTIONS")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, HEAD, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Content-Type")
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_HEAD(self):
        self._dispatch_static(head_only=True)

    def do_GET(self):
        try:
            split = urllib.parse.urlsplit(self.path)
            raw_path = split.path or "/"
            if self._raw_has_traversal(raw_path):
                self._send_json(err("非法路径（拒绝路径穿越）/ path traversal rejected", ""), 400)
                return
            path = urllib.parse.unquote(raw_path)
            query = urllib.parse.parse_qs(split.query, keep_blank_values=True)

            if path.startswith("/api/"):
                self._route_api_get(path, query)
            else:
                self._dispatch_static(head_only=False, path=path)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except Exception as exc:
            try:
                self._send_json(err(f"服务器内部错误 / internal error: {exc}", ""), 500)
            except Exception:
                pass

    def do_POST(self):
        try:
            split = urllib.parse.urlsplit(self.path)
            raw_path = split.path or "/"
            if self._raw_has_traversal(raw_path):
                self._send_json(err("非法路径（拒绝路径穿越）/ path traversal rejected", ""), 400)
                return
            path = urllib.parse.unquote(raw_path).rstrip("/") or "/"

            if not path.startswith("/api/"):
                self._send_json(err("仅 /api/* 支持 POST / method not allowed", ""), 405)
                return

            body, error_resp = self._read_json_body()
            if error_resp is not None:
                self._send_json(error_resp[0], error_resp[1])
                return

            if path == "/api/analyze":
                payload, status = self.app.start_analyze_job(body)
                self._send_json(payload, status)
            elif path == "/api/detect-changes":
                payload, status = self.app.detect_changes(body)
                self._send_json(payload, status)
            elif path == "/api/pick-directory":
                payload, status = self.app.pick_directory(body)
                self._send_json(payload, status)
            elif path.startswith("/api/jobs/") and path.endswith("/cancel"):
                job_id = path[len("/api/jobs/"):-len("/cancel")].rstrip("/")
                if not job_id or "/" in job_id:
                    self._send_json(err("无效的 jobId / invalid jobId", ""), 400)
                    return
                payload, status = self.app.cancel_job(job_id)
                self._send_json(payload, status)
            else:
                self._send_json(err(f"未知 API 端点 / unknown endpoint: {path}", ""), 404)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except Exception as exc:
            try:
                self._send_json(err(f"服务器内部错误 / internal error: {exc}", ""), 500)
            except Exception:
                pass

    def _route_api_get(self, path, query):
        if path == "/api/health":
            self._send_json(self.app.health(), 200)
            return
        if path == "/api/snapshots":
            self._send_json(ok(self.app.list_snapshots()), 200)
            return
        if path.startswith("/api/snapshot/") and path.endswith("/search"):
            sid = path[len("/api/snapshot/"):-len("/search")]
            if not sid or "/" in sid or "\\" in sid or not is_valid_id(sid) or sid == "index":
                self._send_json(
                    err("无效的 snapshot id / invalid snapshot id", "snapshot id 仅允许字母、数字、`.`、`_`、`-`"),
                    400,
                )
                return
            payload, status = self.app.search_snapshot(sid, query)
            self._send_json(payload, status)
            return
        if path.startswith("/api/snapshot/") and path.endswith("/neighbors"):
            sid = path[len("/api/snapshot/"):-len("/neighbors")]
            if not sid or "/" in sid or "\\" in sid or not is_valid_id(sid) or sid == "index":
                self._send_json(
                    err("无效的 snapshot id / invalid snapshot id", "snapshot id 仅允许字母、数字、`.`、`_`、`-`"),
                    400,
                )
                return
            payload, status = self.app.get_neighbors(sid, query)
            self._send_json(payload, status)
            return
        if path.startswith("/api/snapshot/") and path.endswith("/source"):
            sid = path[len("/api/snapshot/"):-len("/source")]
            if not sid or "/" in sid or "\\" in sid or not is_valid_id(sid) or sid == "index":
                self._send_json(
                    err("无效的 snapshot id / invalid snapshot id", "snapshot id 仅允许字母、数字、`.`、`_`、`-`"),
                    400,
                )
                return
            payload, status = self.app.get_source(sid, query)
            self._send_json(payload, status)
            return
        if path.startswith("/api/snapshot/") and path.endswith("/audit"):
            sid = path[len("/api/snapshot/"):-len("/audit")]
            if not sid or "/" in sid or "\\" in sid or not is_valid_id(sid) or sid == "index":
                self._send_json(
                    err("无效的 snapshot id / invalid snapshot id", "snapshot id 仅允许字母、数字、`.`、`_`、`-`"),
                    400,
                )
                return
            payload, status = self.app.get_audit(sid)
            self._send_json(payload, status)
            return
        if path.startswith("/api/snapshot/") and path.endswith("/path"):
            sid = path[len("/api/snapshot/"):-len("/path")]
            if not sid or "/" in sid or "\\" in sid or not is_valid_id(sid) or sid == "index":
                self._send_json(
                    err("无效的 snapshot id / invalid snapshot id", "snapshot id 仅允许字母、数字、`.`、`_`、`-`"),
                    400,
                )
                return
            payload, status = self.app.get_path(sid, query)
            self._send_json(payload, status)
            return
        if path == "/api/snapshot" or path.startswith("/api/snapshot/"):
            sid = path[len("/api/snapshot/"):] if path.startswith("/api/snapshot/") else ""
            if not is_valid_id(sid) or sid == "index":
                self._send_json(
                    err("无效的 snapshot id / invalid snapshot id", "snapshot id 仅允许字母、数字、`.`、`_`、`-`"),
                    400,
                )
                return
            data, info, status = self.app.find_snapshot(sid)
            if data is None:
                self._send_json(err(info.get("error", "snapshot not found"), info.get("hint", "")), status)
            else:
                self._send_json(ok(data), status)
            return
        if path == "/api/jobs" or path.startswith("/api/jobs/"):
            job_id = path[len("/api/jobs/"):] if path.startswith("/api/jobs/") else ""
            job_id = job_id.rstrip("/")
            if not job_id or "/" in job_id:
                self._send_json(err("无效的 jobId / invalid jobId", ""), 400)
                return
            payload, status = self.app.get_job(job_id)
            self._send_json(payload, status)
            return
        if path == "/api/fs/list":
            payload, status = self.app.fs_list(query)
            self._send_json(payload, status)
            return
        self._send_json(err(f"未知 API 端点 / unknown endpoint: {path}", ""), 404)

    def _dispatch_static(self, head_only=False, path=None):
        static_root = str(self.app.static_dir)
        req_path = self.path if path is None else path
        rel = req_path.split("?", 1)[0]
        if rel in ("", "/"):
            rel = "/index.html"
        index_file = os.path.join(static_root, "index.html")

        # 未生成前端目录或入口时给出友好页面（方便后端先行联调，不干扰后续前端构建）
        if rel == "/index.html" and not os.path.isfile(index_file):
            html = (
                "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\">"
                "<title>CodeLattice Observatory</title>"
                "<body style=\"background:#050608;color:#e5e7eb;font:14px/1.6 -apple-system,sans-serif;padding:48px\">"
                "<h2 style=\"font-weight:600\">CodeLattice Observatory 服务运行中</h2>"
                f"<p>未在 <code>{index_file}</code> 找到前端入口 <code>index.html</code>。</p>"
                "<p>API 已就绪：<code>GET /api/health</code> · <code>GET /api/snapshots</code></p>"
                "</body></html>"
            ).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(html)))
            self.end_headers()
            if not head_only:
                self.wfile.write(html)
            return

        # 仅对无扩展名的前端路由回退到 index.html；带扩展名的缺失静态资源正常返回 404
        if rel != "/index.html" and not os.path.splitext(rel)[1] and os.path.isfile(index_file):
            candidate = os.path.join(static_root, rel.lstrip("/"))
            if not os.path.isfile(candidate):
                self.path = "/index.html"

        if head_only:
            super().do_HEAD()
        else:
            super().do_GET()


def bind_server(app, port, strict_port=False):
    """绑定 127.0.0.1；非 strict 模式下端口占用自动递增寻找空闲端口。"""
    port = int(port)
    if port < 0 or port > 65535:
        raise ValueError(f"invalid port: {port}")
    if port == 0 or strict_port:
        candidates = [port]
    else:
        candidates = list(range(port, min(port + 50, 65536))) + [0]

    last_exc = None
    for p in candidates:
        try:
            httpd = ObservatoryHTTPServer((HOST, p), ObservatoryHandler)
            httpd.app = app
            return httpd
        except OSError as exc:
            last_exc = exc
            continue
    raise last_exc


def build_arg_parser():
    p = argparse.ArgumentParser(
        description="CodeLattice Observatory 轻量本地服务（仅 127.0.0.1，不依赖 MCP）"
    )
    p.add_argument("--port", type=int, default=DEFAULT_PORT, help=f"监听端口，默认 {DEFAULT_PORT}；0 表示随机空闲端口")
    p.add_argument("--strict-port", action="store_true", help="端口被占用时直接报错退出，不自动换端口")
    p.add_argument("--bin", dest="bin_path", default=None, help="指定 codelattice 二进制路径")
    p.add_argument("--snapshot-dir", default=None, help="Observatory 快照存储目录（默认 <repo>/.codelattice-webui/observatory-snapshots）")
    p.add_argument("--legacy-snapshot-dir", default=None, help="旧版快照目录（默认 snapshot-dir 同级 snapshots/）")
    p.add_argument("--static-dir", default=None, help="前端静态文件目录（默认 <repo>/webui/observatory）")
    p.add_argument("--open", action="store_true", help="启动后在默认浏览器中打开 Observatory 页面")
    p.add_argument("--analyze-timeout", type=float, default=DEFAULT_ANALYZE_TIMEOUT, help="单次分析超时秒数（默认 300）")
    return p


def main(argv=None):
    args = build_arg_parser().parse_args(argv)
    bin_path = find_codelattice_bin(args.bin_path, REPO_ROOT)
    app = ObservatoryApp(
        repo_root=REPO_ROOT,
        bin_path=bin_path,
        snapshot_dir=args.snapshot_dir,
        legacy_snapshot_dir=args.legacy_snapshot_dir,
        static_dir=args.static_dir,
        default_timeout=args.analyze_timeout,
    )

    try:
        httpd = bind_server(app, args.port, args.strict_port)
    except OSError as exc:
        msg = f"端口 {args.port} 绑定失败 / failed to bind 127.0.0.1:{args.port}: {exc}"
        if args.strict_port:
            msg += "（已指定 --strict-port）"
        sys.stderr.write(msg + "\n")
        return 2

    actual_port = httpd.server_address[1]
    url = f"http://{HOST}:{actual_port}"
    # bash 启动器已打印相同 banner 且端口一致时不重复刷屏；端口回退变化时始终输出真实端口
    banner_shown = os.environ.get("CODELATTICE_UI_BANNER_SHOWN") == "1"
    if not (banner_shown and actual_port == args.port):
        print(f"CodeLattice Observatory UI -> {url} (按 Ctrl+C 退出即释放全部内存，不影响后台 MCP)", flush=True)
    print(f"LISTENING {url}", flush=True)
    print(f"binary: {app.bin_path or '(not found)'} | snapshots: {app.snapshot_dir}", flush=True)

    def _on_signal(signum, frame):
        # HTTPServer.shutdown 必须在非 serve_forever 所在线程调用，否则死锁
        threading.Thread(target=httpd.shutdown, daemon=True).start()

    try:
        signal.signal(signal.SIGINT, _on_signal)
        signal.signal(signal.SIGTERM, _on_signal)
    except ValueError:
        pass  # 非主线程以编程方式启动时忽略

    if args.open:
        timer = threading.Timer(0.3, lambda: webbrowser.open(url))
        timer.daemon = True
        timer.start()

    try:
        httpd.serve_forever(poll_interval=0.2)
    except KeyboardInterrupt:
        pass
    finally:
        app.shutdown_running_jobs()
        httpd.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
