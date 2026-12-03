package inspectbridge

import (
	"testing"
)

func TestLogsSinceIncremental(t *testing.T) {
	logMu.Lock()
	logBuf = nil
	logSeq = 0
	logMu.Unlock()

	LogSrc("info", "first", "test")
	LogSrc("warn", "second", "test")
	LogSrc("error", "third", "test")

	all := logsSince(0)
	if len(all) != 3 {
		t.Fatalf("logsSince(0) got %d, want 3", len(all))
	}
	if all[0].Seq != 1 || all[2].Seq != 3 {
		t.Fatalf("seq 不连续: %+v", all)
	}
	if all[1].Level != "warn" || all[1].Src != "test" || all[1].Time == "" {
		t.Fatalf("日志字段异常: %+v", all[1])
	}

	// 增量：只返回 seq > 1 的两条
	inc := logsSince(1)
	if len(inc) != 2 || inc[0].Msg != "second" || inc[1].Msg != "third" {
		t.Fatalf("logsSince(1) 增量错误: %+v", inc)
	}

	// 拉取到最新后再拉应为空
	if got := logsSince(all[2].Seq); len(got) != 0 {
		t.Fatalf("重复拉取应为空, got %+v", got)
	}
}

func TestLogDefaults(t *testing.T) {
	logMu.Lock()
	logBuf = nil
	logSeq = 0
	logMu.Unlock()

	Log("", "no level") // 默认 level=log, src=app
	e := logsSince(0)
	if len(e) != 1 || e[0].Level != "log" || e[0].Src != "app" {
		t.Fatalf("默认值错误: %+v", e)
	}
}

func TestLogRingBuffer(t *testing.T) {
	logMu.Lock()
	logBuf = nil
	logSeq = 0
	logMu.Unlock()

	for i := 0; i < maxLogEntries+10; i++ {
		Log("log", "x")
	}
	all := logsSince(0)
	if len(all) != maxLogEntries {
		t.Fatalf("环形缓冲应保留 %d 条, got %d", maxLogEntries, len(all))
	}
	if all[0].Seq != 11 {
		t.Fatalf("环形缓冲最老一条 seq 应为 11, got %d", all[0].Seq)
	}
}
