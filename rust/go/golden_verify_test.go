package rustbackend

// golden_verify_test.go：用**浏览器 golden 截图作为视觉标杆**验证 Rust GPU 后端。
//
// 设计（用户拍板：浏览器截图 = CSS 视觉效果权威基准）：
//   - golden 由 web/golden/ 用真实 Web 后端 wasm + Chromium 渲染 threeway 共享场景产生；
//   - 本测试用 Rust GPU 后端渲染同一场景，与 golden 做像素对比；
//   - 两端统一用"视口尺寸 + 白底 wrapper"包住原场景，消除画布背景语义差异
//     （Rust 默认深底 #0b1020，浏览器 body 白底）带来的假差异。
//
// 判定策略（诚实，非逐像素精确相等）：
//   - 单通道容差 tol=12 吸收跨渲染技术的抗锯齿/亚像素差异；
//   - 容差外像素比例 > 5% 判 FAIL（真实渲染语义差异，如布局错位/颜色错误）；
//   - 溢出守卫：浏览器纯白底区出现 Rust 成片内容（多绘制）比例 > 2% 判 FAIL。
//     总比例会把"背景图溢出元素"这类 bug 稀释到 5% 以下假 PASS，必须单列；
//   - 其余判 PASS，报告记录精确一致率/溢出率/最大通道差供人工复核。
//
// 这不是"逐像素必须相等"——CPU 光栅 vs GPU wgpu 的字体/边缘本就不同。
// 它验证的是"Rust 渲染的几何与颜色语义是否与浏览器权威一致"。
//
// 运行（需先生成 golden）：
//   bash web/golden/run.sh
//   GOX_REQUIRE_GPU_OFFSCREEN=1 go test -run TestGoldenVerify ./rust/go
//
// 环境变量：
//   GOLDEN_DIR      浏览器 golden PNG 目录（默认 ../../testdata/golden）
//   GOLDEN_CASES    threeway cases.json（默认 ../../testdata/threeway/cases.json）
//   GOLDEN_OUT      Rust 实拍 PNG 输出目录（可选，便于人工对照）
//   GOLDEN_ONLY     只跑单个场景
//   GOLDEN_REPORT   结构化报告 JSON 输出路径（可选）

import (
	"encoding/json"
	"fmt"
	"image/png"
	"os"
	"path/filepath"
	"sort"
	"testing"

	"github.com/robertpanvip/gox-core/runtime/probe"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

const (
	goldenTol      = 12.0 // 单通道容差：吸收抗锯齿/亚像素
	goldenBigLimit = 0.05 // 容差外像素比例上限：超过即真实差异
	// 溢出守卫：单看总容差外比例会放过一类真 bug——Rust 在浏览器纯白底区域
	// 画出成片内容（背景图平铺溢出元素边界，修复前 2200px / 4.93% 卡在 5% 下
	// 假 PASS）。这类"多绘制"必须单列守卫；阈值 2% 远高于实测抗锯齿上限
	// （文字/近色边界 ≤0.4%），又远低于溢出量（3.7%），不会误伤语义分歧场景
	// （如 absolute 相对包含块差异是对称位移，多/少绘制各 1.5%，不算溢出）。
	goldenOverflowLimit = 0.02
)

// gn 与 web/golden/main.go 的 goldenNode 同构（threeway scene 协议）。
type gn struct {
	Kind     string            `json:"kind"`
	Text     string            `json:"text"`
	Props    map[string]string `json:"props"`
	Name     string            `json:"name"`
	Children []gn              `json:"children"`
}

func gnOps(n gn, ops *[]scene.Op) {
	if n.Kind == "text" {
		*ops = append(*ops, scene.Op{Code: scene.OpChildText, Arg: n.Text})
		return
	}
	kind := n.Kind
	if kind == "" || kind == "div" {
		kind = "div"
	}
	*ops = append(*ops, scene.Op{Code: scene.OpElem, Arg: kind})
	keys := make([]string, 0, len(n.Props))
	for k := range n.Props {
		keys = append(keys, k)
	}
	sort.Strings(keys) // Template 缓存 key 依赖稳定顺序
	for _, k := range keys {
		*ops = append(*ops, scene.Op{Code: scene.OpAttr, Key: k, Arg: n.Props[k]})
	}
	if n.Name != "" {
		*ops = append(*ops, scene.Op{Code: scene.OpAttr, Key: "gx-name", Arg: n.Name})
	}
	for _, c := range n.Children {
		gnOps(c, ops)
	}
	*ops = append(*ops, scene.Op{Code: scene.OpClose})
}

type goldenCaseReport struct {
	Name        string  `json:"name"`
	BigPct      float64 `json:"big_pct"`
	OverflowPct float64 `json:"overflow_pct"`
	MaxDelta    float64 `json:"max_delta"`
	Mismatch    int     `json:"mismatch"`
	Total       int     `json:"total"`
	Pass        bool    `json:"pass"`
	Reason      string  `json:"reason,omitempty"`
}

// overflowRatio 统计"基线近白、实拍明显非白"的像素比例——即 Rust 多绘制溢出。
// 背景图平铺溢出元素边界时，浏览器 golden 是纯白底、Rust 在元素外画出图块，
// 该比例显著升高；而抗锯齿/语义分歧（对称位移）不会单向拉高它。
func overflowRatio(wantPath, gotPath string) (float64, int, error) {
	wf, err := os.Open(wantPath)
	if err != nil {
		return 0, 0, err
	}
	wi, err := png.Decode(wf)
	wf.Close()
	if err != nil {
		return 0, 0, err
	}
	gf, err := os.Open(gotPath)
	if err != nil {
		return 0, 0, err
	}
	gi, err := png.Decode(gf)
	gf.Close()
	if err != nil {
		return 0, 0, err
	}
	wb, gb := wi.Bounds(), gi.Bounds()
	if wb.Dx() != gb.Dx() || wb.Dy() != gb.Dy() {
		return 0, 0, fmt.Errorf("尺寸不一致 want %dx%d got %dx%d", wb.Dx(), wb.Dy(), gb.Dx(), gb.Dy())
	}
	total := wb.Dx() * wb.Dy()
	if total == 0 {
		return 0, 0, nil
	}
	nearWhite := func(r, g, b uint32) bool { return (r>>8) >= 250 && (g>>8) >= 250 && (b>>8) >= 250 }
	visiblyInked := func(r, g, b uint32) bool { return (r>>8) < 200 || (g>>8) < 200 || (b>>8) < 200 }
	var n int
	for y := 0; y < wb.Dy(); y++ {
		for x := 0; x < wb.Dx(); x++ {
			wr, wg, wbv, _ := wi.At(wb.Min.X+x, wb.Min.Y+y).RGBA()
			gr, gg, gbv, _ := gi.At(gb.Min.X+x, gb.Min.Y+y).RGBA()
			if nearWhite(wr, wg, wbv) && visiblyInked(gr, gg, gbv) {
				n++
			}
		}
	}
	return float64(n) / float64(total), n, nil
}

func TestGoldenVerify(t *testing.T) {
	casesPath := os.Getenv("GOLDEN_CASES")
	if casesPath == "" {
		casesPath = "../../testdata/threeway/cases.json"
	}
	goldenDir := os.Getenv("GOLDEN_DIR")
	if goldenDir == "" {
		goldenDir = "../../testdata/golden"
	}
	raw, err := os.ReadFile(casesPath)
	if err != nil {
		t.Fatalf("读取用例 %s: %v", casesPath, err)
	}
	var suite struct {
		Viewport []int `json:"viewport"`
		Cases    []struct {
			Name  string `json:"name"`
			Scene gn     `json:"scene"`
			Skip  string `json:"_skip_golden"` // 非空表示 golden 无法公平对比，原因写在此
		} `json:"cases"`
	}
	if err := json.Unmarshal(raw, &suite); err != nil {
		t.Fatalf("解析用例: %v", err)
	}
	vw, vh := 300, 200
	if len(suite.Viewport) == 2 {
		vw, vh = suite.Viewport[0], suite.Viewport[1]
	}

	only := os.Getenv("GOLDEN_ONLY")
	outDir := os.Getenv("GOLDEN_OUT")
	if outDir != "" {
		_ = os.MkdirAll(outDir, 0o755)
	}
	reportPath := os.Getenv("GOLDEN_REPORT")

	var reports []goldenCaseReport
	checked := 0
	for _, c := range suite.Cases {
		if only != "" && c.Name != only {
			continue
		}
		if c.Skip != "" {
			t.Logf("[golden] 跳过 %s: %s", c.Name, c.Skip)
			continue
		}
		goldenPath := filepath.Join(goldenDir, c.Name+".png")
		if _, err := os.Stat(goldenPath); err != nil {
			t.Logf("跳过 %s: 无 golden（先运行 web/golden/run.sh）", c.Name)
			continue
		}
		checked++

		root := c.Scene
		p := NewGPUProbeDriver()
		bp := &probe.AppBlueprint{
			Name: c.Name, Title: c.Name, Kind: "gx",
			Build: func() any {
				// 视口尺寸 + 白底 wrapper 包住原场景，与 golden wasm 同口径。
				wrapper := gn{Kind: "div", Props: map[string]string{
					"width":  fmt.Sprintf("%d", vw),
					"height": fmt.Sprintf("%d", vh),
					"bg":     "#ffffff",
				}, Children: []gn{root}}
				var ops []scene.Op
				gnOps(wrapper, &ops)
				return scene.Render(scene.Template{Ops: ops})
			},
		}
		cfg := probe.OffscreenConfig{Mode: probe.RenderModeGPUOffscreen, Width: vw, Height: vh,
			Determinism: probe.DeterminismConfig{DPR: 1}}
		if err := p.LoadApp(bp, cfg); err != nil {
			t.Errorf("%s: LoadApp: %v", c.Name, err)
			p.Close()
			continue
		}
		// 关键：Rust 实拍必须写入**独立路径**，绝不能覆盖 golden ——
		// 否则 DiffPixels 变成自己比自己，永远 0% 差异（假 PASS）。
		rustPath := filepath.Join(os.TempDir(), "golden-rust-"+c.Name+".png")
		if outDir != "" {
			rustPath = filepath.Join(outDir, "rust-"+c.Name+".png")
		}
		_, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: rustPath})
		p.Close()
		if err != nil {
			t.Errorf("%s: Snapshot: %v", c.Name, err)
			continue
		}

		// 防线：golden 与实拍必须不同文件，避免自比对假 PASS。
		if goldenPath == rustPath {
			t.Fatalf("%s: golden 与 Rust 实拍路径相同（%s），对比无意义", c.Name, goldenPath)
		}
		d := probe.DiffPixels(goldenPath, rustPath, goldenTol, 0)
		if d.Error != "" {
			t.Errorf("%s: diff: %s", c.Name, d.Error)
			continue
		}
		bigPct := d.Ratio // tolerance 外的比例
		overflowPct, overflowPx, oerr := overflowRatio(goldenPath, rustPath)
		if oerr != nil {
			t.Errorf("%s: overflow 统计: %v", c.Name, oerr)
			continue
		}
		rep := goldenCaseReport{
			Name: c.Name, BigPct: bigPct, OverflowPct: overflowPct, MaxDelta: d.MaxDelta,
			Mismatch: d.Mismatch, Total: d.Total,
			Pass: bigPct <= goldenBigLimit && overflowPct <= goldenOverflowLimit,
		}
		if !rep.Pass {
			switch {
			case overflowPct > goldenOverflowLimit:
				rep.Reason = fmt.Sprintf("Rust 多绘制溢出 %.1f%%（%dpx > %.0f%%），浏览器白底区出现成片内容",
					overflowPct*100, overflowPx, goldenOverflowLimit*100)
			default:
				rep.Reason = fmt.Sprintf("容差外 %.1f%% > %.0f%%（最大通道差 %.0f）",
					bigPct*100, goldenBigLimit*100, d.MaxDelta)
			}
			t.Errorf("[golden] %s: %s", c.Name, rep.Reason)
		} else {
			t.Logf("[golden] %s: PASS（容差外 %.1f%%，溢出 %.1f%%，最大通道差 %.0f）",
				c.Name, bigPct*100, overflowPct*100, d.MaxDelta)
		}
		reports = append(reports, rep)
	}

	if checked == 0 {
		t.Fatalf("无可用 golden，共检查 0 场景。请先运行：bash web/golden/run.sh")
	}
	if reportPath != "" {
		data, _ := json.MarshalIndent(map[string]any{
			"backend": "rust-gpu-offscreen", "reference": "web-wasm-chromium",
			"tol": goldenTol, "big_limit": goldenBigLimit,
			"overflow_limit": goldenOverflowLimit, "cases": reports,
		}, "", "  ")
		_ = os.WriteFile(reportPath, data, 0o644)
	}
	t.Logf("golden 对比完成：%d 场景", checked)
}
