#!/usr/bin/env python3
"""桌面 Skia 转场帧 → 序列对比图 + GIF。"""
from PIL import Image, ImageDraw, ImageFont
import os

D = "/workspace/desktop-transition-frames"

# 起点首页 + 13 帧淡入
files = ["00-home.png"] + [f"{i:02d}-fade.png" for i in range(1, 14)]
opacities = ["起点：首页"] + ["0.00", "0.16", "0.31", "0.44", "0.56", "0.66",
                            "0.75", "0.83", "0.89", "0.94", "0.97", "0.99", "1.00"]
labels = [f"opacity={o}" if i else o for i, o in enumerate(opacities)]

# 序列图
TW, TH, PAD, LH, COLS = 320, 196, 12, 30, 4
ROWS = (len(files) + COLS - 1) // COLS
W = COLS * (TW + PAD) + PAD
H = ROWS * (TH + LH + PAD) + PAD + 48
canvas = Image.new("RGB", (W, H), (14, 18, 26))
draw = ImageDraw.Draw(canvas)
try:
    fnt = ImageFont.truetype("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 15)
    ttl = ImageFont.truetype("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 19)
except Exception:
    fnt = ImageFont.load_default(); ttl = fnt
draw.text((PAD, 11), "GoX 桌面端（Skia 离屏渲染栈）· 路由淡入转场逐帧", fill=(235, 240, 250), font=ttl)
for i, (f, lab) in enumerate(zip(files, labels)):
    r, c = divmod(i, COLS)
    x = PAD + c * (TW + PAD); y = 44 + PAD + r * (TH + LH + PAD)
    im = Image.open(os.path.join(D, f)).convert("RGB").resize((TW, TH))
    canvas.paste(im, (x, y))
    draw.text((x, y + TH + 4), lab, fill=(170, 190, 220), font=fnt)
canvas.save("/workspace/desktop-transition-sequence.png")
print("saved /workspace/desktop-transition-sequence.png", canvas.size)

# GIF：首页停留 + 13 帧淡入
frames = [Image.open(os.path.join(D, f)).convert("RGB") for f in files]
durs = [600] + [110] * (len(frames) - 1)
frames[0].save("/workspace/desktop-transition.gif", save_all=True,
               append_images=frames[1:], duration=durs, loop=0, optimize=True)
print("saved /workspace/desktop-transition.gif", frames[0].size, "frames", len(frames))
