//! 连续滚动：位置是 `(spine, y)`，全书总高只给滚动条。
//!
//! 用 `fixtures/demo.epub`（两章，且没有字体时也有边框/插图可看）；
//! 夹具是生成的，干净 checkout 上没有就跳过。

use std::sync::atomic::{AtomicU64, Ordering};

use ebook_reader::{Cancel, EdgesF, Engine, Style, ViewPos, Viewport, WindowOptions};

fn epub() -> Option<Vec<u8>> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    ))
    .ok()
}

fn txt() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.txt"
    ))
    .unwrap()
}

fn viewport() -> Viewport {
    let mut viewport = Viewport::new(400.0, 700.0);
    viewport.insets = EdgesF {
        top: 0.0,
        right: 24.0,
        bottom: 0.0,
        left: 24.0,
    };
    viewport
}

fn open_epub() -> Option<Engine> {
    let bytes = epub()?;
    Some(Engine::open(bytes, "demo.epub").unwrap())
}

#[test]
fn chapter_heights_are_exact_and_total_is_a_sum() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    assert_eq!(engine.chapter_count(), 2);
    // 还没有 flow：入口明确报错，而不是给一个看起来像 0 的高度。
    assert!(engine.view_total_estimate().is_err());
    assert!(engine.view_progress(ViewPos::default()).is_err());

    assert_eq!(engine.view_begin(viewport(), Style::default()).unwrap(), 2);

    // 先拿估计值：不排版。
    let estimate = engine.view_estimate(1).unwrap();
    assert!(estimate.estimated, "还没实测的章应当是估计值");
    assert!(estimate.height > 0.0);

    let chapters = engine.view_chapters().unwrap();
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters[0].spine, 0);
    assert!(chapters[0].ok, "第 0 章排版失败");
    assert!(chapters[0].height > 0.0, "第 0 章没有高度");
    assert!(!chapters[0].estimated, "实测后不该再标估计");
    assert!(chapters[1].height > 0.0, "第 1 章没有高度");

    let total = engine.view_total_estimate().unwrap();
    assert!((total - (chapters[0].height + chapters[1].height)).abs() < 0.01);

    // 逐章取与一次取一致。
    let one = engine.view_chapter(1).unwrap();
    assert_eq!(one.height, chapters[1].height);
    assert!(!one.estimated);

    assert!(matches!(
        engine.view_chapter(9),
        Err(ebook_reader::EngineError::ChapterOutOfRange(9))
    ));

    // 进度：书首 0，书尾 1。
    assert!(engine.view_progress(ViewPos { spine: 0, y: 0.0 }).unwrap() < 1.0e-6);
    let end = engine
        .view_progress(ViewPos {
            spine: 1,
            y: chapters[1].height,
        })
        .unwrap();
    assert!((end - 1.0).abs() < 1.0e-6);
}

#[test]
fn short_chapters_keep_their_real_height() {
    let mut engine = Engine::new_book("短章");
    engine.append_chapter("一", "只有一行").unwrap();
    engine.append_chapter("二", "也只有一行").unwrap();
    let viewport = viewport();
    engine.view_begin(viewport, Style::default()).unwrap();
    let first = engine.view_chapter(0).unwrap();
    assert!(first.ok);
    assert!(
        first.height < viewport.height,
        "短章不应该被向上取整到一屏：{}",
        first.height
    );
    let second = engine.view_chapter(1).unwrap();
    assert!(second.ok);
    assert!(second.height < viewport.height);
    // 章间默认没有空隙：总高就是两章真实高度之和。
    let total = engine.view_total_estimate().unwrap();
    assert!((total - (first.height + second.height)).abs() < 0.01);
}

#[test]
fn progress_at_the_book_end_is_one_before_everything_is_measured() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    engine.view_begin(viewport(), Style::default()).unwrap();
    let last = engine.view_chapter(1).unwrap();
    // 第 0 章还是估计值；书尾仍必须是 1。
    assert!(engine.view_estimate(0).unwrap().estimated);
    let end = engine
        .view_progress(ViewPos {
            spine: 1,
            y: last.height,
        })
        .unwrap();
    assert!((end - 1.0).abs() < 1.0e-6, "end {end}");
}

#[test]
fn a_tile_can_cross_a_chapter_seam() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    engine.view_begin(viewport(), Style::default()).unwrap();
    let first = engine.view_chapter(0).unwrap();
    let second = engine.view_chapter(1).unwrap();

    // 起点取整，让期望值可以按整数行比较（缩放 1 时 y 就是行号）。
    let y = (first.height - 40.0).floor().max(0.0);
    let seam_row = ((first.height - y).round() as usize).min(120);
    let slice = engine
        .view_tile(ViewPos { spine: 0, y }, 120.0, 1.0, 0, 0, false)
        .unwrap();
    assert_eq!(slice.width, 400);
    assert_eq!(slice.height, 120);

    // 缝前来自第 0 章末尾，缝后来自第 1 章开头。
    let before = engine
        .view_tile(ViewPos { spine: 0, y }, seam_row as f32, 1.0, 0, 0, false)
        .unwrap();
    let after = engine
        .view_tile(
            ViewPos { spine: 1, y: 0.0 },
            (120 - seam_row) as f32,
            1.0,
            0,
            0,
            false,
        )
        .unwrap();
    let stride = 400 * 4;
    assert_rows_equal(
        &slice.rgba[..seam_row * stride],
        &before.rgba,
        stride,
        "缝前",
    );
    assert_rows_equal(
        &slice.rgba[seam_row * stride..slice.height as usize * stride],
        &after.rgba,
        stride,
        "缝后",
    );

    // 内容之外仍然是纸色。
    let beyond = engine
        .view_tile(
            ViewPos {
                spine: second.spine,
                y: second.height + 500.0,
            },
            60.0,
            1.0,
            0,
            0,
            false,
        )
        .unwrap();
    assert_eq!(beyond.height, 60);
    assert!(beyond
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| *pixel == [255, 255, 255, 255]));
}

/// 带子从缝前很远的地方起时，缝后的那截也得画：每一段的选择窗口要用它自己在
/// 屏幕上的起点换成章内坐标。只按首段的 `pos.y` 夹，后半截一条 op 也选不中。
#[test]
fn a_tile_that_starts_before_the_seam_paints_the_next_chapter() {
    let font = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/font/test.ttf"
    ))
    .expect("fixtures/font/test.ttf");
    let text = "Paragraph with enough words to fill several lines, so that the chapter \
                is taller than the band this test paints across its seam.\n\n"
        .repeat(40);
    let mut engine = Engine::new_book("seam");
    engine.register_font(font).expect("font");
    engine.append_chapter("one", &text).unwrap();
    engine.append_chapter("two", &text).unwrap();
    engine.view_begin(viewport(), Style::default()).unwrap();
    let first = engine.view_chapter(0).unwrap();
    let second = engine.view_chapter(1).unwrap();
    assert!(
        first.height > 200.0,
        "第 0 章得比这屏带子高，缝才在带子里：{}",
        first.height
    );

    // 缝前 100pt 起、高 200pt：上半截是第 0 章的末段，下半截是第 1 章的开头。
    let y = first.height - 100.0;
    let band = engine
        .view_tile(ViewPos { spine: 0, y }, 200.0, 1.0, 0, 0, false)
        .unwrap();
    let after = engine
        .view_tile(
            ViewPos {
                spine: second.spine,
                y: 0.0,
            },
            100.0,
            1.0,
            0,
            0,
            false,
        )
        .unwrap();
    let stride = band.width as usize * 4;
    let tail = &band.rgba[100 * stride..];
    assert_rows_equal(tail, &after.rgba, stride, "缝后");
    assert!(
        tail.as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| *pixel != [255, 255, 255, 255]),
        "缝后一片空白"
    );
}

#[test]
fn flow_position_normalizes_and_advances() {
    let mut engine = Engine::open(txt(), "demo.txt").unwrap();
    engine.view_begin(viewport(), Style::default()).unwrap();
    let chapters = engine.view_chapters().unwrap();
    let first = chapters[0];
    let second = chapters[1];

    // 书首之前夹到 0；跨章之后折到下一章。
    assert_eq!(
        engine
            .view_normalize(ViewPos { spine: 0, y: -10.0 })
            .unwrap(),
        ViewPos { spine: 0, y: 0.0 }
    );
    let crossed = engine
        .view_normalize(ViewPos {
            spine: 0,
            y: first.height + 5.0,
        })
        .unwrap();
    assert_eq!(crossed.spine, 1);
    assert!((crossed.y - 5.0).abs() < 0.01);

    // 步进：跨过整章正好到下一章首，再退回来。
    let next = engine
        .view_advance(ViewPos { spine: 0, y: 0.0 }, first.height)
        .unwrap();
    assert_eq!(next.spine, 1);
    assert!(next.y.abs() < 0.01);
    let back = engine.view_advance(next, -first.height).unwrap();
    assert_eq!(back.spine, 0);
    assert!(back.y.abs() < 0.01);

    // 滚动条用的估计偏移与位置可以互相换算。
    let total = engine.view_total_estimate().unwrap();
    let offset = engine
        .view_offset(ViewPos {
            spine: 1,
            y: second.height / 2.0,
        })
        .unwrap();
    let pos = engine.view_pos_at_offset(offset).unwrap();
    assert_eq!(pos.spine, 1);
    assert!((pos.y - second.height / 2.0).abs() < 0.01);
    let end = engine.view_pos_at_offset(total + 100.0).unwrap();
    assert_eq!(end.spine, (chapters.len() - 1) as u32);
    assert!((end.y - chapters.last().unwrap().height).abs() < 0.01);
}

#[test]
fn hits_and_anchors_are_in_chapter_coordinates() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    engine.view_begin(viewport(), Style::default()).unwrap();
    let first = engine.view_chapter(0).unwrap();
    let second = engine.view_chapter(1).unwrap();

    // 第 1 章中间点一下：命中带 spine，y 是章内坐标。
    let hit = engine
        .view_hit(ViewPos { spine: 1, y: 0.0 }, 60.0, 30.0)
        .unwrap()
        .expect("第 1 章应该有行");
    assert_eq!(hit.spine, 1);
    assert!(hit.y >= 0.0);
    assert!(hit.y < second.height);
    let line = engine.view_line(1, hit.line).unwrap().expect("行位置");
    assert_eq!(line.spine, 1);
    assert!((line.y - hit.y).abs() < 0.01);

    // 第 0 章的锚点：`#note` 是带边框的段落，位置落在第 0 章里。
    let anchor = engine.view_anchor(0, "note").unwrap().expect("note 锚点");
    assert_eq!(anchor.spine, 0);
    assert!(anchor.y >= 0.0 && anchor.y < first.height);
    assert_eq!(engine.view_anchor(0, "not-a-real-id").unwrap(), None);
    // 越界的章号是错误，不是 None。
    assert!(engine.view_anchor(9, "note").is_err());
}

#[test]
fn measuring_later_chapters_does_not_move_visible_content() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    engine.view_begin(viewport(), Style::default()).unwrap();
    let origin = ViewPos { spine: 0, y: 0.0 };

    // 第 1 章还没测：画第 0 章的开头。
    assert!(engine.view_estimate(1).unwrap().estimated);
    let before = engine.view_tile(origin, 200.0, 2.0, 0, 0, false).unwrap();
    let offset_before = engine.view_offset(origin).unwrap();

    // 测量第 1 章：只改变滚动条的总高，不改变第 0 章的可见内容。
    engine.view_chapter(1).unwrap();
    let after = engine.view_tile(origin, 200.0, 2.0, 0, 0, false).unwrap();
    assert_eq!(before.rgba, after.rgba, "懒测量移动了已显示内容");
    assert_eq!(
        engine.view_normalize(origin).unwrap(),
        origin,
        "书首位置不该被后面的测量影响"
    );
    // 滚动条数据可以变；内容位置不能变。
    let offset_after = engine.view_offset(origin).unwrap();
    assert!((offset_before - offset_after).abs() < 0.01);
}

#[test]
fn prefetching_a_tile_decodes_its_pictures_once() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    // 宿主要给图片缓存留地方；缓存装不下整本书的图，预热就只是换个地方等。
    engine.set_limits(ebook_reader::Limits {
        image_cache_bytes: 128 * 1024 * 1024,
        ..engine.limits()
    });
    engine.view_begin(viewport(), Style::default()).unwrap();
    let first = engine.view_chapter(0).unwrap();

    let warmed = engine
        .view_prefetch(ViewPos { spine: 0, y: 0.0 }, first.height, 2.0)
        .unwrap();
    assert!(warmed > 0, "demo.epub 里有插图");

    // 再问一次：缓存里已经有了，一张都不用解。
    let twice = engine
        .view_prefetch(ViewPos { spine: 0, y: 0.0 }, first.height, 2.0)
        .unwrap();
    assert_eq!(twice, 0);

    // 预热不动像素。
    let first_tile = engine
        .view_tile(ViewPos { spine: 0, y: 0.0 }, 240.0, 2.0, 0, 0, false)
        .unwrap();
    let again = engine
        .view_tile(ViewPos { spine: 0, y: 0.0 }, 240.0, 2.0, 0, 0, false)
        .unwrap();
    assert_eq!(first_tile.rgba, again.rgba);
    assert_eq!(first_tile.width, 800);

    assert!(engine
        .view_prefetch(ViewPos { spine: 0, y: 0.0 }, 0.0, 2.0)
        .is_err());
}

#[test]
fn a_text_book_flows_too() {
    let mut engine = Engine::open(txt(), "demo.txt").unwrap();
    engine.view_begin(viewport(), Style::default()).unwrap();
    assert!(engine.chapter_count() >= 1);
    let first = engine.view_chapter(0).unwrap();
    assert!(first.height > 0.0);
    let tile = engine
        .view_tile(
            ViewPos {
                spine: 0,
                y: first.height / 3.0,
            },
            240.0,
            2.0,
            0,
            0,
            false,
        )
        .unwrap();
    assert_eq!(tile.width, 800);
    assert_eq!(tile.height, 480);
    assert_eq!(tile.rgba.len(), 800 * 480 * 4);
}

#[test]
fn a_tile_is_deterministic() {
    let mut engine = Engine::open(txt(), "demo.txt").unwrap();
    engine.view_begin(viewport(), Style::default()).unwrap();
    let pos = ViewPos { spine: 0, y: 123.0 };
    let first = engine.view_tile(pos, 200.0, 2.0, 0, 0, false).unwrap();
    let again = engine.view_tile(pos, 200.0, 2.0, 0, 0, false).unwrap();
    assert_eq!(first.rgba, again.rgba);
    let aligned = ViewPos { spine: 0, y: 123.5 };
    let one = engine.view_tile(aligned, 200.0, 2.0, 0, 0, false).unwrap();
    let two = engine.view_tile(aligned, 200.0, 2.0, 0, 0, false).unwrap();
    assert_eq!(one.rgba, two.rgba);
}

fn assert_rows_equal(actual: &[u8], expected: &[u8], stride: usize, label: &str) {
    assert!(
        actual.len() >= expected.len(),
        "{label}: 少了 {} 字节",
        expected.len() - actual.len()
    );
    for row in 0..expected.len() / stride {
        let a = &actual[row * stride..(row + 1) * stride];
        let b = &expected[row * stride..(row + 1) * stride];
        if a != b {
            let column = a.iter().zip(b).position(|(x, y)| x != y).unwrap_or(0);
            panic!("{label}: 第 {row} 行（字节 {column}）不一致");
        }
    }
}

/// 一屏可以先只画字：图片的位置留纸色，字形一个不差。
#[test]
fn a_tile_can_be_drawn_without_its_pictures() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    engine.set_limits(ebook_reader::Limits {
        image_cache_bytes: 128 * 1024 * 1024,
        ..engine.limits()
    });
    engine.view_begin(viewport(), Style::default()).unwrap();
    let first = engine.view_chapter(0).unwrap();
    let pos = ViewPos { spine: 0, y: 0.0 };

    let full = engine
        .view_tile_with(
            pos,
            first.height,
            2.0,
            0,
            0,
            false,
            WindowOptions::default(),
        )
        .unwrap()
        .expect("没人取消");
    let text = engine
        .view_tile_with(
            pos,
            first.height,
            2.0,
            0,
            0,
            false,
            WindowOptions {
                skip_images: true,
                cancel: None,
            },
        )
        .unwrap()
        .expect("没人取消");

    // 同一块位置：尺寸一模一样，所以两版可以直接替换，不会错行。
    assert_eq!((full.width, full.height), (text.width, text.height));
    // 第一章有插图，所以两版必须不同。
    assert_ne!(full.rgba, text.rgba, "demo.epub 第一章应该有插图");

    let ink = |bitmap: &ebook_reader::Bitmap| {
        bitmap
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| **p != [255, 255, 255, 255])
            .count()
    };
    let (full_ink, text_ink) = (ink(&full), ink(&text));
    assert!(
        text_ink < full_ink,
        "文字版应当只少了图：{text_ink} vs {full_ink}"
    );
    assert!(text_ink > 0, "文字版不该是白纸");
}

/// 宿主换了代（读者滑到别处），正在画的那一块立刻不算数。
#[test]
fn a_cancelled_window_is_not_drawn() {
    let Some(mut engine) = open_epub() else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    engine.view_begin(viewport(), Style::default()).unwrap();
    let first = engine.view_chapter(0).unwrap();

    let generation = AtomicU64::new(0);
    let cancel = Cancel::new(&generation);
    generation.fetch_add(1, Ordering::Relaxed);

    let drawn = engine
        .view_tile_with(
            ViewPos { spine: 0, y: 0.0 },
            300.0,
            2.0,
            0,
            0,
            false,
            WindowOptions {
                skip_images: false,
                cancel: Some(cancel),
            },
        )
        .unwrap();
    assert!(drawn.is_none(), "换代之后不该再画这一块");

    // 没有换代时照常画。
    let fresh = Cancel::new(&generation);
    let drawn = engine
        .view_tile_with(
            ViewPos { spine: 0, y: 0.0 },
            first.height.min(300.0),
            2.0,
            0,
            0,
            false,
            WindowOptions {
                skip_images: false,
                cancel: Some(fresh),
            },
        )
        .unwrap();
    assert!(drawn.is_some());
}

#[test]
fn a_flow_index_round_trips_measured_heights() {
    let mut engine = Engine::open(txt(), "demo.txt").unwrap();
    engine.view_begin(viewport(), Style::default()).unwrap();
    let measured = engine.view_chapter(1).unwrap();
    let bytes = engine.view_index_export().unwrap();

    let mut again = Engine::open(txt(), "demo.txt").unwrap();
    again.view_begin(viewport(), Style::default()).unwrap();
    assert!(again.view_index_import(&bytes).unwrap());
    let restored = again.view_chapter(1).unwrap();
    assert!((restored.height - measured.height).abs() < 0.01);
    assert!(!restored.estimated);
    assert_eq!(again.view_metrics().unwrap().measured, 1);

    // 键不匹配：不部分应用。
    let mut other = Engine::open(txt(), "demo.txt").unwrap();
    other
        .view_begin(Viewport::new(500.0, 900.0), Style::default())
        .unwrap();
    assert!(!other.view_index_import(&bytes).unwrap());
}
