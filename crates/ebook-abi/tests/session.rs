//! 会话的 C 面：列、滚动、帧。像素内容由 `ebook-reader` 的测试管；这里只验
//! ABI 把列/帧的形状和生命周期交对了。

use std::ffi::CString;

use ebook_abi::plain::{
    eb_plain_append_chapter, eb_plain_close, eb_plain_last_error, eb_plain_new_book,
    EbLayoutOptions, EB_LAYOUT_OPTIONS_VERSION,
};
use ebook_abi::session::{
    eb_plain_session_content_height, eb_plain_session_frame, eb_plain_session_frame_at,
    eb_plain_session_frame_free, eb_plain_session_free, eb_plain_session_new,
    eb_plain_session_offset, eb_plain_session_open, eb_plain_session_position,
    eb_plain_session_scroll_to, eb_plain_session_set_theme,
};
use ebook_abi::EbEngine;

fn text(prefix: &str) -> String {
    let mut out = String::new();
    for i in 0..80 {
        out.push_str(&format!(
            "{prefix} 第 {i} 行：这是用来测试会话 ABI 的一段正文。\n"
        ));
    }
    out
}

fn engine() -> *mut EbEngine {
    unsafe {
        let name = CString::new("session").unwrap();
        let engine = eb_plain_new_book(name.as_ptr());
        assert!(!engine.is_null());
        for (index, prefix) in ["A", "B", "C"].iter().enumerate() {
            let title = CString::new(format!("chapter {index}")).unwrap();
            let body = CString::new(text(prefix)).unwrap();
            let rc = eb_plain_append_chapter(engine, title.as_ptr(), body.as_ptr());
            assert_eq!(rc, index as i32 + 1, "append {index}");
        }
        engine
    }
}

fn options() -> EbLayoutOptions {
    EbLayoutOptions {
        size: std::mem::size_of::<EbLayoutOptions>() as u32,
        version: EB_LAYOUT_OPTIONS_VERSION,
        spine: 0,
        width: 400.0,
        height: 700.0,
        top: 24.0,
        right: 24.0,
        bottom: 24.0,
        left: 24.0,
        font_scale: 1.0,
        line_scale: 1.0,
        letter_px: 0.0,
        word_px: 0.0,
        align: 0,
        text_rules: 0,
        profile: 0,
    }
}

#[test]
fn a_session_opens_scrolls_and_hands_back_a_frame() {
    unsafe {
        let engine = engine();
        let opts = options();
        let session = eb_plain_session_new(&opts);
        assert!(!session.is_null(), "session: {}", {
            std::ffi::CStr::from_ptr(eb_plain_last_error()).to_string_lossy()
        });

        let rc = eb_plain_session_open(
            session,
            engine,
            ebook_abi::plain::EbViewPos { spine: 2, y: 120.0 },
        );
        assert_eq!(rc, 0);

        let pos = eb_plain_session_position(session);
        assert_eq!(pos.spine, 2);
        assert!((pos.y - 120.0).abs() < 0.01);

        let frame = eb_plain_session_frame(session, engine, false);
        assert!(!frame.is_null());
        let frame = &*frame;
        assert!(frame.tile_count > 0, "no tiles");
        assert!(!frame.tiles.is_null());
        assert!(
            frame.content_height > frame.viewport_height,
            "content {} viewport {}",
            frame.content_height,
            frame.viewport_height
        );
        assert!(frame.offset > 120.0, "previous chapter should mount");
        let tile = &*frame.tiles;
        assert_eq!(tile.len, tile.width as usize * tile.height as usize * 4);
        assert!(!tile.rgba.is_null());

        let before = eb_plain_session_offset(session);
        assert!((before - frame.offset).abs() < 0.01);
        let rc = eb_plain_session_scroll_to(session, engine, before + 300.0);
        assert_eq!(rc, 0);
        let after = eb_plain_session_offset(session);
        assert!(after >= before);
        assert!(
            after <= eb_plain_session_content_height(session),
            "offset {after} beyond {}",
            eb_plain_session_content_height(session)
        );

        eb_plain_session_frame_free(frame as *const _ as *mut _);
        eb_plain_session_free(session);
        eb_plain_close(engine);
    }
}

#[test]
fn theme_change_changes_tile_keys() {
    unsafe {
        let engine = engine();
        let opts = options();
        let session = eb_plain_session_new(&opts);
        assert!(!session.is_null());
        assert_eq!(
            eb_plain_session_open(
                session,
                engine,
                ebook_abi::plain::EbViewPos { spine: 0, y: 0.0 }
            ),
            0
        );
        let first = eb_plain_session_frame(session, engine, false);
        assert!(!first.is_null());
        let first_key = (*first).tiles.as_ref().unwrap().key;
        eb_plain_session_frame_free(first);

        assert_eq!(
            eb_plain_session_set_theme(session, 0x102030ff, 0xf0f0f0ff, false),
            0
        );
        let second = eb_plain_session_frame(session, engine, false);
        assert!(!second.is_null());
        let second_key = (*second).tiles.as_ref().unwrap().key;
        assert_ne!(first_key, second_key, "theme did not invalidate pixels");
        eb_plain_session_frame_free(second);
        eb_plain_session_free(session);
        eb_plain_close(engine);
    }
}

#[test]
fn a_prefetch_frame_leaves_the_position_alone() {
    unsafe {
        let engine = engine();
        let opts = options();
        let session = eb_plain_session_new(&opts);
        assert!(!session.is_null());
        assert_eq!(
            eb_plain_session_open(
                session,
                engine,
                ebook_abi::plain::EbViewPos { spine: 0, y: 0.0 }
            ),
            0
        );
        let first = eb_plain_session_frame(session, engine, false);
        assert!(!first.is_null());
        let before = eb_plain_session_offset(session);
        let ahead = before + 900.0;
        eb_plain_session_frame_free(first);

        let prefetched = eb_plain_session_frame_at(session, engine, ahead, false);
        assert!(!prefetched.is_null(), "prefetch: {}", {
            std::ffi::CStr::from_ptr(eb_plain_last_error()).to_string_lossy()
        });
        assert!((*prefetched).tile_count > 0, "the prefetch drew nothing");
        let after = eb_plain_session_offset(session);
        assert!(
            (after - before).abs() < 0.01,
            "prefetch moved {before} -> {after}"
        );

        // 走到预取过的地方：帧还是同一批像素（键不变）。
        let wanted = (*prefetched).offset;
        let key = (*prefetched).tiles.as_ref().unwrap().key;
        eb_plain_session_frame_free(prefetched);
        assert_eq!(eb_plain_session_scroll_to(session, engine, wanted), 0);
        let frame = eb_plain_session_frame(session, engine, false);
        assert!(!frame.is_null());
        let same = (0..(*frame).tile_count).any(|i| {
            let tile = (*frame).tiles.add(i as usize);
            (*tile).key == key
        });
        assert!(same, "the prefetched band is not the one the frame got");
        eb_plain_session_frame_free(frame);
        eb_plain_session_free(session);
        eb_plain_close(engine);
    }
}
