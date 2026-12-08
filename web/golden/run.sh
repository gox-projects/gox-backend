#!/usr/bin/env bash
# 一键生成浏览器视觉标杆 golden PNG。
#
# 前置：Node 20+（playwright 已全局安装）；Go 1.27（带 js/wasm）。
# 用法（任意目录）：bash web/golden/run.sh [--only NAME] [--out DIR]
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WEB_DIR="$(cd "$HERE/.." && pwd)"
cd "$WEB_DIR"

# PATH 兜底：部分环境 PATH 指向不存在的 nvm 版本，这里取实际存在的 v22.22.3。
if [ -d /root/.nvm/versions/node/v22.22.3/bin ]; then
  export PATH="/root/.nvm/versions/node/v22.22.3/bin:$PATH"
fi
if command -v npm >/dev/null 2>&1; then
  export NODE_PATH="$(npm root -g)"
fi

# Go 1.27 工具链兜底（本地 go 1.21 无法编译 go 1.27 module）。
GO_BIN="$(command -v go)"
if go version 2>/dev/null | grep -q 'go1.21'; then
  GO121=/usr/local/go-packages/pkg/mod/golang.org/toolchain@v0.0.1-go1.27.2.linux-amd64
  if [ -x "$GO121/bin/go" ]; then
    GO_BIN="$GO121/bin/go"
    export GOROOT="$GO121"
    export GOSUMDB=off
  fi
fi

echo "[golden] 编译 golden.wasm ..."
GOOS=js GOARCH=wasm "$GO_BIN" build -o golden/golden.wasm ./golden/

echo "[golden] 拷贝 wasm_exec.js ..."
cp "$($GO_BIN env GOROOT)/lib/wasm/wasm_exec.js" golden/wasm_exec.js

echo "[golden] 真实 Chromium 渲染并截图 ..."
node golden/render.mjs "$@"
