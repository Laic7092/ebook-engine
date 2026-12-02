//! `ebook-web` 的连续流入口：直接验证 wasm 面背后的同一套 `Engine::flow_*`。
//!
//! 与 `ebook-reader/tests/flow.rs` 用同一本 `demo.epub`；这里重点检查
//! wasm 适配层的字节/JSON 形状，而不是重复排版细节。

#![cfg(feature = "epub")]

use ebook_web::{
    flow_advance_json, flow_anchor_json, flow_begin, flow_chapter_json, flow_hit_json,
    flow_line_json, flow_normalize_json, flow_progress, flow_tile, flow_total_estimate, open_book,
};

fn demo() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    ))
    .expect("fixtures/demo.epub")
}

#[test]
fn flow_round_trips_through_the_wasm_shapes() {
    let info = open_book(&demo());
    assert!(!info.contains("error"), "{info}");
    assert_eq!(
        flow_begin(400.0, 700.0, 24.0, 24.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0),
        2
    );

    let first = flow_chapter_json(0);
    let second = flow_chapter_json(1);
    assert!(first.contains("\"ok\":true"), "{first}");
    assert!(second.contains("\"ok\":true"), "{second}");
    let total = flow_total_estimate();
    assert!(total > 0.0);

    // 跨章一屏：从第 0 章末尾起，返回 8 字节头 + RGBA。
    let y = 40.0_f32.max(0.0);
    let tile = flow_tile(0, y, 120.0, 1.0, 0, 0, false);
    assert!(tile.len() >= 8, "tile");
    let width = u32::from_le_bytes(tile[0..4].try_into().unwrap());
    let height = u32::from_le_bytes(tile[4..8].try_into().unwrap());
    assert_eq!(width, 400);
    assert_eq!(height, 120);
    assert_eq!(tile.len(), 8 + 400 * 120 * 4);

    let hit = flow_hit_json(1, 0.0, 60.0, 30.0);
    assert!(hit.contains("\"ok\":true"), "{hit}");
    assert!(hit.contains("\"spine\":1"), "{hit}");

    let line = flow_line_json(1, 0);
    assert!(line.contains("\"spine\":1"), "{line}");
    let anchor = flow_anchor_json(0, "note");
    assert!(anchor.contains("\"spine\":0"), "{anchor}");
    assert_eq!(
        flow_anchor_json(0, "no-such-anchor"),
        "{\"spine\":4294967295,\"y\":0}"
    );

    let normalized = flow_normalize_json(0, -10.0);
    assert_eq!(normalized, "{\"spine\":0,\"y\":0}");
    let advanced = flow_advance_json(0, 0.0, total);
    assert!(advanced.contains("\"spine\":1"), "{advanced}");

    assert!(flow_progress(0, 0.0) < 1.0e-6);
    assert!((flow_progress(1, total) - 1.0).abs() < 1.0e-6);
}
