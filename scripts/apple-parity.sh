#!/usr/bin/env bash
# Apple HIG 组件视觉对齐验证（一键）。
#
# 目标：把 gox-core widgets 层对齐的 Apple HIG 2025+ 设计 token，做成一组
# 可运行的组件级像素对比——用真实 Web 后端 wasm + Chromium 渲染作 HIG 视觉
# 基准，再用 Rust GPU 后端渲染同一场景，逐组件容差对比。替代旧 showcase
# 挂在已废弃 Skia 上的截图对比。
#
# 场景：testdata/threeway/apple-components.json（token 取自 apple_theme.go）。
# golden PNG：testdata/golden/apple/（与三端共享 golden 目录隔离）。
#
# 用法（任意目录）：bash scripts/apple-parity.sh [--only NAME] [--keep-shots]
# 前置同 golden-parity.sh：Node 20+(playwright)、Go 1.27(js/wasm)、GPU/llvmpipe。
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CASES="$ROOT/testdata/threeway/apple-components.json"
GOLDEN_DIR="$ROOT/testdata/golden/apple"
OUT_DIR="${APPLE_PARITY_DIR:-/tmp/apple-parity}"
mkdir -p "$GOLDEN_DIR" "$OUT_DIR"

ONLY=""
KEEP=0
while [ $# -gt 0 ]; do
  case "$1" in
    --only) ONLY="$2"; shift 2 ;;
    --keep-shots) KEEP=1; shift ;;
    *) shift ;;
  esac
done

echo "=== [1/2] 生成 Apple 组件浏览器 golden（真实 Web 后端 wasm + Chromium）==="
GEN_ARGS=(--cases "$CASES" --out "$GOLDEN_DIR")
if [ -n "$ONLY" ]; then GEN_ARGS+=(--only "$ONLY"); fi
if ! bash "$ROOT/web/golden/run.sh" "${GEN_ARGS[@]}"; then
  echo "❌ 浏览器 golden 生成失败"; exit 1
fi

echo ""
echo "=== [2/2] Rust GPU 渲染 + 与 Apple golden 容差对比 ==="
if [ "${GX_SKIP_STATICLIB_BUILD:-0}" != "1" ]; then
  echo "[apple] 重新编译 Rust release staticlib ..."
  if ! cargo build --manifest-path "$ROOT/rust/rust/Cargo.toml" --release; then
    echo "❌ Rust staticlib 编译失败"; exit 1
  fi
fi
GO121=/usr/local/go-packages/pkg/mod/golang.org/toolchain@v0.0.1-go1.27.2.linux-amd64
GO_BIN="$(command -v go)"
if go version 2>/dev/null | grep -q 'go1.21' && [ -x "$GO121/bin/go" ]; then
  GO_BIN="$GO121/bin/go"
  export GOROOT="$GO121" GOSUMDB=off
fi

RUST_SHOTS=""
if [ "$KEEP" -eq 1 ]; then
  RUST_SHOTS="$OUT_DIR/rust"
  mkdir -p "$RUST_SHOTS"
fi

REPORT="$OUT_DIR/report.json"
export GOLDEN_DIR GOLDEN_CASES="$CASES" GOLDEN_REPORT="$REPORT" GOX_REQUIRE_GPU_OFFSCREEN=1
[ -n "$ONLY" ] && export GOLDEN_ONLY="$ONLY"
[ -n "$RUST_SHOTS" ] && export GOLDEN_OUT="$RUST_SHOTS"

RC=0
(cd "$ROOT/rust/go" && "$GO_BIN" test -count=1 -run TestGoldenVerify -v .) || RC=1

echo ""
if [ -f "$REPORT" ]; then
  python3 - "$REPORT" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
print("=== Apple HIG 组件：浏览器 golden vs Rust GPU ===")
print(f"  容差: {d['tol']}   容差外上限: {d['big_limit']*100:.0f}%")
print(f"  {'组件':<26}{'容差外%':>8}{'最大差':>7}  结果")
for c in d['cases']:
    print(f"  {c['name']:<26}{c['big_pct']*100:>7.1f}%{c['max_delta']:>7.0f}  {'PASS' if c['pass'] else 'FAIL'}")
fails = [c for c in d['cases'] if not c['pass']]
print()
print(f"  合计 {len(d['cases'])} 组件，{len(fails)} 失败")
PY
fi
echo "报告: $REPORT"
[ "$KEEP" -eq 1 ] && echo "Rust 实拍: $RUST_SHOTS"
exit "$RC"
