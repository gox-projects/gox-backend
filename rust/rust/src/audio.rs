//! audio 原语：ffmpeg 子进程音频播放器（Rust 侧）。
//!
//! 与 video 同构的进程管理 + 状态 JSON 模式，但不产出帧——ffmpeg 解码音频后
//! 直出平台音频设备（Linux PulseAudio / macOS CoreAudio / Windows WASAPI），
//! 零新增 crate 依赖，静态库体积不变。
//!
//! 线程模型：每个 audio 一个播放进程；Manager 存共享状态（paused/stop/duration/
//! 播放起点），UI 线程经 state_json 读实时状态，sync 按 Props 变化重建/调整进程。
//!
//! pause 用 kill + 记住 currentTime，resume 用 -ss 从该点重启；seek/volume/rate
//! 也通过带参数重启实现（音频进程无法像 rawvideo 那样轻量改共享状态）。
//! 缺 ffmpeg 或设备时发 error 事件，安全降级不 panic。

use std::collections::{HashMap, HashSet};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

/// Windows 上启动 ffmpeg 不弹 CMD 黑框（CREATE_NO_WINDOW）。非 Windows 空操作。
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

/// 播放器回传给宿主的事件。
#[derive(Clone, Debug)]
pub struct AudioEvent {
    pub node_id: String,
    pub kind: String, // audiostate / audiometa / audiotime
    pub text: String,
}

/// 播放参数（来自节点 Props）。
#[derive(Clone, Debug, PartialEq)]
pub struct AudioSpec {
    pub src: String,
    pub playback_id: String,
    pub seek: String,
    pub playing: bool,
    pub autoplay: bool,
    pub loop_: bool,
    pub muted: bool,
    pub volume: f64,
    pub rate: f64,
}

pub fn parse_volume(s: &str) -> f64 {
    let v = s.parse::<f64>().unwrap_or(1.0);
    if !v.is_finite() { return 1.0; }
    v.clamp(0.0, 1.0)
}

pub fn parse_rate(s: &str) -> f64 {
    let r = s.parse::<f64>().unwrap_or(1.0);
    if !r.is_finite() || r <= 0.0 { return 1.0; }
    r
}

/// 单个音频播放器句柄。
struct Decoder {
    spec: AudioSpec,
    paused: Arc<RwLock<bool>>,
    stop: Arc<RwLock<bool>>,
    child: Arc<Mutex<Option<Child>>>,
    duration: Arc<RwLock<f64>>,
    /// 本轮播放起点（墙钟）；currentTime = start_elapsed*rate + seek_base。
    play_start: Arc<RwLock<Option<Instant>>>,
    seek_base: Arc<RwLock<f64>>,
    events: Arc<Mutex<Vec<AudioEvent>>>,
    /// 是否已自然结束（进程退出）。
    ended: Arc<RwLock<bool>>,
}

/// 判断两个 spec 是否需要重启播放进程。
fn needs_restart(a: &AudioSpec, b: &AudioSpec) -> bool {
    a.src != b.src
        || a.playback_id != b.playback_id
        || a.seek != b.seek
        || a.loop_ != b.loop_
        || a.muted != b.muted
        || (a.volume - b.volume).abs() > f64::EPSILON
        || (a.rate - b.rate).abs() > f64::EPSILON
}

struct Manager {
    decoders: HashMap<String, Decoder>,
    events: Vec<AudioEvent>,
    bin: Option<String>,
}

fn manager() -> &'static Mutex<Manager> {
    static M: std::sync::OnceLock<Mutex<Manager>> = std::sync::OnceLock::new();
    M.get_or_init(|| Mutex::new(Manager {
        decoders: HashMap::new(),
        events: Vec::new(),
        bin: None,
    }))
}

fn ffmpeg_bin() -> String {
    let mut m = manager().lock().unwrap();
    if let Some(ref b) = m.bin { return b.clone(); }
    let bin = crate::util::resolve_ffmpeg_bin();
    m.bin = Some(bin.clone());
    bin
}

/// 平台音频输出参数：ffmpeg 输出格式 + 设备名。
/// 返回 (format, device)；无平台匹配时回退 ("", "")——调用方据此降级。
///
/// Windows：ffmpeg 9.x 预编译版已移除 wasapi/dsound 输出设备，`-f wasapi`
/// 会直接失败。改用 `-f s16le pipe:1` 让 ffmpeg 解码出 PCM，由
/// audio_output_win（winmm waveOut）播放。format="s16le" 是这一路的标记。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn platform_output() -> (&'static str, &'static str) {
    #[cfg(target_os = "linux")]
    { ("pulse", "default") }
    #[cfg(target_os = "macos")]
    { ("coreaudio", "default") }
    #[cfg(target_os = "windows")]
    { ("s16le", "") }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    { ("", "") }
}

/// 是否走 PCM-to-stdout 播放路径（Windows waveOut）。
#[cfg(target_os = "windows")]
fn is_pcm_mode(format: &str) -> bool { format == "s16le" }
#[cfg(not(target_os = "windows"))]
fn is_pcm_mode(_format: &str) -> bool { false }

/// 组装 ffmpeg 播放参数（纯函数，便于单测）。
/// seek>0 用 -ss；loop 用 -stream_loop -1；muted 用 -an；volume 用 -af volume；
/// rate 用 -af atempo（ constrain 0.5..2，ffmpeg 支持的合法范围）。
pub fn build_play_args(spec: &AudioSpec, format: &str, device: &str) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(), "-loglevel".into(), "error".into(),
        "-nostdin".into(), "-y".into(),
    ];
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
    } else {
        let mut filters: Vec<String> = Vec::new();
        if (spec.volume - 1.0).abs() > f64::EPSILON {
            filters.push(format!("volume={:.3}", spec.volume));
        }
        if (spec.rate - 1.0).abs() > f64::EPSILON {
            // atempo 合法范围 0.5..2.0；超出则串接多个滤镜。
            let mut r = spec.rate;
            while r > 2.0 { filters.push("atempo=2.0".into()); r /= 2.0; }
            while r < 0.5 { filters.push("atempo=0.5".into()); r /= 0.5; }
            if (r - 1.0).abs() > f64::EPSILON {
                filters.push(format!("atempo={:.3}", r));
            }
        }
    if !filters.is_empty() {
        args.push("-af".into());
        args.push(filters.join(","));
    }
    }
    if is_pcm_mode(format) {
        // Windows：输出 s16le PCM 到 stdout，由 waveOut 播放。
        // 固定 44.1kHz 立体声，与 audio_output_win 的 WAVEFORMATEX 一致。
        args.push("-ar".into());
        args.push("44100".into());
        args.push("-ac".into());
        args.push("2".into());
        args.push("-f".into());
        args.push("s16le".into());
        args.push("pipe:1".into());
    } else if !format.is_empty() {
        args.push("-f".into());
        args.push(format.into());
        args.push(device.into());
    } else {
        // 无平台输出格式：输出到 null 设备（保证进程存活/可测，只是不发声）。
        args.push("-f".into());
        args.push("null".into());
        args.push("-".into());
    }
    args
}

/// 读时长：优先 ffprobe，缺失（裁剪版无 ffprobe）时回退 ffmpeg 解析 stderr。
fn probe_duration(bin: &str, src: &str) -> f64 {
    let probe_bin = bin.replacen("ffmpeg", "ffprobe", 1);
    let d = no_window_cmd(&probe_bin)
        .args(["-v", "error", "-show_entries", "format=duration",
               "-of", "default=nw=1:nk=1", src])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok())
        .unwrap_or(0.0);
    if d > 0.0 {
        return d;
    }
    // ffmpeg -i 的 stderr 里有 "Duration: HH:MM:SS.ss"。
    let txt = match no_window_cmd(bin).args(["-hide_banner", "-i", src]).output() {
        Ok(o) => String::from_utf8_lossy(&o.stderr).into_owned(),
        Err(_) => return 0.0,
    };
    for line in txt.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("Duration:") {
            let time = rest.split(',').next().unwrap_or("").trim();
            let mut it = time.split(':');
            if let (Some(hh), Some(mm), Some(ss)) = (it.next(), it.next(), it.next()) {
                if let (Ok(h), Ok(m), Ok(s)) =
                    (hh.parse::<f64>(), mm.parse::<f64>(), ss.parse::<f64>())
                {
                    return h * 3600.0 + m * 60.0 + s;
                }
            }
        }
    }
    0.0
}

/// 同步播放器集合：对每个 node_id 确保 spec 对应的播放器；清理消失节点。
pub fn sync(specs: &[(String, AudioSpec)]) {
    let seen: HashSet<String> = specs.iter().map(|(id, _)| id.clone()).collect();
    let mut to_stop: Vec<Decoder> = Vec::new();
    let mut to_spawn: Vec<(String, AudioSpec)> = Vec::new();
    {
        let mut m = manager().lock().unwrap();
        for (id, spec) in specs {
            let need_restart = match m.decoders.get_mut(id) {
                None => true,
                Some(d) => {
                    let want_paused = !spec.playing;
                    // 轻量 playing 变化：只切暂停标志（进程仍在跑，currentTime 冻结）。
                    let np = *d.paused.read().unwrap() != want_paused;
                    if np {
                        if want_paused {
                            // 暂停：冻结当前时间到 seek_base，停进程。
                            let cur = current_time_inner(d);
                            *d.seek_base.write().unwrap() = cur;
                            *d.play_start.write().unwrap() = None;
                            kill_child(d);
                        }
                        *d.paused.write().unwrap() = want_paused;
                        if !want_paused {
                            // 恢复：用 seek_base 重启。
                            d.spec.seek = d.seek_base.read().unwrap().to_string();
                            to_spawn.push((id.clone(), d.spec.clone()));
                            if let Some(old) = m.decoders.remove(id) { to_stop.push(old); }
                            continue;
                        }
                    }
                    needs_restart(&d.spec, spec)
                }
            };
            if need_restart {
                if let Some(old) = m.decoders.remove(id) { to_stop.push(old); }
                to_spawn.push((id.clone(), spec.clone()));
            }
        }
        let gone: Vec<String> = m.decoders.keys().filter(|k| !seen.contains(*k)).cloned().collect();
        for id in gone {
            if let Some(d) = m.decoders.remove(&id) { to_stop.push(d); }
        }
    }
    for mut d in to_stop { d.stop(); }
    let bin = if to_spawn.is_empty() { String::new() } else { ffmpeg_bin() };
    let (fmt, dev) = platform_output();
    for (id, spec) in to_spawn {
        let paused = Arc::new(RwLock::new(!spec.autoplay && !spec.playing));
        let stop = Arc::new(RwLock::new(false));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let duration: Arc<RwLock<f64>> = Arc::new(RwLock::new(0.0));
        let play_start: Arc<RwLock<Option<Instant>>> = Arc::new(RwLock::new(None));
        let seek_base: Arc<RwLock<f64>> = Arc::new(RwLock::new(
            spec.seek.parse::<f64>().unwrap_or(0.0),
        ));
        let events: Arc<Mutex<Vec<AudioEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(RwLock::new(false));
        let decoder = Decoder {
            spec: spec.clone(), paused: paused.clone(), stop: stop.clone(),
            child: child.clone(), duration: duration.clone(),
            play_start: play_start.clone(), seek_base: seek_base.clone(),
            events: events.clone(), ended: ended.clone(),
        };
        if bin.is_empty() || spec.src.trim().is_empty() || (fmt.is_empty() && false) {
            events.lock().unwrap().push(AudioEvent {
                node_id: id.clone(), kind: "audiostate".into(), text: "error".into(),
            });
        } else {
            spawn_play(bin.clone(), id.clone(), spec.clone(), fmt, dev,
                       child, duration, play_start, seek_base, events, ended, stop,
                       paused.clone());
        }
        manager().lock().unwrap().decoders.insert(id, decoder);
    }
}

fn kill_child(d: &Decoder) {
    if let Some(c) = d.child.lock().unwrap().as_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

impl Decoder {
    fn stop(&mut self) {
        *self.stop.write().unwrap() = true;
        kill_child(self);
    }
}

fn current_time_inner(d: &Decoder) -> f64 {
    let base = *d.seek_base.read().unwrap();
    let rate = if d.spec.rate > 0.0 { d.spec.rate } else { 1.0 };
    let own = if let Some(start) = *d.play_start.read().unwrap() {
        base + start.elapsed().as_secs_f64() * rate
    } else {
        base
    };
    // 同源跟随：VidPeek 的 <audio> 与 <video> 指向同一本地代理 URL，
    // 视频解码线程发布主时钟（含欠载冻结）。当主时钟存在且与自身进度接近
    // （差值 < 2s，排除纯音乐/不同源场景）时跟随它，音画彻底锁在同一时刻。
    if let Some(master) = crate::playclock::get() {
        if (master - own).abs() < 2.0 {
            return master;
        }
    }
    own
}

/// 启动一个 ffmpeg 播放进程，并起一个轻量线程轮询进度/结束。
fn spawn_play(
    bin: String, node_id: String, spec: AudioSpec,
    format: &'static str, device: &'static str,
    child_slot: Arc<Mutex<Option<Child>>>,
    duration_out: Arc<RwLock<f64>>,
    play_start: Arc<RwLock<Option<Instant>>>,
    seek_base: Arc<RwLock<f64>>,
    events: Arc<Mutex<Vec<AudioEvent>>>,
    ended: Arc<RwLock<bool>>,
    stop: Arc<RwLock<bool>>,
    paused: Arc<RwLock<bool>>,
) {
    let duration = probe_duration(&bin, &spec.src);
    *duration_out.write().unwrap() = duration;
    if let Ok(meta) = serde_json::to_string(&serde_json::json!({ "duration": duration })) {
        events.lock().unwrap().push(AudioEvent {
            node_id: node_id.clone(), kind: "audiometa".into(), text: meta,
        });
    }
    let args = build_play_args(&spec, format, device);
    let pcm_mode = is_pcm_mode(format);
    let result = no_window_cmd(&bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(if pcm_mode { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::null())
        .spawn();
    let mut child = match result {
        Ok(c) => c,
        Err(_) => {
            events.lock().unwrap().push(AudioEvent {
                node_id, kind: "audiostate".into(), text: "error".into(),
            });
            return;
        }
    };
    // Windows PCM 路径：把 ffmpeg 的 stdout（s16le）交给 waveOut 播放线程。
    #[cfg(target_os = "windows")]
    if pcm_mode {
        if let Some(stdout) = child.stdout.take() {
            let ev = events.clone();
            let nid = node_id.clone();
            let stop_w = stop.clone();
            // 音画同步：传给 waveOut 线程本轮音频起播的媒体时间（seek 点），
            // 让它能算出"扬声器正在响哪一刻"并与视频主时钟对齐。
            let base = *seek_base.read().unwrap();
            std::thread::spawn(move || {
                let mut src = stdout;
                if let Err(e) = crate::audio_output_win::play_pcm(&mut src, &stop_w, base) {
                    ev.lock().unwrap().push(AudioEvent {
                        node_id: nid, kind: "audiostate".into(), text: "error".into(),
                    });
                    let _ = e;
                }
            });
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = pcm_mode;
    let paused_snapshot = *paused.read().unwrap();
    *child_slot.lock().unwrap() = Some(child);
    if !paused_snapshot {
        *play_start.write().unwrap() = Some(Instant::now());
    }
    events.lock().unwrap().push(AudioEvent {
        node_id: node_id.clone(), kind: "audiostate".into(),
        text: if paused_snapshot { "paused".into() } else { "playing".into() },
    });

    // 轮询线程：检测进程自然结束 + 节流 audiotime 事件。
    std::thread::spawn(move || {
        let mut last = Instant::now();
        loop {
            if *stop.read().unwrap() { break; }
            std::thread::sleep(std::time::Duration::from_millis(100));
            let finished = {
                let mut slot = child_slot.lock().unwrap();
                match slot.as_mut() {
                    Some(c) => matches!(c.try_wait(), Ok(Some(_))),
                    None => true,
                }
            };
            if finished {
                *ended.write().unwrap() = true;
                events.lock().unwrap().push(AudioEvent {
                    node_id: node_id.clone(), kind: "audiostate".into(), text: "ended".into(),
                });
                break;
            }
            if last.elapsed() >= std::time::Duration::from_millis(250) {
                last = Instant::now();
                let base = *seek_base.read().unwrap();
                let rate = if spec.rate > 0.0 { spec.rate } else { 1.0 };
                let cur = base + play_start.read().unwrap()
                    .map(|s| s.elapsed().as_secs_f64() * rate).unwrap_or(0.0);
                events.lock().unwrap().push(AudioEvent {
                    node_id: node_id.clone(), kind: "audiotime".into(),
                    text: format!("{:.2}", cur),
                });
            }
        }
    });
}

/// drain 事件。
pub fn take_events() -> Vec<AudioEvent> {
    let mut m = manager().lock().unwrap();
    let mut out = std::mem::take(&mut m.events);
    for d in m.decoders.values() {
        let mut evs = d.events.lock().unwrap();
        out.append(&mut evs);
    }
    out
}

/// 播放状态 JSON（供 ref AudioHandle 读实时值）。字段对齐 scene.AudioState。
pub fn state_json(id: &str) -> Option<String> {
    let m = manager().lock().unwrap();
    let d = m.decoders.get(id)?;
    let cur = current_time_inner(d);
    let duration = *d.duration.read().unwrap();
    let paused = *d.paused.read().unwrap();
    let ended = *d.ended.read().unwrap();
    let vol = d.spec.volume;
    let rate = d.spec.rate;
    Some(format!(
        "{{\"currentTime\":{:.3},\"duration\":{:.3},\"volume\":{:.3},\"playbackRate\":{:.3},\"paused\":{},\"ended\":{},\"muted\":{},\"loop\":{}}}",
        cur, duration, vol, rate, paused, ended, d.spec.muted, d.spec.loop_
    ))
}

/// 是否有活跃播放器（供帧调度保活）。
pub fn has_active() -> bool {
    let m = manager().lock().unwrap();
    m.decoders.values().any(|d| !*d.stop.read().unwrap() && d.spec.playing && !*d.paused.read().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> AudioSpec {
        AudioSpec {
            src: "a.mp3".into(), playback_id: "1".into(), seek: "0".into(),
            playing: true, autoplay: true, loop_: false, muted: false,
            volume: 1.0, rate: 1.0,
        }
    }

    #[test]
    fn parse_volume_rate_clamp() {
        assert!((parse_volume("0.4") - 0.4).abs() < 1e-9);
        assert!((parse_volume("-1") - 0.0).abs() < 1e-9);
        assert!((parse_volume("5") - 1.0).abs() < 1e-9);
        assert!((parse_volume("bad") - 1.0).abs() < 1e-9);
        assert!((parse_rate("2") - 2.0).abs() < 1e-9);
        assert!((parse_rate("0") - 1.0).abs() < 1e-9);
        assert!((parse_rate("bad") - 1.0).abs() < 1e-9);
    }

    #[test]
    fn build_args_basic_and_output() {
        let args = build_play_args(&spec(), "pulse", "default");
        assert!(args.iter().any(|a| a == "-i"));
        assert!(args.iter().any(|a| a == "pulse"));
        assert!(args.iter().any(|a| a == "default"));
        assert!(!args.iter().any(|a| a == "-af"), "默认音量/速率不加 -af");
    }

    #[test]
    fn build_args_volume_and_rate() {
        let s = AudioSpec { volume: 0.5, rate: 2.0, ..spec() };
        let args = build_play_args(&s, "pulse", "default");
        let af = args.iter().position(|a| a == "-af").expect("应有 -af");
        let filters = &args[af + 1];
        assert!(filters.contains("volume=0.500"), "{}", filters);
        assert!(filters.contains("atempo=2.000"), "{}", filters);
    }

    #[test]
    fn build_args_high_rate_splits_atempo() {
        let s = AudioSpec { rate: 4.0, ..spec() };
        let args = build_play_args(&s, "pulse", "default");
        let af = args.iter().position(|a| a == "-af").unwrap();
        let filters = &args[af + 1];
        assert!(filters.contains("atempo=2.0"), "超范围速率应拆分: {}", filters);
    }

    #[test]
    fn build_args_muted_and_seek() {
        let s = AudioSpec { muted: true, seek: "5".into(), ..spec() };
        let args = build_play_args(&s, "pulse", "default");
        assert!(args.iter().any(|a| a == "-an"), "静音应 -an");
        assert!(args.iter().any(|a| a == "-ss"), "seek 应 -ss");
        assert!(!args.iter().any(|a| a == "-af"), "静音无 -af");
    }

    #[test]
    fn needs_restart_detects_changes() {
        let a = spec();
        assert!(!needs_restart(&a, &a.clone()));
        assert!(needs_restart(&a, &AudioSpec { volume: 0.5, ..a.clone() }));
        assert!(needs_restart(&a, &AudioSpec { rate: 2.0, ..a.clone() }));
        assert!(needs_restart(&a, &AudioSpec { seek: "3".into(), ..a.clone() }));
        // playing 变化不重启。
        assert!(!needs_restart(&a, &AudioSpec { playing: false, ..a.clone() }));
    }

    #[test]
    fn state_json_no_decoder_returns_none() {
        manager().lock().unwrap().decoders.clear();
        assert!(state_json("__nonexistent__").is_none());
    }
}
