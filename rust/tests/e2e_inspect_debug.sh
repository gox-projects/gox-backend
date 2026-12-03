#!/usr/bin/env bash
# Inspector 第一梯队调试能力端到端验证：
#   1) 盒模型：boxes 快照含 padding/border/margin；选中后真实窗口出分层色块（像素 diff）
#   2) 事件流：xdotool 点击窗口 → /api/logs 收到 level=event 的结构化事件
#   3) panic：GX_DEMO_PANIC=1 → /api/logs 收到 level=error/src=panic 且带堆栈
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BACKEND="$(cd "$ROOT/.." && pwd)"
OUT="${1:-/tmp/gx-inspect-debug-e2e}"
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

# ---- 启动 Xvfb + 应用 ----
echo "[1/4] 启动 Xvfb + inspectdemo(GX_INSPECT=1, GX_DEMO_PANIC=1)..."
# 按 pid 精确清理残留实例（避免 pkill -f 误杀自身 shell；也避免端口/实例串台）
for pf in /tmp/gx-inspect-debug-e2e/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
# 按完整可执行路径匹配，清掉其它目录遗留的 inspector/demo
for p in $(pgrep -f '/target/debug/gxinspect' 2>/dev/null || true); do kill "$p" 2>/dev/null || true; done
for p in $(pgrep -f '/inspectdemo' 2>/dev/null | grep -v "^$$\$" || true); do kill "$p" 2>/dev/null || true; done
pkill Xvfb 2>/dev/null || true
sleep 1
Xvfb :97 -screen 0 1024x768x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVPID=$!
sleep 2
DISPLAY=:97 XDG_RUNTIME_DIR="$OUT/rt" GX_INSPECT=1 GX_DEMO_PANIC=1 \
  "$OUT/inspectdemo" >"$OUT/app.log" 2>&1 &
APPPID=$!
echo "$APPPID" > "$OUT/app.pid"
sleep 4
ADDR=$(cat "$OUT/rt"/gox-inspect-*.addr 2>/dev/null || true)
[ -n "$ADDR" ] || { echo "  应用未启动调试桥"; cat "$OUT/app.log"; kill $XVPID 2>/dev/null; exit 1; }
echo "  调试桥: $ADDR"

# ---- 启动 gxinspect --live（显式 --agent + 随机空闲端口，避免串台） ----
PORT=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()")
BASE="http://127.0.0.1:$PORT"
XDG_RUNTIME_DIR="$OUT/rt" "$GXINSPECT" --live --agent "$ADDR" --no-open --port "$PORT" >"$OUT/inspector.log" 2>&1 &
INSPECTPID=$!
echo "$INSPECTPID" > "$OUT/inspector.pid"
sleep 2
grep -q "Address already in use" "$OUT/inspector.log" && { echo "  端口冲突"; cat "$OUT/inspector.log"; exit 1; }
curl -s "$BASE/health" | grep -q '"ok":true' || { echo "  inspector 未就绪"; cat "$OUT/inspector.log"; exit 1; }
echo "  inspector OK (port $PORT)"

# ---- Part 1: 盒模型数据 ----
echo "[2/4] 盒模型：快照含 padding/border/margin..."
PAGE=$(curl -s $BASE/)
echo "$PAGE" > "$OUT/page.html"
python3 - "$OUT/page.html" <<'PY'
import sys, re, json
html = open(sys.argv[1], encoding='utf-8').read()
# 内嵌 doc JSON 在 const DOC = {...}; 里（已做 < > & 转义，这里键名未受影响）
m = re.search(r'const DOC = (\{.*?\});\nconst VIEW', html, re.S)
assert m, "找不到内嵌 DOC"
doc = json.loads(m.group(1))
nodes = []
def walk(ns):
    for n in ns:
        nodes.append(n); walk(n.get('children', []))
walk(doc['tree'])
withbox = [n for n in nodes if n.get('box')]
assert withbox, "快照里没有任何节点带 box 字段"
# 根容器 padding=28 应被采集（taffy 解析成绝对像素）
padded = [n for n in withbox if any(v > 0 for v in n['box']['padding'])]
assert padded, f"没有任何节点采集到非零 padding（共 {len(withbox)} 个带 box）"
pad = padded[0]['box']['padding']
print(f"  盒模型 OK：{len(withbox)} 个节点带 box，示例 padding={pad}")
PY

# 选中一个节点，截图验证分层色块（与未选中对比）
DISPLAY=:97 ffmpeg -y -v error -f x11grab -video_size 1024x768 -i :97 -frames:v 1 "$OUT/before.png" 2>/dev/null
NID=$(python3 - "$OUT/page.html" <<'PY'
import sys, re, json
html=open(sys.argv[1],encoding='utf-8').read()
doc=json.loads(re.search(r'const DOC = (\{.*?\});\nconst VIEW',html,re.S).group(1))
def walk(ns):
    for n in ns:
        yield n
        yield from walk(n.get('children',[]))
for n in walk(doc['tree']):
    if n.get('kind')=='div' and n.get('box') and any(v>0 for v in n['box']['padding']):
        print(n['id']); break
PY
)
curl -s "$BASE/api/select?node=$NID" >/dev/null
sleep 1
DISPLAY=:97 ffmpeg -y -v error -f x11grab -video_size 1024x768 -i :97 -frames:v 1 "$OUT/selected.png" 2>/dev/null
python3 - "$OUT/before.png" "$OUT/selected.png" <<'PY'
import sys, numpy as np
from PIL import Image
a=np.array(Image.open(sys.argv[1]).convert('RGB')).astype(int)
b=np.array(Image.open(sys.argv[2]).convert('RGB')).astype(int)
d=np.any(np.abs(a-b)>8,axis=2).sum()
assert d>500, f"select 后画面无变化(diff={d})，蒙层/色块未出现"
print(f"  选中后分层蒙层出现 OK：diff={d}")
PY

# ---- Part 2: 事件流 ----
echo "[3/4] 事件流：点击窗口 → level=event 日志..."
# 点击窗口中心（Xvfb 屏幕 1024x768，窗口 640x480 在左上）
DISPLAY=:97 xdotool mousemove 300 250 click 1
sleep 1
curl -s "$BASE/api/logs?since=0" > "$OUT/logs.json"
python3 - "$OUT/logs.json" <<'PY'
import sys, json
j=json.load(open(sys.argv[1]))
logs=j.get('logs',[])
events=[l for l in logs if l.get('level')=='event']
assert events, f"没有 event 级日志，已有 level: {[l.get('level') for l in logs][:10]}"
# 事件 msg 是可展开 JSON
e=events[-1]
m=json.loads(e['msg'])
assert 'event' in m and 'node' in m, f"事件不是结构化 JSON: {e['msg']}"
print(f"  事件流 OK：{len(events)} 条，示例 {m}")
PY

# ---- Part 3: panic 捕获 ----
echo "[4/4] panic：level=error/src=panic 且带堆栈..."
python3 - "$OUT/logs.json" <<'PY'
import sys, json
j=json.load(open(sys.argv[1]))
logs=j.get('logs',[])
panics=[l for l in logs if l.get('src')=='panic' and l.get('level')=='error']
assert panics, f"没有 panic 日志，src 分布: {[l.get('src') for l in logs][:10]}"
p=panics[-1]
assert 'PANIC' in p['msg'] and 'goroutine' in p['msg'], f"panic 日志缺堆栈: {p['msg'][:200]}"
print(f"  panic 捕获 OK：{len(panics)} 条，含堆栈，示例: {p['msg'][:80].replace(chr(10),' ')}...")
PY

# ---- 清理 ----
kill $INSPECTPID $APPPID $XVPID 2>/dev/null || true
echo "全部通过"
