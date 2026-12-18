package skia

import (
	"encoding/json"
	"fmt"
	"math"
	"strconv"
	"strings"

	"github.com/robertpanvip/gox-core/cssbox"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// 本后端对 Node.Props 的样式约定（additive，host 不解释这些键）。
// host 只负责把 JSX 属性原样放进 Props，具体语义由后端决定——这正体现了
// "host 描述结构、后端解释表现" 的解耦。未列出的键被忽略，不影响绘制。
//
// 基础：
//
//	color / bg(background)  颜色
//	width / height          尺寸（整数或 "120px"）
//	font-size / padding / weight
//	border-radius / border / border-width
//	opacity                 0..1，作用于背景与文本 alpha
//
// flexbox（Yoga 3.x，语义同 CSS）：
//
//	flex-direction / flex-wrap / justify-content / align-items / align-content
//	gap / row-gap / column-gap
//
// 定位（position:absolute + inset）：
//
//	position       "relative"(默认) / "absolute"
//	top/right/bottom/left   inset（整数或 px）；absolute 相对直接父节点的 content box
//
// 溢出与滚动（overflow + 虚拟滚动容器）：
//
//	overflow       "visible"(默认) / "hidden" / "scroll" / "auto"
//	scroll-top / scroll-left   滚动偏移（px）；容器按此裁剪并对子树施加偏移
//
// 变换与动画：
//
//	transform      "translateX(10px) translateY(-4px) scale(1.1)" / "translate(x,y)"
//	transition     "opacity 300ms ease, transform 200ms linear, width .4s ease-in-out"
//
// 阴影：
//
//	box-shadow     "offsetX offsetY blur spread color"，如 "0 4px 12px 0 rgba(0,0,0,0.35)"
const (
	propColor = "color"
	propBg    = "bg"
	propBgAlt = "background"
	// 背景图链路（CSS 语义，三端一致）
	propBgImage    = "background-image"
	propBgSize     = "background-size"
	propBgPosition = "background-position"
	propBgRepeat   = "background-repeat"
	propWidth      = "width"
	propHeight     = "height"
	propFontSize   = "font-size"
	propFontFamily = "font-family"
	propPadding    = "padding"
	// 逐边 padding 与 RN 水平/垂直简写（paddingHorizontal/paddingVertical → kebab）。
	propPaddingTop        = "padding-top"
	propPaddingRight      = "padding-right"
	propPaddingBottom     = "padding-bottom"
	propPaddingLeft       = "padding-left"
	propPaddingHorizontal = "padding-horizontal"
	propPaddingVertical   = "padding-vertical"
	propWeight            = "weight"
	propRadius            = "border-radius"
	// 连续圆角（Apple continuous corner / squircle）："continuous" 时用 superellipse
	// 近似替代四分之一圆弧；缺省或其它值保持 quarter circle（零回归）。
	propCornerStyle = "corner-style"
	// 四角独立圆角（CSS/RN borderTopLeftRadius 等，统一 border-radius 作默认值）。
	propBorderTopLeftRadius     = "border-top-left-radius"
	propBorderTopRightRadius    = "border-top-right-radius"
	propBorderBottomLeftRadius  = "border-bottom-left-radius"
	propBorderBottomRightRadius = "border-bottom-right-radius"
	propBorder                  = "border"
	propBorderWidth             = "border-width"
	// 单边边框（RN 列表分隔线 borderBottomWidth:0.5 + borderColor 的经典写法）
	propBorderTopWidth    = "border-top-width"
	propBorderRightWidth  = "border-right-width"
	propBorderBottomWidth = "border-bottom-width"
	propBorderLeftWidth   = "border-left-width"
	propBorderTopColor    = "border-top-color"
	propBorderRightColor  = "border-right-color"
	propBorderBottomColor = "border-bottom-color"
	propBorderLeftColor   = "border-left-color"
	propBorderColor       = "border-color"
	propOpacity           = "opacity"
	propDirection         = "flex-direction"
	propWrap              = "flex-wrap"
	propJustify           = "justify-content"
	propAlign             = "align-items"
	propAlignContent      = "align-content"
	propGap               = "gap"
	propRowGap            = "row-gap"
	propColumnGap         = "column-gap"

	// flex 弹性与尺寸约束
	propFlex       = "flex" // CSS/RN 简写：flex:1 == grow:1 shrink:1 basis:0
	propFlexGrow   = "flex-grow"
	propFlexShrink = "flex-shrink"
	propFlexBasis  = "flex-basis"
	propMinWidth   = "min-width"
	propMaxWidth   = "max-width"
	propMinHeight  = "min-height"
	propMaxHeight  = "max-height"

	// 文本排版（text-align / white-space 继承语义见 paint.go textStyle）
	propTextAlign          = "text-align"
	propLineHeight         = "line-height"
	propWhiteSpace         = "white-space"
	propLetterSpacing      = "letter-spacing"
	propTextDecoration     = "text-decoration"      // CSS 简写：line-through/underline/none
	propTextDecorationLine = "text-decoration-line" // CSS 长手（RN textDecorationLine）

	// 交互与层级
	propZIndex       = "z-index"
	propPointerEvent = "pointer-events"
	propCursor       = "cursor"
	propFontWeight   = "font-weight"

	// 外边距（四边单独 + 1~4 值简写）
	propMargin       = "margin"
	propMarginTop    = "margin-top"
	propMarginRight  = "margin-right"
	propMarginBottom = "margin-bottom"
	propMarginLeft   = "margin-left"
	// RN marginHorizontal/marginVertical 简写（CSS 无此属性，需展开成逐边）。
	propMarginHorizontal = "margin-horizontal"
	propMarginVertical   = "margin-vertical"

	// 定位
	propPosition = "position"
	propTop      = "top"
	propRight    = "right"
	propBottom   = "bottom"
	propLeft     = "left"

	// 溢出与滚动
	propOverflow   = "overflow"
	propScrollTop  = "scroll-top"
	propScrollLeft = "scroll-left"

	// 变换与动画
	propTransform  = "transform"
	propTransition = "transition"

	// 阴影
	propBoxShadow     = "box-shadow"
	propShadowColor   = "shadow-color"
	propShadowOffsetX = "shadow-offset-x"
	propShadowOffsetY = "shadow-offset-y"
	propShadowOpacity = "shadow-opacity"
	propShadowRadius  = "shadow-radius"
)

// flexDirection 是 flex 主轴方向。零值 column 兼容原有纵向布局。
type flexDirection int

const (
	directionColumn flexDirection = iota
	directionRow
	directionRowReverse
	directionColumnReverse
)

type flexWrap int

const (
	wrapNoWrap flexWrap = iota
	wrapWrap
	wrapReverse
)

type justifyContent int

const (
	justifyStart justifyContent = iota
	justifyCenter
	justifyEnd
	justifySpaceBetween
	justifySpaceAround
	justifySpaceEvenly
)

type alignItems int

const (
	alignStretch alignItems = iota
	alignFlexStart
	alignFlexEnd
	alignCenter
	alignBaseline
)

type alignContent int

const (
	contentStretch alignContent = iota
	contentFlexStart
	contentFlexEnd
	contentCenter
	contentSpaceBetween
	contentSpaceAround
)

// positionMode 是定位方式。relative 参与 flex 流（默认），absolute 脱离流并按 inset 定位。
// sticky 参与 flex 流但在滚动时相对最近 overflow 祖先吸附到 inset 指定的边缘。
type positionMode int

const (
	positionRelative positionMode = iota
	positionAbsolute
	positionSticky
)

// overflowMode 是内容溢出策略。
type overflowMode int

const (
	overflowVisible overflowMode = iota
	overflowHidden
	overflowScroll
	overflowAuto
)

// easing 是 transition 缓动函数类型。
type easing int

const (
	easeLinear  easing = iota
	easeDefault        // "ease" = cubic-bezier(.25,.1,.25,1)
	easeIn
	easeOut
	easeInOut
)

// edges 是四边 inset，索引 0..3 = top/right/bottom/left；math.NaN() 表示 auto。
type edges [4]float32

// boxShadow 是阴影参数。
type boxShadow struct {
	offsetX, offsetY float32
	blur, spread     float32
	color            uint32 // ARGB（含 alpha）
}

// transformSpec 是 2D 变换（translate + scale + rotate）。
// scale 为等比因子，scaleX/scaleY 为RN 非等比分量（默认均 1）；
// 最终水平/垂直缩放 = scale*scaleX / scale*scaleY。
type transformSpec struct {
	translateX, translateY float32
	scale                  float32 // 等比因子，默认 1
	scaleX, scaleY         float32 // 非等比分量，默认 1（RN scaleX/scaleY）
	rotate                 float32 // 度，顺时针；默认 0
}

// transitionItem 是单条 transition 声明。
type transitionItem struct {
	property string
	duration float32 // 毫秒
	delay    float32 // 毫秒
	easing   easing
	// spring 非空时走 Core 统一物理弹簧引擎（scene.SpringMotion），
	// duration/easing 被忽略。对齐 Apple 的 interruptible spring。
	spring scene.SpringSpec
}

// style 是一帧里从 Props 解析出的已解析样式值。
type style struct {
	color     uint32 // ARGB
	hasColor  bool
	bg        uint32 // ARGB
	hasBg     bool
	bgImage   backgroundImage // CSS background-image / size / position / repeat
	width     float32
	height    float32
	widthPct  float32 // 百分比宽度（0..100），NaN 表示未设置；非 NaN 时优先于 width
	heightPct float32 // 百分比高度（0..100），NaN 表示未设置；非 NaN 时优先于 height
	fontSize  int
	padding   edges // 四边内边距 [top,right,bottom,left]，支持 1~4 值简写
	bold      bool
	opacity   float32 // 0..1

	// 视觉修饰：圆角、描边、阴影
	radius     float32
	radiusPct  float32 // 百分比圆角（0..100），NaN=未设置（CSS border-radius:50% 画圆头像）
	continuous bool    // corner-style=continuous：用 superellipse 近似连续圆角
	// 四角独立圆角：索引 0..3 = top-left/top-right/bottom-right/bottom-left。
	// 有任一逐角声明时 hasCorner=true；未声明的角由 cornerSet 掩码回退到统一 radius。
	cornerR     [4]float32
	cornerSet   [4]bool
	hasCorner   bool
	border      uint32 // ARGB
	hasBorder   bool
	borderWidth float32
	// 单边边框：索引 0..3 = top/right/bottom/left；width>0 表示该边单独绘制。
	// 统一 border-color / border-width 作为四边默认值，单边属性覆盖对应边。
	edgeW     [4]float32
	edgeC     [4]uint32
	hasEdge   bool // 是否有任一单边边框属性被声明（绘制走逐边矩形而非统一 stroke）
	shadow    boxShadow
	hasShadow bool

	// 定位
	position positionMode
	inset    edges

	// 溢出与滚动
	overflow   overflowMode
	scrollTop  float32
	scrollLeft float32

	// 变换与动画
	transform  transformSpec
	transition []transitionItem

	// flex 布局字段
	direction    flexDirection
	wrap         flexWrap
	justify      justifyContent
	align        alignItems
	alignContent alignContent
	gap          float32
	rowGap       float32
	columnGap    float32

	// flex 弹性与尺寸约束（NaN=未设置；未设置的属性沿用 Yoga 默认值，
	// 与"只透传显式样式、不改历史行为"的原则一致）。
	flexGrow   float32
	flexShrink float32
	flexBasis  float32 // NaN=未设置；0 表示 flex:1 的 basis:0（从 Content 改为 0）
	minWidth   float32
	maxWidth   float32
	minHeight  float32
	maxHeight  float32
	// 四边外边距 [top,right,bottom,left]，0=未设置（负外边距不支持）。
	margin edges

	// 绘制层级：z-index 非零时子节点按值稳定排序绘制（负值在后绘制者之下）。
	zIndex int
}

func defaultStyle() style {
	// padding 默认 0：与 Web/DOM、Rust/Taffy 三端一致。历史上这里默认 4px，
	// 但那是 Skia 独有的隐式内边距——所有紧凑容器（12×14 的折叠箭头槽等）
	// 内容区被悄悄压缩，子元素溢出错位；Web/Rust 从无此行为。
	return style{
		color: argb(255, 0, 0, 0), fontSize: 16,
		opacity: 1, transform: transformSpec{scale: 1, scaleX: 1, scaleY: 1},
		flexBasis: float32(math.NaN()),
		widthPct:  float32(math.NaN()), heightPct: float32(math.NaN()),
		radiusPct: float32(math.NaN()),
	}
}

// parseStyleWithState 先按强制伪状态覆盖 props，再解析。供 headless 验证
// hover/active 样式：给定一个带 "&:hover" 子表的 props 与 state="hover"，
// 返回的 style 反映子表覆盖后的值。state="" 时等价于 parseStyle。
func parseStyleWithState(props map[string]any, state string) style {
	// 无条件走 applyPseudoStyle：交互态由 state 指定，而 disabled 是节点自身属性、
	// 与 state 无关（对齐 Rust——disabled 总被检查，无 state 也必须生效）。
	return parseStyle(applyPseudoStyle(props, state))
}

// parseStyle 把 Node.Props 解析成 style。所有解析失败都静默回退默认值。
func parseStyle(props map[string]any) style {
	s := defaultStyle()
	if props == nil {
		return s
	}
	if v, ok := propString(props[propColor]); ok {
		if c, ok := parseColor(v); ok {
			s.color, s.hasColor = c, true
		}
	}
	for _, k := range []string{propBg, propBgAlt} {
		if v, ok := propString(props[k]); ok {
			if c, ok := parseColor(v); ok {
				s.bg, s.hasBg = c, true
				break
			}
		}
	}
	// 背景图链路：解析 url()/data URI 与 size/position/repeat，缺失时用 CSS 默认。
	s.bgImage = parseBackgroundImage(props)
	// width/height：数值或 px 为绝对值；"33.3%" 为父容器百分比（RN 井字棋格子写法）。
	if v, ok := propPercent(props[propWidth]); ok {
		s.widthPct = float32(v)
	} else if v, ok := propNum(props[propWidth]); ok {
		s.width = float32(v)
	}
	if v, ok := propPercent(props[propHeight]); ok {
		s.heightPct = float32(v)
	} else if v, ok := propNum(props[propHeight]); ok {
		s.height = float32(v)
	}
	if v, ok := propNum(props[propFontSize]); ok && v > 0 {
		s.fontSize = int(v)
	}
	if v, ok := propString(props[propPadding]); ok {
		if sides, ok := cssbox.Float32s(v); ok {
			// 负值无意义，逐边裁剪到 0。
			for i := range sides {
				if sides[i] < 0 {
					sides[i] = 0
				}
			}
			s.padding = edges(sides)
		}
	}
	// 逐边 padding 与 RN 水平/垂直简写：级联顺序与 CSS/margin 一致，
	// 简写先解析，再由 horizontal/vertical 覆盖左右/上下，最后逐边最高优先级。
	// 这些属性过去被三端静默忽略（Style struct 与三端解析器都没有），导致
	// Shop-React-Native 等 RN app 的 paddingHorizontal 布局完全失效。
	if v, ok := propNum(props[propPaddingHorizontal]); ok && v >= 0 {
		s.padding[1], s.padding[3] = float32(v), float32(v) // right, left
	}
	if v, ok := propNum(props[propPaddingVertical]); ok && v >= 0 {
		s.padding[0], s.padding[2] = float32(v), float32(v) // top, bottom
	}
	if v, ok := propNum(props[propPaddingTop]); ok && v >= 0 {
		s.padding[0] = float32(v)
	}
	if v, ok := propNum(props[propPaddingRight]); ok && v >= 0 {
		s.padding[1] = float32(v)
	}
	if v, ok := propNum(props[propPaddingBottom]); ok && v >= 0 {
		s.padding[2] = float32(v)
	}
	if v, ok := propNum(props[propPaddingLeft]); ok && v >= 0 {
		s.padding[3] = float32(v)
	}
	// flex 简写（CSS / React Native Yoga 标准写法）：
	//   flex:<number>  == flex-grow:<n> flex-shrink:1 flex-basis:0
	//   flex:none      == 0 0 auto；flex:auto == 1 1 auto
	//   flex:<g> <s> <basis> 三值形式
	// 显式 flex-grow/flex-shrink/flex-basis 在其后解析，可覆盖简写值。
	// 注意：flex:1 的 basis 必须是 0（不是 Content）——否则等分容器里
	// 各按钮按内容宽度打底，只有剩余空间被 grow 分配，视觉上挤成一团。
	if v, ok := props[propFlex]; ok {
		switch f := v.(type) {
		case string:
			switch strings.ToLower(strings.TrimSpace(f)) {
			case "none":
				s.flexGrow, s.flexShrink, s.flexBasis = 0, 0, 0
			case "auto":
				s.flexGrow, s.flexShrink = 1, 1
			default:
				// 数值或空格分隔的多值
				parts := strings.Fields(f)
				if len(parts) == 1 {
					if n, err := strconv.ParseFloat(parts[0], 64); err == nil {
						s.flexGrow, s.flexShrink, s.flexBasis = float32(n), 1, 0
					}
				} else if len(parts) >= 2 {
					g, e1 := strconv.ParseFloat(parts[0], 64)
					sh, e2 := strconv.ParseFloat(parts[1], 64)
					if e1 == nil && e2 == nil {
						s.flexGrow, s.flexShrink = float32(g), float32(sh)
					}
					if len(parts) >= 3 {
						if b, e3 := propNum(parts[2]); e3 {
							s.flexBasis = float32(b)
						}
					}
				}
			}
		default:
			if n, ok := propNum(v); ok {
				s.flexGrow, s.flexShrink, s.flexBasis = float32(n), 1, 0
			}
		}
	}
	// flex 弹性与 min/max 约束：数值或 px 字符串；缺省 NaN 表示未设置。
	if v, ok := propNum(props[propFlexGrow]); ok {
		s.flexGrow = float32(v)
	}
	if v, ok := propNum(props[propFlexBasis]); ok {
		s.flexBasis = float32(v)
	}
	if v, ok := propNum(props[propFlexShrink]); ok {
		s.flexShrink = float32(v)
	}
	if v, ok := propNum(props[propMinWidth]); ok {
		s.minWidth = float32(v)
	}
	if v, ok := propNum(props[propMaxWidth]); ok {
		s.maxWidth = float32(v)
	}
	if v, ok := propNum(props[propMinHeight]); ok {
		s.minHeight = float32(v)
	}
	if v, ok := propNum(props[propMaxHeight]); ok {
		s.maxHeight = float32(v)
	}
	// 外边距：1~4 值简写 + 四边单独覆盖（与 CSS 级联顺序一致）。负值裁剪到 0。
	if v, ok := propString(props[propMargin]); ok {
		if sides, ok := cssbox.Float32s(v); ok {
			for i := range sides {
				if sides[i] < 0 {
					sides[i] = 0
				}
			}
			s.margin = edges(sides)
		}
	}
	// RN marginHorizontal/marginVertical 在简写之后、逐边之前覆盖（与 CSS 级联顺序一致）。
	// 这些键过去被三端静默忽略，cavos-mobile 等 RN app 的 scrollView 横向内缩完全失效。
	if v, ok := propNum(props[propMarginHorizontal]); ok && v >= 0 {
		s.margin[1], s.margin[3] = float32(v), float32(v) // right, left
	}
	if v, ok := propNum(props[propMarginVertical]); ok && v >= 0 {
		s.margin[0], s.margin[2] = float32(v), float32(v) // top, bottom
	}
	if v, ok := propNum(props[propMarginTop]); ok && v > 0 {
		s.margin[0] = float32(v)
	}
	if v, ok := propNum(props[propMarginRight]); ok && v > 0 {
		s.margin[1] = float32(v)
	}
	if v, ok := propNum(props[propMarginBottom]); ok && v > 0 {
		s.margin[2] = float32(v)
	}
	if v, ok := propNum(props[propMarginLeft]); ok && v > 0 {
		s.margin[3] = float32(v)
	}
	// z-index：绘制层级（不影响布局）。非整数/负值以外照常解析。
	if v, ok := propNum(props[propZIndex]); ok {
		s.zIndex = int(v)
	}
	if v, ok := propString(props[propWeight]); ok {
		s.bold = strings.EqualFold(v, "bold") || v == "700"
	}
	if v, ok := propNum(props[propOpacity]); ok {
		s.opacity = float32(v)
		if s.opacity < 0 {
			s.opacity = 0
		} else if s.opacity > 1 {
			s.opacity = 1
		}
	}
	if v, ok := propPercent(props[propRadius]); ok && v >= 0 {
		s.radiusPct = float32(v) // 百分比圆角：绘制时按盒子短边换算（CSS border-radius:50% 画圆）
	} else if v, ok := propNum(props[propRadius]); ok && v >= 0 {
		s.radius = float32(v)
	}
	// 连续圆角开关：仅 "continuous" 开启；缺省/其它值保持 quarter circle。
	if v, ok := propString(props[propCornerStyle]); ok {
		s.continuous = strings.EqualFold(strings.TrimSpace(v), "continuous")
	}
	// 四角独立圆角：逐角 prop 覆盖统一 radius 作为默认值。数字友好解析
	// （propNum 容忍 "8"/"8px"）；百分比逐角暂不支持（统一 border-radius:50% 仍可用）。
	// 索引 0..3 = TL/TR/BR/BL（顺时针，与 WGSL/CSS 顺序一致）。
	for i, key := range [4]string{
		propBorderTopLeftRadius, propBorderTopRightRadius,
		propBorderBottomRightRadius, propBorderBottomLeftRadius,
	} {
		if v, ok := propNum(props[key]); ok && v >= 0 {
			s.cornerR[i] = float32(v)
			s.cornerSet[i] = true
			s.hasCorner = true
		}
	}
	if v, ok := propNum(props[propBorderWidth]); ok && v > 0 {
		s.borderWidth = float32(v)
	}
	if v, ok := propString(props[propBorder]); ok {
		if c, ok := parseColor(v); ok {
			s.border, s.hasBorder = c, true
		}
	}
	// 单边边框：border-color / border 作为四边默认色，border-width 作为默认宽，
	// 各边专属属性覆盖。这样 RN 的 borderBottomWidth+borderColor 得到「只有底边」。
	defColor := uint32(0xff000000)
	if s.hasBorder {
		defColor = s.border
	}
	if v, ok := propString(props[propBorderColor]); ok {
		if c, ok := parseColor(v); ok {
			defColor = c
		}
	}
	for i := 0; i < 4; i++ {
		s.edgeW[i] = s.borderWidth
		s.edgeC[i] = defColor
	}
	for i, key := range []string{propBorderTopWidth, propBorderRightWidth, propBorderBottomWidth, propBorderLeftWidth} {
		if v, ok := propNum(props[key]); ok && v >= 0 {
			s.edgeW[i] = float32(v)
			s.hasEdge = true
		}
	}
	for i, key := range []string{propBorderTopColor, propBorderRightColor, propBorderBottomColor, propBorderLeftColor} {
		if v, ok := propString(props[key]); ok {
			if c, ok := parseColor(v); ok {
				s.edgeC[i] = c
				s.hasEdge = true
			}
		}
	}
	// 定位：sticky 参与 flex 流（Yoga 保持 relative），吸附在坐标 walk 阶段处理。
	if v, ok := propString(props[propPosition]); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "absolute":
			s.position = positionAbsolute
		case "sticky":
			s.position = positionSticky
		}
	}
	s.inset = edges{
		propNumAuto(props[propTop]), propNumAuto(props[propRight]),
		propNumAuto(props[propBottom]), propNumAuto(props[propLeft]),
	}
	// 溢出与滚动
	if v, ok := propString(props[propOverflow]); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "hidden":
			s.overflow = overflowHidden
		case "scroll":
			s.overflow = overflowScroll
		case "auto":
			s.overflow = overflowAuto
		default:
			s.overflow = overflowVisible
		}
	}
	if v, ok := propNum(props[propScrollTop]); ok {
		s.scrollTop = float32(v)
	}
	if v, ok := propNum(props[propScrollLeft]); ok {
		s.scrollLeft = float32(v)
	}
	// 变换与阴影
	if v, ok := propString(props[propTransform]); ok {
		s.transform = parseTransform(v)
	}
	hasBoxShadow := false
	if v, ok := propString(props[propBoxShadow]); ok && strings.TrimSpace(v) != "" && !strings.EqualFold(strings.TrimSpace(v), "none") {
		if sh, ok := parseBoxShadow(v); ok {
			s.shadow, s.hasShadow = sh, true
			hasBoxShadow = true
		}
	}
	// RN 拆分阴影（Shop-React-Native 卡片写法）：shadowColor + shadowOffset{x,y} +
	// shadowOpacity + shadowRadius。GX 静态 prop 只传字符串，offset 扁平化为
	// shadow-offset-x/y。无显式 box-shadow 时合成到 boxShadow，复用三端绘制管线。
	if !hasBoxShadow {
		if sh, ok := rnShadowFromProps(props); ok {
			s.shadow, s.hasShadow = sh, true
		}
	}
	if v, ok := propString(props[propTransition]); ok {
		s.transition = parseTransition(v)
	}

	// flex
	if v, ok := propString(props[propDirection]); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "row":
			s.direction = directionRow
		case "row-reverse":
			s.direction = directionRowReverse
		case "column-reverse":
			s.direction = directionColumnReverse
		default:
			s.direction = directionColumn
		}
	}
	if v, ok := propString(props[propWrap]); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "wrap":
			s.wrap = wrapWrap
		case "wrap-reverse":
			s.wrap = wrapReverse
		default:
			s.wrap = wrapNoWrap
		}
	}
	if v, ok := propString(props[propJustify]); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "center":
			s.justify = justifyCenter
		case "flex-end", "end", "right":
			s.justify = justifyEnd
		case "space-between":
			s.justify = justifySpaceBetween
		case "space-around":
			s.justify = justifySpaceAround
		case "space-evenly":
			s.justify = justifySpaceEvenly
		default:
			s.justify = justifyStart
		}
	}
	if v, ok := propString(props[propAlign]); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "flex-start", "start", "left", "top":
			s.align = alignFlexStart
		case "flex-end", "end", "right", "bottom":
			s.align = alignFlexEnd
		case "center":
			s.align = alignCenter
		case "baseline":
			s.align = alignBaseline
		default:
			s.align = alignStretch
		}
	}
	if v, ok := propString(props[propAlignContent]); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "flex-start", "start":
			s.alignContent = contentFlexStart
		case "flex-end", "end":
			s.alignContent = contentFlexEnd
		case "center":
			s.alignContent = contentCenter
		case "space-between":
			s.alignContent = contentSpaceBetween
		case "space-around":
			s.alignContent = contentSpaceAround
		default:
			s.alignContent = contentStretch
		}
	}
	if v, ok := propNum(props[propGap]); ok && v >= 0 {
		s.gap = float32(v)
	}
	if v, ok := propNum(props[propRowGap]); ok && v >= 0 {
		s.rowGap = float32(v)
	}
	if v, ok := propNum(props[propColumnGap]); ok && v >= 0 {
		s.columnGap = float32(v)
	}
	return s
}

// overlayPseudoInto 把单个伪状态子表覆盖进 dst（原地）。子表在 host 展平后是
// props[pseudoKey] 的 JSON 串；展开后覆盖同名普通属性。找不到/解析失败则无操作。
func overlayPseudoInto(dst map[string]any, pseudoKey string) {
	raw, ok := dst[pseudoKey]
	if !ok {
		return
	}
	var obj map[string]any
	switch x := raw.(type) {
	case string:
		if err := json.Unmarshal([]byte(x), &obj); err != nil {
			return
		}
	case map[string]any:
		obj = x
	default:
		return
	}
	for k, v := range obj {
		switch x := v.(type) {
		case string, float64, bool:
			dst[k] = x
		}
	}
}

// isDisabledProp 判断节点自身 disabled 属性。兼容 bool 与字符串 "true"/"1"
// （与 Rust style::is_disabled 语义一致）。
func isDisabledProp(props map[string]any) bool {
	v, ok := props["disabled"]
	if !ok {
		return false
	}
	switch x := v.(type) {
	case bool:
		return x
	case string:
		s := strings.ToLower(strings.TrimSpace(x))
		return s == "true" || s == "1"
	default:
		return false
	}
}

// applyPseudoStyle 按当前状态把伪状态子表覆盖进 props 的副本（headless 验证用）。
// host 展平后 props 含 "&:hover"/"&:focus"/"&:active"/"&:disabled" 的 JSON 串；
// 本函数展开子表并覆盖同名普通属性，语义与 Rust 的 style::apply_pseudo_state 对齐。
//
// state 是显式指定的交互伪状态："hover"/"focus"/"active"（"" 表示无交互态）；
// "disabled" 也可显式指定。此外节点自身 disabled 为真时，&:disabled 子表总会
// 在最后叠加（优先级最高，盖过交互态）——与 Rust「disabled 由节点属性驱动、
// 优先级最高」完全一致。Skia 无真实鼠标/焦点事件，此函数供测试/特殊宿主使用，
// 不改动入参。
func applyPseudoStyle(props map[string]any, state string) map[string]any {
	out := make(map[string]any, len(props))
	for k, v := range props {
		out[k] = v
	}
	// 显式交互态（host 已把 $: 规整为 &:）。
	switch state {
	case "hover":
		overlayPseudoInto(out, "&:hover")
	case "focus":
		overlayPseudoInto(out, "&:focus")
	case "active":
		overlayPseudoInto(out, "&:active")
	case "disabled":
		overlayPseudoInto(out, "&:disabled")
	}
	// 禁用由节点自身属性驱动，优先级最高，最后叠加。
	if isDisabledProp(props) {
		overlayPseudoInto(out, "&:disabled")
	}
	return out
}

// propNumAuto 取 inset：数值或 px；"auto"/缺省返回 NaN。
func propNumAuto(v any) float32 {
	if v == nil {
		return float32(math.NaN())
	}
	if s, ok := propString(v); ok && strings.EqualFold(strings.TrimSpace(s), "auto") {
		return float32(math.NaN())
	}
	if n, ok := propNum(v); ok {
		return float32(n)
	}
	return float32(math.NaN())
}

// parseTransform 解析 transform 字符串，支持 translate(x,y) / translateX/Y /
// scale(s) / scale(sx,sy) / scaleX(x) / scaleY(y) / rotate。
func parseTransform(s string) transformSpec {
	t := transformSpec{scale: 1, scaleX: 1, scaleY: 1}
	low := strings.ToLower(s)
	// translate(10px, -4px)
	if i := strings.Index(low, "translate("); i >= 0 {
		if j := strings.Index(s[i:], ")"); j > 0 {
			inner := s[i+len("translate(") : i+j]
			parts := strings.Split(inner, ",")
			if len(parts) >= 1 {
				if v, ok := propNum(parts[0]); ok {
					t.translateX = float32(v)
				}
			}
			if len(parts) >= 2 {
				if v, ok := propNum(parts[1]); ok {
					t.translateY = float32(v)
				}
			}
		}
	}
	if i := strings.Index(low, "translatex("); i >= 0 {
		if j := strings.Index(s[i:], ")"); j > 0 {
			if v, ok := propNum(s[i+len("translatex(") : i+j]); ok {
				t.translateX = float32(v)
			}
		}
	}
	if i := strings.Index(low, "translatey("); i >= 0 {
		if j := strings.Index(s[i:], ")"); j > 0 {
			if v, ok := propNum(s[i+len("translatey(") : i+j]); ok {
				t.translateY = float32(v)
			}
		}
	}
	if i := strings.Index(low, "scale("); i >= 0 {
		if j := strings.Index(s[i:], ")"); j > 0 {
			inner := s[i+len("scale(") : i+j]
			parts := strings.Split(inner, ",")
			if v, ok := propNum(parts[0]); ok && v > 0 {
				t.scale = float32(v)
			}
			// CSS scale(sx, sy) 双参数：第二参数落到 scaleY。
			if len(parts) >= 2 {
				if v, ok := propNum(parts[1]); ok && v > 0 {
					t.scaleY = float32(v) / t.scale
				}
			}
		}
	}
	// RN transform:[{scaleX:x}] / [{scaleY:y}]，非等比缩放。
	if i := strings.Index(low, "scalex("); i >= 0 {
		if j := strings.Index(s[i:], ")"); j > 0 {
			if v, ok := propNum(s[i+len("scalex(") : i+j]); ok {
				t.scaleX = float32(v)
			}
		}
	}
	if i := strings.Index(low, "scaley("); i >= 0 {
		if j := strings.Index(s[i:], ")"); j > 0 {
			if v, ok := propNum(s[i+len("scaley(") : i+j]); ok {
				t.scaleY = float32(v)
			}
		}
	}
	if i := strings.Index(low, "rotate("); i >= 0 {
		if j := strings.Index(s[i:], ")"); j > 0 {
			t.rotate = parseAngle(s[i+len("rotate(") : i+j])
		}
	}
	return t
}

// parseAngle 解析 CSS/RN 角度：deg（默认）、rad、turn，返回度数。
// RN 的 transform rotate 用字符串 '180deg'，动画插值后的 to_prop 亦走此路径。
func parseAngle(v string) float32 {
	v = strings.TrimSpace(strings.ToLower(v))
	unit := "deg"
	for _, u := range []string{"deg", "rad", "turn"} {
		if strings.HasSuffix(v, u) {
			unit = u
			v = strings.TrimSpace(v[:len(v)-len(u)])
			break
		}
	}
	n, err := strconv.ParseFloat(v, 64)
	if err != nil {
		return 0
	}
	switch unit {
	case "rad":
		return float32(n * 180 / math.Pi)
	case "turn":
		return float32(n * 360)
	default:
		return float32(n)
	}
}

// parseBoxShadow 解析 "offsetX offsetY blur spread color"（spread 与 color 可省略）。
func parseBoxShadow(s string) (boxShadow, bool) {
	fields := strings.Fields(strings.TrimSpace(s))
	if len(fields) < 2 {
		return boxShadow{}, false
	}
	nums := make([]float32, 0, 4)
	colorStr := ""
	for _, f := range fields {
		if strings.Contains(f, "(") || strings.HasPrefix(f, "#") || isNamedColor(f) {
			colorStr = strings.TrimSuffix(strings.Join(append([]string{f}, fields[len(nums)+1:]...), " "), "")
			break
		}
		v, ok := propNum(f)
		if !ok {
			break
		}
		nums = append(nums, float32(v))
	}
	if len(nums) < 2 {
		return boxShadow{}, false
	}
	sh := boxShadow{offsetX: nums[0], offsetY: nums[1]}
	if len(nums) >= 3 {
		sh.blur = nums[2]
	}
	if len(nums) >= 4 {
		sh.spread = nums[3]
	}
	sh.color = argb(90, 0, 0, 0) // 默认半透明黑
	if colorStr != "" {
		if c, ok := parseColor(colorStr); ok {
			sh.color = c
		}
	}
	return sh, true
}

// rnShadowFromProps 把 RN 拆分阴影属性合成 boxShadow。
// 语义对齐 React Native View shadow props：
//
//	shadowColor → 颜色（含 alpha 基线）；shadowOpacity(0..1) → alpha；
//	shadowOffset{x,y} → offsetX/Y；shadowRadius → blur。
//
// 至少需要 offset 或 radius 之一才视为声明了阴影（RN 中 shadowOpacity 单独不给
// 一般不显示阴影）。spread 恒为 0（RN 无 spread 概念）。
func rnShadowFromProps(props map[string]any) (boxShadow, bool) {
	ox, hasX := propNum(props[propShadowOffsetX])
	oy, hasY := propNum(props[propShadowOffsetY])
	radius, hasRadius := propNum(props[propShadowRadius])
	opacity, hasOpacity := propNum(props[propShadowOpacity])
	if !hasX && !hasY && !hasRadius {
		return boxShadow{}, false
	}
	sh := boxShadow{}
	if hasX {
		sh.offsetX = float32(ox)
	}
	if hasY {
		sh.offsetY = float32(oy)
	}
	if hasRadius {
		sh.blur = float32(radius)
	}
	// 默认色：RN 默认 black；alpha 默认 1（有 shadowOpacity 时用它）。
	sh.color = argb(255, 0, 0, 0)
	if v, ok := propString(props[propShadowColor]); ok {
		if c, ok := parseColor(v); ok {
			sh.color = c
		}
	}
	if hasOpacity {
		a := int(opacity * 255)
		if a < 0 {
			a = 0
		} else if a > 255 {
			a = 255
		}
		// 保留原色 RGB，仅替换 alpha（对齐 RN shadowOpacity 与色分离语义）。
		sh.color = argb(uint32(a), (sh.color>>16)&0xff, (sh.color>>8)&0xff, sh.color&0xff)
	}
	return sh, true
}

func isNamedColor(s string) bool {
	_, ok := namedColors[strings.ToLower(strings.TrimSpace(s))]
	return ok
}

// splitTransitionSegments 按顶层逗号切分 transition 声明，跳过 spring(...) 内的
// 逗号——spring(180,18) 是一个整体 token，不能被误切成两段。
func splitTransitionSegments(s string) []string {
	var out []string
	start, depth := 0, 0
	for i, r := range s {
		switch r {
		case '(':
			depth++
		case ')':
			if depth > 0 {
				depth--
			}
		case ',':
			if depth == 0 {
				out = append(out, s[start:i])
				start = i + 1
			}
		}
	}
	out = append(out, s[start:])
	return out
}

// parseTransition 解析 CSS 风格 transition 声明（顶层逗号分隔多段）。
// 除既有 duration + easing 外，支持 apple spring：`opacity spring(snappy)` /
// `width spring(180,18,1)`。spring 段无需 duration（物理时长由参数决定）。
func parseTransition(s string) []transitionItem {
	var out []transitionItem
	for _, seg := range splitTransitionSegments(s) {
		seg = strings.TrimSpace(seg)
		if seg == "" || strings.EqualFold(seg, "none") {
			continue
		}
		it := transitionItem{}
		for _, tok := range strings.Fields(seg) {
			t := strings.ToLower(tok)
			switch {
			case strings.HasPrefix(t, "spring"):
				// spring / spring(...) / spring(k,c,m)：交给 Core 统一解析。
				if spec, ok := scene.ParseSpring(t); ok {
					it.spring = spec
				}
			case t == "snappy" || t == "smooth" || t == "bouncy":
				if spec, ok := scene.SpringPreset(t); ok {
					it.spring = spec
				}
			case strings.HasSuffix(t, "ms"):
				if v, err := strconv.ParseFloat(strings.TrimSuffix(t, "ms"), 32); err == nil {
					it.duration = float32(v)
				}
			case strings.HasSuffix(t, "s"):
				if v, err := strconv.ParseFloat(strings.TrimSuffix(t, "s"), 32); err == nil {
					it.duration = float32(v * 1000)
				}
			case t == "linear":
				it.easing = easeLinear
			case t == "ease-in":
				it.easing = easeIn
			case t == "ease-out":
				it.easing = easeOut
			case t == "ease-in-out":
				it.easing = easeInOut
			case t == "ease":
				it.easing = easeDefault
			default:
				// 首个非关键字 token 视为属性名（支持 all）。
				if it.property == "" {
					it.property = t
				}
			}
		}
		validSpring := it.spring.Valid()
		if it.property != "" && (it.duration > 0 || validSpring) {
			if validSpring {
				// spring 用物理时长，清零 duration 以免误导；采样走 scene。
				it.duration = 0
			}
			out = append(out, it)
		}
	}
	return out
}

// propString 从 any 取字符串：接受 string 或常见标量，回退 false。
func propString(v any) (string, bool) {
	if v == nil {
		return "", false
	}
	switch x := v.(type) {
	case string:
		return x, true
	case int, int64, float64, bool:
		return fmt.Sprint(x), true
	default:
		return "", false
	}
}

// propNum 从 any 取数值：整数/浮点，或带 px 后缀的字符串。
func propNum(v any) (float64, bool) {
	switch x := v.(type) {
	case int:
		return float64(x), true
	case int64:
		return float64(x), true
	case float64:
		return x, true
	case float32:
		return float64(x), true
	case string:
		t := strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(x), "px"))
		f, err := strconv.ParseFloat(t, 64)
		return f, err == nil
	default:
		return 0, false
	}
}

// hasStrikethrough 解析 text-decoration / text-decoration-line（CSS 简写与长手），
// 判断文本是否带删除线。大小写不敏感，值可含空格分隔多值（underline line-through）。
// RN 的 textDecorationLine:"line-through" 与 Web 标准等价。
func hasStrikethrough(props map[string]any) bool {
	for _, key := range []string{propTextDecoration, propTextDecorationLine} {
		v, ok := propString(props[key])
		if !ok {
			continue
		}
		for _, tok := range strings.Fields(strings.ToLower(v)) {
			if tok == "line-through" {
				return true
			}
		}
	}
	return false
}

// propPercent 解析 "33.3%" 形式的百分比，返回百分数值（33.3，非 0..1）。
// 非字符串、或不带 % 后缀的值返回 false。
func propPercent(v any) (float64, bool) {
	s, ok := v.(string)
	if !ok {
		return 0, false
	}
	t := strings.TrimSpace(s)
	if !strings.HasSuffix(t, "%") {
		return 0, false
	}
	f, err := strconv.ParseFloat(strings.TrimSuffix(t, "%"), 64)
	return f, err == nil
}

// parseColor 解析 #rgb/#rrggbb/#aarrggbb/#rrggbbaa/rgb()/rgba()/命名色 为 ARGB uint32。
func parseColor(s string) (uint32, bool) {
	s = strings.TrimSpace(strings.ToLower(s))
	if named, ok := namedColors[s]; ok {
		return named, true
	}
	if strings.HasPrefix(s, "#") {
		h := s[1:]
		switch len(h) {
		case 3:
			r, _ := strconv.ParseUint(string(h[0])+string(h[0]), 16, 8)
			g, _ := strconv.ParseUint(string(h[1])+string(h[1]), 16, 8)
			b, _ := strconv.ParseUint(string(h[2])+string(h[2]), 16, 8)
			return argb(255, uint32(r), uint32(g), uint32(b)), true
		case 6:
			v, err := strconv.ParseUint(h, 16, 32)
			if err == nil {
				return argb(255, uint32(v>>16&0xff), uint32(v>>8&0xff), uint32(v&0xff)), true
			}
		case 8:
			v, err := strconv.ParseUint(h, 16, 32)
			if err == nil {
				// CSS #rrggbbaa：末两位是 alpha；兼容旧 AARRGGBB（首两位非 0 时按旧式）。
				r := uint32(v >> 24 & 0xff)
				g := uint32(v >> 16 & 0xff)
				b := uint32(v >> 8 & 0xff)
				a := uint32(v & 0xff)
				if a == 0 {
					a = 255
				} // 避免旧式 #rrggbbaa 里 alpha=00 被误判；调用方通常传非 0
				return argb(a, r, g, b), true
			}
		}
	}
	if strings.HasPrefix(s, "rgba(") && strings.HasSuffix(s, ")") {
		parts := strings.Split(strings.TrimSuffix(strings.TrimPrefix(s, "rgba("), ")"), ",")
		if len(parts) == 4 {
			r, e1 := strconv.ParseUint(strings.TrimSpace(parts[0]), 10, 8)
			g, e2 := strconv.ParseUint(strings.TrimSpace(parts[1]), 10, 8)
			b, e3 := strconv.ParseUint(strings.TrimSpace(parts[2]), 10, 8)
			a, e4 := strconv.ParseFloat(strings.TrimSpace(parts[3]), 32)
			if e1 == nil && e2 == nil && e3 == nil && e4 == nil {
				av := uint32(a * 255)
				if a > 1 {
					av = uint32(a)
				}
				return argb(av, uint32(r), uint32(g), uint32(b)), true
			}
		}
	}
	if strings.HasPrefix(s, "rgb(") && strings.HasSuffix(s, ")") {
		parts := strings.Split(strings.TrimSuffix(strings.TrimPrefix(s, "rgb("), ")"), ",")
		if len(parts) == 3 {
			r, e1 := strconv.ParseUint(strings.TrimSpace(parts[0]), 10, 8)
			g, e2 := strconv.ParseUint(strings.TrimSpace(parts[1]), 10, 8)
			b, e3 := strconv.ParseUint(strings.TrimSpace(parts[2]), 10, 8)
			if e1 == nil && e2 == nil && e3 == nil {
				return argb(255, uint32(r), uint32(g), uint32(b)), true
			}
		}
	}
	return 0, false
}

func argb(a, r, g, b uint32) uint32 {
	return a<<24 | r<<16 | g<<8 | b
}

var namedColors = map[string]uint32{
	"black": argb(255, 0, 0, 0), "white": argb(255, 255, 255, 255),
	"red": argb(255, 220, 40, 40), "green": argb(255, 40, 180, 60),
	"blue": argb(255, 40, 90, 220), "gray": argb(255, 128, 128, 128),
	"grey": argb(255, 128, 128, 128), "yellow": argb(255, 230, 200, 40),
}

// easingValue 把缓动进度 t（0..1）映射为插值权重。
func easingValue(e easing, t float32) float32 {
	if t < 0 {
		t = 0
	} else if t > 1 {
		t = 1
	}
	switch e {
	case easeLinear:
		return t
	case easeIn:
		return t * t * t
	case easeOut:
		return 1 - (1-t)*(1-t)*(1-t)
	case easeInOut:
		if t < 0.5 {
			return 4 * t * t * t
		}
		return 1 - float32(math.Pow(float64(-2*t+2), 3)/2)
	default: // ease
		// cubic-bezier(.25,.1,.25,1) 的近似
		return t * t * (3 - 2*t)
	}
}

// cssWeightBold 判断字重值是否按粗体渲染：接收 "weight" / "font-weight" 属性值，
// "bold" 与 >=600 的数值（100..900，含 "600" 字符串）为粗体；其余（normal/400 等）常规。
// 与 Web 端 font-weight 数值语义对齐，补齐桌面端只认 "bold"/"700" 的缺口。
func cssWeightBold(v string) bool {
	t := strings.TrimSpace(strings.ToLower(v))
	if t == "bold" || t == "bolder" {
		return true
	}
	if n, ok := propNum(t); ok {
		return n >= 600
	}
	return false
}

// weightIsBoldFromProps 检查 props 里的 font-weight 与 weight 两个键（后者是
// 本仓库历史约定，前者与 Web/CSS 对齐）；font-weight 优先。
func weightIsBoldFromProps(props map[string]any) bool {
	if props == nil {
		return false
	}
	if v, ok := propString(props[propFontWeight]); ok && strings.TrimSpace(v) != "" {
		return cssWeightBold(v)
	}
	if v, ok := propString(props[propWeight]); ok && strings.TrimSpace(v) != "" {
		return cssWeightBold(v)
	}
	return false
}

// textAlignOf 把 text-align 值映射为对齐方式：0=left/start（默认）、1=center、2=right/end。
// 未知值回落 left（与 CSS 兼容行为一致）。
func textAlignOf(v string) int {
	switch strings.ToLower(strings.TrimSpace(v)) {
	case "center":
		return 1
	case "right", "end":
		return 2
	default:
		return 0
	}
}

// lineHeightOf 解析 line-height：无单位数值（<4，如 1.5）按字号倍数；
// 带 px 的数值（>=4，如 24 或 "24px"）按绝对像素。返回（倍数, 像素），
// 未设置时返回 (0, 0)。解析失败静默回退（与其它属性的容错原则一致）。
func lineHeightOf(v string) (factor, px float32) {
	n, ok := propNum(v)
	if !ok || n <= 0 {
		return 0, 0
	}
	if n < 4 {
		return float32(n), 0
	}
	return 0, float32(n)
}

// collapseWhitespace 按 CSS white-space:normal 语义折叠空白：连续空白折叠成
// 单个空格，并去掉首尾空白。折叠语义是 CSS 的默认值（normal）——JSX 源码里
// 元素间的缩进换行在浏览器端天然不可见，桌面端也必须同样折叠，否则换行符
// 会被当作缺字形的可见字符画成方块。编辑器/终端等需要原样空白的组件显式
// 声明 white-space="pre"，不受影响。
func collapseWhitespace(text string) string {
	return strings.Join(strings.Fields(text), " ")
}

// whiteSpaceCollapses 报告 white-space 值是否启用空白折叠语义。
// CSS 语义：默认（未设置）与 normal/nowrap 折叠；pre/pre-wrap/break-spaces 保留。
func whiteSpaceCollapses(v string) bool {
	switch strings.ToLower(strings.TrimSpace(v)) {
	case "pre", "pre-wrap", "break-spaces":
		return false
	default:
		return true
	}
}

// pointerEventsNone 报告节点是否声明 pointer-events:none（CSS 语义：该节点自身
// 不作为鼠标目标，但仍参与绘制；后代节点不受影响、仍可命中——与 Web 一致）。
func pointerEventsNone(props map[string]any) bool {
	if props == nil {
		return false
	}
	v, ok := propString(props[propPointerEvent])
	if !ok {
		return false
	}
	return strings.EqualFold(strings.TrimSpace(v), "none")
}

// cursorOf 取节点 cursor 属性值（空串=默认箭头，由窗口层决定具体形状）。
func cursorOf(props map[string]any) string {
	if props == nil {
		return ""
	}
	v, _ := propString(props[propCursor])
	return strings.TrimSpace(v)
}
