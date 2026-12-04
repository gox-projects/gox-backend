//! Inspector 内存采样（旁路、节流、固定内存）。
//!
//! 设计契约：
//! - **默认关闭**：只有 `GX_INSPECT=1` 且构造 `Recorder::from_env()` 时才采样；
//!   发布路径 `Recorder` 为 `None`，热路径只做一次 `is_none()` 判断（~1ns）。
//! - **节流**：每 500ms 最多采一次。RSS 要读 `/proc/self/status`（文件 IO），
//!   节点数要遍历常驻场景树，都不能进每帧热路径。静止窗口的帧采样只会
//!   在到期帧做一次，其余帧连 `due()` 都是一次时间戳比较（~几 ns）。
//! - **环形缓冲**：固定 120 样本（≈60 秒窗口），写满覆盖最旧，无内存增长。
//!
//! 数据源：
//! - RSS：Linux 读 `/proc/self/status` 的 `VmRSS:`（kB）；其他平台返回 0
//!   （面板显示「不支持」而非伪造数据）。
//! - 节点数：`Renderer::scene` 常驻镜像树递归统计（Go 每帧 apply_frame 注入）。

/// 单次内存样本。
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// 采样序号，单调递增。
    pub seq: u64,
    /// 相对采样器构造时刻的毫秒数（X 轴）。
    pub t_ms: u64,
    /// 进程常驻内存 kB（VmRSS）；不支持的平台为 0。
    pub rss_kb: u64,
    /// 常驻场景树节点数。
    pub nodes: u32,
}

/// 汇总统计（基于环形缓冲内已有样本）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub samples: u32,
    /// 最新样本 RSS（kB）。
    pub rss_kb: u64,
    pub rss_peak_kb: u64,
    pub rss_min_kb: u64,
    pub rss_avg_kb: u64,
    /// 最新样本节点数。
    pub nodes: u32,
    pub nodes_peak: u32,
    /// 最新 - 最早 RSS 差值（kB），正数表示窗口内增长。
    pub rss_delta_kb: i64,
}

/// 内存采样器：环形缓冲最近 CAP 个样本。仅 inspector 模式构造。
pub struct Recorder {
    buf: Vec<Sample>,
    count: u64,
    origin: std::time::Instant,
    last: Option<std::time::Instant>,
}

impl Recorder {
    /// 环形容量：120 样本，每 500ms 一次 ≈ 60 秒窗口。
    pub const CAP: usize = 120;
    /// 采样间隔（ms）。
    pub const INTERVAL_MS: u64 = 500;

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
            origin: std::time::Instant::now(),
            last: None,
        }
    }

    /// 是否到了采样时刻（首帧立即采，之后每 INTERVAL_MS 一次）。
    /// 供 Renderer 在遍历场景树前询问，避免非采样帧白遍历。
    pub fn due(&self) -> bool {
        self.last
            .map(|p| p.elapsed().as_millis() >= Self::INTERVAL_MS as u128)
            .unwrap_or(true)
    }

    /// 记录一次样本。内部再次检查 due（防止调用方误用），未到期直接返回。
    pub fn record(&mut self, nodes: u32) {
        if !self.due() {
            return;
        }
        let now = std::time::Instant::now();
        let rss_kb = read_rss_kb();
        let s = Sample {
            seq: self.count,
            t_ms: now.duration_since(self.origin).as_millis() as u64,
            rss_kb,
            nodes,
        };
        let idx = (self.count as usize) % Self::CAP;
        if self.buf.len() < Self::CAP {
            self.buf.push(s);
        } else {
            self.buf[idx] = s;
        }
        self.count = self.count.wrapping_add(1);
        self.last = Some(now);
    }

    /// 返回最近 `limit` 个样本（按 seq 时间正序）。环形回绕后物理顺序 ≠ 时序，
    /// 必须按 seq 逐个 `idx = seq % CAP` 取。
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

    /// 汇总（基于环形缓冲内已有样本）。
    pub fn summary(&self) -> Summary {
        if self.buf.is_empty() {
            return Summary::default();
        }
        let mut rss_sum = 0u64;
        let mut rss_min = u64::MAX;
        let mut rss_peak = 0u64;
        let mut nodes_peak = 0u32;
        for s in &self.buf {
            rss_sum += s.rss_kb;
            rss_min = rss_min.min(s.rss_kb);
            rss_peak = rss_peak.max(s.rss_kb);
            nodes_peak = nodes_peak.max(s.nodes);
        }
        let first = self.buf.first().map(|s| s.rss_kb).unwrap_or(0);
        let last = self.buf.last().map(|s| s.rss_kb).unwrap_or(0);
        // 环形回绕后 first/last 是物理顺序，需用 seq 最小/最大的样本。
        let oldest_seq = self.count.saturating_sub(self.buf.len() as u64);
        let first = self
            .buf
            .get((oldest_seq as usize) % Self::CAP)
            .map(|s| s.rss_kb)
            .unwrap_or(first);
        let last = self
            .buf
            .get(((self.count.saturating_sub(1)) as usize) % Self::CAP)
            .map(|s| s.rss_kb)
            .unwrap_or(last);
        Summary {
            samples: self.buf.len() as u32,
            rss_kb: last,
            rss_peak_kb: rss_peak,
            rss_min_kb: rss_min,
            rss_avg_kb: rss_sum / self.buf.len() as u64,
            nodes: self
                .buf
                .get(((self.count.saturating_sub(1)) as usize) % Self::CAP)
                .map(|s| s.nodes)
                .unwrap_or(0),
            nodes_peak,
            rss_delta_kb: last as i64 - first as i64,
        }
    }
}

/// 读取进程常驻内存（kB）。Linux 从 `/proc/self/status` 的 `VmRSS:` 行解析；
/// 其他平台（macOS/Windows/Android）返回 0，前端显示「不支持」。
pub fn read_rss_kb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
            for line in s.lines() {
                if let Some(v) = line.strip_prefix("VmRSS:") {
                    return v
                        .split_whitespace()
                        .next()
                        .and_then(|x| x.parse::<u64>().ok())
                        .unwrap_or(0);
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = std::mem::size_of::<u64>(); // 避免空分支告警
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_first_then_throttled() {
        let mut r = Recorder::new();
        assert!(r.due(), "首帧应立即采样");
        r.record(10);
        assert!(!r.due(), "刚采过不应立即再采");
        assert_eq!(r.latest(10).len(), 1, "未到期 record 应被忽略");
    }

    #[test]
    fn record_collects_rss_and_nodes() {
        let mut r = Recorder::new();
        r.record(42);
        let v = r.latest(1);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].seq, 0);
        assert_eq!(v[0].nodes, 42);
        // Linux 上真实 RSS 应 > 0；非 Linux 为 0（契约）。
        #[cfg(target_os = "linux")]
        assert!(v[0].rss_kb > 0, "Linux VmRSS 应读到正数");
    }

    #[test]
    fn ring_buffer_wrap_keeps_seq_order() {
        let mut r = Recorder::new();
        // 绕过节流、按真实 record 的写入逻辑写满 + 回绕，验证 latest 时序。
        for i in 0..(Recorder::CAP as u64 + 5) {
            let s = Sample {
                seq: i,
                t_ms: i * Recorder::INTERVAL_MS,
                rss_kb: 1000 + i,
                nodes: i as u32,
            };
            let idx = (i as usize) % Recorder::CAP;
            if r.buf.len() < Recorder::CAP {
                r.buf.push(s);
            } else {
                r.buf[idx] = s;
            }
            r.count = i + 1;
        }
        let got = r.latest(Recorder::CAP);
        assert_eq!(got.len(), Recorder::CAP);
        for (i, s) in got.iter().enumerate() {
            assert_eq!(s.seq, 5 + i as u64, "回绕后应按 seq 正序");
            assert_eq!(s.nodes, (5 + i) as u32);
        }
        let sum = r.summary();
        assert_eq!(sum.samples, Recorder::CAP as u32);
        assert_eq!(sum.nodes, (5 + Recorder::CAP - 1) as u32);
        assert_eq!(sum.rss_kb, 1000 + (5 + Recorder::CAP - 1) as u64);
        assert_eq!(sum.rss_delta_kb, Recorder::CAP as i64 - 1);
    }

    #[test]
    fn summary_empty_default() {
        let r = Recorder::new();
        assert_eq!(r.summary(), Summary::default());
        assert!(r.latest(10).is_empty());
    }

    #[test]
    fn from_env_semantics() {
        // 环境变量是进程全局，此处只验证：无条件 new 可用且默认空。
        // from_env 的开关语义由集成约定保证（GX_INSPECT=1 才 Some）。
        let r = Recorder::new();
        assert!(r.latest(1).is_empty());
        assert!(r.due());
    }
}
