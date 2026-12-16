import json
import os

# Apple HIG 2025+ token 值，取自 gox-core/widgets/apple_theme.go（2025-11-19 HIG 快照）
LIGHT = {
    "blue": "#0088FF", "green": "#34C759", "red": "#FF383C", "orange": "#FF8D28",
    "yellow": "#FFCC00", "purple": "#CB30E0", "pink": "#FF2D55", "teal": "#00C3D0",
    "cyan": "#00C0E8", "indigo": "#6155F5", "mint": "#00C8B3", "gray": "#8E8E93",
}
DARK = {
    "blue": "#0091FF", "green": "#30D158", "red": "#FF4245", "orange": "#FF9230",
    "purple": "#DB34F2", "pink": "#FF375F", "teal": "#00D2E0", "cyan": "#3CD3FE",
    "indigo": "#6D7CFF", "mint": "#00DAC3",
}
WINDOW_BG = "#f2f2f7"     # 浅色分组底 systemGroupedBackground
ELEVATED = "#ffffff"      # 浅色卡片 elevated（白）
FILL = "#e5e5ea"          # 浅色控件填充 systemGray5
SEPARATOR = "#d1d1d6"     # 浅色描边 separator
LABEL = "#000000"         # 浅色主文字 label
LABEL2 = "#6e6e73"        # 浅色次文字 secondaryLabel
INPUT_BG = "#ffffff"      # 浅色输入框底
HAIRLINE = "#ffffff14"    # AppleHairline（8% 白高光描边）
SHADOW_CARD = "0 2px 8px 0 #00000033"  # ShadowCard
R_SMALL = "6"             # RadiusSmall（控件）
R_CARD = "12"             # RadiusCard
R_PANEL = "14"            # RadiusPanel
R_PILL = "999"            # RadiusPill
CONTINUOUS = "continuous" # CornerStyleContinuous（squircle）
H28 = "28"                # ControlHeight

def div(props=None, children=None, name=None):
    n = {"kind": "div"}
    if name:
        n["name"] = name
    if props:
        n["props"] = props
    if children:
        n["children"] = children
    return n

def text(t, props=None):
    n = {"kind": "text", "text": t}
    if props:
        n["props"] = props
    return n

def centered_box(w, h, props, label=None, label_props=None):
    """一个可放文字的居中盒子（flex row + 双向居中）。"""
    p = dict(props)
    p.update({"width": w, "height": h, "flex-direction": "row",
              "align-items": "center", "justify-content": "center"})
    kids = [text(label, label_props)] if label else None
    return div(p, kids)

cases = []

# 1) 系统色板：12 色（亮色 token），白底，4×3 网格
swatches = [div({"width": "60", "height": "40", "bg": c, "border-radius": "4"},
                name="swatch-" + k) for k, c in LIGHT.items()]
cases.append({
    "name": "apple-color-system",
    "scene": div({"width": "300", "height": "200", "bg": "#ffffff", "padding": "12",
                  "flex-direction": "row", "flex-wrap": "wrap",
                  "align-content": "flex-start", "gap": "4"}, swatches),
    "expect": [{"kind": "rect", "bg": LIGHT["blue"], "w": 60, "h": 40, "tol": 1}],
})

# 2) 苹果卡片：elevated 底 + radius12 + continuous squircle + hairline 描边 + shadow-card
cases.append({
    "name": "apple-card",
    "scene": div({"width": "300", "height": "200", "bg": WINDOW_BG, "padding": "24"}, [
        div({"width": "220", "height": "100", "bg": ELEVATED,
             "border-radius": R_CARD,
             "border": HAIRLINE, "border-width": "0.5",
             "shadow-color": "#000000", "shadow-offset-x": "0", "shadow-offset-y": "2",
             "shadow-opacity": "0.2", "shadow-radius": "8"}, name="card"),
    ]),
    "expect": [{"kind": "rect", "bg": ELEVATED, "x": 24, "y": 24, "w": 220, "h": 100, "tol": 2}],
})

# 3) 头像：三个 tone 色圆形（radius 50%）+ 首字母
avs = []
for letter, color, nm in [("A", LIGHT["purple"], "av-purple"),
                          ("B", LIGHT["blue"], "av-blue"),
                          ("C", LIGHT["green"], "av-green")]:
    box = centered_box("36", "36", {"bg": color, "border-radius": "50%", "name": nm},
                       letter, {"font-size": "15", "color": "#ffffff", "font-weight": "bold"})
    avs.append(box)
cases.append({
    "name": "apple-avatar",
    "scene": div({"width": "300", "height": "200", "bg": WINDOW_BG, "padding": "20",
                  "flex-direction": "row", "align-items": "flex-start", "gap": "8"}, avs),
    "expect": [{"kind": "order", "bgs": [LIGHT["purple"], LIGHT["blue"], LIGHT["green"]]}],
})

# 4) 徽章/标签：圆角 + tone 色填充 + 白字
def pill(label, bg, fg, name):
    return centered_box("90", "24", {"bg": bg, "border-radius": R_SMALL, "name": name},
                        label, {"font-size": "12", "color": fg})
cases.append({
    "name": "apple-badge",
    "scene": div({"width": "300", "height": "200", "bg": "#ffffff", "padding": "20",
                  "flex-direction": "column", "gap": "10"}, [
        pill("已发布", LIGHT["green"], "#ffffff", "badge-green"),
        pill("草稿", LIGHT["orange"], "#ffffff", "badge-orange"),
        pill("计数", LIGHT["purple"], "#ffffff", "badge-purple"),
    ]),
    "expect": [{"kind": "rect", "bg": LIGHT["green"], "w": 90, "h": 24, "tol": 1}],
})

# 5) 按钮：primary 蓝 / danger 红 / secondary 填充，radius6，高28，白字居中
def button(label, bg, name):
    return centered_box("200", "40", {"bg": bg, "border-radius": R_SMALL, "name": name},
                        label, {"font-size": "13", "color": "#ffffff", "font-weight": "bold"})
cases.append({
    "name": "apple-buttons",
    "scene": div({"width": "300", "height": "200", "bg": WINDOW_BG, "padding": "24",
                  "flex-direction": "column", "gap": "12"}, [
        button("Primary", LIGHT["blue"], "btn-primary"),
        button("Delete", LIGHT["red"], "btn-danger"),
        button("Secondary", FILL, "btn-secondary"),
    ]),
    "expect": [{"kind": "rect", "bg": LIGHT["blue"], "w": 200, "h": 40, "tol": 1}],
})

# 6) 文字层级：headline bold 13 / body 13 / callout 12 / title2 17 / largeTitle 26
cases.append({
    "name": "apple-typography",
    "scene": div({"width": "300", "height": "200", "bg": WINDOW_BG, "padding": "16",
                  "flex-direction": "column", "gap": "4"}, [
        div({"line-height": "1.2"}, [text("Large Title", {"font-size": "26", "color": LABEL, "font-weight": "bold"})]),
        div({"line-height": "1.2"}, [text("Title 2", {"font-size": "17", "color": LABEL})]),
        div({"line-height": "1.2"}, [text("Body 13pt", {"font-size": "13", "color": LABEL})]),
        div({"line-height": "1.2"}, [text("Callout 12pt", {"font-size": "12", "color": LABEL2})]),
    ]),
    "expect": [],
})

# 7) 输入框：input bg + separator 描边 + radius6 + 占位文字
cases.append({
    "name": "apple-textfield",
    "scene": div({"width": "300", "height": "200", "bg": WINDOW_BG, "padding": "24"}, [
        centered_box("240", H28,
            {"bg": INPUT_BG, "border-radius": R_SMALL, "border": SEPARATOR,
             "border-width": "0.5", "name": "textfield"},
            "项目名称", {"font-size": "13", "color": LABEL2}),
    ]),
    "expect": [{"kind": "rect", "bg": INPUT_BG, "x": 24, "y": 24, "w": 240, "h": 28, "tol": 1}],
})

# 8) 嵌套分组：panel(r14) 内嵌 card(r10，concentric inset4)，验证同心圆角
cases.append({
    "name": "apple-panel-nested",
    "scene": div({"width": "300", "height": "200", "bg": WINDOW_BG, "padding": "20"}, [
        div({"width": "260", "height": "140", "bg": ELEVATED, "border-radius": R_PANEL,
             "name": "panel"}, [
            div({"width": "220", "height": "90", "bg": FILL, "border-radius": "10",
                 "name": "nested-card"}),
        ]),
    ]),
    "expect": [{"kind": "rect", "bg": ELEVATED, "x": 20, "y": 20, "w": 260, "h": 140, "tol": 2}],
})

suite = {
    "viewport": [300, 200],
    "_comment": "Apple HIG 2025+ 组件视觉对齐场景：token 值取自 gox-core/widgets/apple_theme.go，Web(真实 Web 后端 wasm) vs Rust GPU 像素对比。",
    "cases": cases,
}

# 相对脚本位置解析（scripts/ 的上一级是仓库根），避免写死绝对路径。
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
out = os.path.join(ROOT, "testdata", "threeway", "apple-components.json")
with open(out, "w", encoding="utf-8") as f:
    json.dump(suite, f, ensure_ascii=False, indent=1)
print("wrote", out, len(cases), "cases")
for c in cases:
    print(" -", c["name"])
