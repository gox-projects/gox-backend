#!/usr/bin/env python3
"""把 transition-frames 里的逐帧截图拼成序列对比图 + GIF。"""
from PIL import Image, ImageDraw, ImageFont
import json, os

D = "/workspace/transition-frames"
SAMPLES = os.path.join(os.path.dirname(__file__), "samples.json")

samples = json.load(open(SAMPLES))
files = ["00-home.png"] + [r["file"] for r in samples]
labels = ["起点：首页 (opacity=1)"] + [
    f't={r["t"]}ms  alpha={r["opacity"]:.2f}' for r in samples
]

# ---- 序列对比图 ----
TW, TH, PAD, LABEL_H, COLS = 360, 220, 12, 34, 3
ROWS = (len(files) + COLS - 1) // COLS
W = COLS * (TW + PAD) + PAD
H = ROWS * (TH + LABEL_H + PAD) + PAD + 50
canvas = Image.new("RGB", (W, H), (16, 20, 28))
draw = ImageDraw.Draw(canvas)
try:
    font = ImageFont.truetype("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 16)
    titlefont = ImageFont.truetype("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 20)
except Exception:
    font = ImageFont.load_default()
    titlefont = font
draw.text((PAD, 12), "GoX Router 淡入转场 · 真实 Chromium 逐帧截图", fill=(230, 235, 245), font=titlefont)
for i, (f, lab) in enumerate(zip(files, labels)):
    r, c = divmod(i, COLS)
    x = PAD + c * (TW + PAD)
    y = 50 + PAD + r * (TH + LABEL_H + PAD)
    img = Image.open(os.path.join(D, f)).convert("RGB").resize((TW, TH))
    canvas.paste(img, (x, y))
    draw.text((x, y + TH + 6), lab, fill=(180, 195, 220), font=font)
canvas.save("/workspace/transition-sequence.png")
print("saved /workspace/transition-sequence.png", canvas.size)

# ---- GIF ----
frames = [Image.open(os.path.join(D, f)).convert("RGB") for f in files]
durations = [700] + [130] * (len(frames) - 1)
frames[0].save(
    "/workspace/transition-fade.gif", save_all=True,
    append_images=frames[1:], duration=durations, loop=0, optimize=True,
)
print("saved /workspace/transition-fade.gif", frames[0].size, "frames", len(frames))
