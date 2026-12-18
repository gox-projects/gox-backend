//! Windows waveOut PCM 播放器（零外部 crate，直连 winmm.dll）。
//!
//! 背景：ffmpeg 9.x 起预编译版移除了 wasapi/dsound 音频输出设备，旧的
//! `ffmpeg -f wasapi default` 方案彻底失效。改为让 ffmpeg 解码出 s16le PCM
//! 写到 stdout，本模块用 Windows 系统自带的 waveOut API 播放这些 PCM。
//!
//! 设计：
//! - 固定采样率 44100 / 双声道 / s16le（与 audio.rs 的 ffmpeg 参数一致）。
//! - 环形缓冲：N 块 WAVEHDR 轮转，write 前回收已 WHDR_DONE 的块。
//! - 播放线程从调用方提供的 `Read` 源持续读 PCM；读满一块就 waveOutWrite。
//! - stop 标志置位时 waveOutReset + waveOutClose，线程退出。
//! - Windows 之外全部空实现（返回 Err），调用方据此降级。

#![cfg(target_os = "windows")]

use std::ffi::c_void;
use std::io::Read;
use std::sync::{Arc, RwLock};

#[link(name = "winmm")]
extern "system" {
    fn waveOutOpen(
        phwo: *mut HWAVEOUT,
        u_device_id: u32,
        pwfx: *const WAVEFORMATEX,
        dw_callback: usize,
        dw_callback_instance: usize,
        fdw_open: u32,
    ) -> u32;
    fn waveOutClose(hwo: HWAVEOUT) -> u32;
    fn waveOutPrepareHeader(hwo: HWAVEOUT, pwh: *mut WAVEHDR, cb_wh: u32) -> u32;
    fn waveOutUnprepareHeader(hwo: HWAVEOUT, pwh: *mut WAVEHDR, cb_wh: u32) -> u32;
    fn waveOutWrite(hwo: HWAVEOUT, pwh: *mut WAVEHDR, cb_wh: u32) -> u32;
    fn waveOutReset(hwo: HWAVEOUT) -> u32;
}

type HWAVEOUT = *mut c_void;

#[repr(C)]
struct WAVEFORMATEX {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

#[repr(C)]
struct WAVEHDR {
    lp_data: *mut u8,
    dw_buffer_length: u32,
    dw_bytes_recorded: u32,
    dw_flags: u32,
    dw_user: usize,
    dw_user2: usize,
    reserved: [usize; 2],
}

const WAVE_FORMAT_PCM: u16 = 1;
const WHDR_PREPARED: u32 = 0x0000_0002;
const WHDR_DONE: u32 = 0x0000_0001;
const CALLBACK_NULL: u32 = 0x0000_0000;

/// 每块缓冲 100ms：44100*2ch*2byte*0.1s ≈ 17640 字节。
const BLOCK_MS: u32 = 100;
const SAMPLE_RATE: u32 = 44100;
const CHANNELS: u16 = 2;
const BITS: u16 = 16;
const BLOCKS: usize = 6;

/// 阻塞播放：从 `src` 读 s16le PCM 直到 EOF 或 `stop` 置位。
/// 音量由 ffmpeg 的 volume 滤镜处理（见 audio.rs），这里只负责播放。
/// 返回 Err 表示无法打开音频设备（调用方发 error 事件降级）。
pub fn play_pcm<R: Read>(src: &mut R, stop: &Arc<RwLock<bool>>) -> Result<(), String> {
    unsafe {
        let block_bytes = (SAMPLE_RATE * CHANNELS as u32 * BITS as u32 / 8 * BLOCK_MS / 1000) as usize;
        let fmt = WAVEFORMATEX {
            w_format_tag: WAVE_FORMAT_PCM,
            n_channels: CHANNELS,
            n_samples_per_sec: SAMPLE_RATE,
            n_avg_bytes_per_sec: SAMPLE_RATE * CHANNELS as u32 * BITS as u32 / 8,
            n_block_align: CHANNELS * BITS / 8,
            w_bits_per_sample: BITS,
            cb_size: 0,
        };
        let mut hwo: HWAVEOUT = std::ptr::null_mut();
        let r = waveOutOpen(
            &mut hwo,
            0xFFFF_FFFF, // WAVE_MAPPER：系统默认输出设备
            &fmt,
            0,
            0,
            CALLBACK_NULL,
        );
        if r != 0 {
            return Err(format!("waveOutOpen failed: {r}"));
        }

        // 预分配 N 块缓冲 + WAVEHDR（稳定内存：Vec 一旦建好不再移动）。
        let mut blocks: Vec<Vec<u8>> = (0..BLOCKS).map(|_| vec![0u8; block_bytes]).collect();
        let mut headers: Vec<WAVEHDR> = blocks
            .iter_mut()
            .map(|b| WAVEHDR {
                lp_data: b.as_mut_ptr(),
                dw_buffer_length: block_bytes as u32,
                dw_bytes_recorded: 0,
                dw_flags: 0,
                dw_user: 0,
                dw_user2: 0,
                reserved: [0; 2],
            })
            .collect();
        for h in &mut headers {
            let r = waveOutPrepareHeader(hwo, h, std::mem::size_of::<WAVEHDR>() as u32);
            if r != 0 {
                waveOutClose(hwo);
                return Err(format!("waveOutPrepareHeader failed: {r}"));
            }
        }

        let mut next = 0usize; // 下一块要写入的下标
        let mut eof = false;
        loop {
            if *stop.read().unwrap() {
                break;
            }
            // 找到一块已播完（WHDR_DONE）或从未使用的缓冲写入。
            let h = &mut headers[next];
            let busy = (h.dw_flags & WHDR_PREPARED) != 0
                && (h.dw_flags & WHDR_DONE) == 0;
            if busy {
                // 正在播放：稍等再试，避免忙等占满 CPU。
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            // 读满一块（allow partial at EOF）。
            let mut filled = 0usize;
            let data = blocks[next].as_mut_slice();
            while filled < data.len() {
                match src.read(&mut data[filled..]) {
                    Ok(0) => { eof = true; break; }
                    Ok(n) => filled += n,
                    Err(_) => { eof = true; break; }
                }
            }
            if filled == 0 && eof {
                break;
            }
            h.dw_buffer_length = filled as u32;
            h.dw_bytes_recorded = 0;
            h.dw_flags &= !WHDR_DONE;
            waveOutWrite(hwo, h, std::mem::size_of::<WAVEHDR>() as u32);
            next = (next + 1) % BLOCKS;
            // 全部块都排进队列后，等最老的那块播完（自然节流，防止 PCM 读太快）。
            if eof {
                break;
            }
        }

        // 等待剩余缓冲播完（除非 stop）。
        if !*stop.read().unwrap() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(BLOCK_MS as u64 * BLOCKS as u64 + 500);
            loop {
                if *stop.read().unwrap() || std::time::Instant::now() > deadline {
                    break;
                }
                let all_done = headers.iter().all(|h| (h.dw_flags & WHDR_DONE) != 0 || (h.dw_flags & WHDR_PREPARED) == 0);
                if all_done {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        for h in &mut headers {
            waveOutUnprepareHeader(hwo, h, std::mem::size_of::<WAVEHDR>() as u32);
        }
        waveOutReset(hwo);
        waveOutClose(hwo);
        Ok(())
    }
}
