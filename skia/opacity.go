package skia

import (
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// applyGroupOpacity 实现 CSS opacity 的组语义：祖先的 opacity 作用于整棵子树。
//
// 背景：Skia 后端原本把 opacity 只当作"节点自身绘制 alpha"——paintElement 读
// parseStyle().opacity 设 paint alpha，paintText/border 甚至完全不读。这不符合
// CSS opacity（作用于元素及其子树作为整体的语义），导致 router 把 opacity 写在
// 稳定包装节点（无背景 div）时，子树页面完全拿不到透明度，桌面端 fade 失效。
//
// 做法：绘制前遍历整棵树，把每个节点的有效 alpha = 祖先累积 × 自身 opacity
// 写回节点 Props["opacity"]（与 Animator.apply 的"临时写 props + 恢复"同构），
// 绘制后由返回的 restore 恢复宿主原值，绝不污染场景树。这样所有读
// parseStyle().opacity 的绘制路径（背景/渐变/背景图/图片/video/边框）自动继承；
// paintText/paintRichText 单独补读 opacity（见 paint.go）。
//
// 注意：调用方须保证在 Animator/animation 覆盖之后调用（读到动画后的 opacity），
// 且在帧缓存签名计算之后调用（临时值不进入缓存签名）。
func applyGroupOpacity(root *gxscene.Node) func() {
	if root == nil {
		return func() {}
	}
	type saved struct {
		n   *gxscene.Node
		old any
		had bool
	}
	var savedVals []saved
	var walk func(n *gxscene.Node, parentAlpha float64)
	walk = func(n *gxscene.Node, parentAlpha float64) {
		if n == nil {
			return
		}
		alpha := parentAlpha
		if n.Props != nil {
			if v, ok := propNum(n.Props[propOpacity]); ok {
				alpha = parentAlpha * clamp01(v)
			}
		} else {
			n.Props = map[string]any{}
		}
		// 无论节点原本是否声明 opacity，都写入累积值，让子树每个绘制节点
		// 都能从自身 parseStyle().opacity 读到正确的组透明度。
		old, had := n.Props[propOpacity]
		n.Props[propOpacity] = alpha
		savedVals = append(savedVals, saved{n, old, had})
		for _, c := range n.Children {
			walk(c, alpha)
		}
	}
	walk(root, 1)
	return func() {
		for _, s := range savedVals {
			if s.had {
				s.n.Props[propOpacity] = s.old
			} else {
				delete(s.n.Props, propOpacity)
			}
		}
	}
}

func clamp01(v float64) float64 {
	if v < 0 {
		return 0
	}
	if v > 1 {
		return 1
	}
	return v
}
