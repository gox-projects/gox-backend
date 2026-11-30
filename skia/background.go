package skia

// background.go：CSS 背景图链路（background-image / size / position / repeat）。
// 解析结构与 Rust 端 style.rs 严格对齐；绘制在 image.go 的 paintBackgroundImage。
//
// 支持的语法（与 Web 浏览器一致，三端口径统一）：
//
//	background-image: url(...) | "<data URI>" | "none"
//	background-size: auto（默认） | cover | contain | "W" | "W H"（px 或 %）
//	background-position: "0% 0%"（默认） | center/top/left/right/bottom | "X Y"（px 或 %）
//	background-repeat: repeat（默认） | no-repeat | repeat-x | repeat-y
//
// 所有解析失败静默回退默认值，不报错（与 parseStyle 其它字段一致）。

import (
	"strconv"
	"strings"
)

// bgSizeKind 是 background-size 的解析结果类别。
type bgSizeKind int

const (
	bgSizeAuto bgSizeKind = iota // 原图尺寸（默认）
	bgSizeCover                  // 等比缩放铺满，溢出裁剪
	bgSizeContain                // 等比缩放完整放入
	bgSizeLength                 // 显式尺寸（px）；w/h 二值
	bgSizePercent                // 显式尺寸（容器百分比 0..1）；w/h 二值
)

type bgSize struct {
	kind bgSizeKind
	w, h float32 // length: px；percent: 0..1
}

// bgPosUnit 是 background-position 单轴值的单位。
type bgPosUnit int

const (
	bgPosPx bgPosUnit = iota // 像素
	bgPosPct                 // 百分比（0..1）
)

type bgPosValue struct {
	unit bgPosUnit
	v    float32
}

type bgPosition struct {
	x, y bgPosValue
}

type bgRepeat int

const (
	bgRepeatTile bgRepeat = iota // repeat（默认，双轴平铺）
	bgRepeatNone                 // no-repeat
	bgRepeatX                    // repeat-x
	bgRepeatY                    // repeat-y
)

type backgroundImage struct {
	src    string     // 解析后的 src（去 url()/引号）；空表示无背景图
	size   bgSize     // 尺寸
	pos    bgPosition // 定位（相对 padding box 左上角）
	repeat bgRepeat   // 平铺方式
}

// parseBackgroundImage 从 Props 解析背景图链路。
func parseBackgroundImage(props map[string]any) backgroundImage {
	r := backgroundImage{
		size:   bgSize{kind: bgSizeAuto},
		pos:    bgPosition{x: bgPosValue{unit: bgPosPct}, y: bgPosValue{unit: bgPosPct}},
		repeat: bgRepeatTile,
	}
	if props == nil {
		return r
	}
	// image：url(...) / 裸 data URI / 文件路径；"none" 表示无。
	if v, ok := propString(props[propBgImage]); ok {
		r.src = parseImageSrc(v)
	}
	if v, ok := propString(props[propBgSize]); ok {
		r.size = parseBackgroundSize(v)
	}
	if v, ok := propString(props[propBgPosition]); ok {
		r.pos = parseBackgroundPosition(v)
	}
	if v, ok := propString(props[propBgRepeat]); ok {
		r.repeat = parseBackgroundRepeat(v)
	}
	return r
}

// parseImageSrc 从 background-image 值里提取 src：去 url() 包裹与引号。
func parseImageSrc(s string) string {
	v := strings.TrimSpace(s)
	if v == "" || strings.EqualFold(v, "none") {
		return ""
	}
	if strings.HasPrefix(strings.ToLower(v), "url(") && strings.HasSuffix(v, ")") {
		v = strings.TrimSpace(v[4 : len(v)-1])
	}
	if len(v) >= 2 && ((v[0] == '"' && v[len(v)-1] == '"') || (v[0] == '\'' && v[len(v)-1] == '\'')) {
		v = v[1 : len(v)-1]
	}
	return strings.TrimSpace(v)
}

// parseBackgroundSize 解析 background-size。
func parseBackgroundSize(s string) bgSize {
	v := strings.ToLower(strings.TrimSpace(s))
	switch v {
	case "", "auto":
		return bgSize{kind: bgSizeAuto}
	case "cover":
		return bgSize{kind: bgSizeCover}
	case "contain":
		return bgSize{kind: bgSizeContain}
	}
	parts := strings.Fields(v)
	if len(parts) == 0 {
		return bgSize{kind: bgSizeAuto}
	}
	// 单值：宽度为该值，高度 auto（用 w=该值, h=0 表示 auto 高度）。
	if len(parts) == 1 {
		parts = append(parts, "auto")
	}
	if len(parts) >= 2 {
		w, wPct := parseBgLen(parts[0])
		h, hPct := parseBgLen(parts[1])
		if !wPct && !hPct {
			return bgSize{kind: bgSizeLength, w: w, h: h}
		}
		return bgSize{kind: bgSizePercent, w: w, h: h}
	}
	return bgSize{kind: bgSizeAuto}
}

// parseBgLen 解析一个长度值，返回 (值, 是否百分比)。百分比转成 0..1。
// "auto" 返回 (0,false)，调用方据此保留自然尺寸。
func parseBgLen(s string) (float32, bool) {
	s = strings.TrimSpace(strings.ToLower(s))
	if s == "" || s == "auto" {
		return 0, false
	}
	if strings.HasSuffix(s, "%") {
		v, err := strconv.ParseFloat(strings.TrimSuffix(s, "%"), 32)
		if err == nil {
			return float32(v) / 100, true
		}
		return 0, true
	}
	v, err := strconv.ParseFloat(strings.TrimSuffix(s, "px"), 32)
	if err != nil {
		return 0, false
	}
	if v < 0 {
		v = 0
	}
	return float32(v), false
}

// parseBackgroundPosition 解析 background-position，支持关键字与长度/百分比。
func parseBackgroundPosition(s string) bgPosition {
	p := bgPosition{x: bgPosValue{unit: bgPosPct}, y: bgPosValue{unit: bgPosPct}}
	v := strings.ToLower(strings.TrimSpace(s))
	if v == "" {
		return p
	}
	parts := strings.Fields(v)
	if len(parts) == 0 {
		return p
	}
	// 关键字形式："center" / "top left" / "left top" 等（顺序flexible）。
	if len(parts) == 1 {
		if kw, ok := posKeyword(parts[0]); ok {
			p.x, p.y = kw, bgPosValue{unit: bgPosPct, v: 0.5}
			return p
		}
	}
	if len(parts) == 2 {
		a, aok := posKeyword(parts[0])
		b, bok := posKeyword(parts[1])
		if aok && bok {
			// 判断哪个是水平关键字（left/right）与垂直关键字（top/bottom）。
			// center 需结合另一个推断：若另一个是水平词，则 center 为垂直，反之亦然。
			p.x, p.y = resolveKeywords(parts[0], parts[1], a, b)
			return p
		}
	}
	// 数值形式：第一个为 X，第二个为 Y（缺省 Y=center=50%）。
	xv, xPct := parseBgLen(parts[0])
	p.x = bgPosValue{unit: bgPosPx, v: xv}
	if xPct {
		p.x.unit = bgPosPct
	}
	if len(parts) >= 2 {
		yv, yPct := parseBgLen(parts[1])
		p.y = bgPosValue{unit: bgPosPx, v: yv}
		if yPct {
			p.y.unit = bgPosPct
		}
	} else {
		p.y = bgPosValue{unit: bgPosPct, v: 0.5}
	}
	return p
}

// posKeyword 把位置关键字映射到轴值（百分比 0..1）。
// left/top=0，center=0.5，right/bottom=1。
func posKeyword(s string) (bgPosValue, bool) {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "left", "top":
		return bgPosValue{unit: bgPosPct, v: 0}, true
	case "center":
		return bgPosValue{unit: bgPosPct, v: 0.5}, true
	case "right", "bottom":
		return bgPosValue{unit: bgPosPct, v: 1}, true
	}
	return bgPosValue{}, false
}

// isHorizontalKw 报告关键字是否为水平轴专用词。
func isHorizontalKw(s string) bool {
	s = strings.ToLower(strings.TrimSpace(s))
	return s == "left" || s == "right"
}

func isVerticalKw(s string) bool {
	s = strings.ToLower(strings.TrimSpace(s))
	return s == "top" || s == "bottom"
}

// resolveKeywords 处理两个关键字的顺序无关解析（CSS 允许 "left center" 与 "center left"）。
func resolveKeywords(aRaw, bRaw string, a, b bgPosValue) (bgPosValue, bgPosValue) {
	aH, aV := isHorizontalKw(aRaw), isVerticalKw(aRaw)
	bH, bV := isHorizontalKw(bRaw), isVerticalKw(bRaw)
	switch {
	case aH || bV: // 第一个水平词，第二个垂直词（或 center）
		return a, b
	case aV || bH: // 第一个垂直词，第二个水平词
		return b, a
	case strings.EqualFold(aRaw, "center"): // center + 水平词 → center 是垂直
		return b, a
	case strings.EqualFold(bRaw, "center"): // 水平词 + center → center 是垂直
		return a, b
	default: // 两个 center
		return a, b
	}
}

// parseBackgroundRepeat 解析 background-repeat。
func parseBackgroundRepeat(s string) bgRepeat {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "no-repeat":
		return bgRepeatNone
	case "repeat-x":
		return bgRepeatX
	case "repeat-y":
		return bgRepeatY
	default: // repeat / space / round / 未知 → 平铺
		return bgRepeatTile
	}
}
