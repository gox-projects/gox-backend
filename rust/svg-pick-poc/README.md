# resvg + ID 颜色缓冲：像素级点击最小验证（POC）

> 对应调研报告《resvg颜色拾取方案.md》第七节的 **2–3 人日最小验证**。
> 结论：**整条链路已跑通并通过真机验证** —— resvg 管绘制质量，ID 颜色缓冲管精确点击，两者坐标一致、抗锯齿/透明度/重叠/stroke-only 全部命中正确。

## 一、验证目标与结果

| 验证项 | 结果 |
|---|---|
| resvg 渲染视觉图（渐变/透明度/描边全保留） | ✅ 通过 |
| usvg 解析 + 遍历不规则图元几何（曲线/交叉/stroke-only） | ✅ 通过 |
| ID 图生成：唯一色编码、关抗锯齿、去透明度、alpha=255 | ✅ 通过 |
| 离屏读像素 → 颜色反查 id | ✅ 通过 |
| 重叠区命中 z 序最上层 | ✅ 通过 |
| stroke-only 环线命中、环心空洞穿透 | ✅ 通过 |
| DPR 坐标换算一致性（1x/2x 命中同一逻辑点） | ✅ 通过 |
| 真机窗口点击（Xvfb + xdotool）端到端反查 | ✅ 通过 |

单元测试：**8/8 全绿**（`cargo test`）。

## 二、目录结构

```
svg-pick-poc/
├── Cargo.toml              # 依赖 resvg/usvg 0.45.1 + tiny-skia 0.11（与主库对齐）
├── src/
│   ├── lib.rs              # 核心：PickMap（ID 图生成 + 像素反查 + 邻域兜底）
│   ├── main.rs             # 运行器：生成视觉图/ID 图 + 打印探针结果
│   └── bin/click_probe.rs  # 真机点击探针（stdin 坐标 -> JSON 反查结果）
├── svg/shapes.svg          # 测试图：曲线块 a + 重叠块 b + stroke-only 环 c
├── tests/pick_tests.rs     # 8 个锁定测试（覆盖调研报告第四节各坑）
├── tools/click_gui.py      # tkinter 真机点击窗口（标注命中结果）
└── out/                    # 可复现产物：visual.png / id-buffer.png / hitmap.png
```

## 三、核心设计（对应调研报告「必须避开的坑」）

1. **抗锯齿**：ID 图用 `Paint{anti_alias:false}`。实测形状内部读到的色 100% 命中色表，无插值色；`hitmap.png` 边缘干净。
2. **预乘 alpha**：ID 图全程 `alpha=255`，读回的预乘值即原色，无污染。
3. **渐变/滤镜/透明度**：ID 图只取图元几何 + 唯一纯色，天然不受视觉层 paint 影响（视觉图仍用 resvg 完整渲染）。
4. **stroke-only**：`fill` 缺失但有 `stroke` 时，用 `Stroke::to_tiny_skia()` 生成描边几何，宽度按 DPR 同步放大。实测环线可命中、环心穿透。
5. **坐标一致性**：usvg `abs_transform()` 已含祖先链，只左乘一次 DPR 缩放；视觉图 resvg 渲染与 ID 图共用同一变换 + 同一尺寸计算。测试锁定 1x/2x 一致。
6. **颜色容量**：顺序索引编码（id 1→`#010000`，2→`#020000`…），背景保留纯黑 id=0；24 位容量 1600 万，避开冲突。
7. **重叠 z 序**：按 SVG 绘制顺序依次写 ID 图，后绘制者覆盖前者，天然与视觉 z 序一致。

## 四、真机验证证据

在 Xvfb `:99` 上以 960×640（dpr=2）显示视觉图，`xdotool` 点击 7 个坐标，端到端结果：

```
click ( 160, 240) rgba=[1,0,0,255] -> id=1 label=blob-a        # 曲线块内部
click ( 520, 340) rgba=[2,0,0,255] -> id=2 label=blob-b        # 蓝色块内部
click ( 344, 300) rgba=[2,0,0,255] -> id=2 label=blob-b        # a/b 重叠区 -> z 序上层
click ( 800, 230) rgba=[3,0,0,255] -> id=3 label=ring-c        # 环线顶部
click ( 710, 320) rgba=[3,0,0,255] -> id=3 label=ring-c        # 环线左侧
click ( 800, 320) rgba=[0,0,0,255] -> id=None label=None       # 环心空洞 -> 穿透
click ( 920,  60) rgba=[0,0,0,255] -> id=None label=None       # 背景 -> 未命中
```

可视化证据（标注了十字准星与命中标签的真机截图）：`/workspace/gx-svg-pick-realclick.png`。

## 五、复现命令

```bash
cd rust/svg-pick-poc
cargo test                                    # 8 个正确性测试
cargo run --release                           # 生成 out/visual.png、id-buffer.png、hitmap.png 并打印探针
cargo build --release --bin click_probe       # 编译真机点击探针
# 真机点击（需 X 显示）：
DISPLAY=:99 python3 tools/click_gui.py out/visual.png target/release/click_probe svg/shapes.svg 2.0 /tmp/click.log
# 另一个终端用 xdotool 点击窗口内坐标
```

## 六、下一步（验证通过后）

本 POC 证明链路可行。并入主渲染库 `gxbackend_rust` 的增量工作（详见调研报告）：

1. 把 `resvg/usvg` 加进主库依赖，评估静态库体积/构建时间影响。
2. SVG 节点扩展：视觉位图节点（resvg 栅格化 + DPR 缓存）+ 关联 ID 图。
3. 命中接线（零协议改动方案）：给 SVG 节点挂透明命中盒，`hit()` 粗筛后读 ID 图像素确认，再用 `node_id` 回查 `data-path-id` 走现有事件链派发。
4. 窗口缩放时 ID 图按新 DPR 重渲染的缓存失效策略。
5. Web 端不需要本方案：浏览器原生 `<svg>` 自带 DOM 事件，零成本且天然精确。

> 最小验证已排除最大风险（抗锯齿失真、坐标错位），剩余为工程接线，可按 1–1.5 人月整体估算推进。
