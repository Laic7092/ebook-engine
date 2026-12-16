//! `ViewSession`：列在引擎里，宿主只给滚动位置。
//!
//! 这里测的是应用侧最难守的四条：向上扩列文字不动、往下扩列内容变高、
//! 远跳重开、同一帧不重画。像素对不对由 `tile_reuse.rs` 管，这里只验列和缓存。

use ebook_reader::{Engine, FrameOptions, Style, ViewPos, ViewSession, Viewport};

fn text(prefix: &str, lines: usize) -> String {
    let mut out = String::new();
    for i in 0..lines {
        out.push_str(&format!(
            "{prefix} 第 {i} 行：这是用来测试列和帧的一段足够长的正文。\n"
        ));
    }
    out
}

fn engine() -> Engine {
    let mut engine = Engine::new_book("session");
    for (index, prefix) in ["A", "B", "C", "D"].iter().enumerate() {
        engine
            .append_chapter(&format!("chapter {index}"), &text(prefix, 80))
            .expect("append");
    }
    engine
}

fn session() -> (Engine, ViewSession) {
    let engine = engine();
    let view = ViewSession::new(
        Viewport::new(400.0, 700.0).with_margin(24.0),
        Style::default(),
    );
    (engine, view)
}

#[test]
fn opening_in_the_middle_mounts_previous_and_keeps_the_text() {
    let (mut engine, mut view) = session();
    view.open(&mut engine, ViewPos { spine: 2, y: 120.0 })
        .expect("open chapter 2");

    let pos = view.position().expect("position");
    assert_eq!(pos.spine, 2);
    assert!((pos.y - 120.0).abs() < 0.01, "y {}", pos.y);

    let frame = view.frame(&mut engine).expect("frame");
    // 前面那一章被挂进来了，列顶边因此下移；文字仍在同一章同一 y。
    assert!(
        frame.offset > 120.0,
        "opening mid-chapter should mount the previous chapter, offset {}",
        frame.offset
    );
    assert!(
        frame.content_height > view.viewport_height(),
        "content height {}",
        frame.content_height
    );
    assert!(!frame.tiles.is_empty());
}

#[test]
fn scrolling_down_appends_chapters_and_grows_the_column() {
    let (mut engine, mut view) = session();
    view.open_spine(&mut engine, 0).expect("open");
    let first = view.frame(&mut engine).expect("first frame");
    let before = first.content_height;

    view.scroll_to_offset(&mut engine, view.viewport_height() + 400.0)
        .expect("scroll");
    let second = view.frame(&mut engine).expect("second frame");
    assert!(
        second.content_height >= before,
        "content height shrank: {before} -> {}",
        second.content_height
    );
    assert!(
        second.offset <= (second.content_height - view.viewport_height()).max(0.0) + 0.01,
        "offset {} beyond content {}",
        second.offset,
        second.content_height
    );
    let pos = view.position().expect("position");
    assert!(pos.spine > 0 || pos.y > 0.0, "did not move: {pos:?}");
}

#[test]
fn a_jump_to_another_chapter_reopens_the_column() {
    let (mut engine, mut view) = session();
    view.open_spine(&mut engine, 0).expect("open 0");
    view.frame(&mut engine).expect("frame 0");

    view.open_spine(&mut engine, 3).expect("open 3");
    let pos = view.position().expect("position");
    assert_eq!(pos.spine, 3);
    assert!(pos.y.abs() < 0.01, "y {}", pos.y);
    let frame = view.frame(&mut engine).expect("frame 3");
    assert!(
        frame.content_height > 0.0,
        "content height {}",
        frame.content_height
    );
}

#[test]
fn the_same_frame_does_not_repaint_its_tiles() {
    let (mut engine, mut view) = session();
    view.open(&mut engine, ViewPos { spine: 1, y: 100.0 })
        .expect("open chapter 1");

    let first = view.frame(&mut engine).expect("first frame");
    assert!(
        first.misses >= first.tiles.len() as u64,
        "first frame should miss: {} misses for {} tiles",
        first.misses,
        first.tiles.len()
    );

    let second = view.frame(&mut engine).expect("second frame");
    assert_eq!(second.tiles.len(), first.tiles.len());
    assert_eq!(second.misses, 0, "second frame repainted tiles");
    assert_eq!(second.hits, second.tiles.len() as u64);
    assert_eq!(second.generation, first.generation + 1);
    // 缓存命中时共享同一块像素，不复制。
    assert!(std::sync::Arc::ptr_eq(
        &first.tiles[0].bitmap,
        &second.tiles[0].bitmap
    ));
}

#[test]
fn changing_the_theme_drops_the_tile_cache() {
    let (mut engine, mut view) = session();
    view.open_spine(&mut engine, 0).expect("open");
    view.frame(&mut engine).expect("frame");
    let before = view.cache_bytes();
    assert!(before > 0);

    view.set_theme(0x102030ff, 0xf0f0f0ff, false);
    let frame = view.frame(&mut engine).expect("themed frame");
    assert!(frame.misses > 0, "theme change reused old pixels");
    assert!(
        frame.offset <= (frame.content_height - view.viewport_height()).max(0.0) + 0.01,
        "offset {} beyond content {}",
        frame.offset,
        frame.content_height
    );
}

#[test]
fn tiles_are_sorted_and_cover_the_viewport() {
    let (mut engine, mut view) = session();
    view.open(&mut engine, ViewPos { spine: 1, y: 200.0 })
        .expect("open chapter 1");
    let frame = view.frame(&mut engine).expect("frame");
    assert!(!frame.tiles.is_empty());

    for pair in frame.tiles.windows(2) {
        assert!(
            pair[0].top <= pair[1].top,
            "tiles out of order: {} then {}",
            pair[0].top,
            pair[1].top
        );
    }
    let top = frame.tiles.first().unwrap().top;
    let bottom = frame.tiles.last().unwrap();
    assert!(
        top <= frame.offset,
        "first tile starts below viewport: {top} > {}",
        frame.offset
    );
    assert!(
        bottom.top + bottom.height >= frame.offset + view.viewport_height() - 0.01,
        "tiles do not reach viewport bottom: {} < {}",
        bottom.top + bottom.height,
        frame.offset + view.viewport_height()
    );
}

#[test]
fn changing_the_viewport_keeps_the_reading_position() {
    let (mut engine, mut view) = session();
    view.open(&mut engine, ViewPos { spine: 2, y: 150.0 })
        .expect("open chapter 2");
    view.frame(&mut engine).expect("frame");

    view.set_view(
        &mut engine,
        Viewport::new(500.0, 800.0).with_margin(24.0),
        Style::default(),
    )
    .expect("set view");
    let pos = view.position().expect("position");
    assert_eq!(pos.spine, 2);
    assert!((pos.y - 150.0).abs() < 0.5, "y {}", pos.y);
}

#[test]
fn text_and_full_frames_are_cached_separately() {
    let (mut engine, mut view) = session();
    view.open_spine(&mut engine, 0).expect("open");

    let text = view
        .frame_with(&mut engine, FrameOptions { skip_images: true })
        .expect("text frame");
    assert!(text.tiles.iter().all(|tile| tile.skip_images));

    let full = view.frame(&mut engine).expect("full frame");
    assert!(full.tiles.iter().all(|tile| !tile.skip_images));
    assert!(full.misses > 0, "full frame reused text tiles");

    let text_again = view
        .frame_with(&mut engine, FrameOptions { skip_images: true })
        .expect("text frame again");
    assert_eq!(text_again.misses, 0, "text tiles should still be cached");
}

#[test]
fn replacing_the_body_reopens_at_the_same_chapter() {
    let (mut engine, mut view) = session();
    view.open(&mut engine, ViewPos { spine: 1, y: 80.0 })
        .expect("open chapter 1");
    let before = view.frame(&mut engine).expect("frame").content_height;

    let shorter = text("B", 40);
    engine
        .replace_chapter(1, "chapter 1", &shorter)
        .expect("replace");
    view.content_changed(&mut engine).expect("content_changed");
    let pos = view.position().expect("position");
    assert_eq!(pos.spine, 1, "replace moved to another chapter");

    let frame = view.frame(&mut engine).expect("frame after replace");
    assert!(frame.misses > 0, "replace reused old pixels");
    assert!(
        frame.content_height < before,
        "shorter body should shrink the column: {} -> {}",
        before,
        frame.content_height
    );
}

#[test]
fn prefetching_ahead_draws_bands_without_moving_the_reader() {
    let (mut engine, mut view) = session();
    view.open_spine(&mut engine, 0).expect("open");
    let _ = view.frame(&mut engine).expect("frame");
    let place = view.offset();
    let ahead = place + view.viewport_height() + 400.0;

    let prefetched = view
        .frame_at(&mut engine, ahead, FrameOptions::default())
        .expect("prefetch");
    assert!(prefetched.misses > 0, "the prefetch drew nothing");
    assert!(
        (view.offset() - place).abs() < 0.01,
        "prefetch moved the reader: {} -> {}",
        place,
        view.offset()
    );

    // 走到那里时，那些块已经在缓存里：一帧全是命中，不再栅格。
    let target = prefetched.offset;
    view.scroll_to_offset(&mut engine, target).expect("scroll");
    let frame = view.frame(&mut engine).expect("frame");
    assert_eq!(frame.misses, 0, "prefetched bands were drawn again");
    assert!((frame.offset - target).abs() < 0.01);
}

#[test]
fn prefetching_behind_mounts_earlier_chapters_without_moving_the_reader() {
    let (mut engine, mut view) = session();
    // 打开在第 3 章：视口上方只挂到第 2 章，第 1、0 章还没进列。
    view.open_spine(&mut engine, 2).expect("open chapter 2");
    let _ = view.frame(&mut engine).expect("frame");
    let before_pos = view.position().expect("position");
    let before_offset = view.offset();
    assert_eq!(before_pos.spine, 2);

    // 往回调一屏：为了画它，列首会挂上更早的章；旧坐标整体下移，
    // 但读者仍在第 3 章同一位置，而不是被退回第 2 章。
    let prefetched = view
        .frame_at(&mut engine, 0.0, FrameOptions::default())
        .expect("prefetch behind");
    assert!(prefetched.misses > 0, "the backward prefetch drew nothing");

    let after_pos = view.position().expect("position");
    assert_eq!(after_pos.spine, before_pos.spine);
    assert!((after_pos.y - before_pos.y).abs() < 0.01);
    assert!(
        (view.offset() - (before_offset + view.chapter_height(0).unwrap())).abs() < 0.01,
        "offset should shift by the chapters prepended above: {} -> {}",
        before_offset,
        view.offset()
    );
}
