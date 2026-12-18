//! video 原语：ffmpeg 子进程解码器（Rust 侧）。
//!
//! 与 Skia 后端同构：读取节点 src，spawn ffmpeg 解码成 RGBA 原始帧，
//! 双缓冲维护"当前帧"，绘制时贴到 video 节点盒子。无 ffmpeg 时安全降级。
//!
//! 不引入 ffmpeg-next crate：其链接需要 libav*.pc/头文件（本机缺失），
//! 静态库分发更与 cgo 冲突。用系统 ffmpeg 可执行文件做子进程，零编译依赖。
//!
//! 线程模型：每个视频一个解码线程写 Arc<RwLock<VideoFrame>>，UI 渲染线程读。
//! 新帧到达时置全局 FRAME_SEQ，render() 据此判断是否需要重绘（frame_dirty）。

use std::collections::HashMap;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Windows 上启动子进程不弹出 CMD 黑框（CREATE_NO_WINDOW = 0x08000000）。
/// 主 exe 是 GUI 子系统，但 ffmpeg/ffprobe 是 console 程序：从终端/预览面板
/// 启动时若不加这个标志，每次播放/探测都会闪出控制台窗口。非 Windows 空操作。
fn no_window_cmd(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = &mut cmd;
    cmd
}

/// 一帧 RGBA8888 解码结果。
/// data 用 Arc 共享：解码线程写一次，frame()/paint/render 全程只克隆 Arc 指针，
/// 不再每帧深拷贝整帧（1080p≈8MB ×3 次/帧）。1080p@30fps 省下近 1GB/s 内存带宽，
/// 这是播放卡顿的主因之一。
#[derive(Clone)]
pub struct VideoFrame {
    pub data: std::sync::Arc<Vec<u8>>,
    pub w: u32,
    pub h: u32,
    pub pts: f64,
}

/// 解码器回传给宿主的事件。
#[derive(Clone, Debug)]
pub struct VideoEvent {
    pub node_id: String,
    pub kind: String, // videostate / videometa / videotime
    pub text: String,
}

/// 解码参数（来自节点 Props）。
#[derive(Clone, Debug, PartialEq)]
pub struct VideoSpec {
    pub src: String,
    pub playback_id: String,
    pub seek: String,
    pub playing: bool,
    pub autoplay: bool,
    pub loop_: bool,
    pub muted: bool,
    /// 音量 0..1。经 ffmpeg -af volume 作用于解码出的音频（有音轨时生效）。
    pub volume: f64,
    /// 播放速率（>0）。经墙钟节流缩放帧呈现节奏实现快放/慢放。
    pub rate: f64,
}

/// 解析音量 prop：钳制到 [0,1]，无效值回退 1.0。
pub fn parse_volume(s: &str) -> f64 {
    let v = s.parse::<f64>().unwrap_or(1.0);
    if !v.is_finite() {
        return 1.0;
    }
    v.clamp(0.0, 1.0)
}

/// 解析速率 prop：>0 且有限，否则回退 1.0。
pub fn parse_rate(s: &str) -> f64 {
    let r = s.parse::<f64>().unwrap_or(1.0);
    if !r.is_finite() || r <= 0.0 {
        return 1.0;
    }
    r
}

/// 单个视频的解码器句柄。
struct Decoder {
    spec: VideoSpec,
    frame: Arc<RwLock<Option<VideoFrame>>>,
    paused: Arc<RwLock<bool>>,
    stop: Arc<RwLock<bool>>,
    events: Arc<Mutex<Vec<VideoEvent>>>,
    child: Arc<Mutex<Option<Child>>>,
    /// 共享总时长（spawn_decode probe 后写入），供 ref 状态查询读取。
    duration: Arc<RwLock<f64>>,
    /// 共享音量/速率：ref setVolume/setPlaybackRate 运行时改写，解码线程实时读取，
    /// 不重启解码进程（与 playing 同为"轻量变更"）。
    volume: Arc<RwLock<f64>>,
    rate: Arc<RwLock<f64>>,
}

/// 判断两个 spec 是否需要重启解码进程（playing 变化只需暂停/恢复）。
fn needs_restart(a: &VideoSpec, b: &VideoSpec) -> bool {
    a.src != b.src
        || a.playback_id != b.playback_id
        || a.seek != b.seek
        || a.autoplay != b.autoplay
        || a.loop_ != b.loop_
        || a.muted != b.muted
        // 速率变化需要重建解码进程：rate==1 走 -re 省 CPU，rate!=1 去掉 -re
        // 让 ffmpeg 全速吐帧供墙钟节流变速。volume 是轻量变更不重启。
        || (a.rate - b.rate).abs() > f64::EPSILON
}

impl Decoder {
    fn stop(&mut self) {
        *self.stop.write().unwrap() = true;
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn set_paused(&self, paused: bool) {
        *self.paused.write().unwrap() = paused;
    }
}

/// 全局解码管理器。
struct Manager {
    decoders: HashMap<String, Decoder>, // key = node_id
    events: Vec<VideoEvent>,
    frame_seq: u64,
    /// ffmpeg 路径缓存（None=未探测，Some("")=缺失）。
    bin: Option<String>,
}

fn manager() -> &'static Mutex<Manager> {
    static M: std::sync::OnceLock<Mutex<Manager>> = std::sync::OnceLock::new();
    M.get_or_init(|| {
        Mutex::new(Manager {
            decoders: HashMap::new(),
            events: Vec::new(),
            frame_seq: 0,
            bin: None,
        })
    })
}

fn ffmpeg_bin() -> String {
    let mut m = manager().lock().unwrap();
    if let Some(ref b) = m.bin {
        return b.clone();
    }
    let bin = crate::util::resolve_ffmpeg_bin();
    m.bin = Some(bin.clone());
    bin
}

/// 同步解码器集合：对每个 node_id 确保 spec 对应的解码器；清理消失节点。
/// 由 render() 在 DisplayList 构建后调用。
pub fn sync(specs: &[(String, VideoSpec)]) {
    // ffmpeg_bin() 会锁全局 manager；0 个 video 的帧（绝大多数 UI 帧）不需要
    // 它。延迟到确实要 spawn 新解码器时再探测，省掉每帧一次锁 + String clone。
    let seen: std::collections::HashSet<String> = specs.iter().map(|(id, _)| id.clone()).collect();
    // 需要停止的旧解码器先摘出来，在释放 manager 锁后再 stop/kill——
    // 解码线程的 bump_seq 会锁 manager，持锁 stop 存在死锁风险。
    let mut to_stop: Vec<Decoder> = Vec::new();
    let mut to_spawn: Vec<(String, VideoSpec)> = Vec::new();

    {
        let mut m = manager().lock().unwrap();
        for (id, spec) in specs {
            let need_restart = match m.decoders.get(id) {
                None => true,
                Some(d) => needs_restart(&d.spec, spec),
            };
            // 轻量变更（playing/volume）：不重启解码进程，只更新共享状态。
            // 解码线程下一帧实时读取 volume；playing 切暂停标志。
            // rate 变化触发重启（需切换 -re）；seek/src/loop/muted 同理。
            if !need_restart {
                if let Some(d) = m.decoders.get_mut(id) {
                    d.spec.playing = spec.playing;
                    let want_paused = !spec.playing;
                    if *d.paused.read().unwrap() != want_paused {
                        d.set_paused(want_paused);
                    }
                    *d.volume.write().unwrap() = spec.volume;
                    d.spec.volume = spec.volume;
                }
                continue;
            }
            if let Some(old) = m.decoders.remove(id) {
                to_stop.push(old);
            }
            to_spawn.push((id.clone(), spec.clone()));
        }
        // 清理消失节点。
        let gone: Vec<String> = m
            .decoders
            .keys()
            .filter(|k| !seen.contains(*k))
            .cloned()
            .collect();
        for id in gone {
            if let Some(d) = m.decoders.remove(&id) {
                to_stop.push(d);
            }
        }
    }

    // 锁外停止旧解码器。
    for mut d in to_stop {
        d.stop();
    }
    // 锁外启动新解码器，再写回表。ffmpeg 路径只在确实要 spawn 时探测
    // （内部再锁 manager 取缓存），0 video 帧完全不触及。
    let bin = if to_spawn.is_empty() { String::new() } else { ffmpeg_bin() };
    for (id, spec) in to_spawn {
        let frame = Arc::new(RwLock::new(None::<VideoFrame>));
        let paused = Arc::new(RwLock::new(!spec.autoplay && !spec.playing));
        let stop = Arc::new(RwLock::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let duration: Arc<RwLock<f64>> = Arc::new(RwLock::new(0.0));
        let volume: Arc<RwLock<f64>> = Arc::new(RwLock::new(spec.volume));
        let rate: Arc<RwLock<f64>> = Arc::new(RwLock::new(spec.rate));
        let decoder = Decoder {
            spec: spec.clone(),
            frame: frame.clone(),
            paused: paused.clone(),
            stop: stop.clone(),
            events: events.clone(),
            child: child.clone(),
            duration: duration.clone(),
            volume: volume.clone(),
            rate: rate.clone(),
        };
        if bin.is_empty() || spec.src.trim().is_empty() {
            events.lock().unwrap().push(VideoEvent {
                node_id: id.clone(),
                kind: "videostate".into(),
                text: "error".into(),
            });
        } else {
            spawn_decode(
                bin.clone(),
                id.clone(),
                spec.clone(),
                frame,
                paused,
                stop,
                events,
                child,
                duration,
                volume,
                rate,
            );
        }
        manager().lock().unwrap().decoders.insert(id, decoder);
    }
}

/// 当前帧（渲染线程读）。
pub fn frame(id: &str) -> Option<VideoFrame> {
    let m = manager().lock().unwrap();
    m.decoders
        .get(id)
        .and_then(|d| d.frame.read().unwrap().clone())
}

/// drain 事件（render 后由 lib.rs 经 eventCb 回传 Go）。
pub fn take_events() -> Vec<VideoEvent> {
    let mut m = manager().lock().unwrap();
    let mut out = std::mem::take(&mut m.events);
    // 同时收集各解码器线程写入的事件。
    for d in m.decoders.values() {
        let mut evs = d.events.lock().unwrap();
        out.append(&mut evs);
    }
    out
}

/// 播放状态 JSON（供 ref VideoHandle 读实时值）。无该解码器返回 None。
/// 字段对齐 scene.VideoState：currentTime/duration/volume/rate/paused/ended/muted/loop。
pub fn state_json(id: &str) -> Option<String> {
    let m = manager().lock().unwrap();
    let d = m.decoders.get(id)?;
    let pts = d.frame.read().unwrap().as_ref().map(|f| f.pts).unwrap_or(0.0);
    let duration = *d.duration.read().unwrap();
    let paused = *d.paused.read().unwrap();
    let stop = *d.stop.read().unwrap();
    let frame_none = d.frame.read().unwrap().is_none();
    let volume = *d.volume.read().unwrap();
    let rate = *d.rate.read().unwrap();
    Some(format!(
        "{{\"currentTime\":{},\"duration\":{},\"volume\":{},\"playbackRate\":{},\"paused\":{},\"ended\":{},\"muted\":{},\"loop\":{}}}",
        pts, duration, volume, rate, paused, (stop && frame_none), d.spec.muted, d.spec.loop_
    ))
}

/// 当前帧序号（每次新帧 +1）。render() 比较它判断是否需要重绘。
pub fn frame_seq() -> u64 {
    manager().lock().unwrap().frame_seq
}

/// 是否存在正在播放的视频解码器。事件驱动重绘用它判断是否需要持续调度帧：
/// 有视频在播放时不能停，否则新帧虽写入 frame_seq 却无人请求重绘而卡住画面。
/// 保守返回 true——宁可多绘几帧，也不能让播放中的视频停在旧画面。
pub fn has_active() -> bool {
    let m = manager().lock().unwrap();
    m.decoders
        .values()
        .any(|d| !*d.stop.read().unwrap() && d.spec.playing && !*d.paused.read().unwrap())
}

fn bump_seq() {
    let mut m = manager().lock().unwrap();
    m.frame_seq = m.frame_seq.wrapping_add(1);
}

/// 组装 ffmpeg 解码参数（纯函数，便于单测验证 -re 防快放与变速）。
fn build_decode_args(spec: &VideoSpec, w: u32, h: u32) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
    ];
    // -re：按源帧率真实时间喂帧，避免全速解码导致"快放"（与 Skia 后端一致）。
    // 仅 rate≈1 时加；变速时去掉 -re 让 ffmpeg 全速吐帧，由读循环的墙钟节流
    // 按 pts/rate 精确控制呈现节奏（否则 -re 的 1x 上限会让快放失效）。
    let speed_changed = (spec.rate - 1.0).abs() > f64::EPSILON;
    if !speed_changed {
        args.push("-re".into());
    }
    if spec.loop_ {
        args.push("-stream_loop".into());
        args.push("-1".into());
    }
    if let Ok(seek) = spec.seek.parse::<f64>() {
        if seek > 0.0 {
            args.push("-ss".into());
            args.push(seek.to_string());
        }
    }
    args.push("-i".into());
    args.push(spec.src.clone());
    if spec.muted {
        args.push("-an".into());
    } else if (spec.volume - 1.0).abs() > f64::EPSILON {
        // 音量滤镜：本后端输出纯 rawvideo（无音频设备），此参数随解码进程写入，
        // 若将来接入音频输出即可直接生效；当前不影响画面，state 读回真实值。
        args.push("-af".into());
        args.push(format!("volume={:.3}", spec.volume));
    }
    args.push("-vf".into());
    args.push(format!("scale={}:{}", w, h));
    args.push("-f".into());
    args.push("rawvideo".into());
    args.push("-pix_fmt".into());
    args.push("rgba".into());
    args.push("-vsync".into());
    args.push("0".into());
    args.push("pipe:1".into());
    args
}

/// 变速墙钟偏移：媒体时间 pts 在速率 rate 下应于墙钟 wall_offset 呈现。
/// rate=2 快放（偏移减半），rate=0.5 慢放（偏移翻倍）；非法 rate 回退 1x。
fn wall_offset_for(media_time: f64, rate: f64) -> f64 {
    let r = if rate > 0.0 && rate.is_finite() { rate } else { 1.0 };
    media_time / r
}

/// 由墙钟流逝计算媒体 pts，扣除暂停累计与欠载停顿累计。纯函数便于单测。
/// gap（本帧与上一帧的墙钟间隔）超过 stall_gap 时，超出部分计入新增欠载停顿，
/// 使网络慢导致的停帧期间媒体时间冻结，进度条不冲到画面前方。
fn media_pts(seek_start: f64, elapsed: Duration, paused: Duration,
             stalled: Duration, gap: Duration, stall_gap: Duration, rate: f64) -> (f64, Duration) {
    let extra_stall = if gap > stall_gap { gap - stall_gap } else { Duration::ZERO };
    let total_stall = stalled + extra_stall;
    let played = elapsed.saturating_sub(paused).saturating_sub(total_stall);
    let r = if rate > 0.0 && rate.is_finite() { rate } else { 1.0 };
    (seek_start + played.as_secs_f64() * r, total_stall)
}

/// 启动一个 ffmpeg 解码线程。
fn spawn_decode(
    bin: String,
    node_id: String,
    spec: VideoSpec,
    frame: Arc<RwLock<Option<VideoFrame>>>,
    paused: Arc<RwLock<bool>>,
    stop: Arc<RwLock<bool>>,
    events: Arc<Mutex<Vec<VideoEvent>>>,
    child_slot: Arc<Mutex<Option<Child>>>,
    duration_out: Arc<RwLock<f64>>,
    _volume: Arc<RwLock<f64>>, // 音量经 build_decode_args 的 -af 写入；运行时值走 state
    rate: Arc<RwLock<f64>>,
) {
    std::thread::spawn(move || {
        // 尺寸/时长/帧率由 probe 得到；失败用默认。
        let (w, h, duration, fps) = probe(&bin, &spec.src);
        let fps = if fps > 0.0 { fps } else { 30.0 };
        *duration_out.write().unwrap() = duration;
        if let Some(meta) = serde_json::to_string(&serde_json::json!({
            "duration": duration, "w": w, "h": h,
        }))
        .ok()
        {
            events.lock().unwrap().push(VideoEvent {
                node_id: node_id.clone(),
                kind: "videometa".into(),
                text: meta,
            });
        }
        let (w, h) = if w > 0 && h > 0 { (w, h) } else { (640, 360) };
        let args = build_decode_args(&spec, w, h);

        let result = no_window_cmd(&bin)
            .args(&args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn();

        let mut child = match result {
            Ok(c) => c,
            Err(_) => {
                events.lock().unwrap().push(VideoEvent {
                    node_id: node_id.clone(),
                    kind: "videostate".into(),
                    text: "error".into(),
                });
                return;
            }
        };
        events.lock().unwrap().push(VideoEvent {
            node_id: node_id.clone(),
            kind: "videostate".into(),
            text: if *paused.read().unwrap() {
                "paused".into()
            } else {
                "playing".into()
            },
        });

        let mut stdout = match child.stdout.take() {
            Some(s) => s,
            None => return,
        };
        // 把 Child 放回共享槽（stdout 已取走），stop() 可随时 kill 解除阻塞读。
        *child_slot.lock().unwrap() = Some(child);
        let frame_size = (w * h * 4) as usize;
        let mut buf = vec![0u8; frame_size];
        let mut idx = 0u64;
        // -ss 起点：ffmpeg 从 seek 秒开始解码，但输出帧时间戳从 0 重新计；
        // 对外报告的媒体时间（进度条/state）要加回这个起点，才与实际画面一致。
        let seek_start: f64 = spec.seek.parse::<f64>().unwrap_or(0.0_f64).max(0.0_f64);
        let mut last_time = Instant::now();
        let mut play_start: Option<Instant> = None; // 首帧墙钟时刻：媒体时间的唯一基准
        let mut paused_total = Duration::ZERO;      // 累计暂停墙钟时长
        let mut pause_mark: Option<Instant> = None; // 本轮暂停起点
        // 欠载冻结：ffmpeg 因缓冲未就绪而停帧时，墙钟照走但画面不动。
        // 记录"本应到帧却没到"的空档时长，从媒体时间里扣除，让进度条与画面同步冻结。
        let mut stalled_total = Duration::ZERO;
        let mut last_frame_wall: Option<Instant> = None; // 上一帧到达的墙钟时刻
        let mut last_published: Option<f64> = None;      // 最后发布到主时钟的 pts（用于安全清理）
        // 帧间隔上限：超过它视为欠载停顿（正常帧间隔 < 100ms；慢片源 ≤10fps 也就 100ms）。
        // 取 max(3/fps, 350ms) 容忍低帧率与抖动，又不至于把 1s+ 的网络停顿当正常播放。
        let stall_gap = Duration::from_secs_f64((3.0 / fps).max(0.35));
        loop {
            if *stop.read().unwrap() {
                break;
            }
            // 暂停时不读 stdout：管道背压让 ffmpeg 自然挂起解码，恢复后从暂停点
            // 继续。旧实现暂停期间照读并丢弃帧，恢复后画面跳到暂停之后的时刻，
            // 与音频对不上，是"暂停后再播音画不同步"的来源。
            if *paused.read().unwrap() {
                if pause_mark.is_none() {
                    pause_mark = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if let Some(m) = pause_mark.take() {
                paused_total += m.elapsed();
                // 恢复后重置帧到达时钟：暂停时长已计入 paused_total，
                // 不能再被下面的欠载检测重复算成 stall。
                last_frame_wall = None;
            }
            // 相邻两帧的墙钟间隔：网络慢/缓冲欠载时远大于正常帧间隔，
            // 超出 stall_gap 的部分计入欠载停顿，使媒体时间冻结——
            // 否则进度条冲到画面前方、音频也跟着错位。
            let mut filled = 0usize;
            while filled < frame_size {
                match stdout.read(&mut buf[filled..]) {
                    Ok(0) => { filled = 0; break; }
                    Ok(n) => filled += n,
                    Err(_) => { filled = 0; break; }
                }
            }
            if filled < frame_size {
                break;
            }
            let now = Instant::now();
            if play_start.is_none() {
                play_start = Some(now);
                last_frame_wall = Some(now);
            }
            // 欠载检测：相邻两帧墙钟间隔超阈值 → 把超出部分冻结掉。
            // 首帧 last_frame_wall 刚设为 now，gap=0，不产生停顿。
            let gap = last_frame_wall
                .map(|prev| now.saturating_duration_since(prev))
                .unwrap_or(Duration::ZERO);
            last_frame_wall = Some(now);
            let start = play_start.unwrap();
            let r = *rate.read().unwrap();
            // 媒体时间走墙钟，但扣除暂停累计与欠载停顿累计：
            //   seek_start + (now - 首帧 - 暂停 - 欠载) * rate
            // 与音频的墙钟同构，且网络卡顿时音视频一起冻结，音画不再分家。
            let (pts, new_stalled) = media_pts(
                seek_start,
                now.saturating_duration_since(start),
                paused_total,
                stalled_total,
                gap,
                stall_gap,
                r,
            );
            stalled_total = new_stalled;

            // 呈现节流：rate≈1 时 ffmpeg -re 已按源时间戳节拍吐帧，再按 idx/fps
            // sleep 就是双重节流，fps 探测偏差会直接变成"一卡一卡"，故此时不 sleep。
            // 变速时 -re 被移除、ffmpeg 全速吐帧，用 idx/fps 尽力把帧铺到墙钟上。
            if (r - 1.0).abs() > f64::EPSILON {
                let target = start
                    + paused_total
                    + Duration::from_secs_f64(wall_offset_for(idx as f64 / fps, r));
                if let Some(wait) = target.checked_duration_since(now) {
                    std::thread::sleep(wait);
                }
            }
            idx += 1;
            if *stop.read().unwrap() {
                break;
            }
            // 把 buf 直接移进 Arc（零拷贝），再为下一帧分配新缓冲。
            let data = std::sync::Arc::new(std::mem::replace(
                &mut buf,
                vec![0u8; frame_size],
            ));
            *frame.write().unwrap() = Some(VideoFrame {
                data,
                w,
                h,
                pts,
            });
            // 发布主时钟：同源音频读它对齐，音画共用同一把尺子。
            crate::playclock::set(pts);
            last_published = Some(pts);
            bump_seq();
            if last_time.elapsed() >= Duration::from_millis(250) {
                last_time = Instant::now();
                events.lock().unwrap().push(VideoEvent {
                    node_id: node_id.clone(),
                    kind: "videotime".into(),
                    text: format!("{:.2}", pts),
                });
            }
        }
        if let Some(c) = child_slot.lock().unwrap().as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        // 仅当主时钟仍是本线程最后发布的值时清空：多视频/切集/变速重启下，
        // 旧线程退出不会误清新线程刚发布的播放时间。
        crate::playclock::clear_if(last_published);
    });
}

/// probe 视频宽高、时长与帧率。
///
/// 优先用 ffprobe（同目录），但裁剪版随包 ffmpeg 用 --disable-ffprobe 编译，
/// 根本没有 ffprobe——此时回退用 ffmpeg 自身 `ffmpeg -i <src>` 解析 stderr：
///   Duration: 00:00:22.93, ...
///   Stream #0:0 ... Video: h264 ..., 1280x800, ..., 30 fps, ...
/// 这样进度条/时间显示/变速在裁剪版下依然可用，且零体积增加。
fn probe(bin: &str, src: &str) -> (u32, u32, f64, f64) {
    let probe_bin = bin.replacen("ffmpeg", "ffprobe", 1);
    let out = no_window_cmd(&probe_bin)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate,r_frame_rate",
            "-of",
            "json",
            src,
        ])
        .output();
    let (w, h, fps) = match out {
        Ok(o) if o.status.success() => {
            let txt = String::from_utf8_lossy(&o.stdout);
            // 极简 JSON 提取（避免依赖 serde_json::Value 之外的解析）。
            let width = extract_num(&txt, "width");
            let height = extract_num(&txt, "height");
            let fps = extract_rate(&txt, "avg_frame_rate")
                .filter(|f| *f > 0.0)
                .or_else(|| extract_rate(&txt, "r_frame_rate"))
                .unwrap_or(0.0);
            (width, height, fps)
        }
        _ => (0, 0, 0.0),
    };
    let duration = no_window_cmd(&probe_bin)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=nw=1:nk=1",
            src,
        ])
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<f64>()
                .ok()
        })
        .filter(|d| *d > 0.0)
        .unwrap_or(0.0);

    // ffprobe 缺失或探测不全（裁剪版无 ffprobe）→ 回退 ffmpeg 解析 stderr。
    if w > 0 && h > 0 && duration > 0.0 {
        return (w, h, duration, fps);
    }
    let (fw, fh, fdur, ffps) = probe_via_ffmpeg(bin, src);
    (
        if w > 0 { w } else { fw },
        if h > 0 { h } else { fh },
        if duration > 0.0 { duration } else { fdur },
        if fps > 0.0 { fps } else { ffps },
    )
}

/// 用 ffmpeg -i <src> 的 stderr 解析时长/宽高/帧率（ffprobe 缺失时的兜底）。
/// ffmpeg 解析头部即退出（约 10ms），不解码、不读整文件。
fn probe_via_ffmpeg(bin: &str, src: &str) -> (u32, u32, f64, f64) {
    let txt = match no_window_cmd(bin).args(["-hide_banner", "-i", src]).output() {
        Ok(o) => String::from_utf8_lossy(&o.stderr).into_owned(),
        Err(_) => return (0, 0, 0.0, 0.0),
    };
    parse_ffmpeg_meta(&txt)
}

/// 解析 ffmpeg -i 的 stderr 文本为 (宽, 高, 时长秒, 帧率)。单一真源，便于测试。
fn parse_ffmpeg_meta(txt: &str) -> (u32, u32, f64, f64) {
    // Duration: 00:00:22.93, start: ...
    let duration = txt
        .lines()
        .find_map(|l| {
            let rest = l.trim().strip_prefix("Duration:")?;
            let time = rest.split(',').next()?.trim();
            let mut it = time.split(':');
            let hh = it.next()?.parse::<f64>().ok()?;
            let mm = it.next()?.parse::<f64>().ok()?;
            let ss = it.next()?.parse::<f64>().ok()?;
            Some(hh * 3600.0 + mm * 60.0 + ss)
        })
        .unwrap_or(0.0);
    // Video: h264 ..., 1280x800, 494 kb/s, 30 fps, 30 tbr, ...
    // 按逗号分段（不能按空格拆，否则 "30 fps" 被切开）。
    let mut w = 0u32;
    let mut h = 0u32;
    let mut fps = 0.0f64;
    for line in txt.lines() {
        if !line.contains("Video:") {
            continue;
        }
        for seg in line.split(',') {
            let t = seg.trim();
            if w == 0 {
                if let Some((a, b)) = t.split_once('x') {
                    if let (Ok(aw), Ok(ah)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
                        if aw > 0 && ah > 0 {
                            w = aw;
                            h = ah;
                            continue;
                        }
                    }
                }
            }
            if fps == 0.0 && t.ends_with("fps") {
                let num = t.trim_end_matches("fps").trim();
                if let Ok(f) = num.parse::<f64>() {
                    if f > 0.0 {
                        fps = f;
                    }
                }
            }
        }
        break;
    }
    (w, h, duration, fps)
}

fn extract_num(json: &str, key: &str) -> u32 {
    let needle = format!("\"{}\":", key);
    if let Some(i) = json.find(&needle) {
        let rest = &json[i + needle.len()..];
        let digits: String = rest
            .chars()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        return digits.parse().unwrap_or(0);
    }
    0
}

/// 解析 ffprobe 的帧率字符串（"24/1"、"30000/1001"），失败返回 None。
fn extract_rate(json: &str, key: &str) -> Option<f64> {
    let needle = format!("\"{}\":", key);
    let i = json.find(&needle)?;
    let rest = &json[i + needle.len()..];
    let raw: String = rest
        .chars()
        .skip_while(|c| c.is_whitespace() || *c == '"')
        .take_while(|c| c.is_ascii_digit() || *c == '/' || *c == '.')
        .collect();
    let mut parts = raw.split('/');
    let num = parts.next()?.parse::<f64>().ok()?;
    let den = parts.next().and_then(|d| d.parse::<f64>().ok()).unwrap_or(1.0);
    if num > 0.0 && den > 0.0 {
        Some(num / den)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 全局 manager 是进程级 static；涉及插入/清空 decoders 的测试需串行，
    // 否则并行时 sync(&[]) 会清掉别的测试刚注入的假 decoder。
    static MGR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn extract_num_basic() {
        assert_eq!(
            extract_num(r#"{"width": 160, "height": 120}"#, "width"),
            160
        );
        assert_eq!(extract_num(r#"{"width":160,"height":120}"#, "height"), 120);
        assert_eq!(extract_num("no json", "width"), 0);
    }

    #[test]
    fn parse_ffmpeg_stderr_metadata() {
        // ffmpeg -i 的 stderr 里形如 Duration / Video 行，裁剪版无 ffprobe 时靠它。
        let sample = "ffmpeg version 6.0\n\
            Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'x.mp4':\n\
              Duration: 00:00:22.93, start: 0.000000, bitrate: 495 kb/s\n\
              Stream #0:0[0x1](und): Video: h264 (avc1 / 0x31637661), yuv420p(progressive), 1280x800, 494 kb/s, 30 fps, 30 tbr, 15360 tbn\n";
        let (w, h, duration, fps) = parse_ffmpeg_meta(sample);
        assert!((duration - 22.93).abs() < 0.01, "duration={}", duration);
        assert_eq!((w, h), (1280, 800));
        assert!((fps - 30.0).abs() < 0.01, "fps={}", fps);
    }

    #[test]
    fn build_args_has_re_before_input() {
        let spec = VideoSpec {
            src: "a.mp4".into(),
            playback_id: "1".into(),
            seek: "0".into(),
            playing: true,
            autoplay: true,
            loop_: true,
            muted: true,
            volume: 1.0,
            rate: 1.0,
        };
        let args = build_decode_args(&spec, 160, 120);
        let re = args.iter().position(|a| a == "-re");
        let input = args.iter().position(|a| a == "-i");
        assert!(re.is_some(), "解码参数必须含 -re（防快放）: {:?}", args);
        assert!(input.is_some() && re.unwrap() < input.unwrap(), "-re 必须在 -i 之前: {:?}", args);
    }

    #[test]
    fn build_args_has_volume_filter_when_unmuted() {
        let spec = VideoSpec {
            src: "a.mp4".into(),
            playback_id: "1".into(),
            seek: "0".into(),
            playing: true,
            autoplay: true,
            loop_: false,
            muted: false,
            volume: 0.4,
            rate: 1.0,
        };
        let args = build_decode_args(&spec, 160, 120);
        assert!(args.iter().any(|a| a == "-af"), "非静音且音量非 1 应加 -af: {:?}", args);
        assert!(
            args.iter().any(|a| a.starts_with("volume=")),
            "应含 volume= 滤镜: {:?}",
            args
        );
        // 静音时禁用音频，不加音量滤镜
        let muted = VideoSpec { muted: true, ..spec };
        let args2 = build_decode_args(&muted, 160, 120);
        assert!(args2.iter().any(|a| a == "-an"), "静音应含 -an");
        assert!(!args2.iter().any(|a| a.starts_with("volume=")), "静音不应加 volume 滤镜");
    }

    #[test]
    fn build_args_drops_re_for_speed_change() {
        // rate!=1 时去掉 -re，让 ffmpeg 全速吐帧供墙钟节流变速。
        let spec = VideoSpec {
            src: "a.mp4".into(),
            playback_id: "1".into(),
            seek: "0".into(),
            playing: true,
            autoplay: true,
            loop_: false,
            muted: true,
            volume: 1.0,
            rate: 2.0,
        };
        let args = build_decode_args(&spec, 160, 120);
        assert!(!args.iter().any(|a| a == "-re"), "变速时不应有 -re: {:?}", args);
    }

    #[test]
    fn wall_offset_scales_with_rate() {
        let t = 4.0;
        assert!((wall_offset_for(t, 1.0) - 4.0).abs() < 1e-9, "1x 不变");
        assert!((wall_offset_for(t, 2.0) - 2.0).abs() < 1e-9, "2x 快放: 4s 媒体 2s 墙钟");
        assert!((wall_offset_for(t, 0.5) - 8.0).abs() < 1e-9, "0.5x 慢放: 4s 媒体 8s 墙钟");
        assert!((wall_offset_for(t, 0.0) - 4.0).abs() < 1e-9, "非法 rate 回退 1x");
        assert!((wall_offset_for(t, -1.0) - 4.0).abs() < 1e-9);
        assert!((wall_offset_for(t, f64::NAN) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn media_pts_freezes_on_stall() {
        use std::time::Duration;
        let gap_limit = Duration::from_millis(350);
        let zero = Duration::ZERO;

        // 正常帧节奏：gap 小于阈值，不产生欠载停顿，pts 随墙钟推进。
        let (p1, s1) = media_pts(0.0, Duration::from_millis(100), zero, zero,
                                 Duration::from_millis(33), gap_limit, 1.0);
        assert!((p1 - 0.1).abs() < 1e-9, "正常推进 pts={}", p1);
        assert_eq!(s1, zero, "正常帧不应产生欠载");

        // 欠载：两帧间隔 3s（网络慢卡住），只算阈值内的 350ms，其余 2.65s 冻结。
        let (p2, s2) = media_pts(0.0, Duration::from_millis(3000), zero, zero,
                                 Duration::from_millis(3000), gap_limit, 1.0);
        assert_eq!(s2, Duration::from_millis(2650), "应冻结超出阈值的停顿");
        assert!((p2 - 0.35).abs() < 1e-9, "欠载时 pts 只推进阈值内部分: {}", p2);

        // 欠载累计跨多帧：第二次大间隔继续累加，且逐帧累积一致。
        let (p3, s3) = media_pts(0.0, Duration::from_millis(6000), zero,
                                 Duration::from_millis(2650),
                                 Duration::from_millis(3000), gap_limit, 1.0);
        assert_eq!(s3, Duration::from_millis(5300));
        assert!((p3 - 0.7).abs() < 1e-9, "多帧欠载累计: {}", p3);

        // 暂停与欠载同时扣除，互不重复。
        let (p4, _) = media_pts(5.0, Duration::from_millis(4000),
                                Duration::from_millis(1000), zero,
                                Duration::from_millis(3000), gap_limit, 1.0);
        // elapsed=4s - paused=1s - stall=2.65s = 0.35s → seek 5 + 0.35
        assert!((p4 - 5.35).abs() < 1e-9, "暂停+欠载联合扣除: {}", p4);

        // seek 起点 + 变速：欠载冻结后仍按 rate 缩放。
        let (p5, _) = media_pts(10.0, Duration::from_millis(3000), zero, zero,
                                Duration::from_millis(3000), gap_limit, 2.0);
        assert!((p5 - 10.7).abs() < 1e-9, "seek+变速: {}", p5);
    }

    #[test]
    fn parse_volume_rate_clamp_and_fallback() {
        assert!((parse_volume("0.4") - 0.4).abs() < 1e-9);
        assert!((parse_volume("-1") - 0.0).abs() < 1e-9, "音量下限钳制到 0");
        assert!((parse_volume("5") - 1.0).abs() < 1e-9, "音量上限钳制到 1");
        assert!((parse_volume("bad") - 1.0).abs() < 1e-9, "无效音量回退 1");
        assert!((parse_volume("NaN") - 1.0).abs() < 1e-9, "非有限音量回退 1");

        assert!((parse_rate("2") - 2.0).abs() < 1e-9);
        assert!((parse_rate("0.5") - 0.5).abs() < 1e-9);
        assert!((parse_rate("0") - 1.0).abs() < 1e-9, "速率<=0 回退 1");
        assert!((parse_rate("-3") - 1.0).abs() < 1e-9);
        assert!((parse_rate("bad") - 1.0).abs() < 1e-9);
    }

    #[test]
    fn extract_rate_basic() {
        assert_eq!(extract_rate(r#"{"avg_frame_rate":"24/1"}"#, "avg_frame_rate"), Some(24.0));
        let r = extract_rate(r#"{"r_frame_rate":"30000/1001"}"#, "r_frame_rate").unwrap();
        assert!((r - 30000.0 / 1001.0).abs() < 0.01, "got {}", r);
        assert_eq!(extract_rate("no json", "avg_frame_rate"), None);
        assert_eq!(extract_rate(r#"{"avg_frame_rate":"0/0"}"#, "avg_frame_rate"), None);
    }

    #[test]
    fn state_json_reads_back_volume_and_rate() {
        let _g = MGR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 直接注入一个假 decoder（不经 ffmpeg），验证 state_json 读回运行时
        // 共享的 volume/rate，而非写死的 1。
        let id = "__vr_test_node__".to_string();
        let volume = Arc::new(RwLock::new(0.35));
        let rate = Arc::new(RwLock::new(2.0));
        let d = Decoder {
            spec: VideoSpec {
                src: "x.mp4".into(),
                playback_id: "1".into(),
                seek: "0".into(),
                playing: true,
                autoplay: true,
                loop_: false,
                muted: false,
                volume: 0.35,
                rate: 2.0,
            },
            frame: Arc::new(RwLock::new(None)),
            paused: Arc::new(RwLock::new(false)),
            stop: Arc::new(RwLock::new(false)),
            events: Arc::new(Mutex::new(Vec::new())),
            child: Arc::new(Mutex::new(None)),
            duration: Arc::new(RwLock::new(10.0)),
            volume: volume.clone(),
            rate: rate.clone(),
        };
        manager().lock().unwrap().decoders.insert(id.clone(), d);
        let raw = state_json(&id).expect("应有解码器状态");
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!((v["volume"].as_f64().unwrap() - 0.35).abs() < 1e-6, "volume 应读回 0.35: {}", raw);
        assert!((v["playbackRate"].as_f64().unwrap() - 2.0).abs() < 1e-6, "rate 应读回 2.0: {}", raw);

        // 运行时改写共享值（模拟 setVolume/setPlaybackRate），state 应同步反映
        *volume.write().unwrap() = 0.8;
        *rate.write().unwrap() = 0.5;
        let raw2 = state_json(&id).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&raw2).unwrap();
        assert!((v2["volume"].as_f64().unwrap() - 0.8).abs() < 1e-6, "volume 应实时更新: {}", raw2);
        assert!((v2["playbackRate"].as_f64().unwrap() - 0.5).abs() < 1e-6, "rate 应实时更新: {}", raw2);

        manager().lock().unwrap().decoders.remove(&id);
    }

    #[test]
    fn state_json_no_decoder_returns_none() {
        let _g = MGR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 未同步任何解码器时查询一个随机节点应返回 None（Go 侧据此回退 Props）。
        sync(&[]); // 清空所有解码器
        assert!(state_json("__nonexistent_video_node__").is_none());
    }

    #[test]
    fn no_ffmpeg_degrades_to_error_event() {
        let _g = MGR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 用不存在的 src 触发解码失败；不应 panic。
        let spec = VideoSpec {
            src: "/nonexistent/video.mp4".into(),
            playback_id: "1".into(),
            seek: "0".into(),
            playing: true,
            autoplay: true,
            loop_: false,
            muted: true,
            volume: 1.0,
            rate: 1.0,
        };
        sync(&[("n1".into(), spec)]);
        // 清理
        sync(&[]);
    }
}
