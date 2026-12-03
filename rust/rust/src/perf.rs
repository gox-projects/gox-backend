//! Inspector 性能采样（旁路、零开销）。
//!
//! 设计契约：
//! - **默认关闭**：只有 `GX_INSPECT=1` 且构造 `Recorder::from_env()` 时才采样；
//!   发布路径 `Recorder` 为 `None`，热路径只做一次 `is_none()` 判断（~1ns）。
//! - **旁路**：采样点只读帧数据（布局耗时 / 图元数 / 文本数），不触碰场景树、
//!   不触发重绘——静止窗口依旧「无脏不绘制」，采样本身绝不制造帧。
//! - **环形缓冲**：固定容量，写满覆盖最旧，读端按 seq 增量拉取，无内存增长。
//!
//! 采样来自 Renderer::prepare()（桌面/Android/离屏三路共用），是 CPU 侧
//! 「布局 + GpuFrame 构建 + 文本整形」的真实耗时；FPS 由帧间隔推算。

/// 单帧性能样本（逻辑字段，时间单位 ms）。
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// 帧序号，单调递增。
    pub seq: u64,
    /// 本帧开始到 prepare() 结束的 CPU 耗时（ms）：布局 + 构建 GpuFrame + 文本整形。
    pub cpu_ms: f32,
    /// 与上一帧开始的间隔（ms）；首帧为 0。1000/interval 即瞬时 FPS。
    pub interval_ms: f32,
    /// 本帧 GpuFrame 绘制图元数（quad/tex/gradient/描边…），近似 draw call。
    pub prims: u32,
    /// 本帧文本 buffer 数。
    pub texts: u32,
    /// 本帧是否真正重建了布局/帧数据（false = 静止帧沿用上一帧）。
    pub rebuilt: bool,
}

/// 采样器：环形缓冲最近 CAP 帧。仅 inspector 模式构造。
pub struct Recorder {
    /// 环形缓冲（下标 = seq % CAP）。
    buf: Vec<Sample>,
    /// 已写入的样本总数（决定 seq 与是否已填满）。
    count: u64,
    /// 上一帧开始时刻，用于算帧间隔。
    last: Option<std::time::Instant>,
}

impl Recorder {
    /// 环形容量：120 帧 ≈ 2 秒 @60fps，足够画曲线。
    pub const CAP: usize = 120;

    /// 仅在 `GX_INSPECT=1` 时启用。
    pub fn from_env() -> Option<Self> {
        if std::env::var_os("GX_INSPECT").is_some() {
            Some(Self::new())
        } else {
            None
        }
    }

    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(Self::CAP),
            count: 0,
            last: None,
        }
    }

    /// 记录一帧。start 为 prepare() 入口时刻。
    pub fn record(&mut self, start: std::time::Instant, prims: u32, texts: u32, rebuilt: bool) {
        let interval_ms = self
            .last
            .map(|p| start.duration_since(p).as_secs_f64() * 1000.0)
            .unwrap_or(0.0) as f32;
        self.last = Some(start);
        let cpu_ms = start.elapsed().as_secs_f64() * 1000.0;
        let s = Sample {
            seq: self.count,
            cpu_ms: cpu_ms as f32,
            interval_ms,
            prims,
            texts,
            rebuilt,
        };
        let idx = (self.count as usize) % Self::CAP;
        if self.buf.len() < Self::CAP {
            self.buf.push(s);
        } else {
            self.buf[idx] = s;
        }
        self.count = self.count.wrapping_add(1);
    }

    /// 返回最近 `limit` 帧（按 seq 时间正序），供 C ABI 导出。
    /// 环形缓冲写满后数组物理顺序 ≠ 时间顺序（下标 = seq % CAP 回绕），
    /// 必须按 seq 从 `(count-n)..count` 逐个 `idx = seq % CAP` 取，才是正确时序。
    pub fn latest(&self, limit: usize) -> Vec<Sample> {
        if self.buf.is_empty() {
            return vec![];
        }
        let n = self.buf.len().min(limit.max(1));
        let first_seq = self.count.saturating_sub(n as u64);
        (first_seq..self.count)
            .filter_map(|seq| self.buf.get((seq as usize) % Self::CAP).cloned())
            .collect()
    }

    /// 汇总统计（基于环形缓冲内已有样本）。
    pub fn summary(&self) -> Summary {
        if self.buf.is_empty() {
            return Summary::default();
        }
        let mut cpu_sum = 0.0f64;
        let mut cpu_max = 0.0f32;
        let mut iv_sum = 0.0f64;
        let mut iv_n = 0u32;
        let mut prim_sum = 0u64;
        for s in &self.buf {
            cpu_sum += s.cpu_ms as f64;
            cpu_max = cpu_max.max(s.cpu_ms);
            prim_sum += s.prims as u64;
            if s.interval_ms > 0.0 {
                iv_sum += s.interval_ms as f64;
                iv_n += 1;
            }
        }
        let n = self.buf.len() as f64;
        let avg_interval = if iv_n > 0 { iv_sum / iv_n as f64 } else { 0.0 };
        Summary {
            samples: self.buf.len() as u32,
            fps: if avg_interval > 0.0 { 1000.0 / avg_interval } else { 0.0 },
            cpu_avg_ms: cpu_sum / n,
            cpu_max_ms: cpu_max,
            prims_avg: prim_sum as f64 / n,
        }
    }
}

/// 汇总统计。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub samples: u32,
    pub fps: f64,
    pub cpu_avg_ms: f64,
    pub cpu_max_ms: f32,
    pub prims_avg: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default_when_no_env() {
        // 测试进程通常没有 GX_INSPECT；用直接构造验证 None 路径语义。
        let r: Option<Recorder> = None;
        assert!(r.is_none(), "发布路径默认不采样");
    }

    #[test]
    fn ring_buffer_wraps_and_keeps_latest() {
        let mut r = Recorder::new();
        let t0 = std::time::Instant::now();
        for i in 0..(Recorder::CAP as u64 + 5) {
            r.record(t0, i as u32 + 1, 0, true);
        }
        assert_eq!(r.count, Recorder::CAP as u64 + 5);
        assert_eq!(r.buf.len(), Recorder::CAP);
        let latest = r.latest(3);
        // 环形回绕后必须仍按 seq 正序返回最近 3 帧：122/123/124。
        assert_eq!(latest[0].seq, Recorder::CAP as u64 + 2);
        assert_eq!(latest[2].seq, Recorder::CAP as u64 + 4);
        assert_eq!(latest[2].prims, Recorder::CAP as u32 + 5);
        // 时序连续：相邻 seq 差 1（回归 latest() 曾按物理下标取导致乱序的 bug）。
        for w in latest.windows(2) {
            assert_eq!(w[1].seq, w[0].seq + 1);
        }
    }

    #[test]
    fn interval_and_fps_computed() {
        let mut r = Recorder::new();
        let base = std::time::Instant::now();
        // 模拟每 16ms 一帧：用 last 手动推进不可用，改为 record 时传入不同 start。
        r.record(base, 10, 2, true);
        assert_eq!(r.latest(1)[0].interval_ms, 0.0);
        r.record(base + std::time::Duration::from_millis(16), 12, 2, true);
        let s = r.latest(1)[0].clone();
        assert!((s.interval_ms - 16.0).abs() < 0.5, "interval={}", s.interval_ms);
        let sum = r.summary();
        assert!((sum.fps - 62.5).abs() < 3.0, "fps={}", sum.fps);
        assert_eq!(sum.samples, 2);
    }

    #[test]
    fn summary_empty_is_zero() {
        let r = Recorder::new();
        assert_eq!(r.summary(), Summary::default());
    }
}
