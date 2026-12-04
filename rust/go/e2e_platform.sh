#!/usr/bin/env bash
# 桌面平台能力端到端验证（无头 Xvfb）。
# 覆盖：注册链路、环境信息、剪贴板读写/清空、状态持久化、快捷键注册、自启动查询、更新器 noop。
set -euo pipefail
cd "$(dirname "$0")"

if ! command -v xvfb-run >/dev/null 2>&1; then
  echo "SKIP: 未安装 xvfb-run（桌面平台 e2e 需要虚拟显示）"
  exit 0
fi

echo "== platform e2e =="
xvfb-run -a go run ./cmd/platformverify
echo "== platform e2e PASS =="
