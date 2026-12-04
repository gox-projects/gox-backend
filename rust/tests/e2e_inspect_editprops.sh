#!/usr/bin/env bash
# Inspector 实时属性编辑端到端验证：
#   1) 应用以 GX_INSPECT=1 启动，TCP boxes 拿节点 nid
#   2) TCP props 读节点真实属性（非空，含 bg/width）
#   3) TCP setprop 写 bg → props 读回生效值变化；debug boxes 的 props 也变化
#   4) TCP clearprop 恢复原值
#   5) HTTP /api/props /api/setprop 经 gxinspect 转发
#   6) 前端页面含可编辑属性 UI（editable / setprop 请求）
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BACKEND="$(cd "$ROOT/.." && pwd)"
OUT="${1:-/tmp/gx-inspect-editprops-e2e}"
CAPTURE="/workspace/gox-capture/rust"
rm -rf "$OUT"; mkdir -p "$OUT/rt"
echo "== e2e output: $OUT =="

export GOWORK="$BACKEND/go.work" GOTOOLCHAIN=auto

# ---- 前置：构建 ----
echo "[0/6] 构建 inspectdemo + gxinspect..."
cd "$ROOT"
go build -o "$OUT/inspectdemo" ./go/cmd/inspectdemo
cd "$CAPTURE" && cargo build --offline >/dev/null 2>&1
GXINSPECT="$CAPTURE/target/debug/gxinspect"
echo "  OK"

# ---- 启动 Xvfb + 应用 ----
echo "[1/6] 启动 Xvfb + inspectdemo(GX_INSPECT=1)..."
for pf in /tmp/gx-inspect-editprops-e2e/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
for p in $(pgrep -f '/target/debug/gxinspect' 2>/dev/null || true); do kill "$p" 2>/dev/null || true; done
for p in $(pgrep -f '/inspectdemo' 2>/dev/null | grep -v "^$$\$" || true); do kill "$p" 2>/dev/null || true; done
pkill Xvfb 2>/dev/null || true
sleep 1
Xvfb :95 -screen 0 1024x768x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
echo $! > "$OUT/xvfb.pid"
sleep 2
DISPLAY=:95 XDG_RUNTIME_DIR="$OUT/rt" GX_INSPECT=1 "$OUT/inspectdemo" >"$OUT/app.log" 2>&1 &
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

# ---- Part 1: TCP props / setprop / clearprop ----
echo "[2/6] TCP 属性读 / 写 / 撤销..."
python3 - "$OUT/rt" <<'PY'
import sys, socket, json, glob
rt = sys.argv[1]
f = glob.glob(rt + '/gox-inspect-*.addr'); assert f, "无 addr 文件"
addr = open(f[0]).read().strip()
s = socket.create_connection((addr.split(':')[0], int(addr.split(':')[1])))
def cmd(req):
    s.sendall((json.dumps(req)+'\n').encode())
    buf=b''
    while b'\n' not in buf: buf += s.recv(65536)
    return json.loads(buf.split(b'\n')[0])

# 拿节点盒，找一个有 bg 的节点（card-red 之类）
boxes = cmd({'cmd':'boxes'})['boxes']
assert boxes, "无节点盒"
nid = None
for b in boxes:
    label = b.get('label','') or ''
    if 'card' in label or b.get('props',{}).get('bg'):
        nid = str(b['nid']); break
assert nid, "找不到带 bg 的卡片节点"
print(f"  选中节点 nid={nid}")

# 读原始属性
r = cmd({'cmd':'props','node':nid})
assert r.get('ok') is True, f"props 失败: {r}"
props = r.get('props', {})
assert 'bg' in props and 'width' in props, f"属性不全: {props}"
orig_bg = props['bg']
print(f"  原始 bg={orig_bg}, 属性数={len(props)}")

# 写覆盖
new_bg = '#123456'
r = cmd({'cmd':'setprop','node':nid,'key':'bg','value':new_bg})
assert r.get('ok') is True, f"setprop 失败: {r}"
# 读回生效值
r = cmd({'cmd':'props','node':nid})
assert r['props']['bg'] == new_bg, f"覆盖未生效: {r['props']['bg']}"
# debug boxes 的 props 也合并覆盖
b2 = cmd({'cmd':'boxes'})
hit = [b for b in b2['boxes'] if str(b['nid'])==nid][0]
assert hit['props']['bg'] == new_bg, f"boxes 未反映覆盖: {hit['props']}"
print(f"  setprop 生效: bg {orig_bg} → {new_bg}，boxes 同步")

# 撤销单个覆盖
r = cmd({'cmd':'clearprop','node':nid,'key':'bg'})
assert r.get('ok') is True, f"clearprop 失败: {r}"
r = cmd({'cmd':'props','node':nid})
assert r['props']['bg'] == orig_bg, f"撤销未恢复: {r['props']['bg']}"
print(f"  clearprop 恢复原值: bg={r['props']['bg']}")
s.close()
PY

# ---- Part 2: HTTP /api/props /api/setprop ----
echo "[3/6] HTTP 属性命令转发..."
# 通过 TCP boxes 取一个真实 nid（gxinspect HTTP 无 boxes 路由，元素树来自启动快照）
NID=$(python3 - "$OUT/rt" <<'PY'
import socket,json,glob,sys
f=glob.glob(sys.argv[1]+'/gox-inspect-*.addr'); addr=open(f[0]).read().strip()
s=socket.create_connection((addr.split(':')[0],int(addr.split(':')[1])))
s.sendall(b'{"cmd":"boxes"}\n'); buf=b''
while b'\n' not in buf: buf+=s.recv(65536)
print(json.loads(buf.split(b'\n')[0])['boxes'][0]['nid'])
PY
)
PROPS=$(curl -s "$BASE/api/props?node=$NID")
echo "$PROPS" | python3 -c 'import sys,json; j=json.load(sys.stdin); assert j.get("ok") is True and isinstance(j.get("props"),dict), j'
SET=$(curl -s "$BASE/api/setprop?node=$NID&key=width&value=200")
echo "$SET" | python3 -c 'import sys,json; j=json.load(sys.stdin); assert j.get("ok") is True, j'
# 读回确认 HTTP 写入生效
PROPS2=$(curl -s "$BASE/api/props?node=$NID")
echo "$PROPS2" | python3 -c 'import sys,json; j=json.load(sys.stdin); assert j["props"].get("width")=="200", j'
curl -s "$BASE/api/clearprop?node=$NID&key=width" >/dev/null
echo "  HTTP props/setprop/clearprop 均正确"

# ---- Part 4: 断连清理 ----
echo "[4/6] 断连自动撤销编辑..."
python3 - "$OUT/rt" <<'PY'
import socket,json,glob,sys,time
f=glob.glob(sys.argv[1]+'/gox-inspect-*.addr'); addr=open(f[0]).read().strip()
s=socket.create_connection((addr.split(':')[0],int(addr.split(':')[1])))
def cmd(req):
    s.sendall((json.dumps(req)+'\n').encode()); buf=b''
    while b'\n' not in buf: buf+=s.recv(65536)
    return json.loads(buf.split(b'\n')[0])
boxes=cmd({'cmd':'boxes'})['boxes']; nid=str(boxes[0]['nid'])
orig=cmd({'cmd':'props','node':nid})['props'].get('width','')
cmd({'cmd':'setprop','node':nid,'key':'width','value':'999'})
assert cmd({'cmd':'props','node':nid})['props']['width']=='999'
s.close()  # 断开连接
time.sleep(1)
# 新连接读回应恢复原值
s2=socket.create_connection((addr.split(':')[0],int(addr.split(':')[1])))
s2.sendall((json.dumps({'cmd':'props','node':nid})+'\n').encode()); buf=b''
while b'\n' not in buf: buf+=s2.recv(65536)
after=json.loads(buf.split(b'\n')[0])['props'].get('width','')
assert after==orig, f"断连后未恢复: {after} != {orig}"
print(f"  断连恢复原值: width={after}")
s2.close()
PY

# ---- Part 5: 前端可编辑 UI ----
echo "[5/6] 前端属性编辑 UI..."
PAGE=$(curl -s "$BASE/")
echo "$PAGE" > "$OUT/page.html"
grep -q 'class="v editable' "$OUT/page.html" || { echo "  页面缺可编辑属性样式/模板"; exit 1; }
grep -q '/api/setprop?' "$OUT/page.html" || { echo "  页面缺 setprop 请求"; exit 1; }
grep -q 'beginPropEdit' "$OUT/page.html" || { echo "  页面缺编辑逻辑"; exit 1; }
grep -q '/api/props?' "$OUT/page.html" || { echo "  页面缺实时属性拉取"; exit 1; }
echo "  可编辑属性 UI / setprop / 编辑逻辑 均存在"

# ---- 应用仍在运行 ----
kill -0 "$(cat "$OUT/app.pid")" 2>/dev/null || { echo "  应用意外退出"; cat "$OUT/app.log"; exit 1; }

# ---- 清理 ----
for pf in "$OUT"/*.pid; do [ -f "$pf" ] && kill "$(cat "$pf")" 2>/dev/null || true; done
echo "== ALL PASS =="
