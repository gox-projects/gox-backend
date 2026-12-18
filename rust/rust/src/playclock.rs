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
}
