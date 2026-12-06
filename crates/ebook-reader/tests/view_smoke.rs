//! 端到端冒烟：打开 → view 会话 → 瓦片 → 命中/locator/选区。

use ebook_reader::{EdgesF, Engine, Style, ViewPos, Viewport};

fn demo() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.txt"
    ))
    .unwrap()
}

fn viewport() -> Viewport {
    let mut viewport = Viewport::new(400.0, 700.0);
    viewport.insets = EdgesF {
        top: 24.0,
        right: 24.0,
        bottom: 24.0,
        left: 24.0,
    };
    viewport
}

fn open() -> Engine {
    let mut engine = Engine::open(demo(), "demo.txt").unwrap();
    engine.view_begin(viewport(), Style::default()).unwrap();
    engine
}

#[test]
fn view_tile_and_hit_share_one_chapter_flow() {
    let mut engine = open();
    let chapter = engine.view_chapter(0).unwrap();
    assert!(chapter.ok);
    assert!(chapter.height > 0.0);

    let top = engine
        .view_tile(ViewPos { spine: 0, y: 0.0 }, 120.0, 1.0, 0, 0, false)
        .unwrap();
    assert_eq!(top.width, 400);
    assert_eq!(top.height, 120);
    assert_eq!(top.rgba.len(), 400 * 120 * 4);
    assert!(engine
        .view_tile(ViewPos { spine: 0, y: 0.0 }, 0.0, 1.0, 0, 0, false)
        .is_err());

    let hit = engine
        .view_hit(ViewPos { spine: 0, y: 0.0 }, 60.0, 40.0)
        .unwrap()
        .expect("第一行");
    assert_eq!(hit.spine, 0);
    assert_eq!(hit.locator.spine, 0);
    let back = engine
        .view_locate(0, &hit.locator)
        .unwrap()
        .expect("locator 必须能换算回来");
    assert_eq!((back.line, back.byte), (hit.line, hit.byte));
}

#[test]
fn selection_is_built_from_locators() {
    let mut engine = open();
    let hit = engine
        .view_hit(ViewPos { spine: 0, y: 0.0 }, 200.0, 120.0)
        .unwrap()
        .expect("正文");
    let a = engine.view_locator(0, 0, 0).unwrap().unwrap();
    let b = engine.view_locator(0, hit.line, hit.byte).unwrap().unwrap();
    let selection = engine.view_select(&b, &a).unwrap().expect("选区");
    assert!(selection.start <= selection.end);
    assert!(!selection.text.is_empty());
    assert!(!selection.segments.is_empty());
    assert!(selection.segments[0].spine == 0);
}

#[test]
fn style_changes_repaginate_the_same_chapter_flow() {
    let mut engine = open();
    let before = engine.view_page_info(0, 0).unwrap().unwrap().count;
    engine
        .view_begin(
            viewport(),
            Style {
                font_scale: 1.6,
                line_scale: 1.5,
                ..Style::default()
            },
        )
        .unwrap();
    let after = engine.view_page_info(0, 0).unwrap().unwrap().count;
    assert!(after >= before, "{before} -> {after}");
    let page = engine.view_page_info(0, 0).unwrap().unwrap();
    assert_eq!(page.inset.left, 24.0);
}

#[test]
fn engines_and_memory_are_independent() {
    let handle = std::thread::spawn(|| {
        let mut engine = open();
        engine
            .view_tile(ViewPos { spine: 0, y: 0.0 }, 240.0, 1.0, 0, 0, false)
            .unwrap()
            .rgba
            .len()
    });
    let mut engine = open();
    engine
        .view_tile(ViewPos { spine: 0, y: 0.0 }, 240.0, 1.0, 0, 0, false)
        .unwrap();
    let before = engine.memory_usage();
    assert!(before.total_bytes > 0);
    engine.trim_memory();
    assert!(engine.memory_usage().total_bytes <= before.total_bytes);
    assert_eq!(handle.join().unwrap(), 400 * 240 * 4);
}
