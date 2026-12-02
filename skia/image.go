package skia

// img 原语：把 <img src> 解码为 Skia Image 并按 object-fit 绘制到布局盒。
// src 解析复用核心 runtime/imgutil（data URI / 本地路径 / http），因此两端
// 图片来源语义完全一致。解码结果按 src 缓存，避免每帧重复解码——响应式重绘
// 时同一张图只解码一次。

import (
	"image"
	"image/draw"
	"math"
	"strconv"
	"strings"
	"sync"

	sk "github.com/gox-projects/gox-backend/third_party/skia/compat"
	"github.com/robertpanvip/gox-core/runtime/imgutil"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// imageCache 进程级缓存：src → *sk.Image。Skia Image 是 immutable 可共享的。
// 用 Unref 需要谨慎，这里让缓存常驻（后端生命周期内图片集合有限）。
var imageCache sync.Map // map[string]sk.Image

func loadSkImage(src string) (sk.Image, bool) {
	if v, ok := imageCache.Load(src); ok {
		return v.(sk.Image), true
	}
	img, err := imgutil.Resolve(src)
	if err != nil {
		return sk.Image{}, false
	}
	si := skImageFromGo(img)
	if si.IsNil() {
		return sk.Image{}, false
	}
	imageCache.Store(src, si)
	return si, true
}

// skImageFromGo 把 image.Image 转成 premultiplied RGBA8888 的 sk.Image。
func skImageFromGo(img image.Image) sk.Image {
	b := img.Bounds()
	w, h := b.Dx(), b.Dy()
	if w <= 0 || h <= 0 {
		return sk.Image{}
	}
	rgba := image.NewRGBA(image.Rect(0, 0, w, h))
	draw.Draw(rgba, rgba.Bounds(), img, b.Min, draw.Src)
	// Skia RGBA_8888 期望 premultiplied alpha。
	premulRGBA(rgba.Pix)
	rowBytes := rgba.Stride
	info := sk.NewImageInfo().
		MakeWH(int32(w), int32(h)).
		MakeColorType(sk.ColorTypeRGBA_8888).
		MakeAlphaType(sk.AlphaTypePremul)
	data := sk.DataMakeWithCopy(rgba.Pix, uint32(len(rgba.Pix)))
	return sk.ImagesRasterFromData(info, data, uint32(rowBytes))
}

// premulRGBA 就地做 alpha 预乘：c' = c * a / 255。
func premulRGBA(px []byte) {
	for i := 0; i+3 < len(px); i += 4 {
		a := uint16(px[i+3])
		px[i] = uint8((uint16(px[i]) * a) / 255)
		px[i+1] = uint8((uint16(px[i+1]) * a) / 255)
		px[i+2] = uint8((uint16(px[i+2]) * a) / 255)
	}
}

// objectFit 决定图片如何映射进布局盒；对应 CSS object-fit 的常用值。
type objectFit int

const (
	fitFill    objectFit = iota // 拉伸铺满（默认，等同无 object-fit）
	fitContain                  // 等比缩放完整放入，留白
	fitCover                    // 等比缩放铺满，溢出裁剪
)

func parseObjectFit(s string) objectFit {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "contain":
		return fitContain
	case "cover":
		return fitCover
	default:
		return fitFill
	}
}

// imageDstRect 按 object-fit 计算绘制目标矩形。
func imageDstRect(box layoutBox, iw, ih int, fit objectFit) sk.Rect {
	bx, by, bw, bh := box.X, box.Y, box.W, maxF(box.H, 1)
	if iw <= 0 || ih <= 0 {
		return sk.RectMakeXYWH(bx, by, bw, bh)
	}
	if fit == fitFill {
		return sk.RectMakeXYWH(bx, by, bw, bh)
	}
	ar := float32(iw) / float32(ih)
	bar := bw / bh
	switch fit {
	case fitContain:
		if ar > bar { // 图更宽：按宽适配
			h := bw / ar
			return sk.RectMakeXYWH(bx, by+(bh-h)/2, bw, h)
		}
		w := bh * ar
		return sk.RectMakeXYWH(bx+(bw-w)/2, by, w, bh)
	case fitCover:
		if ar > bar { // 图更宽：按高铺满，裁剪左右
			w := bh * ar
			return sk.RectMakeXYWH(bx+(bw-w)/2, by, w, bh)
		}
		h := bw / ar
		return sk.RectMakeXYWH(bx, by+(bh-h)/2, bw, h)
	}
	return sk.RectMakeXYWH(bx, by, bw, bh)
}

// radiusFromProp 读取 border-radius（数字或 "8px"）。
func radiusFromProp(s string) float32 {
	s = strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(s), "px"))
	v, err := strconv.ParseFloat(s, 32)
	if err != nil || v < 0 {
		return 0
	}
	return float32(v)
}

// paintImage 画一张图到布局盒，支持 object-fit 与圆角裁剪。
func paintImage(p *painter, n *gxscene.Node, box layoutBox, src string, s style) {
	img, ok := loadSkImage(src)
	if !ok {
		return
	}
	fit := fitFill
	if v, _ := n.Props["object-fit"].(string); v != "" {
		fit = parseObjectFit(v)
	}
	radius := s.radius
	if v, _ := n.Props["border-radius"].(string); v != "" {
		if r := radiusFromProp(v); r > 0 {
			radius = r
		}
	}
	dst := imageDstRect(box, int(img.Width()), int(img.Height()), fit)
	needClip := radius > 0
	if needClip {
		p.canvas.Save()
		r := radiusClamp(radius, box.W, maxF(box.H, 1))
		path := sk.NewPath()
		path.AddRoundRect1(sk.RectMakeXYWH(box.X, box.Y, box.W, maxF(box.H, 1)), r, r, sk.PathDirectionCW)
		p.canvas.ClipPath(path, sk.ClipOpIntersect, true)
	}
	paint := sk.NewPaint()
	paint.SetAntiAlias(true)
	alpha := s.opacity
	if alpha <= 0 || alpha > 1 {
		alpha = 1
	}
	paint.SetAlpha(uint32(alpha * 255))
	srcRect := sk.RectMakeWH(float32(img.Width()), float32(img.Height()))
	sampling := sk.NewSamplingOptions()
	p.canvas.DrawImageRect(img, srcRect, dst, sampling, paint, sk.CanvasSrcRectConstraintStrict)
	paint.Delete()
	if needClip {
		p.canvas.Restore()
	}
	*p.log = append(*p.log, DrawOp{Kind: "image", Name: n.Kind, X: box.X, Y: box.Y, W: box.W, H: box.H})
}

// bgTileSize 按 background-size 计算单个平铺单元在容器 (bw,bh) 内的绘制尺寸。
// 返回 (tw,th)；某个维度为 0 表示该维度用图片的原始像素尺寸（auto）。
func bgTileSize(sz bgSize, bw, bh, iw, ih float32) (float32, float32) {
	if iw <= 0 || ih <= 0 {
		return 0, 0
	}
	switch sz.kind {
	case bgSizeCover:
		scale := maxF(bw/iw, bh/ih)
		return iw * scale, ih * scale
	case bgSizeContain:
		scale := minF(bw/iw, bh/ih)
		return iw * scale, ih * scale
	case bgSizeLength:
		tw, th := sz.w, sz.h
		if th <= 0 { // 单值：高度按原图比例（auto）
			if tw > 0 {
				th = tw * ih / iw
			} else {
				tw, th = iw, ih
			}
		}
		if tw <= 0 {
			tw = iw
		}
		return tw, th
	case bgSizePercent:
		tw, th := bw*sz.w, bh*sz.h
		if sz.h <= 0 { // 单值百分比：高度按比例
			if sz.w > 0 {
				th = tw * ih / iw
			} else {
				tw, th = iw, ih
			}
		}
		return tw, th
	default: // auto
		return iw, ih
	}
}

// bgOrigin 按 background-position 计算首个平铺单元的左上角偏移。
// 百分比定位语义：offset = (容器尺寸 - 单元尺寸) × 百分比；长度定位直接用值。
func bgOrigin(pos bgPosValue, container, tile float32) float32 {
	if pos.unit == bgPosPct {
		return (container - tile) * pos.v
	}
	return pos.v
}

// paintBackgroundImage 画 CSS 背景图（background-image + size/position/repeat）。
// 画在纯色背景之上、渐变与内容之下；圆角裁剪到 box；opacity 作用于整体 alpha。
func paintBackgroundImage(p *painter, box layoutBox, bi backgroundImage, radius, opacity float32) {
	if bi.src == "" {
		return
	}
	img, ok := loadSkImage(bi.src)
	if !ok {
		return
	}
	iw, ih := float32(img.Width()), float32(img.Height())
	if iw <= 0 || ih <= 0 {
		return
	}
	bw := box.W
	bh := maxF(box.H, 1)
	tw, th := bgTileSize(bi.size, bw, bh, iw, ih)
	if tw <= 0 || th <= 0 {
		return
	}
	ox := bgOrigin(bi.pos.x, bw, tw)
	oy := bgOrigin(bi.pos.y, bh, th)

	// 圆角裁剪路径（与 paintImage 同口径）。
	r := radiusClamp(radius, bw, bh)
	needClip := r > 0

	// 计算平铺的起止下标。no-repeat 只画一个；repeat-x 仅水平平铺；repeat-y 仅垂直。
	xFrom, xTo := 0, 0
	yFrom, yTo := 0, 0
	switch bi.repeat {
	case bgRepeatNone:
		xFrom, xTo, yFrom, yTo = 0, 0, 0, 0
	case bgRepeatX:
		xFrom, xTo = tileRange(ox, tw, bw)
		yFrom, yTo = 0, 0
	case bgRepeatY:
		xFrom, xTo = 0, 0
		yFrom, yTo = tileRange(oy, th, bh)
	default: // tile 双轴
		xFrom, xTo = tileRange(ox, tw, bw)
		yFrom, yTo = tileRange(oy, th, bh)
	}

	if needClip {
		p.canvas.Save()
		path := sk.NewPath()
		path.AddRoundRect1(sk.RectMakeXYWH(box.X, box.Y, bw, bh), r, r, sk.PathDirectionCW)
		p.canvas.ClipPath(path, sk.ClipOpIntersect, true)
	}
	paint := sk.NewPaint()
	paint.SetAntiAlias(true)
	alpha := opacity
	if alpha <= 0 || alpha > 1 {
		alpha = 1
	}
	paint.SetAlpha(uint32(alpha * 255))
	srcRect := sk.RectMakeWH(iw, ih)
	sampling := sk.NewSamplingOptions()
	for xi := xFrom; xi <= xTo; xi++ {
		for yi := yFrom; yi <= yTo; yi++ {
			dx := box.X + ox + float32(xi)*tw
			dy := box.Y + oy + float32(yi)*th
			dst := sk.RectMakeXYWH(dx, dy, tw, th)
			p.canvas.DrawImageRect(img, srcRect, dst, sampling, paint, sk.CanvasSrcRectConstraintStrict)
		}
	}
	paint.Delete()
	if needClip {
		p.canvas.Restore()
	}
	*p.log = append(*p.log, DrawOp{Kind: "bg-image", Name: "div", X: box.X, Y: box.Y, W: bw, H: bh})
}

// tileRange 返回覆盖容器所需的平铺下标区间（含负值，保证左上角有图可裁）。
func tileRange(origin, tile, container float32) (int, int) {
	if tile <= 0 {
		return 0, 0
	}
	from := int(math.Floor(float64(-origin / tile)))
	to := int(math.Ceil(float64((container - origin) / tile)))
	// 防呆：限制平铺数量，避免 1px 图在超大容器上爆量绘制。
	const maxTiles = 512
	if from < -maxTiles {
		from = -maxTiles
	}
	if to > maxTiles {
		to = maxTiles
	}
	return from, to
}
