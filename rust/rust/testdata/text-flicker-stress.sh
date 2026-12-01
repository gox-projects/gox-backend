#!/usr/bin/env bash
# 文本「时有时无/取决于时序」回归压力脚本。
#
# 背景（P4.7 文本随帧走修复前）：glyphon prepare 在 pump 线程、render 在
# present 线程共享同一顶点缓冲，通道积压 ≥2 帧时后帧 prepare 覆盖前帧顶点，
# 且 pump 端 atlas.trim() 会驱逐在途帧引用的字形 → 文本错帧/整段消失。
#
# 本脚本验证的 invariant（自动化、无头可跑）：
#   1. FrameText 载荷随帧自洽（不同帧不共享 shaped Buffer）
#   2. prepare → 离屏渲染走配对管线后文字真实画上且逐帧不同（文字丢失=FAIL）
# 真实窗口路径（present_loop）与离屏路径共用 render_frame_text 同一实现，
# 离屏像素断言即锁死该实现；soak 循环捕捉状态残留/时序相关 flake。
#
# 用法：./testdata/text-flicker-stress.sh [soak迭代数，默认 30]
set -u
cd "$(dirname "$0")/.." || exit 1
ITERS="${1:-30}"
FAIL=0

echo "== [1/2] frame_text invariant soak x${ITERS} =="
for i in $(seq 1 "$ITERS"); do
  if ! cargo test --lib frame_text -- --test-threads=1 >/tmp/gx_flicker_$i.log 2>&1; then
    echo "FAIL: iteration $i（详见 /tmp/gx_flicker_$i.log）"
    tail -30 /tmp/gx_flicker_$i.log
    FAIL=1
    break
  fi
  printf '.'
done
echo ""

echo "== [2/2] 全量单测 =="
if ! cargo test --lib >/tmp/gx_flicker_full.log 2>&1; then
  echo "FAIL: 全量单测（详见 /tmp/gx_flicker_full.log）"
  tail -30 /tmp/gx_flicker_full.log
  FAIL=1
else
  grep "test result" /tmp/gx_flicker_full.log | tail -1
fi

if [ "$FAIL" -eq 0 ]; then
  echo "PASS: 文本时序回归全部通过"
else
  echo "FAIL: 存在失败项"
fi
exit "$FAIL"
