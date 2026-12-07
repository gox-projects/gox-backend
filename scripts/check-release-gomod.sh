#!/usr/bin/env bash
# 发布就绪检查：确保 go.mod 不含本地开发占位版本/相对 replace。
#
# 背景：Go 不会继承依赖模块中的 replace 指令。Backend 各模块在本地三仓开发时
# 用 `require gox-core v0.0.0` + `replace => ../../gox-core`，这适合相邻仓库
# 联调；但若把这样的 go.mod 直接发布，`go get` 安装 Backend 的用户因 Core 没有
# v0.0.0 版本、且 replace 不随模块分发，将无法解析依赖。
#
# 用法：
#   bash scripts/check-release-gomod.sh [module_dir ...]
#   不传参数时检查本仓所有含 gox-core 依赖的 go.mod。
#
# 退出码：0=全部就绪；1=发现占位版本或本地 replace（禁止发布）。
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [ "$#" -gt 0 ]; then
    modules=("$@")
else
    # 找本仓所有 go.mod（排除 target/构建产物），只检查含 gox-core 依赖的。
    mapfile -t modules < <(find "$ROOT" -name go.mod -not -path '*/target/*' \
        -not -path '*/.git/*' -print | sort)
fi

fail=0
for mod in "${modules[@]}"; do
    [ -f "$mod" ] || { echo "!! 找不到 $mod"; fail=1; continue; }
    ver="$(grep -E 'github\.com/robertpanvip/gox-core[[:space:]]+v' "$mod" | head -1 | grep -oE 'v[0-9][^[:space:]]*' | head -1)"
    [ -z "$ver" ] && continue # 该模块不依赖 gox-core
    rel="$(grep -E '^[[:space:]]*replace[[:space:]]+github\.com/robertpanvip/gox-core[[:space:]]+=>' "$mod" | head -1)"

    bad=""
    case "$ver" in
        v0.0.0|v0.0.0-*) bad="$bad require 占位版本($ver);" ;;
    esac
    if [ -n "$rel" ]; then
        bad="$bad 本地 replace(${rel##*=> });"
    fi

    if [ -n "$bad" ]; then
        echo "FAIL ${mod#$ROOT/}:$bad"
        fail=1
    else
        echo "OK   ${mod#$ROOT/}: gox-core $ver"
    fi
done

if [ "$fail" -ne 0 ]; then
    echo
    echo "发现本地开发配置。发布前请："
    echo "  1. 将 require gox-core 改为正式的 vX.Y.Z 版本（该版本须已在 Go proxy 可用）"
    echo "  2. 删除指向相对路径的 replace 指令"
    echo "  3. go mod tidy && go build ./... 验证"
    exit 1
fi
echo "全部 go.mod 发布就绪。"
exit 0
