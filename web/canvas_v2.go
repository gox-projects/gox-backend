// canvas_v2.go —— 命令式 canvas 的 v2 位图命令流执行逻辑（跨构建标签共享）。
//
// 与 v1「每帧全清 + 全量重放 Op 列表」不同，v2 描述对一块**持久位图**的就地
// 增量操作。Web 的真实 <canvas> 元素、Rust 的 Pixmap 都是天然持久位图，因此
// v2 是跨后端统一的正确模型。
//
// 本文件只含纯逻辑（状态推进 + 命令翻译），不依赖 syscall/js，因此 native
// 单测可完整验证游标增量、变换矩阵下传、局部擦除、重置检测；jsDriver（js/wasm）
// 只需把 CanvasSink 实现成 syscall/js 绘制即可。
//
// 命令结构定义见 gox-core/runtime/canvas/bitmap.go。

package web

import (
	"math"

	"github.com/robertpanvip/gox-core/runtime/canvas"
)

// CanvasSink 是 v2 绘制原语的抽象。jsCanvasSink（真实浏览器）和 v2Sink（测试）
// 各自实现，applyCanvasV2 只面向这个接口。
type CanvasSink interface {
	SetTransform(a, b, c, d, e, f float32)
	SetAlpha(a float32)
	SetComposite(mode string)
	ClearRect(x, y, w, h float32)
	FillRect(x, y, w, h, radius float32, fill string)
	StrokeRect(x, y, w, h, radius float32, stroke string, lineWidth float32)
	FillPath(d, fill string)
	StrokePath(d, stroke string, lineWidth float32)
}

// canvasV2Surface 是一个 canvas 节点的 v2 执行状态。
// 与 Rust canvas_bitmap.rs 的 BitmapSurface 语义对齐：
//   - cursor：已执行的命令数（增量游标）
//   - signature：命令流前缀指纹（检测画布被重建/流重置）
//   - w/h：上次画布尺寸（变化则重置）
type canvasV2Surface struct {
	cursor    int
	signature uint64
	w, h      int
	init      bool
}

// applyCanvasV2 把命令流增量执行到 sink，并返回更新后的状态。
//
// 语义：
//  1. 尺寸变化、命令流缩短、前缀签名变化 → 判定画布被重置，先全清再从头重放全部；
//  2. 否则只执行 cursor 之后的新增命令（旧像素保留，不整幅清屏）；
//  3. 每条命令先下传完整状态快照（变换矩阵 / alpha / composite），再画几何。
func applyCanvasV2(surf *canvasV2Surface, cmds []canvas.BitmapCmd, w, h int, sink CanvasSink) {
	// 命令流清空（画布重建）：曾画过则全清并复位状态。
	if len(cmds) == 0 {
		if surf.init {
			sink.ClearRect(0, 0, float32(w), float32(h))
			*surf = canvasV2Surface{}
		}
		return
	}
	// 签名基于「已执行前缀」而非整个流：纯追加命令时前缀不变 ⇒ 增量执行；
	// 若已执行命令被改写（流从头重建）⇒ 签名变化 ⇒ 全清重放。
	prefix := surf.cursor
	if prefix > len(cmds) {
		prefix = len(cmds)
	}
	sig := streamSignature(cmds[:prefix])

	// 首帧画布本来就是空的（JS 侧设置 width/height 即清屏），无需再 clearRect。
	// 只有「曾画过但需重来」才先全清：尺寸变化 / 流缩短 / 已执行前缀被改写。
	needClear := surf.init && (surf.w != w || surf.h != h || len(cmds) < surf.cursor || sig != surf.signature)
	replay := !surf.init || needClear

	start := surf.cursor
	if needClear {
		sink.ClearRect(0, 0, float32(w), float32(h))
	}
	if replay {
		start = 0
	}
	for _, c := range cmds[start:] {
		drawCmd(sink, c)
	}
	surf.cursor = len(cmds)
	// 存整条流的前缀签名（此时 cursor=len，即全流前 4 条），供下帧对比已执行前缀。
	surf.signature = streamSignature(cmds)
	surf.w, surf.h = w, h
	surf.init = true
}

// drawCmd 把一条 BitmapCmd 翻译成 sink 调用序列。
// 每条命令自带完整状态快照，故开头统一下传 transform/alpha/composite，
// 后续几何调用无需依赖后端重现状态机——这是 BUG-1（变换在 Web 丢失）的修复点。
func drawCmd(sink CanvasSink, c canvas.BitmapCmd) {
	m := c.M
	if m == (canvas.Matrix{}) {
		m = canvas.Identity()
	}
	sink.SetTransform(m.A, m.B, m.C, m.D, m.E, m.F)
	alpha := c.Alpha
	if alpha == 0 {
		alpha = 1
	}
	sink.SetAlpha(alpha)
	// composite 是持久状态，每条都下传（空=source-over），避免上一条的
	// multiply 等模式泄漏到本条。这是「每条自带完整状态快照」的应有语义。
	sink.SetComposite(c.Composite)
	switch c.Op {
	case canvas.CmdClearRect:
		sink.ClearRect(c.X, c.Y, c.W, c.H)
	case canvas.CmdFillRect:
		sink.FillRect(c.X, c.Y, c.W, c.H, c.Radius, c.Fill)
	case canvas.CmdStrokeRect:
		sink.StrokeRect(c.X, c.Y, c.W, c.H, c.Radius, c.Stroke, c.LineWidth)
	case canvas.CmdFill:
		if c.D != "" {
			sink.FillPath(c.D, c.Fill)
		}
	case canvas.CmdStroke:
		if c.D != "" {
			sink.StrokePath(c.D, c.Stroke, c.LineWidth)
		}
	case canvas.CmdDrawImage:
		// drawImage 需跨节点像素读，Web 侧后续扩展；当前安全跳过（与 Rust v2 一致）。
	}
}

// streamSignature 取命令流前 4 条的 op + 关键几何做 FNV-1a 指纹，
// 用于检测「命令流从头重写」（画布重建）的情况。成本低，且与 Rust 后端一致。
func streamSignature(cmds []canvas.BitmapCmd) uint64 {
	var h uint64 = 14695981039346656037
	for _, c := range cmds[:min(len(cmds), 4)] {
		for _, b := range []byte(c.Op) {
			h ^= uint64(b)
			h *= 1099511628211
		}
		for _, v := range [4]float32{c.X, c.Y, c.W, c.H} {
			h ^= uint64(math.Float32bits(v))
			h *= 1099511628211
		}
	}
	return h
}
