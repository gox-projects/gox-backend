//! 真机点击探针：给定 SVG 与显示 DPR，从 stdin 读「设备像素坐标 x y」，
//! 输出该点的颜色与反查 id（JSON 行，供 Python tkinter 窗口消费）。
//!
//! 用法：echo "160 240" | click_probe [svg路径] [dpr]
//! 每行输出：{"x":160,"y":240,"rgba":[1,0,0,255],"id":1,"label":"blob-a"} 或 "id":null

use std::io::{self, BufRead};
use std::path::PathBuf;

use svg_pick_poc::PickMap;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let svg_path = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("svg/shapes.svg"));
    let dpr: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(2.0);

    let svg = std::fs::read(&svg_path).expect("read svg");
    let pick = PickMap::build(&svg, dpr).expect("build PickMap");

    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let line = match line { Ok(l) => l, Err(_) => break };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let x: u32 = match parts[0].parse() { Ok(v) => v, Err(_) => continue };
        let y: u32 = match parts[1].parse() { Ok(v) => v, Err(_) => continue };
        let rgba = pick.pixel_rgba(x, y);
        let hit = pick.pick_pixel(x, y);
        let (rgba_s, id_s, label_s) = match hit {
            Some((id, label, c)) => (
                format!("[{},{},{},{}]", c.0, c.1, c.2, c.3),
                id.to_string(),
                format!("\"{}\"", label),
            ),
            None => {
                let c = rgba.map(|(r, g, b, a)| format!("[{},{},{},{}]", r, g, b, a))
                    .unwrap_or_else(|| "null".into());
                (c, "null".into(), "null".into())
            }
        };
        println!("{{\"x\":{},\"y\":{},\"rgba\":{},\"id\":{},\"label\":{}}}", x, y, rgba_s, id_s, label_s);
    }
}
