#!/usr/bin/env bash
# Headless screenshot of the OpenLiveDAW UI (Linux): Xvfb + Mesa lavapipe (software Vulkan).
#
# Usage:
#   scripts/ui-screenshot.sh OUT.png [--settle SECONDS] [--size WxH]
#                            [--click X,Y]... [--drag X1,Y1,X2,Y2]... [--key KEYSYM]...
#                            [--type TEXT]... [--wait SECONDS]...
#                            [--shot FILE.png]... [--release] [-- APP ARGS...]
#
#   OUT.png          final capture (taken after every action has been performed)
#   --settle S       seconds to wait after start-up before the first action (default 3)
#   --size WxH       virtual screen and window size in logical px (default 1440x900)
#   --click X,Y      left click at X,Y (window coordinates = screen coordinates)
#   --drag X1,Y1,X2,Y2  press at X1,Y1, move to X2,Y2 in steps, release (pan, drag-scroll)
#   --key KEYSYM     press a key, xdotool syntax (space, Escape, ctrl+2, m ...)
#   --type TEXT      type TEXT into the focused text field
#   --wait S         pause S seconds between actions (default pause after an action: 0.6 s)
#   --shot FILE      intermediate capture at this point of the action sequence
#   --release        use the release build instead of the dev build
#   -- APP ARGS      passed to the app; default: --demo
#
# Actions run in the order given, so one launch can produce several pictures:
#   ui-screenshot.sh stop.png --shot idle.png --click 792,848 --shot rec.png --click 620,848
#
# Requirements: Xvfb, xdotool, ImageMagick (import), Mesa lavapipe
# (/usr/share/vulkan/icd.d/lvp_icd.json). Exit status is non-zero when the app dies
# before the capture.
set -euo pipefail

usage() { sed -n '2,27p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-2}"; }

[[ $# -ge 1 ]] || usage
case "$1" in -h|--help) usage 0 ;; esac
OUT=$1; shift

SETTLE=3
SIZE=1440x900
PROFILE=debug
ACTIONS=()
APP_ARGS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --settle) SETTLE=$2; shift 2 ;;
    --size) SIZE=$2; shift 2 ;;
    --click|--drag|--key|--type|--wait|--shot) ACTIONS+=("${1#--}=$2"); shift 2 ;;
    --release) PROFILE=release; shift ;;
    --) shift; APP_ARGS=("$@"); break ;;
    -h|--help) usage 0 ;;
    *) echo "unknown option: $1" >&2; usage ;;
  esac
done
[[ $SIZE =~ ^[0-9]+x[0-9]+$ ]] || { echo "bad --size: $SIZE" >&2; exit 2; }
[[ ${#APP_ARGS[@]} -gt 0 ]] || APP_ARGS=(--demo)

for tool in Xvfb xdotool import; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 3; }
done
ICD=${OLDAW_VK_ICD:-/usr/share/vulkan/icd.d/lvp_icd.json}
[[ -f $ICD ]] || { echo "missing software Vulkan driver (Mesa lavapipe): $ICD" >&2; exit 3; }

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
BIN=$TARGET_DIR/$PROFILE/openlivedaw

# Build if needed (cargo is a no-op when the binary is current).
if [[ ${OLDAW_SKIP_BUILD:-0} != 1 ]]; then
  if [[ $PROFILE == release ]]; then
    (cd "$ROOT" && cargo build --release -p oldaw-app --bin openlivedaw) >&2
  else
    (cd "$ROOT" && cargo build -p oldaw-app --bin openlivedaw) >&2
  fi
fi
[[ -x $BIN ]] || { echo "binary not found: $BIN" >&2; exit 3; }

# Find a free X display.
DISP=""
for n in $(seq 90 140); do
  if [[ ! -e /tmp/.X11-unix/X$n && ! -e /tmp/.X$n-lock ]]; then DISP=$n; break; fi
done
[[ -n $DISP ]] || { echo "no free X display" >&2; exit 3; }

LOG=$(mktemp -t oldaw-shot.XXXXXX.log)
XVFB_PID=""
APP_PID=""
cleanup() {
  [[ -n $APP_PID ]] && kill "$APP_PID" 2>/dev/null || true
  [[ -n $XVFB_PID ]] && kill "$XVFB_PID" 2>/dev/null || true
  wait 2>/dev/null || true
  [[ ${OLDAW_KEEP_LOG:-0} == 1 ]] && echo "log: $LOG" >&2 || rm -f "$LOG"
}
trap cleanup EXIT

Xvfb ":$DISP" -screen 0 "${SIZE}x24" -nolisten tcp >/dev/null 2>&1 &
XVFB_PID=$!
for _ in $(seq 50); do
  [[ -e /tmp/.X11-unix/X$DISP ]] && break
  sleep 0.1
done
[[ -e /tmp/.X11-unix/X$DISP ]] || { echo "Xvfb did not start" >&2; exit 3; }

# gpui picks Wayland when WAYLAND_DISPLAY is set, X11 when only DISPLAY is set.
# VK_ICD_FILENAMES / VK_DRIVER_FILES restrict the Vulkan loader to lavapipe; gpui 0.2.2
# (blade) accepts a CPU device without any extra opt-in.
env -u WAYLAND_DISPLAY \
  DISPLAY=":$DISP" \
  VK_ICD_FILENAMES="$ICD" VK_DRIVER_FILES="$ICD" \
  XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}" \
  "$BIN" --window-size "$SIZE" "${APP_ARGS[@]}" >"$LOG" 2>&1 &
APP_PID=$!

export DISPLAY=":$DISP"
alive() { kill -0 "$APP_PID" 2>/dev/null; }
die_with_log() { echo "$1" >&2; tail -n 30 "$LOG" >&2; exit 4; }
capture() {
  alive || die_with_log "app exited before capture"
  mkdir -p "$(dirname "$1")"
  import -window root "$1"
}

# Wake gpui's X11 event loop. With lavapipe, Mesa's swapchain thread reads the shared X
# connection too and can swallow the socket wake-up for the initial MapNotify/Expose; gpui
# then never starts its refresh timer and the window stays black. A few pointer events make
# gpui poll the connection, after which its 60 Hz refresh timer keeps it going.
sleep 1.5
for i in 1 2 3 4 5 6; do
  alive || die_with_log "app exited during start-up"
  xdotool mousemove $((3 + i)) $((3 + i % 2))
  sleep 0.15
done
sleep "$SETTLE"
alive || die_with_log "app exited during start-up"

for action in ${ACTIONS[@]+"${ACTIONS[@]}"}; do
  kind=${action%%=*}
  arg=${action#*=}
  case "$kind" in
    click)
      # Press, hold for a few frames, release: like a finger. An instant down+up
      # (xdotool click) can leave gpui's pressed style stuck, because the listener that
      # clears it is only registered by the frame painted after the press.
      xdotool mousemove "${arg%,*}" "${arg#*,}"
      sleep 0.15
      xdotool mousedown 1
      sleep 0.12
      xdotool mouseup 1
      sleep 0.6 ;;
    drag)
      IFS=, read -r x1 y1 x2 y2 <<<"$arg"
      xdotool mousemove "$x1" "$y1"
      sleep 0.15
      xdotool mousedown 1
      sleep 0.12
      for step in 1 2 3 4 5 6 7 8; do
        xdotool mousemove $(( x1 + (x2 - x1) * step / 8 )) $(( y1 + (y2 - y1) * step / 8 ))
        sleep 0.05
      done
      sleep 0.1
      xdotool mouseup 1
      sleep 0.6 ;;
    key) xdotool key "$arg"; sleep 0.6 ;;
    type) xdotool type --delay 40 "$arg"; sleep 0.6 ;;
    wait) sleep "$arg" ;;
    shot) capture "$arg" ;;
  esac
done

capture "$OUT"
echo "$OUT"
