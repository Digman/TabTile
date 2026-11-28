#!/bin/bash
# 以 app 身份运行应用包（默认集成测试包 target/TabTileITest.app）的子命令，使系统按 app 授予辅助功能等权限。
# 用法：mac-run.sh [--app <bundle>] [--bg] <子命令> [参数...]（前台等待上限 TABTILE_TIMEOUT 秒，默认 900）
#   默认前台等待程序退出后打印日志；--bg 后台运行并打印日志路径与进程号，用 pkill -x <可执行文件名> 停止。
# 不用 open -W：程序退出过快时 open 拿不到进程号（GetProcessPID 返回 -600），会提前返回。
set -uo pipefail
cd "$(dirname "$0")/.."
APP=target/TabTileITest.app
if [ "${1:-}" = "--app" ]; then APP="$2"; shift 2; fi
BG=0
if [ "${1:-}" = "--bg" ]; then BG=1; shift; fi
# 进程名取 bundle 的可执行文件名
PROC="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$APP/Contents/Info.plist")"
mkdir -p /tmp/tabtile-run
LOG="/tmp/tabtile-run/run-${1:-none}-$(date +%H%M%S).log"
: > "$LOG"
BEFORE="$(pgrep -x "$PROC" | sort)"
if ! open -n --stdout "$LOG" --stderr "$LOG" "$APP" --args "$@"; then
  echo "error: open $APP 失败" >&2
  exit 1
fi

# 找出本次新启动的进程号；程序可能在被看到之前就已结束。
# 只认唯一一个新出现、且可执行文件位于本次应用包内的进程：无法确认归属时不等待。
APP_DIR="$(cd "$APP" && pwd)"
PID=""
for _ in $(seq 1 50); do
  NEW="$(comm -13 <(echo "$BEFORE") <(pgrep -x "$PROC" | sort) | grep -v '^$')"
  if [ "$(printf '%s\n' "$NEW" | grep -c .)" -gt 1 ]; then
    echo "error: 同时出现多个新的 $PROC 进程（$(echo $NEW)），无法确认本次启动的是哪个" >&2
    break
  fi
  if [ -n "$NEW" ]; then
    case "$(ps -o command= -p "$NEW")" in
      "$APP_DIR"/*) PID="$NEW" ;;
      *) echo "error: 新进程 $NEW 不属于 $APP_DIR" >&2 ;;
    esac
    break
  fi
  sleep 0.1
done

# 被运行的进程存活期间阻止显示器休眠与系统闲置休眠，避免自动锁屏：
# 锁屏时 AX 会把各应用窗口替换为应用元素（AXRole=AXApplication），读不到窗口信息。
if [ -n "$PID" ]; then
  caffeinate -di -w "$PID" </dev/null >/dev/null 2>&1 &
fi

if [ "$BG" -eq 1 ]; then
  echo "log: $LOG"
  echo "pid: ${PID:-unknown}"
  exit 0
fi
# 前台等待有上限（TABTILE_TIMEOUT 秒，默认 900）：超时只停止等待并返回非零，不终止进程。
# 进程号是按名称与应用包路径观察到的，不能完全排除同一应用包的另一次运行，终止它可能误伤。
TIMED_OUT=0
if [ -n "$PID" ]; then
  END=$(( $(date +%s) + ${TABTILE_TIMEOUT:-900} ))
  while kill -0 "$PID" 2>/dev/null; do
    if [ "$(date +%s)" -ge "$END" ]; then
      TIMED_OUT=1
      break
    fi
    sleep 0.2
  done
fi
cat "$LOG"
if [ "$TIMED_OUT" -eq 1 ]; then
  echo "error: 超过 ${TABTILE_TIMEOUT:-900} 秒仍未结束，已停止等待；进程 $PID 仍在运行，未终止" >&2
  exit 1
fi
# 集成测试驱动（tabtile-itest）以日志最后一个 “exit:” 行判定结果：没有该行或不是 “exit: ok” 时返回非零。
if [ "$PROC" = "tabtile-itest" ]; then
  [ "$(grep '^exit: ' "$LOG" | tail -1)" = "exit: ok" ]
  exit $?
fi
