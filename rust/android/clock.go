//go:build android

package androidbackend

import (
	"sync"
	"sync/atomic"
	"time"

	"github.com/robertpanvip/gox-core/runtime/scheduler"
)

// PaintClock 把 Kotlin 宿主的 Choreographer 帧回调（vsync 驱动）适配为
// scheduler.FrameClock。迁移后不再经 x/mobile 的 a.Send(paint.Event{})——
// send 回调由装配层注入为 JNI upcall：请求 Kotlin Choreographer.postFrameCallback，
// 下一 vsync 回调里调 Go 的 onPaintTick → OnPaint。
//
// RequestFrame：置 pending 并触发一次 send()（CAS 去重，高频 Signal 更新不
// 堆积）；onPaintTick 到达时调用 emit() 派发 OnFrame → FrameScheduler 的 dirty
// 门控决定是否真正绘制（无变化零绘制）。动画续帧：drawNowErr 内的 RAF
// scheduleRAFNext → Scheduler.RequestFrame → 本时钟再次触发 send()，形成
// 严格 vsync 对齐的动画循环——这是迁移的核心收益（取代伪 vsync）。
type PaintClock struct {
	send    func() // 发送 paint.Event 的回调（由 main 注入 a.Send 包装）
	pending atomic.Bool

	mu      sync.Mutex
	fn      func(scheduler.FrameTime)
	last    time.Duration
	frameID uint64
}

func NewPaintClock(send func()) *PaintClock {
	return &PaintClock{send: send}
}

// SetSend 注入/替换 paint.Event 发送回调（装配层拿到 App 后才能提供 a.Send）。
func (c *PaintClock) SetSend(fn func()) {
	c.mu.Lock()
	c.send = fn
	c.mu.Unlock()
}

func (c *PaintClock) Now() time.Duration {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.last
}

func (c *PaintClock) OnFrame(fn func(scheduler.FrameTime)) {
	c.mu.Lock()
	c.fn = fn
	c.mu.Unlock()
}

// RequestFrame 置 pending 并 Send 一次 paint.Event；pending 已置位时不再发送
// （已排队的事件到达时会带走本次变更——Scheduler 读 dirty 而非 pending）。
func (c *PaintClock) RequestFrame() {
	if c.pending.Swap(true) {
		return
	}
	if c.send != nil {
		c.send()
	}
}

func (c *PaintClock) CancelFrame() { c.pending.Store(false) }

// Pending 报告是否有未消费的帧预约（main.go 判断是否需要继续自发 paint）。
func (c *PaintClock) Pending() bool { return c.pending.Load() }

// emit 在 paint.Event 处理里调用：派发一次 OnFrame。
// dirty 门控在 Scheduler 内——空闲帧回调直接空跑，paintNow 的 dirty 短路
// 保证不发生 CPU raster 与纹理上传。
func (c *PaintClock) emit() {
	c.pending.Store(false)
	now := time.Duration(time.Now().UnixNano())
	c.mu.Lock()
	fn := c.fn
	last := c.last
	ft := scheduler.FrameTime{Timestamp: now}
	if last != 0 && now > last {
		ft.Delta = now - last
	}
	c.last = now
	c.frameID++
	ft.FrameID = c.frameID
	c.mu.Unlock()
	if fn != nil {
		fn(ft)
	}
}
