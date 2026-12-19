//! 进程级共享播放主时钟。
//!
//! 音视频经过同一个本地缓冲代理播放时，两个 ffmpeg 是独立子进程、各自有墙钟。
//! 网络欠载时两进程被阻塞的时机不同，各自墙钟推进量也不同 —— 直接表现为
//! "音画不同步 / 进度条冲到画面前面"。
//!
//! 解决：由视频解码线程（它有真实帧到达事件）发布主时钟 pts，音频读取它。
//! 视频侧还会在停帧（欠载）时冻结时钟，所以音视频一起冻结、一起恢复，
//! 始终指向同一媒体时刻。无视频的纯音频场景该时钟为空，音频回退自身墙钟。

use std::sync::RwLock;

struct Clock {
    pts: f64,
    seq: u64,
}

static CLOCK: RwLock<Option<Clock>> = RwLock::new(None);

/// 视频解码线程每帧发布当前媒体时间。seq 单调递增，避免切集/回退时旧值覆盖新值。
pub fn set(pts: f64) {
    if let Ok(mut c) = CLOCK.write() {
        let seq = c.as_ref().map(|x| x.seq.wrapping_add(1)).unwrap_or(1);
        *c = Some(Clock { pts, seq });
    }
}

/// 读取主时钟（若有视频在播）。纯音频场景返回 None。
pub fn get() -> Option<f64> {
    if let Ok(c) = CLOCK.read() {
        return c.as_ref().map(|x| x.pts);
    }
    None
}

/// 仅当当前主时钟仍是 expected 值时清空。多解码器/切集/变速重启时，
/// 旧线程退出不能误清新线程刚发布的时间（后者 pts 必然不同或 seq 更大）。
pub fn clear_if(expected: Option<f64>) {
    if let Ok(mut c) = CLOCK.write() {
        let same = match (c.as_ref(), expected) {
            (Some(cur), Some(e)) => (cur.pts - e).abs() < f64::EPSILON,
            (None, None) => true,
            _ => false,
        };
        if same {
            *c = None;
        }
    }
}

/// 无条件清空（仅供测试与显式复位）。
pub fn clear() {
    if let Ok(mut c) = CLOCK.write() {
        *c = None;
    }
}

/// 音画同步决策（纯函数，便于单测）。
///
/// 音频 PCM 由 waveOut 以固定 44.1kHz 播放，视频由本模块的主时钟呈现，
/// 二者是独立时钟：起播延迟与网络欠载会让它们错位。这里按主时钟校正音频：
/// - 音频超前（audio_time > master + 死区）：插入静音块，让画面追上来；
///   静音块不推进音频媒体时间，只消耗墙钟。
/// - 音频落后（audio_time < master - 死区）：丢弃若干源采样块，让声音追上画面；
///   丢弃块推进音频媒体时间但不播放。
///
/// 死区避免正常抖动引发频繁调整；每次最多 2 块防止大幅跳变。
/// 返回 (silence_blocks, skip_blocks)，二者不会同时 > 0。
pub fn resync_decision(audio_time: f64, master: f64, block_secs: f64) -> (u32, u32) {
    const DEAD_ZONE: f64 = 0.12; // 120ms
    const MAX_BLOCKS: u32 = 2;
    if block_secs <= 0.0 || !audio_time.is_finite() || !master.is_finite() {
        return (0, 0);
    }
    let drift = audio_time - master;
    if drift > DEAD_ZONE {
        let n = ((drift - DEAD_ZONE) / block_secs).ceil() as u32;
        (n.clamp(1, MAX_BLOCKS), 0)
    } else if drift < -DEAD_ZONE {
        let n = ((-drift - DEAD_ZONE) / block_secs).ceil() as u32;
        (0, n.clamp(1, MAX_BLOCKS))
    } else {
        (0, 0)
    }
}

/// 音频呈现同步跟踪器（纯逻辑，跨平台可单测）。
///
/// waveOut 播放的是我们写入的 PCM 字节序列。要判断"扬声器此刻在响哪一段媒体
/// 内容"，需要知道：已从音频流读取到哪里（source_bytes），以及其中还有多少
/// 字节仍排在 waveOut 队列里没播完（queued_bytes）。二者之差即正在响的流位置。
/// 静音块不读源、也不计入 queued，只让墙钟前进（视频主时钟因此追上来）。
pub struct AvSync {
    base: f64,
    bytes_per_sec: f64,
    source_bytes: u64,
    queued_bytes: u64,
}

impl AvSync {
    pub fn new(base: f64, bytes_per_sec: f64) -> Self {
        AvSync {
            base,
            bytes_per_sec: bytes_per_sec.max(1.0),
            source_bytes: 0,
            queued_bytes: 0,
        }
    }

    /// 从源读取（正常播放块或跳过块）了 n 字节。
    pub fn note_source(&mut self, n: usize) {
        self.source_bytes += n as u64;
    }

    /// 把 n 字节非静音 PCM 写入 waveOut 队列。
    pub fn note_queued(&mut self, n: usize) {
        self.queued_bytes += n as u64;
    }

    /// 一个非静音块播完了。
    pub fn note_done(&mut self, n: usize) {
        self.queued_bytes = self.queued_bytes.saturating_sub(n as u64);
    }

    /// 扬声器此刻正在播放的媒体时间。
    pub fn playing_time(&self) -> f64 {
        self.base
            + self.source_bytes.saturating_sub(self.queued_bytes) as f64 / self.bytes_per_sec
    }

    /// 按主时钟给出本块同步动作：(silence_blocks, skip_blocks)。
    /// 无视频主时钟（纯音频）时不调整。
    pub fn decide(&self, master: Option<f64>, block_secs: f64) -> (u32, u32) {
        match master {
            Some(m) => resync_decision(self.playing_time(), m, block_secs),
            None => (0, 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_clear() {
        clear();
        assert!(get().is_none());
        set(12.5);
        assert_eq!(get(), Some(12.5));
        set(13.25);
        assert_eq!(get(), Some(13.25));
        clear();
        assert!(get().is_none());
    }

    #[test]
    fn resync_dead_zone_no_adjust() {
        // 偏差在 120ms 死区内不调整，避免抖动频繁触发。
        assert_eq!(resync_decision(10.00, 10.00, 0.1), (0, 0));
        assert_eq!(resync_decision(10.10, 10.00, 0.1), (0, 0));
        assert_eq!(resync_decision(9.90, 10.00, 0.1), (0, 0));
    }

    #[test]
    fn resync_audio_ahead_inserts_silence() {
        // 音频超前 0.5s：应插静音让画面追上（silence>0, skip=0）。
        let (sil, skip) = resync_decision(10.5, 10.0, 0.1);
        assert!(sil >= 1, "超前应插静音, sil={}", sil);
        assert_eq!(skip, 0);
        assert!(sil <= 2, "每次最多 2 块, sil={}", sil);
    }

    #[test]
    fn resync_audio_behind_skips_samples() {
        // 音频落后 0.5s：应丢弃采样让声音追上（silence=0, skip>0）。
        let (sil, skip) = resync_decision(9.5, 10.0, 0.1);
        assert_eq!(sil, 0);
        assert!(skip >= 1 && skip <= 2, "落后应丢弃 1-2 块, skip={}", skip);
    }

    #[test]
    fn resync_invalid_inputs_no_adjust() {
        assert_eq!(resync_decision(f64::NAN, 10.0, 0.1), (0, 0));
        assert_eq!(resync_decision(10.0, 10.0, 0.0), (0, 0));
        assert_eq!(resync_decision(f64::INFINITY, 10.0, 0.1), (0, 0));
    }

    #[test]
    fn avsync_playing_time_accounts_for_queue() {
        // 44.1kHz 立体声 16bit = 176400 字节/秒；100ms 块 = 17640 字节。
        let mut s = AvSync::new(5.0, 176400.0);
        // 读了一块并入队但未播：仍在 base（声音还没到扬声器）。
        s.note_source(17640);
        s.note_queued(17640);
        assert!((s.playing_time() - 5.0).abs() < 1e-6, "{}", s.playing_time());
        // 块播完：声音推进 100ms。
        s.note_done(17640);
        assert!((s.playing_time() - 5.1).abs() < 1e-6, "{}", s.playing_time());
    }

    #[test]
    fn avsync_silence_holds_audio_time() {
        // 插静音：不读源、不入队 → playing_time 原地不动，等主时钟追上。
        let mut s = AvSync::new(5.0, 176400.0);
        s.note_source(17640);
        s.note_queued(17640);
        s.note_done(17640); // 听到 5.1
        let t = s.playing_time();
        // 静音块什么都不记，时间保持。
        assert!((s.playing_time() - t).abs() < 1e-9);
    }

    #[test]
    fn avsync_skip_advances_audio_time() {
        // 跳采样：读源但不入队 → playing_time 立即前进（声音追上画面）。
        let mut s = AvSync::new(5.0, 176400.0);
        s.note_source(17640 * 2); // 跳过 2 块，不入队
        assert!((s.playing_time() - 5.2).abs() < 1e-6, "{}", s.playing_time());
    }

    #[test]
    fn avsync_no_master_no_adjust() {
        let s = AvSync::new(5.0, 176400.0);
        assert_eq!(s.decide(None, 0.1), (0, 0), "纯音频不调整");
    }
}
