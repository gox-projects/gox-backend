// genicon：用**真实的** gox-core/runtime/icon 解析链路产出浏览器标杆用例。
//
// 为什么需要它：SVG 标杆测的是 resvg 直接吃 SVG，Canvas 标杆测的是手写
// canvas-ops；而 Icon 组件的真实链路是「内置 SVG → icon.IconOps 解析成
// canvas.Op → 两后端 canvas 绘制」。这条链路从未纳入浏览器标杆。
//
// 本生成器调用 icon.IconOps（与 widgets.Icon 完全同一入口），把产出的 ops
// 用 canvas.Encode 编码进 kind="canvas" 节点的 canvas-ops prop，组装成
// golden-vectors 格式的 icon-cases.json。随后 render.mjs 抓真实 Chromium
// canvas 2D 像素作 golden，golden_verify_test.go 用 Rust tiny-skia 渲染对比。
//
// 用法（rust/go 目录）：go run ./tools/genicon
//   -out 输出路径（默认 ../../testdata/golden-vectors/icon-cases.json）
package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"

	"github.com/robertpanvip/gox-core/runtime/canvas"
	gxicon "github.com/robertpanvip/gox-core/runtime/icon"
)

type gnode struct {
	Kind     string            `json:"kind"`
	Props    map[string]string `json:"props"`
	Children []gnode           `json:"children"`
}

type gcase struct {
	Name string `json:"name"`
	Note string `json:"_note"`
	Scene gnode `json:"scene"`
}

type suite struct {
	Viewport []int   `json:"viewport"`
	Comment  string  `json:"_comment"`
	Cases    []gcase `json:"cases"`
}

// 选覆盖各解析路径的内置图标：
//   - 纯 path 直线：house, chevron-down, check, plus, close, edit
//   - A 弧转贝塞尔：link, bell, lock（历史 bug 高发：latex 弧选错侧画成乱圈）
//   - circle 图元：search, locate, gear, camera, person
//   - rect 图元 + rx：photo, mail
//   - fill 实心：play, heart, star（含 C 曲线）
//   - line 图元：locate, minus
//   - 多子路径 M 重复：trash, house
//   - ellipse/polygon（外部 SVG）：单独一个 src 场景
var builtinCases = []struct {
	name string
	note string
}{
	{"house", "多子路径 path + L 直线"},
	{"chevron-down", "基础折线 path"},
	{"check", "两线段勾"},
	{"plus", "十字双线"},
	{"close", "交叉双线"},
	{"edit", "Z 闭合 + 多子路径"},
	{"link", "A 弧转贝塞尔（laf/sf 组合）"},
	{"bell", "A 弧 + C 曲线复合"},
	{"lock", "rect + rx + A 弧"},
	{"search", "circle + path 描边"},
	{"locate", "多 line + 双 circle"},
	{"gear", "circle + 辐射线"},
	{"camera", "path + circle"},
	{"person", "circle + C 曲线"},
	{"photo", "rect rx + circle + path"},
	{"mail", "rect rx + path"},
	{"play", "fill 实心三角"},
	{"heart", "fill + 多段 C 曲线"},
	{"star", "fill 实心多边形 path"},
	{"trash", "多子路径 + L"},
	{"minus", "单 line"},
	{"folder", "path 折线填充 none"},
}

const (
	size  = 96 // 图标目标尺寸 px（放大便于观察弧线/圆角细节）
	color = "#1e88e5"
	sw    = 1.8 // 与 Icon 组件默认 stroke-width 一致
)

func canvasNode(name string, ops []canvas.Op) gnode {
	return gnode{
		Kind: "canvas",
		Props: map[string]string{
			"width":      fmt.Sprintf("%d", size),
			"height":     fmt.Sprintf("%d", size),
			canvas.PropKey: canvas.Encode(ops),
		},
		Children: []gnode{},
	}
}

func sceneWith(child gnode) gnode {
	return gnode{
		Kind: "div",
		Props: map[string]string{
			"width":  "160",
			"height": "140",
			"bg":     "#ffffff",
		},
		Children: []gnode{child},
	}
}

func main() {
	out := flag.String("out", "../../testdata/golden-vectors/icon-cases.json", "输出 cases.json 路径")
	flag.Parse()

	cases := make([]gcase, 0, len(builtinCases)+3)
	for _, bc := range builtinCases {
		ops, err := gxicon.IconOps(bc.name, "", gxicon.ParseOptions{
			Size: size, Color: color, StrokeWidth: sw,
		})
		if err != nil {
			fmt.Fprintf(os.Stderr, "跳过 %s: %v\n", bc.name, err)
			continue
		}
		if len(ops) == 0 {
			fmt.Fprintf(os.Stderr, "跳过 %s: 无 ops\n", bc.name)
			continue
		}
		cases = append(cases, gcase{
			Name:  "icon-" + bc.name,
			Note:  bc.note + "（name=" + bc.name + "）",
			Scene: sceneWith(canvasNode(bc.name, ops)),
		})
	}

	// 外部 SVG src 场景：ellipse / polygon / g 变换，验证 icon.Parse 的
	// 非 path 图元 + 样式继承路径（内置图标几乎不含这些）。
	external := []struct {
		name, note, svg string
	}{
		{"icon-src-ellipse-polygon", "外部 SVG: ellipse + polygon + g 继承",
			`<svg viewBox="0 0 24 24"><g fill="none" stroke="` + color + `" stroke-width="2"><ellipse cx="8" cy="8" rx="6" ry="4"/><polygon points="12,14 20,14 16,22"/></g></svg>`},
		{"icon-src-nonuniform-viewbox", "外部 SVG: 非等比 viewBox 缩放居中",
			`<svg viewBox="0 0 48 24"><rect x="4" y="4" width="16" height="16" fill="` + color + `"/><circle cx="36" cy="12" r="8" fill="` + color + `"/></svg>`},
		{"icon-src-multi-fill", "外部 SVG: 多元素独立 fill/stroke",
			`<svg viewBox="0 0 24 24"><rect x="2" y="2" width="9" height="9" fill="#e53935"/><circle cx="17" cy="6" r="4.5" fill="#43a047"/><path d="M4 14 L20 14 L12 22 Z" fill="#1e88e5"/></svg>`},
	}
	for _, e := range external {
		ops, err := gxicon.IconOps("", e.svg, gxicon.ParseOptions{
			Size: size, Color: color, StrokeWidth: sw,
		})
		if err != nil {
			fmt.Fprintf(os.Stderr, "跳过 %s: %v\n", e.name, err)
			continue
		}
		cases = append(cases, gcase{
			Name: e.name, Note: e.note, Scene: sceneWith(canvasNode(e.name, ops)),
		})
	}

	s := suite{
		Viewport: []int{160, 140},
		Comment:  "Icon 实现浏览器标杆：真实 icon.IconOps 解析产物（内置图标 + 外部 SVG），验证 Web canvas 2D vs Rust tiny-skia 绘制一致性。",
		Cases:    cases,
	}
	data, err := json.MarshalIndent(s, "", "  ")
	if err != nil {
		panic(err)
	}
	if err := os.WriteFile(*out, data, 0o644); err != nil {
		panic(err)
	}
	fmt.Printf("已生成 %d 个 Icon 标杆场景 → %s\n", len(cases), *out)
}
