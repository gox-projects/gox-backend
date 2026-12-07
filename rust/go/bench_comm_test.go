package rustbackend

import (
	"fmt"
	"testing"
)

// ============================================================================
// Go↔Rust 通信效率实验（bench-only）
//
// 目的：量化帧传输链路各段成本，回答"改用共享内存（消除 Rust 侧 to_vec
// 整帧拷贝）能省多少"。生产路径不依赖本文件任何代码。
//
// 链路回顾（Go→Rust 一帧）：
//   ① Go 场景树 → serializeFrameBinV3 → []byte      （Go CPU + 分配）
//   ② cWindowDraw(&buf[0], len)                      （cgo 传指针，零拷贝）
//   ③ Rust gx_window_draw: slice.to_vec()            （整帧 memcpy，唯一真拷贝）
//   ④ redraw: FrameView::parse + from_frame           （Rust CPU 建树）
//
// 关键事实：cgo 传的是同一进程地址空间的指针，② 本身零拷贝。所以"共享内存"
// 在这里只能消除 ③ 的一次 memcpy——本实验正是量化的这次 memcpy 占多少。
// ============================================================================

// benchCommFrame 生成一棵 N 节点的 GRX3 帧，返回帧字节与节点数。
func benchCommFrame(cards int) ([]byte, int) {
	root := makeBenchTree(cards)
	buf, err := serializeFrameBinV3(root, 760, 560)
	if err != nil {
		panic(err)
	}
	return buf, countBenchNodes(root)
}

const commIters = 400 // Rust 内循环次数，摊薄 cgo 往返以测纯 Rust 侧成本

// ① Go 侧序列化成本（GRX3）。这段与通信方式无关，共享内存也省不掉。
func BenchmarkComm1_SerializeGo(b *testing.B) {
	for _, cards := range []int{10, 100, 500, 2000} {
		root := makeBenchTree(cards)
		buf, _ := serializeFrameBinV3(root, 760, 560)
		b.Run(fmt.Sprintf("nodes=%d/bytes=%d", countBenchNodes(root), len(buf)), func(b *testing.B) {
			b.ReportAllocs()
			for i := 0; i < b.N; i++ {
				_, _ = serializeFrameBinV3(root, 760, 560)
			}
		})
	}
}

// ② cgo 往返固定开销：用 mode 3（纯 parse，单次极短）with iters=1 近似
// 一次 cgo 调用 + 一次 parse 的成本。多次 iters 对比可反推每次 cgo 开销。
func BenchmarkComm2_CgoRoundtrip(b *testing.B) {
	buf, n := benchCommFrame(100)
	b.Run(fmt.Sprintf("nodes=%d", n), func(b *testing.B) {
		for i := 0; i < b.N; i++ {
			cBenchComm(buf, 1, 3)
		}
	})
}

// ③ Rust 侧三种传输语义对比（摊薄 cgo）：
//   - mode0 当前：to_vec + parse + build
//   - mode1 共享：零拷贝借视图 parse + build
//   - mode2 纯 memcpy：只有 to_vec
//   - mode3 纯 parse：只有 parse
//
// mode0 - mode1 = to_vec 带来的额外成本（含 cache miss）；
// mode2 单独看整帧拷贝的绝对成本。
func BenchmarkComm3_RustTransferModes(b *testing.B) {
	for _, cards := range []int{10, 100, 500, 2000} {
		buf, n := benchCommFrame(cards)
		for _, m := range []struct {
			mode int
			name string
		}{
			{0, "current_to_vec+parse+build"},
			{1, "shm_zerocopy_parse+build"},
			{2, "pure_memcpy"},
			{3, "pure_parse"},
		} {
			b.Run(fmt.Sprintf("nodes=%d/bytes=%d/%s", n, len(buf), m.name), func(b *testing.B) {
				b.ReportMetric(0, "allocs/op") // Rust 侧分配 cgo 边界不统计
				for i := 0; i < b.N; i++ {
					ns := cBenchComm(buf, commIters, m.mode)
					b.ReportMetric(float64(ns)/float64(commIters), "ns/op-rust")
				}
			})
		}
	}
}
