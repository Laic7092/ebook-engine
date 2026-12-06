//! `ebook-web` 的连续流入口：直接验证 wasm 面背后的同一套 `Engine::view_*`。
//!
//! 与 `ebook-reader/tests/view.rs` 用同一本 `demo.epub`；这里重点检查
//! wasm 适配层的字节/JSON 形状，而不是重复排版细节。

#![cfg(feature = "epub")]

use ebook_web::{
    open_book, view_advance_json, view_anchor_json, view_begin, view_bitmap, view_chapter_json,
    view_fragment_line, view_hit_json, view_line_json, view_link_json, view_normalize_json,
    view_page_meta, view_progress, view_resolve_link_json, view_selection_json, view_tile,
    view_total_estimate,
};

fn demo() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    ))
    .expect("fixtures/demo.epub")
}

#[test]
fn view_round_trips_through_the_wasm_shapes() {
    let info = open_book(&demo());
    assert!(!info.contains("error"), "{info}");
    assert_eq!(
        view_begin(400.0, 700.0, 24.0, 24.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0),
        2
    );

    let first = view_chapter_json(0);
    let second = view_chapter_json(1);
    assert!(first.contains("\"ok\":true"), "{first}");
    assert!(second.contains("\"ok\":true"), "{second}");
    let total = view_total_estimate();
    assert!(total > 0.0);

    let meta = view_page_meta(0);
    assert!(meta.len() >= 4, "page meta");
    let pages = u32::from_le_bytes(meta[0..4].try_into().unwrap());
    assert!(pages > 0);
    assert_eq!(meta.len(), 4 + pages as usize * 10 * 4);
    let page_bitmap = view_bitmap(0, 0, 1.0, 0, 0, false);
    assert!(page_bitmap.len() >= 8, "page bitmap");
    let page_w = u32::from_le_bytes(page_bitmap[0..4].try_into().unwrap());
    let page_h = u32::from_le_bytes(page_bitmap[4..8].try_into().unwrap());
    assert_eq!(page_bitmap.len(), 8 + page_w as usize * page_h as usize * 4);
    assert_ne!(view_fragment_line(0, "note"), u32::MAX);
    assert_eq!(view_fragment_line(0, "no-such-anchor"), u32::MAX);
    let resolved = view_resolve_link_json(0, "#note");
    assert!(resolved.contains("\"target\":{"), "{resolved}");

    // 跨章一屏：从第 0 章末尾起，返回 8 字节头 + RGBA。
    let y = 40.0_f32.max(0.0);
    let tile = view_tile(0, y, 120.0, 1.0, 0, 0, false);
    assert!(tile.len() >= 8, "tile");
    let width = u32::from_le_bytes(tile[0..4].try_into().unwrap());
    let height = u32::from_le_bytes(tile[4..8].try_into().unwrap());
    assert_eq!(width, 400);
    assert_eq!(height, 120);
    assert_eq!(tile.len(), 8 + 400 * 120 * 4);

    let hit = view_hit_json(1, 0.0, 60.0, 30.0);
    assert!(hit.contains("\"ok\":true"), "{hit}");
    assert!(hit.contains("\"spine\":1"), "{hit}");

    let line = view_line_json(1, 0);
    assert!(line.contains("\"spine\":1"), "{line}");

    let link = view_link_json(1, 0.0, 60.0, 30.0);
    assert_eq!(link, "{\"href\":null}");
    let selection = view_selection_json(1, 0, 0, 0, 2);
    assert!(selection.contains("\"rects\":["), "{selection}");
    assert!(selection.contains("\"text\":"), "{selection}");
    let anchor = view_anchor_json(0, "note");
    assert!(anchor.contains("\"spine\":0"), "{anchor}");
    assert_eq!(
        view_anchor_json(0, "no-such-anchor"),
        "{\"spine\":4294967295,\"y\":0}"
    );

    let normalized = view_normalize_json(0, -10.0);
    assert_eq!(normalized, "{\"spine\":0,\"y\":0}");
    let advanced = view_advance_json(0, 0.0, total);
    assert!(advanced.contains("\"spine\":1"), "{advanced}");

    assert!(view_progress(0, 0.0) < 1.0e-6);
    assert!((view_progress(1, total) - 1.0).abs() < 1.0e-6);
}
