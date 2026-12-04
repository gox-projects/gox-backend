//! 锁定调研报告《resvg颜色拾取方案.md》第四节「必须避开的坑」的可自动化部分：
//!   - 颜色编解码可逆、避开背景保留色
//!   - 形状内部命中正确 id
//!   - 重叠区命中 z 序最上层（视觉图最后一次绘制者）
//!   - stroke-only 图元可命中、其内部空洞不命中
//!   - 背景空白不命中
//!   - 关闭 AA 后边缘不会出现第三种「插值色」
//!   - DPR 坐标换算一致（1x 与 2x 命中同一逻辑点）

use std::path::PathBuf;
use svg_pick_poc::{color_to_id, id_to_color, PickMap, BACKGROUND_ID};

fn svg() -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("svg/shapes.svg");
    std::fs::read(p).unwrap()
}

#[test]
fn color_codec_is_reversible_and_skips_background() {
    for id in [1u32, 2, 255, 256, 65535, 0x00ff_ffff] {
        let (r, g, b) = id_to_color(id);
        assert_eq!(color_to_id(r, g, b), id, "id={} 编解码应可逆", id);
    }
    // id 0 是背景保留色，编码为纯黑。
    assert_eq!(id_to_color(BACKGROUND_ID), (0, 0, 0));
    // 合法 id 不应编码为纯黑。
    for id in 1..=1000 {
        assert_ne!(id_to_color(id), (0, 0, 0), "id={} 不能撞背景色", id);
    }
}

#[test]
fn interior_points_hit_correct_ids() {
    let pick = PickMap::build(&svg(), 2.0).unwrap();
    assert_eq!(pick.pick(80.0, 120.0).map(|(_, l)| l), Some("blob-a".into()));
    assert_eq!(pick.pick(260.0, 170.0).map(|(_, l)| l), Some("blob-b".into()));
}

#[test]
fn overlap_hits_topmost_z_order() {
    let pick = PickMap::build(&svg(), 2.0).unwrap();
    // blob-b 在 SVG 中排在 blob-a 之后，视觉上覆盖它；重叠区应命中 blob-b。
    let hit = pick.pick(172.0, 150.0);
    assert!(hit.is_some(), "重叠区应命中某图元");
    assert_eq!(hit.unwrap().1, "blob-b", "重叠区应命中 z 序最上层 blob-b");
}

#[test]
fn stroke_only_ring_hits_on_line_but_not_in_hole() {
    let pick = PickMap::build(&svg(), 2.0).unwrap();
    // 环线（stroke）上应命中 ring-c。
    assert_eq!(
        pick.pick(400.0, 115.0).map(|(_, l)| l),
        Some("ring-c".into()),
        "stroke-only 描边应可命中"
    );
    // 环的中心空洞（独立空白区，不在 a/b 也不在环线上）应不命中。
    let hole = pick.pick(400.0, 160.0);
    assert!(hole.is_none(), "环内部空洞不应命中，实际: {:?}", hole);
}

#[test]
fn background_misses() {
    let pick = PickMap::build(&svg(), 2.0).unwrap();
    assert!(pick.pick(460.0, 30.0).is_none(), "背景空白处不应命中");
}

#[test]
fn no_interpolated_color_inside_solid_regions() {
    let pick = PickMap::build(&svg(), 2.0).unwrap();
    // 关掉 AA 后，形状内部任一点读到的色必须命中色表（不是插值色）。
    for &(x, y) in &[(80.0, 120.0), (260.0, 170.0), (172.0, 150.0), (400.0, 115.0)] {
        let px = (x * pick.dpr).round() as u32;
        let py = (y * pick.dpr).round() as u32;
        let (r, g, b, a) = pick.pixel_rgba(px, py).unwrap();
        assert_eq!(a, 255, "ID 图必须全程不透明（避免预乘 alpha 污染）");
        let packed = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        assert!(
            pick.color_to_id.contains_key(&packed),
            "({},{}) 读到插值色 {:06x}，AA 未关闭或缺省色",
            x, y, packed
        );
    }
}

#[test]
fn dpr_coordinate_mapping_is_consistent() {
    let p1 = PickMap::build(&svg(), 1.0).unwrap();
    let p2 = PickMap::build(&svg(), 2.0).unwrap();
    // 同一逻辑坐标在 1x / 2x 下都应命中同一图元。
    for &(x, y) in &[(80.0, 120.0), (260.0, 170.0), (172.0, 150.0)] {
        let a = p1.pick(x, y).map(|(_, l)| l);
        let b = p2.pick(x, y).map(|(_, l)| l);
        assert_eq!(a, b, "逻辑点 ({},{}) 在 1x/2x 命中不一致", x, y);
    }
    // 分辨率应随 DPR 缩放。
    assert_eq!(p2.width, p1.width * 2);
    assert_eq!(p2.height, p1.height * 2);
}

#[test]
fn neighborhood_fallback_returns_valid_id() {
    let pick = PickMap::build(&svg(), 2.0).unwrap();
    // 邻域兜底对内部点应与精确命中一致；对背景点应返回 None。
    assert_eq!(
        pick.pick_with_neighborhood(80.0, 120.0).map(|(_, l)| l),
        Some("blob-a".into())
    );
    assert!(pick.pick_with_neighborhood(470.0, 310.0).is_none());
}
