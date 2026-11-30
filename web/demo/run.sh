#!/usr/bin/env bash
# 一键运行 GoX Router 转场动画演示（真实 Chromium 抓帧）。
# 用法：bash web/demo/run.sh
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WEB_DIR="$(cd "$HERE/.." && pwd)"
cd "$WEB_DIR"

echo "[demo] 编译 wasm ..."
GOOS=js GOARCH=wasm go build -o demo/demo.wasm ./demo/
cp "$(go env GOROOT)/lib/wasm/wasm_exec.js" demo/wasm_exec.js

echo "[demo] Chromium 抓帧 ..."
NODE_PATH="$(npm root -g)" node demo/run.mjs

echo "[demo] 帧已输出到 /workspace/transition-frames/"
echo "[demo] 用 demo/montage.py 可生成序列对比图 / GIF"
