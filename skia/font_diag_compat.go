package skia

// font_diag_compat.go —— 补回 Kotlin 宿主诊断链需要的三个字体辅助函数。
//
// 背景：桌面 Skia 后端已切换到纯 Go 的 richardwilkes/canvas（compat 包），
// SurfaceProps 变为空 struct、LCD subpixel 开关不再有对应概念，因此原本
// font.go / window.go 中的三个辅助函数被移除。但 Android Kotlin 宿主的
// window.go 仍调用它们来构造 canvas 参数与输出诊断串。
//
// 本文件以最小侵入方式补回这三个导出函数：
//   - SurfacePropsForDpr：compat 层忽略几何参数，返回默认 SurfaceProps 即可；
//   - DprAllowsSubpixel：保留整数倍判定（诊断串仍显示"整数倍"状态）；
//   - TextSubpixelEnabled：新架构无 subpixel 概念，恒 false。
//
// 桌面渲染行为零影响（这三个函数桌面端已不再调用）。
import (
	sk "github.com/gox-projects/gox-backend/third_party/skia/compat"
)

// SurfacePropsForDpr 返回与 dpr 匹配的 SurfaceProps。
// compat 层 SurfaceProps 为空且 NewCanvasWithDimensions 忽略该参数，
// 故统一返回默认值即可；保留函数签名以兼容 Kotlin 宿主调用。
func SurfacePropsForDpr(dpr float32) sk.SurfaceProps {
	return sk.NewSurfaceProps()
}

// DprAllowsSubpixel 判断 dpr 是否适合 LCD subpixel 渲染（整数倍为 true）。
func DprAllowsSubpixel(dpr float32) bool {
	if dpr <= 0 {
		return false
	}
	const eps = 1e-3
	diff := dpr - float32(int(dpr))
	if diff < 0 {
		diff = -diff
	}
	return diff < eps
}

// TextSubpixelEnabled 报告字体 LCD subpixel 开关状态。
// 新渲染架构（wgpu/gx_gpu）无此开关，恒 false。
func TextSubpixelEnabled() bool {
	return false
}
