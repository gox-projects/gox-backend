#!/usr/bin/env bash
# SVG / Canvas / Icon 实现 —— 浏览器截图标杆视觉一致性验证（一键）。
#
# 核心理念（用户拍板）：真实浏览器渲染 = 视觉权威基准。
#   - SVG：浏览器 <img src="data:image/svg+xml;base64,..."> 原生渲染作 golden，
#     验证 Rust 后端 resvg（svg_pick.rs）栅格化一致性；
#   - Canvas：浏览器真实 <canvas> 2D ctx 执行指令作 golden，验证 Rust tiny-skia
#     （canvas.rs v1 + canvas_bitmap.rs v2）一致性；
#   - Icon：调用真实 icon.IconOps（SVG→canvas.Op）产出 ops，浏览器 canvas 2D vs
#     Rust tiny-skia 绘制同一批 ops，覆盖内置图标 + 外部 SVG 的解析/绘制整链路。
#     （曾抓到 Web 端 strokeRect 丢圆角的真 bug，见 dom_js.go。）
# 两端统一"视口尺寸 + 白底 wrapper"背景口径；容差 12 / 容差外 >5% 判 FAIL。
#
# 用法（任意目录）：bash scripts/golden-vectors-parity.sh [--only NAME] [--keep-shots]
#   --only NAME      只验证单个场景（跨 svg/canvas/icon 三套场景按名匹配）
#   --keep-shots     保留 Rust 实拍 PNG 到 $OUT_DIR/rust/
#
# 前置：Node 20+（playwright）、Go 1.27（js/wasm）、Rust 静态库已 cargo build --release
#       （GPU 或 llvmpipe 软件渲染）。
# 退出码：全部通过 0；任一场景容差外差异 >5% 或执行失败 1。

set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${GOLDEN_VECTORS_DIR:-/tmp/golden-vectors-parity}"
VECTORS_DIR="$ROOT/testdata/golden-vectors"
mkdir -p "$OUT_DIR"

ONLY=""
KEEP=0
while [ $# -gt 0 ]; do
  case "$1" in
    --only) ONLY="$2"; shift 2 ;;
    --keep-shots) KEEP=1; shift ;;
    *) shift ;;
  esac
done

# Node 兜底：部分环境 PATH 指向不存在的 nvm 版本。
if [ -d /root/.nvm/versions/node/v22.22.3/bin ]; then
  export PATH="/root/.nvm/versions/node/v22.22.3/bin:$PATH"
fi
if command -v npm >/dev/null 2>&1; then
  export NODE_PATH="$(npm root -g 2>/dev/null)"
fi

# Go 1.27 工具链兜底。
GO121=/usr/local/go-packages/pkg/mod/golang.org/toolchain@v0.0.1-go1.27.4.linux-amd64
GO_BIN="$(command -v go)"
if go version 2>/dev/null | grep -q 'go1.21' && [ -x "$GO121/bin/go" ]; then
  GO_BIN="$GO121/bin/go"
  export GOROOT="$GO121" GOSUMDB=off
fi

# 重新生成 Icon 标杆用例：调用真实 icon.IconOps（gox-core 唯一来源），
# 确保 cases 始终反映当前解析实现，而非陈旧的手写快照。
echo "=== [0/3] 用真实 icon.IconOps 生成 Icon 标杆用例 ==="
(cd "$ROOT/rust/go" && "$GO_BIN" run ./tools/genicon --out "$VECTORS_DIR/icon-cases.json") || {
  echo "❌ Icon 标杆用例生成失败"; exit 1;
}

echo "=== [1/3] 生成浏览器 golden（真实 Chromium + Web 后端 wasm）==="
for suite in svg-cases canvas-cases icon-cases; do
  GEN_ARGS=(--cases "$VECTORS_DIR/$suite.json" --out "$VECTORS_DIR")
  if [ -n "$ONLY" ]; then GEN_ARGS+=(--only "$ONLY"); fi
  if ! node "$ROOT/web/golden/render.mjs" "${GEN_ARGS[@]}"; then
    echo "❌ 浏览器 golden 生成失败: $suite"; exit 1
  fi
done

echo ""
echo "=== [2/3] Rust 渲染 + 与 golden 容差对比 ==="
RUST_SHOTS=""
if [ "$KEEP" -eq 1 ]; then
  RUST_SHOTS="$OUT_DIR/rust"
  mkdir -p "$RUST_SHOTS"
fi

RC=0
for suite in svg-cases canvas-cases icon-cases; do
  REPORT="$OUT_DIR/$suite-report.json"
  export GOLDEN_DIR="$VECTORS_DIR" GOLDEN_REPORT="$REPORT" GOX_REQUIRE_GPU_OFFSCREEN=1
  export GOLDEN_CASES="$VECTORS_DIR/$suite.json"
  [ -n "$ONLY" ] && export GOLDEN_ONLY="$ONLY" || unset GOLDEN_ONLY
  [ -n "$RUST_SHOTS" ] && export GOLDEN_OUT="$RUST_SHOTS" || unset GOLDEN_OUT

  echo "--- $suite ---"
  (cd "$ROOT/rust/go" && "$GO_BIN" test -count=1 -run TestGoldenVerify -v .) || RC=1

  if [ -f "$REPORT" ]; then
    python3 - "$REPORT" "$suite" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
print(f"  {'场景':<26}{'容差外%':>8}{'最大差':>7}  结果")
for c in d['cases']:
    print(f"  {c['name']:<26}{c['big_pct']*100:>7.1f}%{c['max_delta']:>7.0f}  {'PASS' if c['pass'] else 'FAIL'}")
fails = [c for c in d['cases'] if not c['pass']]
print(f"  合计 {len(d['cases'])} 场景，{len(fails)} 失败")
PY
  fi
done

echo ""
echo "报告目录: $OUT_DIR"
[ "$KEEP" -eq 1 ] && echo "Rust 实拍: $RUST_SHOTS"
exit "$RC"
