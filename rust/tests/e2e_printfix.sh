#!/usr/bin/env bash
# gxprintfix 端到端验证：
#   1) 单测：改写库 + gxos 入口
#   2) 编译期改写：普通 print/fmt.Println 的应用 → gxprintfix → gxos.*
#   3) 真实运行：改写后的应用(GX_INSPECT=1) + gxinspect --live，
#      /api/logs 收到对象 JSON，浏览器 Console 里可展开成树
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BACKEND="$(cd "$ROOT/.." && pwd)"
OUT="${1:-/tmp/gx-printfix-e2e}"
rm -rf "$OUT"; mkdir -p "$OUT/app" "$OUT/rt"
echo "== e2e output: $OUT =="

export GOWORK="$BACKEND/go.work" GOTOOLCHAIN=auto

# ---- Part 1: 单测 ----
echo "[1/3] 单测（rewrite + gxos + inspectbridge）..."
cd "$ROOT"
go test ./go/inspectbridge/... ./go/gxos/ >/dev/null
echo "  单测 OK"

# ---- Part 2: 编译期改写 ----
echo "[2/3] 编译期改写普通打印..."
go build -o "$OUT/gxprintfix" ./go/cmd/gxprintfix
# 一份「业务代码零改动」的应用：内置 print + fmt.Println 打印对象
cat > "$OUT/app/main.go" <<'EOF'
package main

import (
	"fmt"
	"os"

	rb "github.com/gox-projects/gox-backend/rust/go"
	"github.com/gox-projects/gox-backend/rust/go/inspectbridge"
	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

type Order struct {
	ID   int      `json:"id"`
	Name string   `json:"name"`
	Tags []string `json:"tags"`
	OK   bool     `json:"ok"`
}

func build() *scene.Instance {
	return scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "width", Arg: "640"},
		{Code: scene.OpAttr, Key: "height", Arg: "480"},
		{Code: scene.OpAttr, Key: "bg", Arg: "#0f172a"},
		{Code: scene.OpChildText, Arg: "gxprintfix e2e"},
		{Code: scene.OpClose},
	}})
}

func main() {
	backend := rb.NewBackend()
	handle := app.Use(backend)
	a, err := handle.Render(func() any { return build() },
		app.WindowConfig{Title: "printfix", Width: 640, Height: 480})
	if err != nil { fmt.Fprintln(os.Stderr, err); os.Exit(1) }
	defer handle.Close()
	win := handle.WindowOf(a).(*rb.Window)
	win.BindApp(a)

	if os.Getenv("GX_INSPECT") == "1" {
		srv, addr, err := inspectbridge.Start(win, inspectbridge.Options{})
		if err != nil { fmt.Fprintln(os.Stderr, err) } else {
			defer srv.Close()
			fmt.Println("bridge", addr)
			// 业务代码照常 print —— 构建期由 gxprintfix 自动改写
			order := Order{1001, "MacBook Pro", []string{"数码", "热销"}, true}
			print(order)                              // 内置 print 对象
			fmt.Println(map[string]any{"fps": 60, "dirty": false}) // fmt 对象
		}
	}
	if err := handle.Run(); err != nil { fmt.Fprintln(os.Stderr, err) }
}
EOF
"$OUT/gxprintfix" -w "$OUT/app" >/dev/null
grep -q "gxos.Print(order)" "$OUT/app/main.go" || { echo "  改写失败"; cat "$OUT/app/main.go"; exit 1; }
echo "  改写 OK（内置 print 对象 → gxos.Print）"

# 在模块内编译（用临时 cmd 目录）
TMP="$ROOT/go/cmd/_printfix_e2e"
rm -rf "$TMP"; mkdir -p "$TMP"; cp "$OUT/app/main.go" "$TMP/main.go"
go build -o "$OUT/app-bin" ./go/cmd/_printfix_e2e
rm -rf "$TMP"
echo "  编译 OK"

if ! command -v Xvfb >/dev/null; then echo "  跳过运行验证（无 Xvfb）"; exit 0; fi

# ---- Part 3: 真实运行 + Console 展开 ----
echo "[3/3] 运行应用 + 验证 Console 对象展开..."
Xvfb :95 -screen 0 1024x768x24 -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVPID=$!; sleep 2
DISPLAY=:95 XDG_RUNTIME_DIR="$OUT/rt" GX_INSPECT=1 "$OUT/app-bin" >"$OUT/app.log" 2>&1 &
APPPID=$!; sleep 4
ADDR=$(cat "$OUT/rt"/gox-inspect-*.addr 2>/dev/null | head -1 | tr -d '\n')
[ -n "$ADDR" ] || { echo "  应用未启动"; cat "$OUT/app.log"; kill $XVPID 2>/dev/null; exit 1; }

cd /workspace/gox-capture/rust 2>/dev/null && cargo build --offline >/dev/null 2>&1 && GXINSPECT="$PWD/target/debug/gxinspect" || GXINSPECT=""
[ -n "$GXINSPECT" ] || { echo "  跳过（无 gxinspect）"; kill $APPPID $XVPID 2>/dev/null; exit 0; }
XDG_RUNTIME_DIR="$OUT/rt" "$GXINSPECT" --live --agent "$ADDR" --no-open --port 4796 >"$OUT/inspector.log" 2>&1 &
INSPECTPID=$!
# 轮询等待服务就绪（固定 sleep 在慢机器上不稳）
for i in $(seq 1 20); do
  curl -sf http://127.0.0.1:4796/health >/dev/null 2>&1 && break
  sleep 0.3
done

# 校验 /api/logs 里对象 JSON 独占一行（结果写文件，避免 stdin 与 heredoc 冲突）
curl -s 'http://127.0.0.1:4796/api/logs?since=0' > "$OUT/logs.json"
python3 - "$OUT/logs.json" <<'PY'
import sys, json
d = json.load(open(sys.argv[1]))
logs = d.get('logs', [])
objs = [l['msg'] for l in logs if l['msg'].startswith('{')]
assert any('"id":1001' in m for m in objs), f"未收到订单对象 JSON: {[l['msg'] for l in logs]}"
assert any(m.rstrip().endswith('}') for m in objs), f"对象 JSON 未独占一行: {objs}"
print(f"  /api/logs 收到对象 JSON 且独占一行: {objs[0][:50]}...")
PY

# 浏览器验证展开（若 playwright-core 可用）
if [ -d /tmp/node_modules/playwright-core ]; then
  cat > "$OUT/check.js" <<'EOF'
const { chromium } = require('/tmp/node_modules/playwright-core');
(async () => {
  const b = await chromium.launch({ headless:true, executablePath:'/usr/bin/chromium', args:['--no-sandbox','--disable-dev-shm-usage'] });
  const p = await b.newPage({ viewport:{width:1280,height:800} });
  await p.goto('http://127.0.0.1:4796/', { waitUntil:'domcontentloaded' });
  await p.click('.tab[data-t="console"]');
  await p.waitForTimeout(800);
  await p.evaluate(() => document.querySelector('.log-row .j-toggle')?.click());
  await p.waitForTimeout(100);
  const r = await p.evaluate(() => {
    const row = [...document.querySelectorAll('.log-row')].find(x => x.querySelectorAll('.j-child').length);
    return [...(row?.querySelectorAll('.j-key')||[])].map(e=>e.textContent.trim());
  });
  if (!r.some(k=>k.startsWith('id'))) throw new Error('对象未展开: '+JSON.stringify(r));
  console.log('  Console 展开对象字段: '+JSON.stringify(r));
  await b.close();
})().catch(e=>{console.error(e);process.exit(1);});
EOF
  node "$OUT/check.js"
fi

kill $INSPECTPID $APPPID $XVPID 2>/dev/null || true
echo "全部通过"
