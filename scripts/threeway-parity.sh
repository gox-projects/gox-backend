#!/usr/bin/env bash
# 双端实现一致性测试（Web/DOM、Rust/Taffy）
#
# 两端共享同一份用例（testdata/threeway/cases.json），各自以无头方式渲染/消费
# 并按用例断言；本脚本顺序跑两端、汇总成「用例 × 后端」矩阵报告。
# Skia/Yoga 后端已废弃（目录保留但不再纳入验证）——新增样式属性只需两端对齐。
#
# 用法：bash scripts/threeway-parity.sh [--quiet]
# 退出码：两端全绿 0；任何失败 1。

set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${GX_THREEWAY_DIR:-/tmp/threeway}"
mkdir -p "$OUT_DIR"
QUIET=0
[ "${1:-}" = "--quiet" ] && QUIET=1

WEB_RC=1
RUST_RC=1

# Go 1.27 工具链兜底：系统 go 1.21 无法编译 go.work（requires >=1.27.2），
# 否则 Web 端测试静默不跑、矩阵读到旧 out-web.json 造成「假全绿」。
GO_BIN="$(command -v go)"
WEB_GOROOT=""
if go version 2>/dev/null | grep -q 'go1.21'; then
  GO121=/usr/local/go-packages/pkg/mod/golang.org/toolchain@v0.0.1-go1.27.2.linux-amd64
  if [ -x "$GO121/bin/go" ]; then
    GO_BIN="$GO121/bin/go"
    WEB_GOROOT="$GO121"
  fi
fi

# 1) Web：memDriver 镜像消费 → 样式透传 + css 转换断言
if [ -n "$WEB_GOROOT" ]; then
  if (cd "$ROOT/web" && GX_THREEWAY_OUT="$OUT_DIR/out-web.json" \
      GOROOT="$WEB_GOROOT" GOTOOLCHAIN=local GOSUMDB=off \
      "$GO_BIN" test -count=1 -run 'TestThreeWayMatrixWeb|TestFlexDefaultColumn' . ) ; then WEB_RC=0; fi
else
  if (cd "$ROOT/web" && GX_THREEWAY_OUT="$OUT_DIR/out-web.json" \
      go test -count=1 -run 'TestThreeWayMatrixWeb|TestFlexDefaultColumn' . ) ; then WEB_RC=0; fi
fi

# 2) Rust：GRX 同源消费 → Taffy 布局 + 绘制指令 + 命中框 观测面
RUSTCargo="$(ls -d "$HOME"/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin 2>/dev/null || true)"
if [ -n "$RUSTCargo" ]; then export PATH="$RUSTCargo:$PATH"; fi
if GX_THREEWAY_OUT="$OUT_DIR/out-rust.json" \
   cargo test --manifest-path "$ROOT/rust/rust/Cargo.toml" threeway_matrix ; then RUST_RC=0; fi

# 3) 汇总矩阵报告
python3 - "$OUT_DIR" "$QUIET" <<'PYEOF'
import json, os, sys

out_dir, quiet = sys.argv[1], sys.argv[2] == "1"

# Rust 端失败时 cargo 不一定写出 JSON；缺文件则按整体 RC 标注。
files = {
    "web":  os.path.join(out_dir, "out-web.json"),
    "rust": os.path.join(out_dir, "out-rust.json"),
}
results = {}   # backend -> {case: (pass, fails)}
for be, path in files.items():
    m = {}
    if os.path.exists(path):
        try:
            d = json.load(open(path))
            for c in d.get("cases", []):
                m[c["name"]] = (bool(c.get("pass")), c.get("fails", []))
        except Exception as e:
            print(f"[warn] 解析 {path}: {e}")
    results[be] = m

# 用例名直接从两份报告并集推导，保持与用例文件解耦。
names = []
for be in ("web", "rust"):
    for n in results[be]:
        if n not in names:
            names.append(n)

fails_total = 0
lines = []
for n in names:
    cells = []
    for be in ("web", "rust"):
        if n in results[be]:
            ok, fails = results[be][n]
            if ok:
                cells.append("✅")
            else:
                fails_total += len(fails)
                cells.append("❌ " + "; ".join(fails[:2]))
        else:
            cells.append("➖")
    lines.append(f"  {n:<26} {cells[0]:<4} {cells[1]}")

print()
print("=== 双端一致性矩阵（testdata/threeway/cases.json）===")
print(f"  {'用例':<26} Web   Rust")
for l in lines:
    print(l)
print()
if fails_total:
    print(f"❌ 共 {fails_total} 项断言失败")
    sys.exit(1)
print("✅ Web/Rust 双端全部一致")
PYEOF

# Rust 失败时可能无 out-rust.json；用 RC 兜底判定。
if [ "$WEB_RC" -ne 0 ] || [ "$RUST_RC" -ne 0 ]; then
  echo "❌ 测试进程退出码：web=$WEB_RC rust=$RUST_RC"
  exit 1
fi
