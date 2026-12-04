//! 最小验证运行器：
//!   - resvg 渲染视觉图 -> visual.png
//!   - ID 图 -> id-buffer.png（肉眼可见的编码色）
//!   - 在一批坐标上「点击」，打印读到的颜色与反查的 id/label
//!
//! 运行：cargo run --release -- [svg路径] [输出目录]

use std::path::PathBuf;

use svg_pick_poc::PickMap;
use tiny_skia::{Color, Pixmap, Transform};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let svg_path = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("svg/shapes.svg"));
    let out_dir = args
        .get(2)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("out"));
    std::fs::create_dir_all(&out_dir).expect("create out dir");

    let svg = std::fs::read(&svg_path).expect("read svg");
    let dpr = 2.0f32; // 模拟 2x 高清屏，验证坐标换算

    // ---------- 1) 视觉图：resvg 原样渲染（渐变/描边/透明度全保留） ----------
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_data(&svg, &opt).expect("parse svg");
    let sz = tree.size();
    let w = (sz.width() * dpr).round() as u32;
    let h = (sz.height() * dpr).round() as u32;
    let mut visual = Pixmap::new(w, h).unwrap();
    visual.fill(Color::from_rgba8(16, 16, 24, 255));
    resvg::render(&tree, Transform::from_scale(dpr, dpr), &mut visual.as_mut());
    let visual_png = out_dir.join("visual.png");
    visual.save_png(&visual_png).expect("save visual.png");
    println!("[visual] {}x{} -> {}", w, h, visual_png.display());

    // ---------- 2) ID 图 ----------
    let pick = PickMap::build(&svg, dpr).expect("build PickMap");
    let id_png = out_dir.join("id-buffer.png");
    pick.write_debug_png(&id_png).expect("save id-buffer.png");
    let hitmap_png = out_dir.join("hitmap.png");
    pick.write_hitmap_png(&hitmap_png).expect("save hitmap.png");
    println!(
        "[id-buffer] {}x{} colors={} -> {} / {}",
        pick.width,
        pick.height,
        pick.color_to_id.len(),
        id_png.display(),
        hitmap_png.display()
    );

    // ---------- 3) 模拟点击：逻辑坐标 -> 读像素 -> 反查 id ----------
    // 覆盖：形状内部、两形状重叠区、stroke-only 环线上、背景空白、环内部空洞。
    let probes: &[(&str, f32, f32)] = &[
        ("blob-a 内部", 80.0, 120.0),
        ("blob-b 内部", 260.0, 170.0),
        ("a/b 重叠区", 172.0, 150.0),
        ("ring-c 环线顶部", 400.0, 115.0),
        ("ring-c 环线左侧", 355.0, 160.0),
        ("ring-c 内部空洞", 400.0, 160.0),
        ("背景空白处", 460.0, 30.0),
    ];

    println!("\n=== 点击拾取结果 (dpr={}) ===", dpr);
    println!("{:<22} {:>12} {:>10} {:>10}", "探针", "逻辑坐标", "命中ID", "label");
    for &(name, x, y) in probes {
        let px = (x * dpr).round() as u32;
        let py = (y * dpr).round() as u32;
        let rgba = pick.pixel_rgba(px, py);
        let color_str = rgba
            .map(|(r, g, b, a)| format!("#{:02x}{:02x}{:02x}/{}", r, g, b, a))
            .unwrap_or_else(|| "--".into());
        let exact = pick.pick(x, y);
        let robust = pick.pick_with_neighborhood(x, y);
        let (id_s, label_s) = match exact {
            Some((id, label)) => (id.to_string(), label),
            None => ("-".into(), "(背景)".into()),
        };
        println!(
            "{:<22} ({:>5.0},{:>4.0}) {:>10} {:>10}  color={} neighbor={:?}",
            name, x, y, id_s, label_s, color_str,
            robust.map(|(id, l)| format!("{}:{}", id, l))
        );
    }
    println!("\n完成。证据文件在：{}", out_dir.display());
}
