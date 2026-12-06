//! `Store` 跨会话命中：同一输入第二次 `view_chapter` 不再重排整章。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ebook_ir::Store;
use ebook_reader::{Engine, Style, ViewPos, Viewport};

#[derive(Default)]
struct MemStore {
    map: Mutex<HashMap<u64, Vec<u8>>>,
    hits: AtomicU64,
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
        }
        self.map.lock().unwrap().insert(key, value.to_vec());
    }
}

fn chapter() -> String {
    "Paragraph with enough words to fill several lines, and the next paragraph keeps the chapter long.\n\n"
        .repeat(40)
}

fn book(store: Arc<MemStore>) -> Engine {
    let mut engine = Engine::new_book("store");
    engine.set_store(Some(store as Arc<dyn Store>));
    engine.append_chapter("one", &chapter()).unwrap();
    engine.append_chapter("two", &chapter()).unwrap();
    engine
        .view_begin(Viewport::new(480.0, 800.0), Style::default())
        .unwrap();
    engine
}

#[test]
fn a_full_chapter_is_reused_from_the_store() {
    let store = Arc::new(MemStore::default());

    let mut first = book(store.clone());
    let first_height = first.view_chapter(0).unwrap().height;
    assert!(first_height > 0.0);
    assert_eq!(store.ir_puts.load(Ordering::Relaxed), 1);
    let before = first
        .view_tile(ViewPos { spine: 0, y: 0.0 }, 200.0, 1.0, 0, 0, false)
        .unwrap();

    let mut second = book(store.clone());
    let second_height = second.view_chapter(0).unwrap().height;
    assert_eq!(second_height, first_height);
    assert_eq!(
        store.ir_puts.load(Ordering::Relaxed),
        1,
        "第二次不应再写整章 IR"
    );
    assert!(store.hits.load(Ordering::Relaxed) > 0, "应从 store 命中");
    let after = second
        .view_tile(ViewPos { spine: 0, y: 0.0 }, 200.0, 1.0, 0, 0, false)
        .unwrap();
    assert_eq!(before.rgba, after.rgba);
}
