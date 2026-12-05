//! 一屏像素的三种交付方式：复制出去（`flow_tile`）、借出去（`flow_tile_view`）、
//! 画进宿主自己的画布（`flow_tile_into`）。
//!
//! 三条路必须逐字节相同——省掉拷贝不能省掉任何像素。借出去那一版还多一层
//! 责任：缓冲归引擎所有，下一次绘制就会覆盖它，所以这里连「文字没变时借出的
//! 切片内容不变」也一并钉住。

use ebook_reader::{EdgesF, Engine, FlowPos, Style, Viewport, WindowOptions};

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

fn chapter() -> String {
    let mut text = String::new();
    for paragraph in 0..80 {
        text.push_str(&format!(
            "Paragraph {paragraph} exists so the chapter is long enough to need several screens of text, \
             and so that a scroll moves real glyphs instead of empty paper. "
        ));
        text.push_str("\n\n");
    }
    text
}

fn book(font: &[u8]) -> Engine {
    let mut engine = Engine::new_book("tile");
    engine.register_font(font.to_vec()).expect("font");
    for index in 0..3 {
        engine
            .append_chapter(&format!("chapter {index}"), &chapter())
            .expect("append");
    }
    engine
        .flow_begin(viewport(), Style::default())
        .expect("flow_begin");
    engine
}

fn tile(engine: &mut Engine, y: f32) -> ebook_reader::Bitmap {
    engine
        .flow_tile(FlowPos { spine: 0, y }, 800.0, 1.0, 0, 0, false)
        .expect("tile")
}

#[test]
fn the_borrowed_tile_is_the_same_pixels() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut copied = book(&font_bytes);
    let mut borrowed = book(&font_bytes);
    let expected = tile(&mut copied, 0.0);

    let view = borrowed
        .flow_tile_view(
            FlowPos { spine: 0, y: 0.0 },
            800.0,
            1.0,
            0,
            0,
            false,
            WindowOptions::default(),
        )
        .expect("view")
        .expect("drawn");
    assert_eq!((view.width, view.height), (expected.width, expected.height));
    assert_eq!(view.rgba, &expected.rgba[..], "借出的像素必须逐字节相同");
}

#[test]
fn drawing_into_a_host_canvas_is_the_same_pixels() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut copied = book(&font_bytes);
    let mut lined = book(&font_bytes);
    let expected = tile(&mut copied, 0.0);

    let (width, rows) = lined.flow_tile_size(800.0, 1.0);
    assert_eq!((width, rows), (expected.width, expected.height));
    let mut canvas = vec![0u8; width as usize * rows as usize * 4];
    let drawn = lined
        .flow_tile_into(
            FlowPos { spine: 0, y: 0.0 },
            800.0,
            1.0,
            0,
            0,
            false,
            WindowOptions::default(),
            &mut canvas,
        )
        .expect("into");
    assert!(drawn);
    assert_eq!(canvas, expected.rgba);
}

#[test]
fn a_short_canvas_is_an_error_not_a_crop() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut engine = book(&font_bytes);
    let mut canvas = vec![0u8; 16];
    let drawn = engine.flow_tile_into(
        FlowPos { spine: 0, y: 0.0 },
        800.0,
        1.0,
        0,
        0,
        false,
        WindowOptions::default(),
        &mut canvas,
    );
    assert!(drawn.is_err(), "画布太小时不能默默截断");
}

/// 滚动几十帧，每一帧都和「关掉复用的另一个引擎」逐字节相同。
#[test]
fn a_scroll_hands_back_the_same_pixels_it_would_have_copied() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let mut reused = book(&font_bytes);
    let mut fresh = book(&font_bytes);
    fresh.set_tile_reuse(false);

    let mut y = 0.0f32;
    for frame in 0..12 {
        let expected = tile(&mut fresh, y);
        let view = reused
            .flow_tile_view(
                FlowPos { spine: 0, y },
                800.0,
                1.0,
                0,
                0,
                false,
                WindowOptions::default(),
            )
            .expect("view")
            .expect("drawn");
        assert_eq!(
            view.rgba,
            &expected.rgba[..],
            "第 {frame} 帧（y={y}）借出的像素与逐帧重画不同"
        );
        // 再要一次同一屏：缓存命中，像素还是这些。
        let again = tile(&mut reused, y);
        assert_eq!(again.rgba, expected.rgba, "第 {frame} 帧原地复用出错");
        y += 37.0;
    }
}
