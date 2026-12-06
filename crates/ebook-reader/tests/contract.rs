//! Host-contract regression tests: explicit spine, locator round-trip,
//! cross-chapter selection, and page metadata.

use ebook_reader::{Engine, Style, ViewPos, Viewport};

fn text(prefix: &str, lines: usize) -> String {
    let mut out = String::new();
    for i in 0..lines {
        out.push_str(&format!(
            "{prefix} 第 {i} 行：这是一个用来测试排版和选择的句子。\n"
        ));
    }
    out
}

fn engine() -> Engine {
    let mut engine = Engine::new_book("contract");
    engine.append_chapter("一", &text("A", 80)).unwrap();
    engine.append_chapter("二", &text("B", 80)).unwrap();
    engine.append_chapter("三", &text("C", 80)).unwrap();
    engine
        .view_begin(
            Viewport::new(400.0, 700.0).with_margin(24.0),
            Style::default(),
        )
        .unwrap();
    engine
}

#[test]
fn hit_locator_belongs_to_the_hit_chapter() {
    let mut engine = engine();
    // Measure chapter 0 first: this used to leave `last` on chapter 0, so a
    // following hit in chapter 1 could resolve its locator against chapter 0.
    assert!(engine.view_chapter(0).unwrap().ok);

    let hit = engine
        .view_hit(ViewPos { spine: 1, y: 1.0 }, 30.0, 10.0)
        .unwrap()
        .expect("chapter 1 should have text under the point");
    assert_eq!(hit.spine, 1);
    assert_eq!(hit.locator.spine, 1, "locator came from another chapter");

    let located = engine
        .view_locate(1, &hit.locator)
        .unwrap()
        .expect("hit locator must resolve in its chapter");
    assert_eq!(located.line, hit.line);

    let round = engine
        .view_locator(1, hit.line, hit.byte)
        .unwrap()
        .expect("line/byte must produce a locator");
    assert_eq!(round, hit.locator);

    let line = engine
        .view_line_text(1, hit.line)
        .unwrap()
        .expect("hit line must have text");
    assert!(line.contains('B'), "line text from wrong chapter: {line:?}");
}

#[test]
fn locator_range_is_per_spine() {
    let mut engine = engine();
    let hit = engine
        .view_hit(ViewPos { spine: 2, y: 1.0 }, 30.0, 10.0)
        .unwrap()
        .expect("chapter 2 should have text");
    let range = engine
        .view_locator_range(
            2,
            ebook_reader::Location {
                page: 0,
                line: hit.line,
                byte: 0,
            },
            ebook_reader::Location {
                page: 0,
                line: hit.line,
                byte: hit.byte.max(1),
            },
        )
        .unwrap()
        .expect("range in chapter 2");
    assert_eq!(range.start.spine, 2);
    assert_eq!(range.end.spine, 2);
}

#[test]
fn page_info_carries_the_chapter_page_count() {
    let mut engine = engine();
    let count = engine.view_page_count(1).unwrap();
    assert!(count > 1);
    let first = engine.view_page_info(1, 0).unwrap().unwrap();
    let last = engine.view_page_info(1, count - 1).unwrap().unwrap();
    assert_eq!(first.count, count);
    assert_eq!(last.count, count);
    assert_eq!(first.index, 0);
    assert_eq!(last.index, count - 1);
    assert!(last.start >= first.start);
}

#[test]
fn selection_crosses_chapters() {
    let mut engine = engine();
    let first_pages = engine.view_page_count(0).unwrap();
    let last_page = engine.view_page_info(0, first_pages - 1).unwrap().unwrap();
    let last_line = last_page.line_from + last_page.line_len.saturating_sub(1);
    let start = engine
        .view_locator(0, last_line, 0)
        .unwrap()
        .expect("last line of chapter 0");
    let end = engine
        .view_locator(1, 1, 0)
        .unwrap()
        .expect("second line of chapter 1");

    let selection = engine
        .view_select(&start, &end)
        .unwrap()
        .expect("cross-chapter selection");
    assert_eq!(selection.start, start);
    assert_eq!(selection.end, end);
    assert_eq!(selection.segments.len(), 2, "one segment per chapter");
    assert_eq!(selection.segments[0].spine, 0);
    assert_eq!(selection.segments[1].spine, 1);
    assert!(!selection.segments[0].rects.is_empty());
    assert!(!selection.segments[1].rects.is_empty());
    assert!(selection.segments[0].text.contains('句'));
    assert!(selection.text.contains('B'));
}

#[test]
fn selection_is_symmetric() {
    let mut engine = engine();
    let a = engine.view_locator(1, 0, 0).unwrap().unwrap();
    let b = engine.view_locator(2, 0, 0).unwrap().unwrap();
    let forward = engine.view_select(&a, &b).unwrap().unwrap();
    let backward = engine.view_select(&b, &a).unwrap().unwrap();
    assert_eq!(forward.start, backward.start);
    assert_eq!(forward.end, backward.end);
    assert_eq!(forward.text, backward.text);
    assert_eq!(forward.segments.len(), backward.segments.len());
}
