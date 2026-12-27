//! 内存归因探针：分阶段打印 RSS，区分「裸进程 / wgpu Instance+ICD 枚举 /
//! adapter+device / gx_gpu Offscreen」各阶段的开销。
//! 用法：DISPLAY=:99 cargo run --release --example memprobe

use std::time::Duration;

fn rss_kb() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    for line in s.lines() {
        if let Some(v) = line.strip_prefix("VmRSS:") {
            return v
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .unwrap_or(0);
        }
    }
    0
}

fn stage(tag: &str) {
    println!("[memprobe] {} rss={}kB", tag, rss_kb());
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

fn main() {
    std::thread::sleep(Duration::from_millis(1200));
    stage("stage0-bare");

    let instance = wgpu::Instance::new(gx_gpu::wgpu::gx_gpu_backend_env_override());
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    stage(&format!("stage1-instance+icd n={}", adapters.len()));

    std::thread::sleep(Duration::from_millis(1500));

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        ..Default::default()
    }))
    .expect("request_adapter");
    let info = adapter.get_info();
    stage(&format!("stage2-adapter {} ({})", info.name, info.backend));

    let (_device, _queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }),
    )
    .expect("request_device");
    stage("stage3-device(memory_hints=MemoryUsage)");

    std::thread::sleep(Duration::from_millis(1500));
    let _quad = gx_gpu::QuadGpu::new(_device.clone(), _queue.clone(), wgpu::TextureFormat::Bgra8Unorm);
    stage("stage3b-quadgpu-pipelines");

    let dev = gx_gpu::Offscreen::new(360, 64).expect("offscreen");
    stage("stage4-offscreen-toolbar-size");

    std::thread::sleep(Duration::from_millis(1500));
    let _fs = glyphon::FontSystem::new();
    stage("stage5-fontsystem");

    std::thread::sleep(Duration::from_millis(4000));
    stage("stage-final");
}
