//! 持久化缝（`Store`）：整章 IR 与字形位图跨会话命中。
//!
//! 这里用一个内存 `Store` 模拟宿主的磁盘/IndexedDB。真正要验证的是：
//! 同样的输入第二次排版/绘制时，不再重排、不再光栅化，而且结果逐字节相同。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ebook_ir::{codec, Store};
use ebook_reader::{EdgesF, Engine, Style, Viewport};

/// 只存在于测试进程里的存储。按 `EBIR` 魔数把整章 IR 和字形位图分开计数。
#[derive(Default)]
struct MemStore {
    map: Mutex<HashMap<u64, Vec<u8>>>,
    hits: AtomicU64,
    glyph_puts: AtomicU64,
    ir_puts: AtomicU64,
}

impl Store for MemStore {
    fn get(&self, key: u64, out: &mut Vec<u8>) -> bool {
        let map = self.map.lock().unwrap();
        match map.get(&key) {
            Some(bytes) => {
                out.clear();
                out.extend_from_slice(bytes);
                self.hits.fetch_add(1, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    fn put(&self, key: u64, value: &[u8]) {
        if value.starts_with(b"EBIR") {
            self.ir_puts.fetch_add(1, Ordering::Relaxed);
        } else {
            self.glyph_puts.fetch_add(1, Ordering::Relaxed);
        }
        self.map.lock().unwrap().insert(key, value.to_vec());
    }
}

impl MemStore {
    fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    fn glyph_puts(&self) -> u64 {
        self.glyph_puts.load(Ordering::Relaxed)
    }

    fn ir_puts(&self) -> u64 {
        self.ir_puts.load(Ordering::Relaxed)
    }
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

fn chapter() -> String {
    let mut text = String::new();
    for paragraph in 0..60 {
        text.push_str(&format!(
            "Paragraph {paragraph} exists so the chapter is long enough to need more than one screen of text. \
             A reader should see the first page without waiting for the rest of the chapter. "
        ));
        text.push_str("\n\n");
    }
    text
}

fn book(font: &[u8], store: Option<Arc<MemStore>>) -> Engine {
    let mut engine = Engine::new_book("persist");
    engine.set_store(store.map(|store| store as Arc<dyn Store>));
    engine.register_font(font.to_vec()).expect("font");
    for index in 0..3 {
        engine
            .append_chapter(&format!("chapter {index}"), &chapter())
            .expect("append");
    }
    engine
}

/// 整章 IR 命中：同一个输入第二次排版不重排，IR 逐字节相同。
#[test]
fn layout_ir_survives_a_new_engine() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let store = Arc::new(MemStore::default());

    let mut first = book(&font_bytes, Some(store.clone()));
    first
        .layout(0, viewport(), Style::default())
        .expect("layout");
    let bytes = codec::to_bytes(first.ir().expect("ir")).expect("encode");
    assert_eq!(store.ir_puts(), 1, "第一次排版应该写一条 IR");

    let mut second = book(&font_bytes, Some(store.clone()));
    second
        .layout(0, viewport(), Style::default())
        .expect("layout");
    assert_eq!(second.store_stats().0, 1, "第二次应该命中持久化 IR");
    assert_eq!(store.ir_puts(), 1, "命中后不应重写");
    assert_eq!(
        codec::to_bytes(second.ir().expect("ir")).expect("encode"),
        bytes,
        "持久化命中与现场排版必须逐字节相同"
    );
}

/// 页宽变了，键就变了：不能拿旧 IR 充数。
#[test]
fn a_different_width_misses_the_store() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let store = Arc::new(MemStore::default());
    let mut first = book(&font_bytes, Some(store.clone()));
    first
        .layout(0, viewport(), Style::default())
        .expect("layout");

    let mut second = book(&font_bytes, Some(store.clone()));
    let narrow = Viewport::new(320.0, 800.0);
    second.layout(0, narrow, Style::default()).expect("layout");
    assert_eq!(second.store_stats().0, 0, "宽度变了不该命中");
    assert_eq!(store.ir_puts(), 2, "不同宽度各写一条");
}

/// 字形位图命中：第二次绘制同一页不再光栅化，像素相同。
#[test]
fn glyph_raster_survives_a_new_engine() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let store = Arc::new(MemStore::default());
    let mut first = book(&font_bytes, Some(store.clone()));
    first
        .layout(0, viewport(), Style::default())
        .expect("layout");
    let page = first.bitmap(0, 1.0, 0, 0, false).expect("bitmap");
    let glyph_puts = store.glyph_puts();
    assert!(glyph_puts > 0, "第一次绘制应该落一些字形位图");

    let mut second = book(&font_bytes, Some(store.clone()));
    second
        .layout(0, viewport(), Style::default())
        .expect("layout");
    let again = second.bitmap(0, 1.0, 0, 0, false).expect("bitmap");
    assert_eq!(page.rgba, again.rgba, "命中持久化位图后像素必须相同");
    assert_eq!(
        store.glyph_puts(),
        glyph_puts,
        "字形全部命中，不应再写新位图"
    );
    assert!(
        store.hits() >= glyph_puts,
        "命中次数 {} 应覆盖 {} 张位图",
        store.hits(),
        glyph_puts
    );
}

/// 版式档案不进文档指纹，但会改变断行/均排：键里必须包含它。
#[test]
fn a_different_profile_misses_the_store() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let store = Arc::new(MemStore::default());
    let mut first = book(&font_bytes, Some(store.clone()));
    first
        .layout(0, viewport(), Style::default())
        .expect("layout");

    let mut second = book(&font_bytes, Some(store.clone()));
    let style = Style {
        profile: 2,
        ..Style::default()
    };
    second.layout(0, viewport(), style).expect("layout");
    assert_eq!(second.store_stats().0, 0, "换档案不该命中旧 IR");
    assert_eq!(store.ir_puts(), 2, "两种档案各写一条");
}

// ---------------------------------------------------------------------------
// 首屏前缀：冷启动只解一屏的 IR，不碰整章
// ---------------------------------------------------------------------------

fn first_tile(engine: &mut Engine) -> ebook_reader::Bitmap {
    engine
        .flow_begin(viewport(), Style::default())
        .expect("flow_begin");
    engine
        .flow_tile(
            ebook_reader::FlowPos { spine: 0, y: 0.0 },
            800.0,
            1.0,
            0,
            0,
            false,
        )
        .expect("tile")
}

/// 只画首屏（不先 `layout_flow`）：第二次打开从 store 里拿前缀记录，
/// 像素和现场排出来的第一帧逐字节相同，而且没有落一份整章。
#[test]
fn the_first_screen_survives_a_new_engine() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let store = Arc::new(MemStore::default());

    // 参照：完全不落盘的一本书。
    let reference = first_tile(&mut book(&font_bytes, None));

    let mut first = book(&font_bytes, Some(store.clone()));
    let cold = first_tile(&mut first);
    assert_eq!(cold.rgba, reference.rgba, "落盘的这一帧必须和现场排版一致");
    assert_eq!(store.ir_puts(), 1, "只该写一条前缀，不写整章");
    assert!(!first.flow_complete(), "首帧之后整章还没排完");

    let mut second = book(&font_bytes, Some(store.clone()));
    let warm = first_tile(&mut second);
    assert_eq!(warm.rgba, reference.rgba, "从前缀记录画出来必须逐字节相同");
    assert!(second.store_stats().0 >= 1, "第二次应该命中前缀记录");
    assert_eq!(store.ir_puts(), 1, "命中后不该再写");
}

/// 视口更高时不能拿一份盖不住的前缀凑合：那是另一条键，命中不了就重排。
#[test]
fn a_taller_viewport_does_not_borrow_a_short_prefix() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let store = Arc::new(MemStore::default());
    let short = || book(&font_bytes, Some(store.clone()));
    let tall = || book(&font_bytes, Some(store.clone()));

    let _ = first_tile(&mut short());
    let mut tall_engine = tall();
    tall_engine
        .flow_begin(viewport(), Style::default())
        .expect("flow");
    let tall_tile = tall_engine
        .flow_tile(
            ebook_reader::FlowPos { spine: 0, y: 0.0 },
            1600.0,
            1.0,
            0,
            0,
            false,
        )
        .expect("tile");
    assert_eq!(tall_engine.store_stats().0, 0, "高度不同的前缀不能拿去凑合");
    assert_eq!(store.ir_puts(), 2, "两档高度各写一条");

    // 回到原来的高度：那条短前缀还在，照样命中。
    let mut again = short();
    let tile = first_tile(&mut again);
    assert!(again.store_stats().0 >= 1, "回到原来的高度应该命中");
    // 高一倍的窗口包含原来那一屏的开头，前 800 行必须一致。
    let rows = 480 * 4;
    assert_eq!(
        &tile.rgba[..800 * rows],
        &tall_tile.rgba[..800 * rows],
        "同一块位置，取多高都该是同一份像素"
    );
}

/// 章内容变了：文档指纹变，前缀记录的键跟着变，不会画上一版的首屏。
#[test]
fn replacing_a_chapter_misses_the_first_screen() {
    let Some(font_bytes) = font() else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let store = Arc::new(MemStore::default());
    let _ = first_tile(&mut book(&font_bytes, Some(store.clone())));

    let mut second = book(&font_bytes, Some(store.clone()));
    second
        .replace_chapter(
            0,
            "chapter 0",
            &chapter().replace("Paragraph 1 ", "PARAGRAPH ONE "),
        )
        .expect("replace");
    let tile = first_tile(&mut second);
    assert_eq!(second.store_stats().0, 0, "内容变了不该命中旧前缀");

    let mut reference = book(&font_bytes, None);
    reference
        .replace_chapter(
            0,
            "chapter 0",
            &chapter().replace("Paragraph 1 ", "PARAGRAPH ONE "),
        )
        .expect("replace");
    let reference = first_tile(&mut reference);
    assert_eq!(tile.rgba, reference.rgba, "重排的首屏必须和现场排版一致");
}
