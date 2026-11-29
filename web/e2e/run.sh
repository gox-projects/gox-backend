#!/usr/bin/env bash
# 一键运行 GoX Web 后端浏览器 E2E。
#
# 前置：
#   - Go（带 js/wasm target，官方发行版自带）
#   - Node.js + 全局安装的 playwright（含 chromium）：npm i -g playwright && npx playwright install chromium
#
# 用法（任意目录）：bash web/e2e/run.sh
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WEB_DIR="$(cd "$HERE/.." && pwd)"
cd "$WEB_DIR"

echo "[e2e] 编译 wasm 探针 ..."
GOOS=js GOARCH=wasm go build -o e2e/e2e.wasm ./e2e/

echo "[e2e] 拷贝 wasm_exec.js ..."
cp "$(go env GOROOT)/lib/wasm/wasm_exec.js" e2e/wasm_exec.js

echo "[e2e] 启动 Chromium 跑 E2E ..."
NODE_PATH="$(npm root -g)" node e2e/run.mjs
