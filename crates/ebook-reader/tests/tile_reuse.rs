//! 滚动帧的脏矩形复用：搬过来的像素必须和「每帧都重画」逐字节相同。
//!
//! 参照物是**另一个关掉复用的 `Engine`**（`set_tile_reuse(false)`）：同样的书、
//! 同样的视口、同样的位置，每一帧都整块重画。两边逐字节比对。
//!
//! 这里不测时间——CI 上不可靠；测的是「复用有没有偷偷改变像素」。速度那笔账
//! 在 `macro/*/scroll` 里量。

use ebook_reader::{Bitmap, EdgesF, Engine, FlowPos, Style, Viewport};

fn font() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/font/test.ttf"
    ))
    .expect("fixtures/font/test.ttf")
}

fn viewport() -> Viewport {
    let mut viewport = Viewport::new(480.0, 800.0);
    viewport.insets = EdgesF {
        top: 0.0,
        right: 24.0,
        bottom: 0.0,
        left: 24.0,
    };
    viewport
}

/// 够长的一章：40 段，滚动几十帧都不会到底。
fn long_text() -> String {
    let mut text = String::new();
    for paragraph in 0..40 {
        text.push_str(&format!(
            "Paragraph {paragraph} has enough words to fill several lines, so that a \
             scrolling reader has something to move past on every frame. "
        ));
        text.push_str("\n\n");
    }
    text
}

fn short_text(tag: usize) -> String {
    (0..3)
        .map(|line| format!("Chapter {tag} line {line}: a short chapter that ends quickly.\n\n"))
        .collect()
}

fn engine(font: &[u8], chapters: usize, reuse: bool) -> Engine {
    let mut engine = Engine::new_book("tile");
    engine.register_font(font.to_vec()).expect("font");
    for index in 0..chapters {
        engine
            .append_chapter(&format!("chapter {index}"), &long_text())
            .expect("append");
    }
    engine
        .flow_begin(viewport(), Style::default())
        .expect("flow_begin");
    // 先实测每一章：章高从估计变实测会改 `cuts`，那一帧本来就不该复用。
    for index in 0..chapters {
        let _ = engine.flow_chapter(index);
    }
    engine.set_tile_reuse(reuse);
    engine
}

fn tile(engine: &mut Engine, spine: usize, y: f32, height: f32, scale: f32) -> Bitmap {
    engine
        .flow_tile(
            FlowPos {
                spine: spine as u32,
                y,
            },
            height,
            scale,
            0,
            0,
            false,
        )
        .expect("tile")
}

/// 逐字节比，但失败时说人话（`Vec<u8>` 的 assert_eq 会吐出一万个数）。
fn assert_same(a: &Bitmap, b: &Bitmap, what: &str) {
    assert_eq!((a.width, a.height), (b.width, b.height), "尺寸 {what}");
    let width = a.width as usize * 4;
    let mut differ = 0usize;
    let mut first = None;
    let mut max = 0u8;
    for (index, (x, y)) in a.rgba.iter().zip(b.rgba.iter()).enumerate() {
        let delta = x.abs_diff(*y);
        if delta > 0 {
            differ += 1;
            max = max.max(delta);
            if first.is_none() {
                first = Some((index % width / 4, index / width, *x, *y));
            }
        }
    }
    assert_eq!(
        differ, 0,
        "{what}：{differ} 个字节不同，最大差 {max}，首个不同的像素 {:?}",
        first
    );
}

/// 同一串位置，一边开着复用、一边每帧重画，逐帧比对。
fn compare(positions: &[(usize, f32)], height: f32, scale: f32) -> (u64, u64) {
    let font = font();
    let mut reused = engine(&font, 3, true);
    let mut fresh = engine(&font, 3, false);
    for (spine, y) in positions {
        let a = tile(&mut reused, *spine, *y, height, scale);
        let b = tile(&mut fresh, *spine, *y, height, scale);
        assert_same(&a, &b, &format!("spine {spine} y {y}"));
    }
    reused.tile_cache_stats()
}

#[test]
fn scrolling_a_long_way_matches_a_full_repaint() {
    let positions: Vec<(usize, f32)> = (0..30).map(|frame| (0, frame as f32 * 400.0)).collect();
    let (hits, misses) = compare(&positions, 800.0, 1.0);
    // 前提：除了第一帧和「窗口里换了章」的那两帧，其余每一帧都该命中，
    // 否则这个测试只是在重复画同一块，什么也没证明。
    assert_eq!(hits + misses, 30);
    assert!(misses <= 3, "too many misses: {misses}");
}

#[test]
fn fine_scroll_matches_a_full_repaint() {
    // 37 像素一帧：真实手势的步长，复用几乎整块。
    let positions: Vec<(usize, f32)> = (0..60).map(|frame| (0, frame as f32 * 37.0)).collect();
    let (hits, misses) = compare(&positions, 800.0, 1.0);
    assert_eq!(hits + misses, 60);
    assert!(misses <= 2, "too many misses: {misses}");
    assert!(hits >= 58, "fine scrolling should reuse nearly every frame");
}

#[test]
fn scrolling_back_up_matches_a_full_repaint() {
    let mut positions: Vec<(usize, f32)> = (0..12).map(|frame| (0, frame as f32 * 211.0)).collect();
    positions.extend((0..12).rev().map(|frame| (0, frame as f32 * 211.0)));
    compare(&positions, 800.0, 1.0);
}

#[test]
fn fractional_scale_matches_a_full_repaint() {
    // DPR 1.5：瓦片顶边量化到设备像素后，两帧之间仍然是整数行。
    let positions: Vec<(usize, f32)> = (0..20).map(|frame| (0, frame as f32 * 13.3)).collect();
    compare(&positions, 800.0, 1.5);
}

#[test]
fn a_shorter_window_matches_a_full_repaint() {
    // 视口高变了：行数变了，整块重画也必须一模一样。
    let mut positions: Vec<(usize, f32)> = (0..6).map(|frame| (0, frame as f32 * 120.0)).collect();
    positions.truncate(6);
    compare(&positions, 800.0, 1.0);
    let positions: Vec<(usize, f32)> = (0..6).map(|frame| (0, frame as f32 * 120.0)).collect();
    compare(&positions, 500.0, 1.0);
}

#[test]
fn crossing_a_chapter_boundary_matches_a_full_repaint() {
    let font = font();
    let build = |reuse: bool| {
        let mut engine = Engine::new_book("tile");
        engine.register_font(font.clone()).expect("font");
        for index in 0..4 {
            engine
                .append_chapter(&format!("chapter {index}"), &short_text(index))
                .expect("append");
        }
        engine
            .flow_begin(viewport(), Style::default())
            .expect("flow_begin");
        engine.set_tile_reuse(reuse);
        engine
    };
    let mut reused = build(true);
    let mut fresh = build(false);
    // 短章一屏能跨好几章：每一帧的段都不一样，跨章那几帧必须整块重画。
    for frame in 0..24 {
        let (spine, y) = (0usize, frame as f32 * 150.0);
        let a = tile(&mut reused, spine, y, 800.0, 1.0);
        let b = tile(&mut fresh, spine, y, 800.0, 1.0);
        assert_same(&a, &b, &format!("y {y}"));
    }
}

#[test]
fn replacing_a_chapter_invalidates_the_cached_tile() {
    let font = font();
    let build = |reuse: bool| {
        let mut engine = Engine::new_book("tile");
        engine.register_font(font.clone()).expect("font");
        for index in 0..2 {
            engine
                .append_chapter(&format!("chapter {index}"), &long_text())
                .expect("append");
        }
        engine
            .flow_begin(viewport(), Style::default())
            .expect("flow_begin");
        engine.set_tile_reuse(reuse);
        engine
    };
    let mut reused = build(true);
    let mut fresh = build(false);
    for engine in [&mut reused, &mut fresh] {
        tile(engine, 0, 0.0, 800.0, 1.0);
        engine
            .replace_chapter(
                0,
                "chapter 0",
                &long_text().replace("Paragraph 3", "Replaced"),
            )
            .expect("replace");
    }
    // 第一章的内容换了：位置没动，但像素必须跟着换。
    for y in [0.0f32, 40.0, 400.0] {
        let a = tile(&mut reused, 0, y, 800.0, 1.0);
        let b = tile(&mut fresh, 0, y, 800.0, 1.0);
        assert_same(&a, &b, &format!("y {y}"));
    }
}

#[test]
fn changing_the_style_invalidates_the_cached_tile() {
    let font = font();
    let mut reused = engine(&font, 2, true);
    tile(&mut reused, 0, 0.0, 800.0, 1.0);
    let style = Style {
        font_scale: 1.25,
        ..Style::default()
    };
    reused
        .flow_begin(viewport(), style)
        .expect("flow_begin again");
    let mut fresh = engine(&font, 2, false);
    fresh
        .flow_begin(viewport(), style)
        .expect("flow_begin again");
    for y in [0.0f32, 60.0] {
        let a = tile(&mut reused, 0, y, 800.0, 1.0);
        let b = tile(&mut fresh, 0, y, 800.0, 1.0);
        assert_same(&a, &b, &format!("y {y}"));
    }
}
