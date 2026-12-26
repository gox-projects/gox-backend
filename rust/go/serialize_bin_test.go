package rustbackend

import (
	"strings"
	"testing"
)

func TestStrPoolLargeString(t *testing.T) {
	pool := newStrPool()
	// 1) 普通字符串：u16 路径
	off1 := pool.add("hello")
	// 2) 超大字符串（模拟大截图 data URI）：哨兵 + u32
	big := strings.Repeat("A", 100000)
	off2 := pool.add(big)
	// 3) 去重
	off3 := pool.add(big)
	if off2 != off3 {
		t.Fatal("大字符串去重失败")
	}
	// 读取校验：小字符串 u16 前缀
	if got := pool.buf[off1 : off1+2]; uint16(got[0])|uint16(got[1])<<8 != 5 {
		t.Fatalf("小字符串长度前缀错误: %v", got)
	}
	if string(pool.buf[off1+2:off1+7]) != "hello" {
		t.Fatal("小字符串内容错误")
	}
	// 大字符串：0xFFFF 哨兵 + u32 长度
	l0 := uint16(pool.buf[off2]) | uint16(pool.buf[off2+1])<<8
	if l0 != 0xFFFF {
		t.Fatalf("哨兵缺失: %x", l0)
	}
	l32 := uint32(pool.buf[off2+2]) | uint32(pool.buf[off2+3])<<8 | uint32(pool.buf[off2+4])<<16 | uint32(pool.buf[off2+5])<<24
	if int(l32) != 100000 {
		t.Fatalf("u32 长度错误: %d", l32)
	}
	if string(pool.buf[off2+6:off2+6+10]) != "AAAAAAAAAA" {
		t.Fatal("大字符串内容错误")
	}
}
