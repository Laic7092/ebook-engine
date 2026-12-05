//! 长章首屏：只排到够一屏，剩下的等真要滚动时再排。
//!
//! 不测时间（CI 上不可靠），测可观察的行为与输出：首帧只产生前缀、前缀不
//! 顶替整章 `blocks()`、像素与整章排版后画出的同一带子逐字节相同。

use ebook_reader::{EdgesF, Engine, FlowPos, Style, Viewport};

fn hit(engine: &mut Engine, x: f32, y: f32) -> Option<ebook_reader::FlowHit> {
    engine
        .flow_hit(FlowPos { spine: 0, y: 0.0 }, x, y)
        .expect("flow_hit")
}

fn font() -> Option<Vec<u8>> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/font/test.ttf"
    ))
    .ok()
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

fn long_text() -> String {
    let mut text = String::new();
    for paragraph in 0..120 {
        text.push_str(&format!(
            "Paragraph {paragraph} is long enough that a whole chapter cannot fit on one screen. \
             The reader should paint the first page before the rest of the chapter is laid out. "
        ));
        text.push_str("\n\n");
    }
    text
}

fn engine(font: &[u8]) -> Engine {
    let mut engine = Engine::new_book("flow");
    engine.register_font(font.to_vec()).expect("font");
    for index in 0..3 {
        engine
            .append_chapter(&format!("chapter {index}"), &long_text())
            .expect("append");
    }
    engine
}

fn tile(engine: &mut Engine, y: f32, height: f32) -> ebook_reader::Bitmap {
    engine
        .flow_tile(FlowPos { spine: 0, y }, height, 1.0, 0, 0, false)
        .expect("tile")
}

#[test]
fn first_tile_is_a_prefix_not_the_whole_chapter() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut cold = engine(&font_bytes);
    cold.flow_begin(viewport(), Style::default()).expect("flow");
    let first = tile(&mut cold, 0.0, 800.0);

    // 首屏前缀不顶替 `last`：查询/持久化看到的仍是“没有整章”。
    assert!(!cold.flow_complete(), "首帧不应该排完整章");
    assert!(cold.blocks().is_empty(), "前缀不能顶替整章 blocks()");

    // 参照：先把整章排完，再画同一条带子。
    let mut full = engine(&font_bytes);
    full.flow_begin(viewport(), Style::default()).expect("flow");
    full.layout_flow(0, viewport(), Style::default())
        .expect("layout_flow");
    assert!(full.flow_complete());
    let same = tile(&mut full, 0.0, 800.0);
    assert_eq!(first.rgba, same.rgba, "首屏像素必须与整章排版一致");

    // 预热之后整章就位，`blocks()` 才是完整的。
    cold.flow_prefetch(FlowPos { spine: 0, y: 0.0 }, 800.0, 1.0)
        .expect("prefetch");
    assert!(cold.flow_complete(), "prefetch 应该把整章补上");
    assert!(!cold.blocks().is_empty());
}

#[test]
fn scrolling_past_the_prefix_matches_the_full_layout() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut cold = engine(&font_bytes);
    cold.flow_begin(viewport(), Style::default()).expect("flow");
    let first = tile(&mut cold, 0.0, 800.0);
    // 往下滚过首屏前缀：必须自动升级成整章，且像素与整章排版一致。
    let second = tile(&mut cold, 2400.0, 800.0);

    let mut full = engine(&font_bytes);
    full.flow_begin(viewport(), Style::default()).expect("flow");
    full.layout_flow(0, viewport(), Style::default())
        .expect("layout_flow");
    let reference = tile(&mut full, 2400.0, 800.0);

    assert_eq!(second.rgba, reference.rgba);
    assert_ne!(first.rgba, second.rgba);
    assert!(cold.flow_complete(), "越过前缀后应升级成整章");
}

#[test]
fn a_short_chapter_still_hands_over_to_the_next_one() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut engine = Engine::new_book("flow");
    engine.register_font(font_bytes.clone()).expect("font");
    engine
        .append_chapter("short", "One line.\n\n")
        .expect("append");
    engine.append_chapter("long", &long_text()).expect("append");
    engine
        .flow_begin(viewport(), Style::default())
        .expect("flow");
    let first = tile(&mut engine, 0.0, 800.0);

    let mut full = Engine::new_book("flow");
    full.register_font(font_bytes).expect("font");
    full.append_chapter("short", "One line.\n\n")
        .expect("append");
    full.append_chapter("long", &long_text()).expect("append");
    full.flow_begin(viewport(), Style::default()).expect("flow");
    full.layout_flow(0, viewport(), Style::default())
        .expect("layout_flow");
    full.layout_flow(1, viewport(), Style::default())
        .expect("layout_flow");
    let reference = tile(&mut full, 0.0, 800.0);
    assert_eq!(first.rgba, reference.rgba, "跨章首屏必须与整章排版一致");
}

#[test]
fn tiles_inside_the_prefix_do_not_require_a_full_layout() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut cold = engine(&font_bytes);
    cold.flow_begin(viewport(), Style::default()).expect("flow");
    let a = tile(&mut cold, 0.0, 800.0);
    // 首屏前缀留了余量：往回画一条更小的带子不该触发整章排版。
    let b = tile(&mut cold, 0.0, 400.0);
    assert!(!cold.flow_complete(), "带子仍在前缀内，不应排整章");
    let n = b.rgba.len();
    let first = a.rgba[..n]
        .iter()
        .zip(b.rgba.iter())
        .position(|(x, y)| x != y);
    assert!(
        first.is_none(),
        "小带子在同一份前缀的第 {first:?} 个字节开始不同"
    );
}

#[test]
fn tapping_the_first_screen_hits_without_laying_out_the_chapter() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut cold = engine(&font_bytes);
    cold.flow_begin(viewport(), Style::default()).expect("flow");
    let _ = tile(&mut cold, 0.0, 800.0);
    // 首屏正中偏上的一点：应该落在第一段的第一行。
    let first = hit(&mut cold, 60.0, 24.0).expect("hit");
    assert!(!cold.flow_complete(), "命中不该顺手把整章排完");

    let mut full = engine(&font_bytes);
    full.flow_begin(viewport(), Style::default()).expect("flow");
    full.layout_flow(0, viewport(), Style::default())
        .expect("layout_flow");
    let same = hit(&mut full, 60.0, 24.0).expect("hit");
    assert_eq!(first.line, same.line);
    assert_eq!(first.byte, same.byte);
    assert_eq!(first.y, same.y);
}
