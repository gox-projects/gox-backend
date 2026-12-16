#!/usr/bin/env bash
# 浏览器 golden → 其它后端视觉一致性验证（一键）。
#
# 核心理念（用户拍板）：浏览器截图 = CSS 视觉效果的权威基准。
# 用真实 Web 后端 wasm + Chromium 渲染 threeway 共享场景产生 golden PNG，
# 再用 Rust GPU 后端渲染同一场景，做容差像素对比（容差吸收抗锯齿差异，
# 容差外 >5% 判真实差异）。
#
# 用法（任意目录）：bash scripts/golden-parity.sh [--only NAME] [--keep-shots]
#   --only NAME      只验证单个场景
#   --keep-shots     保留 Rust 实拍 PNG 到 /tmp/golden-parity/rust/
#
# 前置：Node 20+（playwright）、Go 1.27（js/wasm）、GPU 或 llvmpipe 软件渲染。
# 退出码：全部场景通过 0；任一场景容差外差异 >5% 或执行失败 1。

set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${GOLDEN_PARITY_DIR:-/tmp/golden-parity}"
GOLDEN_DIR="$ROOT/testdata/golden"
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

echo "=== [1/2] 生成浏览器 golden（真实 Web 后端 wasm + Chromium）==="
GEN_ARGS=(--out "$GOLDEN_DIR")
if [ -n "$ONLY" ]; then GEN_ARGS+=(--only "$ONLY"); fi
if ! bash "$ROOT/web/golden/run.sh" "${GEN_ARGS[@]}"; then
  echo "❌ 浏览器 golden 生成失败"; exit 1
fi

echo ""
echo "=== [2/2] Rust GPU 渲染 + 与 golden 容差对比 ==="
# rust/go 通过 cgo 链接预编译 staticlib；源码改动后必须重编，否则对比用旧库
# 造成「源码 PASS 但 golden FAIL」的假象。GX_SKIP_STATICLIB_BUILD=1 可跳过。
if [ "${GX_SKIP_STATICLIB_BUILD:-0}" != "1" ]; then
  echo "[golden] 重新编译 Rust release staticlib ..."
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
export GOLDEN_DIR GOLDEN_REPORT="$REPORT" GOX_REQUIRE_GPU_OFFSCREEN=1
[ -n "$ONLY" ] && export GOLDEN_ONLY="$ONLY"
[ -n "$RUST_SHOTS" ] && export GOLDEN_OUT="$RUST_SHOTS"

RC=0
(cd "$ROOT/rust/go" && "$GO_BIN" test -count=1 -run TestGoldenVerify -v .) || RC=1

echo ""
if [ -f "$REPORT" ]; then
  python3 - "$REPORT" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
print("=== 浏览器 golden vs Rust GPU 视觉一致性 ===")
print(f"  基准: {d['reference']}   待验: {d['backend']}")
print(f"  容差: {d['tol']}   容差外上限: {d['big_limit']*100:.0f}%")
print(f"  {'场景':<34}{'容差外%':>8}{'最大差':>7}  结果")
for c in d['cases']:
    print(f"  {c['name']:<34}{c['big_pct']*100:>7.1f}%{c['max_delta']:>7.0f}  {'PASS' if c['pass'] else 'FAIL'}")
fails = [c for c in d['cases'] if not c['pass']]
print()
print(f"  合计 {len(d['cases'])} 场景，{len(fails)} 失败")
PY
fi
echo "报告: $REPORT"
[ "$KEEP" -eq 1 ] && echo "Rust 实拍: $RUST_SHOTS"
exit "$RC"
