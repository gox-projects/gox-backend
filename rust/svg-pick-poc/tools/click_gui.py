#!/usr/bin/env python3
"""真机点击验证 GUI：显示 resvg 视觉图，鼠标点击时调用 Rust click_probe
读取 ID 图像素并反查元素 id，在点击点标注结果。全程跑在真实 X 显示上。

用法：
  DISPLAY=:99 python3 click_gui.py <visual.png> <click_probe_bin> <svg> <dpr> <log_file>
"""

import json
import subprocess
import sys
import tkinter as tk
from PIL import Image, ImageDraw, ImageTk

visual_png, probe_bin, svg_path, dpr, log_file = sys.argv[1:6]
dpr = float(dpr)

img = Image.open(visual_png).convert("RGBA")
W, H = img.size  # 设备像素尺寸（visual.png 已按 dpr 渲染）

# 启动 Rust 探针子进程，常驻 stdin/stdout
probe = subprocess.Popen(
    [probe_bin, svg_path, str(dpr)],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1,
)

log = open(log_file, "a", encoding="utf-8")
log.write(f"# 真机点击验证 dpr={dpr} 窗口={W}x{H}\n")
log.flush()

root = tk.Tk()
root.title("resvg 颜色拾取 - 真机点击验证（点击任意位置）")
canvas = tk.Canvas(root, width=W, height=H, cursor="crosshair")
canvas.pack()
tk_img = ImageTk.PhotoImage(img)
canvas.create_image(0, 0, anchor="nw", image=tk_img)

# 标注层：记录每次点击
marks = []


def on_click(event):
    x, y = event.x, event.y
    probe.stdin.write(f"{x} {y}\n")
    probe.stdin.flush()
    resp = json.loads(probe.stdout.readline())
    rgba = resp["rgba"]
    cid = resp["id"]
    label = resp["label"]

    color = "#ff2d2d" if cid is not None else "#7a7a7a"
    label_txt = f"{label} (id={cid})" if cid is not None else "背景/未命中"
    # 十字准星 + 文本标注
    canvas.create_line(x - 8, y, x + 8, y, fill=color, width=2)
    canvas.create_line(x, y - 8, x, y + 8, fill=color, width=2)
    canvas.create_text(x + 12, y - 12, text=label_txt, fill=color,
                       anchor="nw", font=("Helvetica", 11, "bold"))
    marks.append((x, y))

    line = f"click ({x:>4},{y:>4}) rgba={rgba} -> id={cid} label={label}"
    print(line)
    log.write(line + "\n")
    log.flush()


canvas.bind("<Button-1>", on_click)
root.update_idletasks()
root.after(200, lambda: log.write("# GUI ready\n") or log.flush())

# 自动退出钩子（供脚本定时关闭）
def auto_quit():
    root.destroy()

import os
_timeout_ms = int(os.environ.get("CLICK_GUI_TIMEOUT_MS", "120000"))
root.after(_timeout_ms, auto_quit)  # 默认 120 秒后自动关闭，便于无人值守脚本
root.mainloop()

log.close()
probe.stdin.close()
probe.terminate()
