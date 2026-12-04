#!/usr/bin/env bash
# Inspector 内存面板端到端验证：
#   1) 应用以 GX_INSPECT=1 启动（无需动画，内存采样是 500ms 节流、不依赖重绘）
#   2) TCP mem 命令直连 → enabled:true、samples 非空、RSS>0、节点数>0、go 堆字段齐全
#   3) HTTP /api/mem 转发一致 + 样本序号连续 + 汇总合理
#   4) 前端页面含内存 tab / 曲线 / 轮询
#   5) 发布路径零开销：不带 GX_INSPECT 时 Rust 采样器为 None（由单测保证），
#      且 gxinspect 非 live 模式 /api/mem 返回 enabled:false（无应用可采）
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BACKEND="$(cd "$ROOT/.." && pwd)"
OUT="${1:-/tmp/gx-inspect-mem-e2e}"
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

# ---- 启动 Xvfb + 应用 ----
echo "[1/5] 启动 Xvfb + inspectdemo(GX_INSPECT=1)..."
for pf in /tmp/gx-inspect-mem-e2e/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
for p in $(pgrep -f '/target/debug/gxinspect' 2>/dev/null || true); do kill "$p" 2>/dev/null || true; done
for p in $(pgrep -f '/inspectdemo' 2>/dev/null | grep -v "^$$\$" || true); do kill "$p" 2>/dev/null || true; done
pkill Xvfb 2>/dev/null || true
sleep 1
Xvfb :97 -screen 0 1024x768x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
echo $! > "$OUT/xvfb.pid"
sleep 2
DISPLAY=:97 XDG_RUNTIME_DIR="$OUT/rt" GX_INSPECT=1 \
  "$OUT/inspectdemo" >"$OUT/app.log" 2>&1 &
echo $! > "$OUT/app.pid"
sleep 5
ADDR=$(cat "$OUT/rt"/gox-inspect-*.addr 2>/dev/null || true)
[ -n "$ADDR" ] || { echo "  应用未启动调试桥"; cat "$OUT/app.log"; exit 1; }
echo "  调试桥: $ADDR"

# ---- 启动 gxinspect --live ----
PORT=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()")
BASE="http://127.0.0.1:$PORT"
XDG_RUNTIME_DIR="$OUT/rt" "$GXINSPECT" --live --agent "$ADDR" --no-open --port "$PORT" >"$OUT/inspector.log" 2>&1 &
echo $! > "$OUT/inspector.pid"
sleep 2
grep -q "Address already in use" "$OUT/inspector.log" && { echo "  端口冲突"; cat "$OUT/inspector.log"; exit 1; }
curl -s "$BASE/health" | grep -q '"ok":true' || { echo "  inspector 未就绪"; cat "$OUT/inspector.log"; exit 1; }
echo "  inspector OK (port $PORT)"

# 模拟前端轮询（静止窗口不重绘，靠查询驱动采样）：每 600ms 拉一次，积累样本。
# 真实使用中浏览器打开 inspector 页面后 pollAppMem 每 1s 做同样的事。
echo "  模拟前端轮询积累样本..."
for i in $(seq 1 6); do curl -s "$BASE/api/mem?limit=120" >/dev/null; sleep 0.6; done

# ---- Part 1: TCP mem 命令直连 ----
echo "[2/5] TCP mem 命令直连..."
python3 - "$OUT/rt" <<'PY'
import sys, socket, json, glob
rt = sys.argv[1]
f = glob.glob(rt + '/gox-inspect-*.addr')
assert f, "无 addr 文件"
addr = open(f[0]).read().strip()
s = socket.create_connection((addr.split(':')[0], int(addr.split(':')[1])))
s.sendall(b'{"cmd":"mem","limit":60}\n')
buf = b''
while b'\n' not in buf:
    buf += s.recv(65536)
j = json.loads(buf.split(b'\n')[0])
assert j.get('enabled') is True, f"mem 未启用: {j}"
samples = j.get('samples', [])
assert len(samples) > 2, f"内存样本过少: {len(samples)}"
assert samples[0].get('rss_kb', 0) > 0, f"RSS 应 >0: {samples[0]}"
assert samples[0].get('nodes', 0) > 0, f"节点数应 >0: {samples[0]}"
go = j.get('go') or {}
for k in ('heap_alloc_mb','heap_sys_mb','num_gc','goroutines','total_alloc_mb'):
    assert k in go, f"Go 堆字段缺失 {k}: {go}"
s.close()
print(f"  TCP mem OK: {len(samples)} 样本, RSS={samples[0]['rss_kb']}KB, nodes={samples[0]['nodes']}, go.heap_alloc={go['heap_alloc_mb']}MB, gc={go['num_gc']}")
PY

# ---- Part 2: HTTP /api/mem ----
echo "[3/5] HTTP /api/mem..."
curl -s "$BASE/api/mem?limit=120" > "$OUT/mem.json"
python3 - "$OUT/mem.json" <<'PY'
import sys, json
j = json.load(open(sys.argv[1]))
assert j.get('enabled') is True, f"HTTP mem 未启用: {j}"
samples = j.get('samples', [])
assert len(samples) > 2, f"样本过少: {len(samples)}"
sm = j.get('summary', {})
assert sm.get('samples', 0) > 2, f"summary.samples 异常: {sm}"
assert sm.get('rss_kb', 0) > 0, f"rss_kb 应 >0: {sm}"
assert sm.get('rss_peak_kb', 0) >= sm.get('rss_kb', 0), f"peak 应 >= 当前: {sm}"
assert sm.get('nodes', 0) > 0, f"nodes 应 >0: {sm}"
assert 'rss_delta_kb' in sm, f"缺 rss_delta_kb: {sm}"
# 样本序号严格递增（回归环形缓冲乱序 bug）
seqs = [x['seq'] for x in samples]
assert all(b == a+1 for a,b in zip(seqs, seqs[1:])), f"样本序号不连续: {seqs[:8]}"
# 时间轴单调递增
ts = [x['t_ms'] for x in samples]
assert all(b >= a for a,b in zip(ts, ts[1:])), f"时间轴倒退: {ts[:8]}"
go = j.get('go') or {}
assert go.get('goroutines', 0) > 0, f"goroutines 应 >0: {go}"
print(f"  HTTP mem OK: {len(samples)} 样本, rss={sm['rss_kb']}KB, peak={sm['rss_peak_kb']}KB, nodes={sm['nodes']}, go.heap={go['heap_alloc_mb']}MB")
PY

# ---- Part 3: 前端页面含内存 tab ----
echo "[4/5] 前端内存 tab..."
PAGE=$(curl -s "$BASE/")
echo "$PAGE" > "$OUT/page.html"
grep -q 'data-t="mem"' "$OUT/page.html" || { echo "  页面缺内存 tab"; exit 1; }
grep -q 'id="mem-chart"' "$OUT/page.html" || { echo "  页面缺内存曲线 canvas"; exit 1; }
grep -q 'pollAppMem' "$OUT/page.html" || { echo "  页面缺 mem 轮询"; exit 1; }
grep -q 'renderMemGo' "$OUT/page.html" || { echo "  页面缺 Go 堆明细渲染"; exit 1; }
echo "  内存 tab / 曲线 / Go 堆明细 / 轮询 均存在"

# ---- Part 4: 发布路径零开销（非 live 模式无应用 → enabled:false）----
echo "[5/5] 非 live 模式（快照） /api/mem 返回未启用..."
# 静态模式需一个非空快照才能启动；无 app agent → mem 未启用（发布路径零开销的客户端侧体现）
echo '[{"id":"r","kind":"div","name":"root","rect":[0,0,100,100]}]' > "$OUT/min.json"
PORT2=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()")
XDG_RUNTIME_DIR="$OUT/rt" "$GXINSPECT" "$OUT/min.json" --no-open --port "$PORT2" >"$OUT/inspector-static.log" 2>&1 &
echo $! > "$OUT/inspector-static.pid"
sleep 2
curl -s "http://127.0.0.1:$PORT2/api/mem" | python3 -c '
import sys,json
j=json.load(sys.stdin)
assert j.get("enabled") is False, f"非 live 应未启用: {j}"
assert j.get("samples")==[], f"非 live 样本应空: {j}"
print("  非 live /api/mem OK: enabled=false, samples=[]")'
kill "$(cat "$OUT/inspector-static.pid")" 2>/dev/null || true

# ---- 清理 ----
for pf in "$OUT"/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
echo "== ALL PASS =="
