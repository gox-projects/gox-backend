module github.com/robertpanvip/gox-backend-android

go 1.27.2

require (
	github.com/robertpanvip/gox-backend-rust v0.0.0
	github.com/robertpanvip/gox-core v0.0.0
)

replace github.com/robertpanvip/gox-core => ../../../gox-core

replace github.com/robertpanvip/gox-backend-rust => ../go

// 命中框（gxscene.HitBox）与实测尺寸回流均来自 Rust V2 渲染内核的只读导出，
// 不再依赖 gox-backend-skia / gox-skia：Android 无 Skia 原生库依赖。
