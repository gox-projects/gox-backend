#!/usr/bin/env bash
# Inspector 联动蒙层端到端验证：
#   1) 离屏渲染验证蒙层像素（暗化环/挖空/描边/角标/标签）
#   2) 真实窗口：inspectdemo(GX_INSPECT=1) + gxinspect --live
#   3) 点选转发 → 应用画蒙层；关掉 inspector → 蒙层自动消失
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-/tmp/gx-inspector-e2e}"
mkdir -p "$OUT"
echo "== e2e output: $OUT =="

# ---- Part 1: 离屏蒙层像素验证 ----
echo "[1/3] 离屏蒙层像素验证..."
cd "$ROOT/rust"
cargo build --offline --release >/dev/null 2>&1
cd "$ROOT"
GOWORK="$ROOT/../go.work" GOTOOLCHAIN=auto go run -a ./go/cmd/inspectverify > "$OUT/px.log" 2>&1 || { cat "$OUT/px.log"; exit 1; }
grep -q "PASS: 蒙层像素验证通过" "$OUT/px.log" || { cat "$OUT/px.log"; exit 1; }
echo "  蒙层像素 OK（选中区透亮/其余压暗/角标）"

# ---- Part 2: 真实窗口联动 ----
echo "[2/3] 真实窗口联动..."
if ! command -v Xvfb >/dev/null; then echo "  跳过（无 Xvfb）"; exit 0; fi
pkill Xvfb 2>/dev/null || true
Xvfb :96 -screen 0 1024x768x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVPID=$!
sleep 2
GOWORK="$ROOT/../go.work" GOTOOLCHAIN=auto go build -o "$OUT/inspectdemo" ./go/cmd/inspectdemo
mkdir -p "$OUT/rt"
DISPLAY=:96 XDG_RUNTIME_DIR="$OUT/rt" GX_INSPECT=1 "$OUT/inspectdemo" >"$OUT/app.log" 2>&1 &
APPPID=$!
sleep 4
ADDR=$(cat "$OUT/rt"/gox-inspect-*.addr 2>/dev/null || true)
[ -n "$ADDR" ] || { echo "  应用未启动调试桥"; cat "$OUT/app.log"; kill $XVPID 2>/dev/null; exit 1; }
echo "  应用调试桥: $ADDR"

# 构建 gxinspect（若可用）
cd /workspace/gox-capture/rust 2>/dev/null && cargo build --offline >/dev/null 2>&1 && GXINSPECT="$PWD/target/debug/gxinspect" || GXINSPECT=""
[ -n "$GXINSPECT" ] || { echo "  跳过（无 gxinspect）"; kill $APPPID $XVPID 2>/dev/null; exit 0; }
XDG_RUNTIME_DIR="$OUT/rt" "$GXINSPECT" --live --no-open --port 4797 >"$OUT/inspector.log" 2>&1 &
INSPECTPID=$!
sleep 2

snap() { DISPLAY=:96 ffmpeg -y -v error -f x11grab -video_size 1024x768 -i :96 -frames:v 1 "$1"; }

snap "$OUT/before.png"
curl -s "http://127.0.0.1:4797/api/select?node=6" >/dev/null
sleep 1
snap "$OUT/masked.png"
python3 - "$OUT/before.png" "$OUT/masked.png" <<'PY'
import sys, numpy as np
from PIL import Image
a=np.array(Image.open(sys.argv[1]).convert('RGB')).astype(int)
b=np.array(Image.open(sys.argv[2]).convert('RGB')).astype(int)
d=np.any(np.abs(a-b)>8,axis=2).sum()
assert d>1000, f"select 后画面无变化(diff={d})"
print(f"  select 后蒙层出现: diff={d} OK")
PY

# ---- Part 3: 关掉 inspector → 蒙层消失 ----
echo "[3/3] 断连自动清蒙层..."
kill $INSPECTPID 2>/dev/null
sleep 2
snap "$OUT/cleared.png"
python3 - "$OUT/masked.png" "$OUT/cleared.png" <<'PY'
import sys, numpy as np
from PIL import Image
a=np.array(Image.open(sys.argv[1]).convert('RGB')).astype(int)
b=np.array(Image.open(sys.argv[2]).convert('RGB')).astype(int)
d=np.any(np.abs(a-b)>8,axis=2).sum()
assert d>1000, f"关掉 inspector 后蒙层未消失(diff={d})"
print(f"  关掉 inspector 蒙层消失: diff={d} OK")
PY

kill $APPPID $XVPID 2>/dev/null || true
echo "全部通过"
