#!/usr/bin/env bash
# Inspector 性能面板端到端验证：
#   1) 应用以 GX_INSPECT=1 + GX_DEMO_ANIM=1 启动 → 持续重绘
#   2) /api/perf 返回 enabled:true、frames 非空、cpu/fps 汇总合理
#   3) TCP perf 命令直连也一致
#   4) 前端页面含性能 tab；用真实采样注入快照验证渲染（可选 playwright）
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BACKEND="$(cd "$ROOT/.." && pwd)"
OUT="${1:-/tmp/gx-inspect-perf-e2e}"
CAPTURE="/workspace/gox-capture/rust"
rm -rf "$OUT"; mkdir -p "$OUT/rt"
echo "== e2e output: $OUT =="

export GOWORK="$BACKEND/go.work" GOTOOLCHAIN=auto

# ---- 前置：构建 ----
echo "[0/4] 构建 inspectdemo + gxinspect..."
cd "$ROOT"
go build -o "$OUT/inspectdemo" ./go/cmd/inspectdemo
cd "$CAPTURE" && cargo build --offline >/dev/null 2>&1
GXINSPECT="$CAPTURE/target/debug/gxinspect"
echo "  OK"

# ---- 启动 Xvfb + 应用（带动画驱动持续重绘）----
echo "[1/4] 启动 Xvfb + inspectdemo(GX_INSPECT=1, GX_DEMO_ANIM=1)..."
for pf in /tmp/gx-inspect-perf-e2e/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
for p in $(pgrep -f '/target/debug/gxinspect' 2>/dev/null || true); do kill "$p" 2>/dev/null || true; done
for p in $(pgrep -f '/inspectdemo' 2>/dev/null | grep -v "^$$\$" || true); do kill "$p" 2>/dev/null || true; done
pkill Xvfb 2>/dev/null || true
sleep 1
Xvfb :98 -screen 0 1024x768x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVPID=$!
echo "$XVPID" > "$OUT/xvfb.pid"
sleep 2
DISPLAY=:98 XDG_RUNTIME_DIR="$OUT/rt" GX_INSPECT=1 GX_DEMO_ANIM=1 \
  "$OUT/inspectdemo" >"$OUT/app.log" 2>&1 &
APPPID=$!
echo "$APPPID" > "$OUT/app.pid"
sleep 5
ADDR=$(cat "$OUT/rt"/gox-inspect-*.addr 2>/dev/null || true)
[ -n "$ADDR" ] || { echo "  应用未启动调试桥"; cat "$OUT/app.log"; exit 1; }
echo "  调试桥: $ADDR"

# ---- 启动 gxinspect --live ----
PORT=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()")
BASE="http://127.0.0.1:$PORT"
XDG_RUNTIME_DIR="$OUT/rt" "$GXINSPECT" --live --agent "$ADDR" --no-open --port "$PORT" >"$OUT/inspector.log" 2>&1 &
INSPECTPID=$!
echo "$INSPECTPID" > "$OUT/inspector.pid"
sleep 2
grep -q "Address already in use" "$OUT/inspector.log" && { echo "  端口冲突"; cat "$OUT/inspector.log"; exit 1; }
curl -s "$BASE/health" | grep -q '"ok":true' || { echo "  inspector 未就绪"; cat "$OUT/inspector.log"; exit 1; }
echo "  inspector OK (port $PORT)"

# ---- Part 1: TCP perf 命令直连 ----
echo "[2/4] TCP perf 命令直连..."
python3 - "$OUT/rt" <<'PY'
import sys, socket, json, glob
rt = sys.argv[1]
f = glob.glob(rt + '/gox-inspect-*.addr')
assert f, "无 addr 文件"
addr = open(f[0]).read().strip()
s = socket.create_connection((addr.split(':')[0], int(addr.split(':')[1])))
s.sendall(b'{"cmd":"perf","limit":60}\n')
buf = b''
while b'\n' not in buf:
    buf += s.recv(65536)
j = json.loads(buf.split(b'\n')[0])
assert j.get('enabled') is True, f"perf 未启用: {j}"
frames = j.get('frames', [])
assert len(frames) > 3, f"帧样本过少: {len(frames)}"
s.close()
print(f"  TCP perf OK: enabled, {len(frames)} 帧, fps={j['summary']['fps']}")
PY

# ---- Part 2: HTTP /api/perf ----
echo "[3/4] HTTP /api/perf..."
curl -s "$BASE/api/perf?limit=120" > "$OUT/perf.json"
python3 - "$OUT/perf.json" <<'PY'
import sys, json
j = json.load(open(sys.argv[1]))
assert j.get('enabled') is True, f"HTTP perf 未启用: {j}"
frames = j.get('frames', [])
assert len(frames) > 3, f"帧样本过少: {len(frames)}"
sm = j.get('summary', {})
assert sm.get('samples', 0) > 3, f"summary.samples 异常: {sm}"
assert sm.get('fps', 0) > 0, f"fps 应 >0: {sm}"
assert sm.get('cpu_avg_ms', -1) >= 0, f"cpu_avg_ms 异常: {sm}"
assert sm.get('prims_avg', -1) > 0, f"prims_avg 应 >0: {sm}"
# 帧序号严格递增（回归环形缓冲乱序 bug）
seqs = [f['seq'] for f in frames]
assert all(b == a+1 for a,b in zip(seqs, seqs[1:])), f"帧序号不连续: {seqs[:8]}"
# 有 rebuilt 帧（动画在跑）
assert any(f.get('rebuilt') for f in frames), "动画帧应触发 rebuild"
print(f"  HTTP perf OK: {len(frames)} 帧, fps={sm['fps']}, cpu_avg={sm['cpu_avg_ms']}ms, prims_avg={sm['prims_avg']}")
PY

# ---- Part 3: 前端页面含性能 tab ----
echo "[4/4] 前端性能 tab..."
PAGE=$(curl -s "$BASE/")
echo "$PAGE" > "$OUT/page.html"
grep -q 'data-t="perf"' "$OUT/page.html" || { echo "  页面缺性能 tab"; exit 1; }
grep -q 'id="perf-chart"' "$OUT/page.html" || { echo "  页面缺性能曲线 canvas"; exit 1; }
grep -q 'pollAppPerf' "$OUT/page.html" || { echo "  页面缺 perf 轮询"; exit 1; }
echo "  性能 tab / 曲线 / 轮询 均存在"

# ---- 清理 ----
for pf in "$OUT"/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
echo "== ALL PASS =="
