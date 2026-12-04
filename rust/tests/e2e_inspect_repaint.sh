#!/usr/bin/env bash
# Inspector 重绘闪烁端到端验证：
#   1) 应用以 GX_INSPECT=1 + GX_DEMO_ANIM=1 启动（持续重绘，有动画节点）
#   2) TCP repaint 命令开关返回 ok / on 正确
#   3) HTTP /api/repaint?on=1|0 经 gxinspect 转发到应用
#   4) 开关打开后 perf 采样仍正常（闪烁不破坏帧链路），关闭后无残留异常
#   5) 前端页面含重绘开关 UI 与 JS（include_str! 编进二进制）
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BACKEND="$(cd "$ROOT/.." && pwd)"
OUT="${1:-/tmp/gx-inspect-repaint-e2e}"
CAPTURE="/workspace/gox-capture/rust"
rm -rf "$OUT"; mkdir -p "$OUT/rt"
echo "== e2e output: $OUT =="

export GOWORK="$BACKEND/go.work" GOTOOLCHAIN=auto

# ---- 前置：构建 ----
echo "[0/5] 构建 inspectdemo + gxinspect..."
cd "$ROOT"
go build -o "$OUT/inspectdemo" ./go/cmd/inspectdemo
cd "$CAPTURE" && cargo build --offline >/dev/null 2>&1
GXINSPECT="$CAPTURE/target/debug/gxinspect"
echo "  OK"

# ---- 启动 Xvfb + 应用（动画驱动持续重绘）----
echo "[1/5] 启动 Xvfb + inspectdemo(GX_INSPECT=1, GX_DEMO_ANIM=1)..."
for pf in /tmp/gx-inspect-repaint-e2e/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
for p in $(pgrep -f '/target/debug/gxinspect' 2>/dev/null || true); do kill "$p" 2>/dev/null || true; done
for p in $(pgrep -f '/inspectdemo' 2>/dev/null | grep -v "^$$\$" || true); do kill "$p" 2>/dev/null || true; done
pkill Xvfb 2>/dev/null || true
sleep 1
Xvfb :97 -screen 0 1024x768x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVPID=$!
echo "$XVPID" > "$OUT/xvfb.pid"
sleep 2
DISPLAY=:97 XDG_RUNTIME_DIR="$OUT/rt" GX_INSPECT=1 GX_DEMO_ANIM=1 \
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

# ---- Part 1: TCP repaint 命令直连 ----
echo "[2/5] TCP repaint 命令直连..."
python3 - "$OUT/rt" <<'PY'
import sys, socket, json, glob
rt = sys.argv[1]
f = glob.glob(rt + '/gox-inspect-*.addr')
assert f, "无 addr 文件"
addr = open(f[0]).read().strip()
s = socket.create_connection((addr.split(':')[0], int(addr.split(':')[1])))
def cmd(req):
    s.sendall((json.dumps(req)+'\n').encode())
    buf = b''
    while b'\n' not in buf:
        buf += s.recv(65536)
    return json.loads(buf.split(b'\n')[0])
r1 = cmd({'cmd':'repaint','on':True})
assert r1.get('ok') is True, f"开启失败: {r1}"
assert r1.get('on') is True, f"开启应回显 on:true: {r1}"
r2 = cmd({'cmd':'repaint','on':False})
assert r2.get('ok') is True, f"关闭失败: {r2}"
assert r2.get('on') is False, f"关闭应回显 on:false: {r2}"
s.close()
print("  TCP repaint OK: 开/关均正确回显")
PY

# ---- Part 2: HTTP /api/repaint 经 gxinspect 转发 ----
echo "[3/5] HTTP /api/repaint..."
ON=$(curl -s "$BASE/api/repaint?on=1")
echo "$ON" | python3 -c 'import sys,json; j=json.load(sys.stdin); assert j.get("ok") is True and j.get("on") is True, j'
OFF=$(curl -s "$BASE/api/repaint?on=0")
echo "$OFF" | python3 -c 'import sys,json; j=json.load(sys.stdin); assert j.get("ok") is True and j.get("on") is False, j'
echo "  HTTP repaint OK: on=1 / on=0 均正确"

# ---- Part 3: 开关打开后 perf 仍正常（帧链路未被破坏）----
echo "[4/5] 闪烁开启期间 perf 采样正常..."
curl -s "$BASE/api/repaint?on=1" >/dev/null
sleep 2
curl -s "$BASE/api/perf?limit=60" > "$OUT/perf.json"
python3 - "$OUT/perf.json" <<'PY'
import sys, json
j = json.load(open(sys.argv[1]))
assert j.get('enabled') is True, f"perf 未启用: {j}"
frames = j.get('frames', [])
assert len(frames) > 3, f"帧样本过少: {len(frames)}"
seqs = [f['seq'] for f in frames]
assert all(b == a+1 for a,b in zip(seqs, seqs[1:])), f"帧序号不连续: {seqs[:8]}"
assert any(f.get('rebuilt') for f in frames), "动画帧应触发 rebuild"
print(f"  perf OK: {len(frames)} 帧, fps={j['summary']['fps']}, 闪烁开启下帧链路正常")
PY
curl -s "$BASE/api/repaint?on=0" >/dev/null

# ---- Part 4: 前端页面含重绘开关 UI ----
echo "[5/5] 前端重绘开关 UI..."
PAGE=$(curl -s "$BASE/")
echo "$PAGE" > "$OUT/page.html"
grep -q 'id="pf-switch"' "$OUT/page.html" || { echo "  页面缺重绘开关"; exit 1; }
grep -q 'Paint Flashing' "$OUT/page.html" || { echo "  页面缺重绘闪烁说明"; exit 1; }
grep -q '/api/repaint?on=' "$OUT/page.html" || { echo "  页面缺 repaint 请求逻辑"; exit 1; }
grep -q 'pf-switch.on' "$OUT/page.html" || { echo "  页面缺开关样式"; exit 1; }
echo "  重绘开关 UI / 说明 / 请求逻辑 均存在"

# ---- 应用仍在运行（未因闪烁崩溃）----
kill -0 "$APPPID" 2>/dev/null || { echo "  应用意外退出"; cat "$OUT/app.log"; exit 1; }
grep -qi "panic" "$OUT/app.log" && { echo "  应用日志含 panic"; cat "$OUT/app.log"; exit 1; } || true

# ---- 清理 ----
for pf in "$OUT"/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
echo "== ALL PASS =="
