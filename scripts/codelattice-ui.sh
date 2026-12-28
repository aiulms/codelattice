#!/usr/bin/env bash
# CodeLattice Web Observatory — 轻量本地服务启动器（不依赖 codelattice mcp）。
# 兼容 macOS 自带 bash 3.2，不使用外部依赖。

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SERVER_PY="${SCRIPT_DIR}/codelattice-ui-server.py"
PYTHON_BIN="${PYTHON:-python3}"

PORT=8787
OPEN_BROWSER=0
BIN_ARG=""
SNAP_DIR_ARG=""
EXTRA_ARGS=()

usage() {
  cat <<'EOF'
CodeLattice Web Observatory UI 启动器

用法:
  scripts/codelattice-ui.sh [选项]

选项:
  --port <端口>           监听端口（默认 8787；被占用时自动寻找空闲端口）
  --open                  启动后自动在浏览器打开页面
  --bin <路径>            指定 codelattice 二进制路径（也可用 CODELATTICE_BIN 环境变量）
  --snapshot-dir <目录>   指定快照存储目录（默认 <repo>/.codelattice-webui/observatory-snapshots）
  --strict-port           端口被占用时直接报错退出（不自动切换端口）
  --static-dir <目录>     指定前端静态目录（默认 <repo>/webui/observatory）
  -h, --help              显示本帮助信息

说明:
  - 仅绑定 127.0.0.1，不启动/不依赖 codelattice mcp，退出即释放内存。
  - 分析命令通过 nice -n 10 一次性子进程运行，避免抢占后台 Agent MCP 资源。
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --port)
      if [[ $# -lt 2 ]]; then echo "错误：--port 需要一个端口参数" >&2; exit 2; fi
      PORT="$2"
      shift 2
      ;;
    --port=*)
      PORT="${1#--port=}"
      shift
      ;;
    --open)
      OPEN_BROWSER=1
      shift
      ;;
    --bin)
      if [[ $# -lt 2 ]]; then echo "错误：--bin 需要一个路径参数" >&2; exit 2; fi
      BIN_ARG="$2"
      shift 2
      ;;
    --bin=*)
      BIN_ARG="${1#--bin=}"
      shift
      ;;
    --snapshot-dir)
      if [[ $# -lt 2 ]]; then echo "错误：--snapshot-dir 需要一个目录参数" >&2; exit 2; fi
      SNAP_DIR_ARG="$2"
      shift 2
      ;;
    --snapshot-dir=*)
      SNAP_DIR_ARG="${1#--snapshot-dir=}"
      shift
      ;;
    --strict-port|--static-dir)
      EXTRA_ARGS+=("$1")
      if [[ "$1" == "--static-dir" ]]; then
        if [[ $# -lt 2 ]]; then echo "错误：--static-dir 需要一个目录参数" >&2; exit 2; fi
        EXTRA_ARGS+=("$2")
        shift 2
      else
        shift
      fi
      ;;
    --static-dir=*)
      EXTRA_ARGS+=("$1")
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "未知参数: $1（使用 -h 或 --help 查看帮助）" >&2
      exit 2
      ;;
  esac
done

case "$PORT" in
  ''|*[!0-9]*) echo "错误：--port 必须是非负整数: $PORT" >&2; exit 2 ;;
esac

# 输出明确 banner；告知 Python 端已在默认端口一致时避免重复打印
export CODELATTICE_UI_BANNER_SHOWN=1
echo "CodeLattice Observatory UI -> http://127.0.0.1:${PORT} (按 Ctrl+C 退出即释放全部内存，不影响后台 MCP)"

CMD=("$PYTHON_BIN" "$SERVER_PY" --port "$PORT")
if [[ "$OPEN_BROWSER" -eq 1 ]]; then
  CMD+=(--open)
fi
if [[ -n "$BIN_ARG" ]]; then
  CMD+=(--bin "$BIN_ARG")
fi
if [[ -n "$SNAP_DIR_ARG" ]]; then
  CMD+=(--snapshot-dir "$SNAP_DIR_ARG")
fi
if [[ ${#EXTRA_ARGS[@]} -gt 0 ]]; then
  CMD+=("${EXTRA_ARGS[@]}")
fi

# exec 直接替换 shell 进程，使 Ctrl+C (SIGINT/SIGTERM) 直达 Python 服务并清理全部子进程
exec "${CMD[@]}"
