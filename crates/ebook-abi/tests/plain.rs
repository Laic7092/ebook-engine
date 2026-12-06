//! 标量 C 面的往返测试：真实 `extern "C"` 入口，位图落到临时文件。

use std::ffi::{CStr, CString};

use ebook_abi::plain::*;
use ebook_abi::EbEngine;

/// `eb_last_error` / `eb_plain_last_error` 是进程级缓冲：成功开书会清空它。
/// 测试默认并行，任何一次成功的 `open` 都能把另一个测试刚设的错误擦掉。
/// 这个互斥把每个 ABI 测试串起来；整套只有几百毫秒，稳定性比并行更值钱。
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn demo() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.txt"
    ))
    .unwrap()
}

/// 本机有 CJK 字形的系统字体；没有的话测试跳过。
fn font() -> Vec<u8> {
    for path in [
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            return bytes;
        }
    }
    Vec::new()
}

/// 打开示例书，返回句柄和「注册上字体了吗」：CI 的机器上可能没有中文字体，
/// 没有字体时页照样出，位图上没有字。
fn open_book() -> (*mut EbEngine, bool) {
    let bytes = demo();
    let name = c"demo.txt";
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), name.as_ptr()) };
    assert!(!engine.is_null(), "eb_plain_open 失败");
    let font = font();
    let mut has_font = false;
    if !font.is_empty() {
        let id = unsafe { eb_plain_register_font(engine, font.as_ptr(), font.len()) };
        assert!(id >= 0, "注册字体失败");
        has_font = true;
    }
    (engine, has_font)
}

#[allow(clippy::too_many_arguments)]
fn layout_options(
    spine: u32,
    width: f32,
    height: f32,
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
    font_scale: f32,
    line_scale: f32,
    letter_px: f32,
    word_px: f32,
    align: u32,
) -> EbLayoutOptions {
    EbLayoutOptions {
        size: std::mem::size_of::<EbLayoutOptions>() as u32,
        version: EB_LAYOUT_OPTIONS_VERSION,
        spine,
        width,
        height,
        top,
        right,
        bottom,
        left,
        font_scale,
        line_scale,
        letter_px,
        word_px,
        align,
        text_rules: 0,
        profile: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn layout(
    engine: *mut EbEngine,
    spine: u32,
    width: f32,
    height: f32,
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
    font_scale: f32,
    line_scale: f32,
    letter_px: f32,
    word_px: f32,
    align: u32,
) -> i32 {
    let options = layout_options(
        spine, width, height, top, right, bottom, left, font_scale, line_scale, letter_px, word_px,
        align,
    );
    unsafe { eb_plain_layout(engine, &options) }
}
#[allow(clippy::too_many_arguments)]
fn view_begin(
    engine: *mut EbEngine,
    width: f32,
    height: f32,
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
    font_scale: f32,
    line_scale: f32,
    letter_px: f32,
    word_px: f32,
    align: u32,
) -> i32 {
    let options = layout_options(
        0, width, height, top, right, bottom, left, font_scale, line_scale, letter_px, word_px,
        align,
    );
    unsafe { eb_plain_view_begin(engine, &options) }
}

#[allow(clippy::too_many_arguments)]
fn view_tile_options(
    pos: EbViewPos,
    height: f32,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
    skip_images: bool,
) -> EbViewTileOptions {
    EbViewTileOptions {
        size: std::mem::size_of::<EbViewTileOptions>() as u32,
        version: EB_VIEW_TILE_OPTIONS_VERSION,
        pos,
        height,
        scale,
        ink,
        paper,
        bold,
        skip_images,
    }
}

#[test]
fn lays_out_and_writes_a_raw_page() {
    let _guard = serial();
    let (engine, has_font) = open_book();
    assert!(eb_plain_spine_count(engine) > 0);
    assert!(eb_plain_page_count(engine) == 0, "排版前没有页");
    let rc = layout(
        engine, 0, 400.0, 700.0, 24.0, 24.0, 24.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0,
    );
    assert_eq!(rc, 0, "排版失败");
    assert!(eb_plain_page_count(engine) > 0, "排出来没有页");

    let info = eb_plain_page_info(engine, 0);
    assert_eq!(info.ok, 1);
    // 页框是内容盒：视口减去四边留白。
    assert!((info.width - 352.0).abs() < 1.0, "页宽 {}", info.width);
    assert!((info.height - 652.0).abs() < 1.0, "页高 {}", info.height);

    let path = std::env::temp_dir().join("eb-plain-page0.raw");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    let rc = eb_plain_page_raw(engine, 0, 2.0, 0, 0, false, c_path.as_ptr());
    assert_eq!(rc, 0, "光栅化失败");

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"EQP1");
    let width = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let height = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    // 位图覆盖整个视口（含四边留白），不是内容盒。
    assert_eq!(width, 800);
    assert_eq!(height, 1400);
    assert_eq!(bytes.len(), 12 + (width * height * 4) as usize);

    // 有字体时页上一定不是全白：有字。
    let ink = bytes[12..].as_chunks::<4>().0.iter().any(|px| px[0] < 200);
    if has_font {
        assert!(ink, "位图是空的");
    } else {
        eprintln!("no font on this machine: the page is blank, as it should be");
    }

    let hit = eb_plain_hit(engine, 0, 40.0, 40.0);
    assert!(hit.page >= 0, "点在页上没有位置");
    assert!(hit.progress >= 0.0 && hit.progress <= 1.0);

    eb_plain_close(engine);
}

/// 落盘先写临时文件再 `rename`：目标路径要么不存在，要么是完整位图，成功
/// 之后也不留下 `.part` 残片。
#[test]
fn raw_writes_are_atomic_and_leave_no_parts() {
    let _guard = serial();
    let (engine, _) = open_book();
    assert_eq!(
        layout(engine, 0, 400.0, 700.0, 24.0, 24.0, 24.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0,),
        0
    );

    let dir = std::env::temp_dir().join("eb-abi-atomic");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("page.raw");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(
        eb_plain_page_raw(engine, 0, 1.0, 0, 0, false, c_path.as_ptr()),
        0
    );

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"EQP1");
    let width = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let height = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(), 12 + width * height * 4, "目标文件不是完整位图");

    let leftovers: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "page.raw")
        .collect();
    assert!(leftovers.is_empty(), "临时文件没清掉: {leftovers:?}");

    // 目录不存在：失败返回 -3，也不会凭空留下文件。
    let missing = dir.join("nope").join("page.raw");
    let c_missing = CString::new(missing.to_str().unwrap()).unwrap();
    assert_eq!(
        eb_plain_page_raw(engine, 0, 1.0, 0, 0, false, c_missing.as_ptr()),
        -3
    );
    assert!(!missing.exists());

    // 覆盖同一个目标路径：仍然是完整位图。
    assert_eq!(
        eb_plain_page_raw(engine, 0, 1.0, 0, 0, false, c_path.as_ptr()),
        0
    );
    let again = std::fs::read(&path).unwrap();
    assert_eq!(again.len(), bytes.len());

    let _ = std::fs::remove_dir_all(&dir);
    eb_plain_close(engine);
}

#[test]
fn view_writes_a_tile_and_is_deterministic() {
    let _guard = serial();
    let (engine, has_font) = open_book();
    assert!(view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0) >= 1);
    let chapter = eb_plain_view_chapter(engine, 0);
    assert_eq!(chapter.ok, 1);
    assert!(chapter.height > 0.0, "content height {}", chapter.height);

    let pos = EbViewPos { spine: 0, y: 0.0 };
    let opts = view_tile_options(pos, 300.0, 2.0, 0, 0, false, false);
    let path = std::env::temp_dir().join("eb-plain-view-slice.raw");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &opts, c_path.as_ptr()) },
        0,
        "瓦片光栅化失败"
    );
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"EQP1");
    let width = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let slice_height = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    assert_eq!(width, 800);
    assert_eq!(slice_height, 600);
    assert_eq!(bytes.len(), 12 + (width * slice_height * 4) as usize);

    // 同一位置再来一次逐字节相同。
    let again = std::env::temp_dir().join("eb-plain-view-slice-again.raw");
    let c_again = CString::new(again.to_str().unwrap()).unwrap();
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &opts, c_again.as_ptr()) },
        0
    );
    assert_eq!(std::fs::read(&again).unwrap(), bytes);

    // 不同 y 是不同的一片。
    let lower = std::env::temp_dir().join("eb-plain-view-lower.raw");
    let c_lower = CString::new(lower.to_str().unwrap()).unwrap();
    let lower_opts = view_tile_options(
        EbViewPos {
            spine: 0,
            y: chapter.height / 2.0,
        },
        300.0,
        2.0,
        0,
        0,
        false,
        false,
    );
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &lower_opts, c_lower.as_ptr()) },
        0
    );
    let lower_bytes = std::fs::read(&lower).unwrap();
    if has_font {
        assert_ne!(lower_bytes, bytes, "不同 y 的瓦片居然逐字节相同");
    } else {
        assert_eq!(lower_bytes.len(), bytes.len());
    }

    let hit = eb_plain_view_hit(engine, pos, 40.0, 40.0);
    assert_eq!(hit.ok, 1);
    assert_eq!(hit.spine, 0);

    if !has_font {
        eprintln!("no font on this machine: slices are paper, as they should be");
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&again);
    let _ = std::fs::remove_file(&lower);
    eb_plain_close(engine);
}

#[test]
fn no_font_makes_blank_pages() {
    let _guard = serial();
    // 没有注册字体时排版仍然出页（StubMeasurer），但位图上一个字也没有：
    // 这正是 iOS 上「有页码、无正文」的样子。
    let bytes = demo();
    let name = c"demo.txt";
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), name.as_ptr()) };
    assert!(!engine.is_null());
    let _ = layout(
        engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, 0.0, 0,
    );
    let pages = eb_plain_page_count(engine);
    let path = std::env::temp_dir().join("eb-nofont.eqp");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(
        eb_plain_page_raw(engine, 0, 2.0, 0, 0, false, c_path.as_ptr()),
        0
    );
    let bytes = std::fs::read(&path).unwrap();
    let ink = bytes[12..].as_chunks::<4>().0.iter().any(|px| px[0] < 200);
    eprintln!("no font: {pages} pages, ink drawn: {ink}");
    assert!(pages > 0);
    assert!(!ink, "没有字体时不该有字");
    eb_plain_close(engine);
}

#[test]
fn the_ink_colors_the_glyphs() {
    let _guard = serial();
    // 夜纸：黑底浅字。排版时写进 IR 的是黑色，墨色在这一层覆盖它——不然
    // 夜里就是黑字画在黑纸上。
    let (engine, has_font) = open_book();
    if !has_font {
        eprintln!("no font on this machine: nothing to colour");
        eb_plain_close(engine);
        return;
    }
    let _ = layout(
        engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, 0.0, 0,
    );
    let path = std::env::temp_dir().join("eb-night.eqp");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(
        eb_plain_page_raw(
            engine,
            0,
            2.0,
            0xd8d6_cfff,
            0x1616_1aff,
            false,
            c_path.as_ptr()
        ),
        0
    );
    let bytes = std::fs::read(&path).unwrap();
    let pixels = bytes[12..].as_chunks::<4>().0;
    let ink = pixels.iter().filter(|px| px[0] > 0xc0).count();
    let paper = pixels
        .iter()
        .filter(|px| px[0] == 0x16 && px[1] == 0x16 && px[2] == 0x1a)
        .count();
    assert!(
        paper > pixels.len() / 2,
        "纸面不是夜纸: {paper} of {}",
        pixels.len()
    );
    assert!(ink > 500, "没有浅色的字: {ink} 个像素");
    eb_plain_close(engine);
}

#[test]
fn metadata_bundle_matches_single_field_getters() {
    let _guard = serial();
    let (engine, _) = open_book();
    let meta = eb_plain_metadata(engine);
    assert_eq!(meta.ok, 1);
    assert!(!meta.title.is_null());
    let bundle_title = unsafe { std::ffi::CStr::from_ptr(meta.title) };
    let single_title = unsafe { std::ffi::CStr::from_ptr(eb_plain_title(engine)) };
    assert_eq!(bundle_title, single_title);
    assert_eq!(meta.creator_count, eb_plain_creator_count(engine));
    assert_ne!(eb_plain_capabilities(engine) & EB_CAP_TXT, 0);
    assert_eq!(eb_plain_metadata(std::ptr::null_mut()).ok, 0);
    eb_plain_close(engine);
}

#[test]
fn page_bytes_match_the_raw_file_format() {
    let _guard = serial();
    let (engine, _) = open_book();
    assert_eq!(
        layout(engine, 0, 400.0, 700.0, 24.0, 24.0, 24.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        0
    );
    let mut len = 0usize;
    let ptr = eb_plain_page_bytes(engine, 0, 1.0, 0, 0, false, &mut len);
    assert!(!ptr.is_null());
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
    unsafe { ebook_abi::eb_free(ptr, len) };
    assert_eq!(&bytes[..4], b"EQP1");
    let width = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let height = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    assert_eq!(bytes.len(), 12 + (width * height * 4) as usize);
    eb_plain_close(engine);
}

#[test]
fn enumerates_images_and_returns_full_resolution_bytes() {
    let _guard = serial();
    let Ok(bytes) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/images.epub"
    )) else {
        eprintln!("fixtures/images.epub 不在，跳过图片枚举测试");
        return;
    };
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"images.epub".as_ptr()) };
    assert!(!engine.is_null());
    assert_eq!(
        layout(engine, 0, 400.0, 700.0, 24.0, 24.0, 24.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        0
    );
    let count = eb_plain_image_count(engine);
    assert!(count > 0, "images.epub 应该有图");
    let info = eb_plain_image_info(engine, 0);
    assert_eq!(info.ok, 1);
    assert_eq!(info.id, 0);
    assert!(info.width > 0 && info.height > 0);
    assert!(!info.src.is_null());
    let mut len = 0usize;
    let ptr = eb_plain_image_full_bytes(engine, 0, &mut len);
    assert!(!ptr.is_null());
    let image = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
    unsafe { ebook_abi::eb_free(ptr, len) };
    assert_eq!(&image[..4], b"EQP1");
    eb_plain_close(engine);
}

#[test]
fn word_spacing_reaches_the_layout() {
    let _guard = serial();
    // 词距是西文的事：同样的字，词与词之间放宽一点，一行就装不下了。
    // 它走的是 `Style::word_px` → 节点的 `word-spacing`，不经过任何 UI。
    let text = "the quick brown fox jumps over the lazy dog. ".repeat(400);
    let bytes = text.into_bytes();
    let name = c"english.txt";
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), name.as_ptr()) };
    assert!(!engine.is_null());
    let pages = |word: f32| {
        let _ = layout(
            engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, word, 0,
        );
        eb_plain_page_count(engine)
    };
    let tight = pages(0.0);
    let wide = pages(12.0);
    assert!(tight > 0);
    assert!(wide > tight, "词距没进排版: {tight} 页 -> {wide} 页");
    eb_plain_close(engine);
}

#[test]
fn reports_book_and_toc() {
    let _guard = serial();
    let (engine, _) = open_book();
    let title = eb_plain_title(engine);
    assert!(!title.is_null());
    let href = eb_plain_spine_href(engine, 0);
    assert!(!href.is_null());
    assert!(eb_plain_toc_count(engine) > 0);
    assert!(eb_plain_toc_spine(engine, 0) >= 0);

    // 新增的书目/spine/TOC 字段：越界一律给空串或 0，不是 null、不 panic。
    for getter in [
        eb_plain_language,
        eb_plain_creator,
        eb_plain_publisher,
        eb_plain_identifier,
        eb_plain_date,
        eb_plain_description,
        eb_plain_cover_href,
        eb_plain_cover_mime,
    ] {
        assert!(!getter(engine).is_null(), "句柄有效时不该返回 null");
        assert!(
            !getter(std::ptr::null_mut()).is_null(),
            "无效句柄时也不该返回 null"
        );
    }
    assert_eq!(eb_plain_cover_len(std::ptr::null_mut()), 0);
    // TXT 没有封面：-1 而不是写一个空文件。
    let path = std::env::temp_dir().join("eb-no-cover.png");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(eb_plain_cover_write(engine, c_path.as_ptr()), -1);
    assert!(!path.exists());

    assert!(!eb_plain_spine_id(engine, 0).is_null());
    assert!(!eb_plain_spine_media_type(engine, 0).is_null());
    assert_eq!(eb_plain_spine_linear(engine, 0), 1);
    assert_eq!(eb_plain_spine_linear(engine, 9999), 0);
    assert!(!eb_plain_spine_href(engine, 9999).is_null());

    assert!(!eb_plain_toc_href(engine, 0).is_null());
    // `eb_plain_toc_fragment` 没有 fragment 时是空串，不是 null。
    assert!(!eb_plain_toc_fragment(engine, 0).is_null());

    eb_plain_close(engine);
}

#[test]
fn selection_round_trip() {
    let _guard = serial();
    let (engine, _) = open_book();
    // 没排版时选不出来，但不干预。
    assert!(eb_plain_select(engine, 0, 0, 0, 0, 1, 0).is_null());
    let rc = layout(
        engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, 0.0, 0,
    );
    assert_eq!(rc, 0);

    let selection = eb_plain_select(engine, 0, 0, 0, 0, 2, 0);
    assert!(!selection.is_null(), "跨行选区应该有结果");
    let count = unsafe { (*selection).rect_count };
    assert!(count > 0);

    let text = unsafe { (*selection).text };
    assert!(!text.is_null());
    assert!(!unsafe { std::ffi::CStr::from_ptr(text) }
        .to_bytes()
        .is_empty());

    for index in 0..count {
        let rect = unsafe { *(*selection).rects.add(index as usize) };
        assert_eq!(rect.ok, 1, "第 {index} 块");
        assert!(rect.w > 0.0 && rect.h > 0.0, "第 {index} 块是空矩形");
    }

    let start = unsafe { (*selection).start };
    let end = unsafe { (*selection).end };
    assert_eq!(start.page, 0, "起点应在第 0 页");
    assert!(end.page >= 0);
    assert!((0.0..=1.0).contains(&start.progress));

    // 两份快照互不覆盖：释放前一份，后一份仍然可读。
    let other = eb_plain_select(engine, 0, 0, 0, 0, 1, 0);
    assert!(!other.is_null());
    eb_plain_selection_free(selection);
    let other_text = unsafe { std::ffi::CStr::from_ptr((*other).text) };
    assert!(!other_text.to_bytes().is_empty());
    eb_plain_selection_free(other);
    eb_plain_selection_free(std::ptr::null_mut());

    // 端点越界：NULL；上一份快照早就独立释放了，不受影响。
    assert!(eb_plain_select(engine, 0, 0, 0, 99, 0, 0).is_null());
    eb_plain_close(engine);
}

#[test]
fn resolves_links_and_fragments() {
    let _guard = serial();
    // 用真 EPUB：书内链接是相对当前章解析的，TXT 没有这套路径语义。
    let Ok(bytes) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    )) else {
        // 夹具是生成的（`scripts/generate.sh`），干净 checkout 上没有就跳过，
        // 与「本机没字体就跳过」同一个态度。
        eprintln!("fixtures/demo.epub 不在，跳过链接解析测试");
        return;
    };
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"demo.epub".as_ptr()) };
    assert!(!engine.is_null(), "打开 demo.epub 失败");
    assert_eq!(eb_plain_spine_count(engine), 2);
    let rc = layout(
        engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, 0.0, 0,
    );
    assert_eq!(rc, 0);

    // 从第 0 章解 `ch2.xhtml`：落到 spine 1。
    let link = eb_plain_resolve_link(engine, c"ch2.xhtml".as_ptr());
    assert_eq!(link.ok, 1, "相对链接应该能解开");
    assert_eq!(link.spine, 1);
    assert_eq!(link.external, 0);
    assert_eq!(
        unsafe { std::ffi::CStr::from_ptr(link.fragment) }.to_bytes(),
        b""
    );

    // 带 fragment 的书内链接。
    let link = eb_plain_resolve_link(engine, c"ch2.xhtml#snow".as_ptr());
    assert_eq!(link.ok, 1);
    assert_eq!(link.spine, 1);
    assert_eq!(
        unsafe { std::ffi::CStr::from_ptr(link.fragment) }.to_bytes(),
        b"snow"
    );

    // 本书内 `#id`：指向当前章。
    let link = eb_plain_resolve_link(engine, c"#snow".as_ptr());
    assert_eq!(link.ok, 1);
    assert_eq!(link.spine, 0);

    // 外链：ok，external == 1，spine == -1。
    let link = eb_plain_resolve_link(engine, c"https://example.com/x#y".as_ptr());
    assert_eq!(link.ok, 1);
    assert_eq!(link.external, 1);
    assert_eq!(link.spine, -1);

    // 解不出的 href：ok == 0，fragment 是空串，和上一次解析无关。
    let missing = eb_plain_resolve_link(engine, c"nope.xhtml#x".as_ptr());
    assert_eq!(missing.ok, 0);
    assert_eq!(
        unsafe { std::ffi::CStr::from_ptr(missing.fragment) }.to_bytes(),
        b""
    );

    // 锚点行号：本章没有这个 fragment 就是 -1。
    assert_eq!(
        eb_plain_fragment_line(engine, c"definitely-not-here".as_ptr()),
        -1
    );
    assert_eq!(eb_plain_fragment_line(engine, std::ptr::null()), -1);
    eb_plain_close(engine);
}

#[test]
fn limits_are_enforced() {
    let _guard = serial();
    let (engine, _) = open_book();
    let rc = layout(
        engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, 0.0, 0,
    );
    assert_eq!(rc, 0);

    // 一个很小的单页上限：1x（390×760 = 296k）能过，3x（2.67M）过不去。
    assert_eq!(eb_plain_set_limits(engine, 400_000, 1024 * 1024), 0);
    let small = std::env::temp_dir().join("eb-limit-small.eqp");
    let c_small = CString::new(small.to_str().unwrap()).unwrap();
    assert_eq!(
        eb_plain_page_raw(engine, 0, 1.0, 0, 0, false, c_small.as_ptr()),
        0
    );
    let big = std::env::temp_dir().join("eb-limit-big.eqp");
    let c_big = CString::new(big.to_str().unwrap()).unwrap();
    assert_eq!(
        eb_plain_page_raw(engine, 0, 3.0, 0, 0, false, c_big.as_ptr()),
        -2,
        "超过 max_page_pixels 应拒绝"
    );
    eb_plain_close(engine);
}

#[test]
fn the_error_string_is_a_pointer_not_a_leak() {
    let _guard = serial();
    // 失败一次：错误串就在库内的缓冲里，指针不归调用方、也不该每次漏一份。
    let engine = unsafe { eb_plain_open(std::ptr::null(), 0, std::ptr::null()) };
    assert!(engine.is_null());
    let first = eb_plain_last_error();
    assert!(!first.is_null());
    let message = unsafe { std::ffi::CStr::from_ptr(first) }
        .to_string_lossy()
        .into_owned();
    assert!(!message.is_empty(), "失败的 open 应该留下原因");

    // 再失败一次：还是同一块缓冲（没有 mem::forget 漏出去的旧串），内容不变。
    let engine = unsafe { eb_plain_open(std::ptr::null(), 0, std::ptr::null()) };
    assert!(engine.is_null());
    let second = unsafe { std::ffi::CStr::from_ptr(eb_plain_last_error()) }
        .to_string_lossy()
        .into_owned();
    assert_eq!(second, message, "同一个失败应该给同一条原因");

    // 成功一次就清空。
    let bytes = demo();
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"demo.txt".as_ptr()) };
    assert!(!engine.is_null());
    assert_eq!(
        unsafe { std::ffi::CStr::from_ptr(eb_plain_last_error()) }.to_bytes(),
        b""
    );
    eb_plain_close(engine);
}

#[test]
fn version_is_not_hard_coded_to_an_old_release() {
    let _guard = serial();
    let version = unsafe { std::ffi::CStr::from_ptr(eb_plain_version()) }
        .to_string_lossy()
        .into_owned();
    assert_eq!(version, format!("ebook-abi {}", env!("CARGO_PKG_VERSION")));
    assert_eq!(eb_plain_abi_version(), ebook_abi::ABI_VERSION);
}

#[test]
fn timings() {
    let _guard = serial();
    let (engine, _) = open_book();
    let _ = layout(
        engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, 0.0, 0,
    );
    let pages = eb_plain_page_count(engine);
    let run = pages.min(5);
    let start = std::time::Instant::now();
    for page in 0..run {
        let path = std::env::temp_dir().join(format!("eb-bench-{page}.eqp"));
        let c = CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(
            eb_plain_page_raw(engine, page, 3.0, 0, 0, false, c.as_ptr()),
            0
        );
    }
    eprintln!(
        "{run} pages at 3x: {:?} ({} ms a page)",
        start.elapsed(),
        start.elapsed().as_millis() / u128::from(run)
    );
    let start = std::time::Instant::now();
    let _ = layout(
        engine, 0, 390.0, 760.0, 26.0, 30.0, 26.0, 30.0, 1.0, 1.6, 0.0, 0.0, 0,
    );
    eprintln!("one chapter layout: {:?}", start.elapsed());
    eb_plain_close(engine);
}

#[test]
fn view_session_is_cross_chapter_and_tile_rendering_works() {
    let _guard = serial();
    // 跨章需要真 EPUB（两章）；夹具不在就跳过。
    let Ok(bytes) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    )) else {
        eprintln!("fixtures/demo.epub 不在，跳过 view 测试");
        return;
    };
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"demo.epub".as_ptr()) };
    assert!(!engine.is_null());

    let origin = EbViewPos { spine: 0, y: 0.0 };
    // 没开始 view：明确错误，而不是看起来像 0 的值。
    assert_eq!(eb_plain_view_total_estimate(engine), -1.0);
    assert_eq!(eb_plain_view_chapter(engine, 0).ok, 0);
    assert_eq!(eb_plain_view_hit(engine, origin, 0.0, 0.0).ok, 0);

    assert_eq!(
        view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        2,
        "demo.epub 应有两章"
    );
    assert_eq!(eb_plain_view_chapter_count(engine), 2);

    let first = eb_plain_view_chapter(engine, 0);
    assert_eq!(first.ok, 1);
    assert_eq!(first.spine, 0);
    assert_eq!(first.estimated, 0);
    assert!(first.height > 0.0, "第 0 章没有高度");
    let second = eb_plain_view_chapter(engine, 1);
    assert_eq!(second.ok, 1);
    assert_eq!(second.spine, 1);
    assert_eq!(second.estimated, 0);
    assert!(second.height > 0.0, "第 1 章没有高度");

    // 越界下标：ok == 0，不是崩溃。
    let beyond = eb_plain_view_chapter(engine, 7);
    assert_eq!(beyond.ok, 0);

    // 两章都实测过，估计总高就是两章真实高度之和；没有取整到视口倍数。
    let total = eb_plain_view_total_estimate(engine);
    assert!(total > 0.0);
    assert!((total - (first.height + second.height)).abs() < 0.01);

    // 跨章的一屏：从第 0 章末尾开始，高度 120。
    let y = (first.height - 40.0).max(0.0);
    let path = std::env::temp_dir().join("eb-plain-view-tile.eqp");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    let opts = view_tile_options(EbViewPos { spine: 0, y }, 120.0, 1.0, 0, 0, false, false);
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &opts, c_path.as_ptr()) },
        0,
        "跨章瓦片写文件失败"
    );
    let on_disk = std::fs::read(&path).unwrap();
    let mut len = 0usize;
    let ptr = unsafe { eb_plain_view_tile_bytes(engine, &opts, &mut len) };
    assert!(!ptr.is_null(), "内存瓦片返回空指针");
    let in_memory = unsafe { std::slice::from_raw_parts(ptr, len).to_vec() };
    unsafe { ebook_abi::eb_free(ptr, len) };
    assert_eq!(on_disk, in_memory, "两条路应给逐字节相同的 EQP1");
    assert_eq!(&on_disk[..4], b"EQP1");
    assert_eq!(u32::from_le_bytes(on_disk[4..8].try_into().unwrap()), 400);
    assert_eq!(u32::from_le_bytes(on_disk[8..12].try_into().unwrap()), 120);

    // 命中：位置是 (spine, y)，不是全书 y。
    let hit = eb_plain_view_hit(engine, EbViewPos { spine: 1, y: 0.0 }, 60.0, 30.0);
    assert_eq!(hit.ok, 1);
    assert_eq!(hit.spine, 1);
    let line = eb_plain_view_line(engine, 1, hit.line);
    assert_eq!(line.spine, 1);
    assert!((line.y - hit.y).abs() < 0.01, "{} vs {}", line.y, hit.y);

    // 目录/链接跳转：锚点 → 位置。
    let anchor = unsafe { eb_plain_view_anchor(engine, 0, c"note".as_ptr()) };
    assert_eq!(anchor.spine, 0);
    assert!(
        anchor.y >= 0.0 && anchor.y < first.height,
        "anchor {anchor:?}"
    );
    let missing = unsafe { eb_plain_view_anchor(engine, 0, c"nope".as_ptr()) };
    assert_eq!(missing.spine, u32::MAX);
    let bad = unsafe { eb_plain_view_anchor(engine, 99, c"note".as_ptr()) };
    assert_eq!(bad.spine, u32::MAX);

    // 进度：书首 0，书尾 1。
    assert!(eb_plain_view_progress(engine, origin).abs() < 1.0e-6);
    let end = eb_plain_view_progress(
        engine,
        EbViewPos {
            spine: 1,
            y: second.height,
        },
    );
    assert!((end - 1.0).abs() < 1.0e-6, "end {end}");

    // 步进：跨过第 0 章正好到第 1 章首；再退回来。
    let next = eb_plain_view_advance(engine, origin, first.height);
    assert_eq!(next.spine, 1);
    assert!(next.y.abs() < 0.01, "next {next:?}");
    let back = eb_plain_view_advance(engine, next, -first.height);
    assert_eq!(back.spine, 0);
    assert!(back.y.abs() < 0.01, "back {back:?}");

    // 高度索引落盘/读回：键一致就成功，缺文件返回 0。
    let index_path = std::env::temp_dir().join("eb-plain-view-index.bin");
    let c_index = CString::new(index_path.to_str().unwrap()).unwrap();
    assert!(eb_plain_view_index_write(engine, c_index.as_ptr()) > 0);
    assert_eq!(eb_plain_view_index_read(engine, c_index.as_ptr()), 1);
    let _ = std::fs::remove_file(&index_path);
    assert_eq!(eb_plain_view_index_read(engine, c_index.as_ptr()), 0);

    let _ = std::fs::remove_file(&path);
    eb_plain_close(engine);
}

#[test]
fn view_page_and_interactions_are_chapter_local() {
    let _guard = serial();
    let Ok(bytes) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    )) else {
        eprintln!("fixtures/demo.epub 不在，跳过 view page 测试");
        return;
    };
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"demo.epub".as_ptr()) };
    assert!(!engine.is_null());
    assert_eq!(
        view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        2
    );

    // 页是统一视口的切点：同一章问页，不依赖「上次排了哪一章」。
    let pages = eb_plain_view_page_count(engine, 1);
    assert!(pages > 0, "第 1 章应有一页以上");
    let first = eb_plain_view_page_info(engine, 1, 0);
    assert_eq!(first.ok, 1);
    assert_eq!(first.start, 0.0);
    assert!(first.height > 0.0 && first.width > 0.0);
    let second = eb_plain_view_page_info(engine, 1, 1);
    if pages > 1 {
        assert!((second.start - first.height).abs() < 0.01);
    }
    // 越界章/页是 0，不是崩溃。
    assert_eq!(eb_plain_view_page_count(engine, 99), 0);
    assert_eq!(eb_plain_view_page_info(engine, 99, 0).ok, 0);
    assert_eq!(eb_plain_view_page_info(engine, 1, 99).ok, 0);

    // 位图是这一页的视口，不是上一章的。
    let path = std::env::temp_dir().join("eb-plain-view-page.eqp");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(
        eb_plain_view_page_raw(engine, 1, 0, 1.0, 0, 0, false, c_path.as_ptr()),
        0
    );
    let on_disk = std::fs::read(&path).unwrap();
    assert_eq!(&on_disk[..4], b"EQP1");
    assert_eq!(u32::from_le_bytes(on_disk[4..8].try_into().unwrap()), 400);

    // 命中给的是章内行号，选区矩形是章内流坐标（page 恒 0）。
    let hit = eb_plain_view_hit(engine, EbViewPos { spine: 1, y: 1.0 }, 60.0, 20.0);
    assert_eq!(hit.ok, 1);
    assert_eq!(hit.spine, 1);
    let selection_ptr = eb_plain_view_selection(engine, 1, hit.line, 0, hit.line, 1);
    assert!(!selection_ptr.is_null(), "单字节选区不应为空");
    let selection = unsafe { &*selection_ptr };
    assert_eq!(selection.start.page, 0);
    assert!(selection.rect_count > 0);
    let rect = unsafe { &*selection.rects };
    assert_eq!(rect.page, 0);
    assert!(rect.y >= 0.0 && rect.y < 700.0, "rect y {}", rect.y);
    assert!(!selection.text.is_null());
    eb_plain_selection_free(selection_ptr);

    // 没有链接的位置是 ""；不是空指针。
    let link = eb_plain_view_link_at(engine, EbViewPos { spine: 1, y: 1.0 }, 2.0, 2.0);
    assert!(!link.is_null());

    let _ = std::fs::remove_file(&path);
    eb_plain_close(engine);

    // 空句柄：页数 0、选区空、链接空串、位图 -1。
    assert_eq!(eb_plain_view_page_count(std::ptr::null_mut(), 0), 0);
    assert_eq!(eb_plain_view_page_info(std::ptr::null_mut(), 0, 0).ok, 0);
    assert!(eb_plain_view_selection(std::ptr::null_mut(), 0, 0, 0, 0, 0).is_null());
    assert!(!eb_plain_view_link_at(
        std::ptr::null_mut(),
        EbViewPos { spine: 0, y: 0.0 },
        0.0,
        0.0
    )
    .is_null());
    assert_eq!(
        eb_plain_view_page_raw(
            std::ptr::null_mut(),
            0,
            0,
            1.0,
            0,
            0,
            false,
            c"x.eqp".as_ptr(),
        ),
        -1
    );
}

#[test]
fn a_view_page_is_the_chapter_it_names_not_the_last_one() {
    let _guard = serial();
    let font = font();
    if font.is_empty() {
        eprintln!("没有中文字体，跳过 view page chapter 测试");
        return;
    }
    let title = CString::new("两章").unwrap();
    let engine = unsafe { eb_plain_new_book(title.as_ptr()) };
    assert!(!engine.is_null());
    let a = CString::new("第一章").unwrap();
    let b = CString::new("第二章").unwrap();
    let text_a = CString::new("第一章的正文，和第二章完全不一样。\n第二行。\n第三行。").unwrap();
    let text_b = CString::new("第二章的文字更短。").unwrap();
    assert_eq!(
        eb_plain_append_chapter(engine, a.as_ptr(), text_a.as_ptr()),
        1
    );
    assert_eq!(
        eb_plain_append_chapter(engine, b.as_ptr(), text_b.as_ptr()),
        2
    );
    assert!(unsafe { eb_plain_register_font(engine, font.as_ptr(), font.len()) } >= 0);
    assert_eq!(
        view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        2
    );

    let render = |spine: u32, path: &str| {
        let c = CString::new(path).unwrap();
        assert_eq!(
            eb_plain_view_page_raw(engine, spine, 0, 1.0, 0, 0, false, c.as_ptr()),
            0
        );
        std::fs::read(path).unwrap()
    };

    // 先量第 1 章（last 变成第 1 章），再画第 0 章的第一页。
    assert!(eb_plain_view_chapter(engine, 1).ok == 1);
    let first = std::env::temp_dir().join("eb-view-page-a.eqp");
    let after_b = render(0, first.to_str().unwrap());

    // 把第 0 章量回来；同一页必须逐字节相同。
    assert!(eb_plain_view_chapter(engine, 0).ok == 1);
    let second = std::env::temp_dir().join("eb-view-page-b.eqp");
    let focused = render(0, second.to_str().unwrap());
    assert_eq!(after_b, focused, "页用了「上次排版的那一章」");
    assert_ne!(after_b, render(1, first.to_str().unwrap()));

    // view_hit 之后，跟随它的行文本/选区读到的也必须是这一章。
    let _ = eb_plain_view_chapter(engine, 1);
    let hit = eb_plain_view_hit(engine, EbViewPos { spine: 0, y: 1.0 }, 40.0, 10.0);
    assert_eq!(hit.ok, 1);
    assert_eq!(
        eb_plain_page_count(engine),
        eb_plain_view_page_count(engine, 0)
    );

    let _ = std::fs::remove_file(&first);
    let _ = std::fs::remove_file(&second);
    eb_plain_close(engine);
}

#[test]
fn view_requires_a_handle_and_a_book() {
    let _guard = serial();
    let pos = EbViewPos { spine: 0, y: 0.0 };
    let opts = view_tile_options(pos, 10.0, 1.0, 0, 0, false, false);
    let path = std::env::temp_dir().join("eb-plain-view-none.eqp");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();

    assert_eq!(
        view_begin(
            std::ptr::null_mut(),
            400.0,
            700.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            1.0,
            0.0,
            0.0,
            0
        ),
        -1
    );
    assert_eq!(eb_plain_view_chapter_count(std::ptr::null_mut()), 0);
    assert_eq!(eb_plain_view_chapter(std::ptr::null_mut(), 0).ok, 0);
    assert_eq!(eb_plain_view_total_estimate(std::ptr::null_mut()), -1.0);
    assert_eq!(eb_plain_view_hit(std::ptr::null_mut(), pos, 0.0, 0.0).ok, 0);
    assert_eq!(
        eb_plain_view_line(std::ptr::null_mut(), 0, 0).spine,
        u32::MAX
    );
    assert_eq!(
        unsafe { eb_plain_view_anchor(std::ptr::null_mut(), 0, c"x".as_ptr()) }.spine,
        u32::MAX
    );
    assert_eq!(eb_plain_view_progress(std::ptr::null_mut(), pos), -1.0);
    assert_eq!(
        eb_plain_view_advance(std::ptr::null_mut(), pos, 1.0).spine,
        u32::MAX
    );

    let mut len = 123usize;
    assert!(unsafe { eb_plain_view_tile_bytes(std::ptr::null_mut(), &opts, &mut len) }.is_null());
    assert_eq!(len, 0, "失败时 out_len 要清 0");
    assert_eq!(
        unsafe { eb_plain_view_tile(std::ptr::null_mut(), &opts, c_path.as_ptr()) },
        -1
    );
    assert_eq!(
        unsafe { eb_plain_view_tile(std::ptr::null_mut(), std::ptr::null(), c_path.as_ptr()) },
        -2
    );
    // 空句柄上换代不崩。
    eb_plain_view_cancel(std::ptr::null_mut());
}

#[test]
fn stream_book_appends_and_replaces_without_a_file() {
    let _guard = serial();
    let title = CString::new("流式书").unwrap();
    let id = unsafe { eb_plain_new_book(title.as_ptr()) };
    assert!(!id.is_null(), "new_book 失败");

    let chapter_title = CString::new("第一章").unwrap();
    let text = CString::new("第一行\n第二行").unwrap();
    assert_eq!(
        eb_plain_append_chapter(id, chapter_title.as_ptr(), text.as_ptr()),
        1
    );
    let rev = eb_plain_chapter_rev(id, 0);
    assert!(rev > 0);

    let replaced = CString::new("第一行\n改过的第二行").unwrap();
    assert_eq!(
        eb_plain_replace_chapter(id, 0, chapter_title.as_ptr(), replaced.as_ptr()),
        0
    );
    assert_ne!(eb_plain_chapter_rev(id, 0), rev);
    assert_eq!(eb_plain_spine_count(id), 1);

    // 越界与空文本都是错误码，不是 panic。
    assert_eq!(
        eb_plain_replace_chapter(id, 9, chapter_title.as_ptr(), text.as_ptr()),
        -2
    );
    let empty = CString::new("").unwrap();
    assert_eq!(
        eb_plain_append_chapter(id, chapter_title.as_ptr(), empty.as_ptr()),
        -2
    );

    assert_eq!(eb_plain_clear_chapters(id), 0);
    assert_eq!(eb_plain_spine_count(id), 0);
    assert_eq!(eb_plain_close(id), 0);
}

#[test]
fn a_locator_survives_a_relayout() {
    let _guard = serial();
    let (id, _) = open_book();
    assert_eq!(
        layout(id, 0, 400.0, 700.0, 24.0, 24.0, 24.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        0
    );
    let hit = eb_plain_hit(id, 0, 40.0, 40.0);
    assert!(hit.page >= 0, "第一页应该能命中正文");
    let text = eb_plain_locator_at(id, 0, 40.0, 40.0);
    assert!(!text.is_null());
    let text = unsafe { std::ffi::CStr::from_ptr(text) }
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(text.split(':').count(), 3, "格式是 spine:node:offset");
    let back = eb_plain_locate(id, CString::new(text.clone()).unwrap().as_ptr());
    assert_eq!(back.page, hit.page);
    assert_eq!((back.line, back.byte), (hit.line, hit.byte));

    // 换页高重新排版后，同一个 locator 仍指向同一行。
    assert_eq!(
        layout(id, 0, 420.0, 760.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0),
        0
    );
    let again = eb_plain_locate(id, CString::new(text).unwrap().as_ptr());
    assert!(again.page >= 0);

    let range = eb_plain_locator_range(
        id,
        hit.page as u32,
        hit.line,
        hit.byte,
        hit.page as u32,
        hit.line,
        hit.byte,
    );
    assert!(!range.is_null());
    let range = unsafe { std::ffi::CStr::from_ptr(range) }.to_str().unwrap();
    assert_eq!(range.split('|').count(), 2);

    let none = eb_plain_locate(id, c"not-a-locator".as_ptr());
    assert_eq!(none.page, -1);
    assert_eq!(eb_plain_close(id), 0);
}

/// 一屏 view 可以分两次落盘：先只有字（几毫秒），再把图画上。
///
/// 这是宿主「先字后图」用的入口，也是滚动的白块消失的地方：读者滑到一块新
/// 瓦子的那一刻就有字可看，不必等一张图解完。
#[test]
fn a_view_tile_can_be_written_text_first_and_cancelled() {
    let _guard = serial();
    let Ok(bytes) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    )) else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"demo.epub".as_ptr()) };
    assert!(!engine.is_null());
    assert_eq!(
        view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        2
    );
    let chapter = eb_plain_view_chapter(engine, 0);
    assert_eq!(chapter.ok, 1);

    // 同一块位置，先只有字，再全是图。
    let text_path = std::env::temp_dir().join("eb-plain-view-text.eqp");
    let full_path = std::env::temp_dir().join("eb-plain-view-full.eqp");
    let _ = std::fs::remove_file(&text_path);
    let _ = std::fs::remove_file(&full_path);
    let text_c = CString::new(text_path.to_str().unwrap()).unwrap();
    let full_c = CString::new(full_path.to_str().unwrap()).unwrap();
    let pos = EbViewPos { spine: 0, y: 0.0 };

    let text_opts = view_tile_options(pos, chapter.height, 2.0, 0, 0, false, true);
    let full_opts = view_tile_options(pos, chapter.height, 2.0, 0, 0, false, false);
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &text_opts, text_c.as_ptr()) },
        0,
        "文字版落盘失败"
    );
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &full_opts, full_c.as_ptr()) },
        0,
        "完整版落盘失败"
    );

    let text = std::fs::read(&text_path).unwrap();
    let full = std::fs::read(&full_path).unwrap();
    assert_eq!(&text[..4], b"EQP1");
    assert_eq!(&full[..4], b"EQP1");
    // 同一块位置、同一个尺寸：两版可以直接替换，不会错行。
    assert_eq!(text.len(), full.len());
    assert_eq!(&text[..12], &full[..12]);
    // 第一章有插图，所以两版的内容必须不同。
    assert_ne!(text, full, "demo.epub 第一章应该有插图");

    // 取消只是「下一次别再画了」，不是「以后都别画了」：换代之后开始的
    // 一次绘制照常完成（宿主的每次滑动都会先换代再画）。
    eb_plain_view_cancel(engine);
    let again = std::env::temp_dir().join("eb-plain-view-again.eqp");
    let _ = std::fs::remove_file(&again);
    let again_c = CString::new(again.to_str().unwrap()).unwrap();
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &text_opts, again_c.as_ptr()) },
        0,
        "换代之后新的一块应当照常画"
    );

    // 参数错照旧给错误码，不 panic。
    let zero = view_tile_options(pos, 0.0, 1.0, 0, 0, false, true);
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &zero, text_c.as_ptr()) },
        -2
    );
    assert_eq!(
        unsafe { eb_plain_view_tile(engine, &text_opts, std::ptr::null()) },
        -1
    );
    // 空句柄上换代不崩。
    eb_plain_view_cancel(std::ptr::null_mut());

    let _ = std::fs::remove_file(&text_path);
    let _ = std::fs::remove_file(&full_path);
    let _ = std::fs::remove_file(&again);
    eb_plain_close(engine);
}

fn fingerprint_text(engine: *mut EbEngine) -> String {
    let ptr = eb_plain_view_fingerprint(engine);
    assert!(!ptr.is_null());
    unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_owned()
}

/// 指纹只由排版输入决定：同输入同串，改任何一个输入串都变。
#[test]
fn view_fingerprint_covers_every_layout_input() {
    let _guard = serial();
    let title = CString::new("指纹").unwrap();
    let text = CString::new("一行正文，用来确保 view 有章节。\n第二行。").unwrap();

    let base = EbLayoutOptions {
        size: std::mem::size_of::<EbLayoutOptions>() as u32,
        version: EB_LAYOUT_OPTIONS_VERSION,
        spine: 0,
        width: 400.0,
        height: 700.0,
        top: 10.0,
        right: 24.0,
        bottom: 12.0,
        left: 24.0,
        font_scale: 1.0,
        line_scale: 1.2,
        letter_px: 0.5,
        word_px: 1.5,
        align: 1,
        text_rules: 0b01 | 0b01 << 2 | 0b01 << 4,
        profile: 2,
    };
    // 还没 begin 时是空串。
    let empty_engine = unsafe { eb_plain_new_book(c"空".as_ptr()) };
    assert!(!empty_engine.is_null());
    assert_eq!(fingerprint_text(empty_engine), "");
    assert_eq!(fingerprint_text(std::ptr::null_mut()), "");
    eb_plain_close(empty_engine);

    let engine = unsafe { eb_plain_new_book(title.as_ptr()) };
    assert_eq!(
        eb_plain_append_chapter(engine, c"第一章".as_ptr(), text.as_ptr()),
        1
    );
    let fingerprint = |options: &EbLayoutOptions| {
        assert!(unsafe { eb_plain_view_begin(engine, options) } >= 1);
        fingerprint_text(engine)
    };
    let first = fingerprint(&base);
    assert_eq!(fingerprint(&base), first, "同一输入必须同串");
    assert_eq!(fingerprint(&base), first, "重复 begin 不能改变指纹");

    let mut changes: Vec<(&str, EbLayoutOptions)> = Vec::new();
    let mut change = |name: &'static str, edit: &dyn Fn(&mut EbLayoutOptions)| {
        let mut options = base;
        edit(&mut options);
        changes.push((name, options));
    };
    change("width", &|o| o.width = 401.0);
    change("height", &|o| o.height = 701.0);
    change("top", &|o| o.top = 11.0);
    change("right", &|o| o.right = 25.0);
    change("bottom", &|o| o.bottom = 13.0);
    change("left", &|o| o.left = 25.0);
    change("font_scale", &|o| o.font_scale = 1.1);
    change("line_scale", &|o| o.line_scale = 1.3);
    change("letter_px", &|o| o.letter_px = 0.6);
    change("word_px", &|o| o.word_px = 1.6);
    change("align", &|o| o.align = 4);
    change("text_rules", &|o| o.text_rules = 0b10);
    change("profile", &|o| o.profile = 1);
    for (name, options) in changes {
        assert_ne!(fingerprint(&options), first, "{name} 没有进入指纹");
    }
    assert_eq!(fingerprint(&base), first, "改回来应当回到同一个串");

    // 字体集合（含内容摘要）也是输入。
    if let Ok(font) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/font/test.ttf"
    )) {
        let before = fingerprint(&base);
        assert!(unsafe { eb_plain_register_font(engine, font.as_ptr(), font.len()) } >= 0);
        assert_ne!(
            fingerprint(&base),
            before,
            "换字体没有进入指纹（宿主会把旧页当成新页）"
        );
    }

    eb_plain_close(engine);
}

/// 页下标与章内进度只认 `(spine, y)`：页边界归本页，章末归最后一页，
/// 别的章量没量都不影响这一章的刻度。
#[test]
fn view_page_at_and_chapter_progress_are_chapter_local() {
    let _guard = serial();
    let Ok(font) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/font/test.ttf"
    )) else {
        eprintln!("fixtures/font/test.ttf 不在，跳过");
        return;
    };
    let engine = unsafe { eb_plain_new_book(c"分页".as_ptr()) };
    assert!(!engine.is_null());
    let mut text = String::new();
    for index in 0..160 {
        text.push_str(&format!(
            "Paragraph {index} has enough words to fill several lines of the page, \
             and the next paragraph keeps the chapter long. "
        ));
        text.push('\n');
    }
    let text = CString::new(text).unwrap();
    assert_eq!(
        eb_plain_append_chapter(engine, c"长章".as_ptr(), text.as_ptr()),
        1
    );
    let short = CString::new("另一章只有一行。").unwrap();
    assert_eq!(
        eb_plain_append_chapter(engine, c"短章".as_ptr(), short.as_ptr()),
        2
    );
    assert!(unsafe { eb_plain_register_font(engine, font.as_ptr(), font.len()) } >= 0);
    assert_eq!(
        view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        2
    );
    let chapter = eb_plain_view_chapter(engine, 0);
    assert_eq!(chapter.ok, 1);
    let pages = eb_plain_view_page_count(engine, 0);
    assert!(pages > 1, "长章应当有不止一页，实际 {pages}");

    for page in 0..pages {
        let info = eb_plain_view_page_info(engine, 0, page);
        assert_eq!(info.ok, 1);
        assert_eq!(
            eb_plain_view_page_at(engine, 0, info.start),
            page,
            "页边界 start 应属于本页"
        );
        if page > 0 {
            assert_eq!(
                eb_plain_view_page_at(engine, 0, info.start - 0.5),
                page - 1,
                "start 前半个点应属于上一页"
            );
        }
    }
    assert_eq!(eb_plain_view_page_at(engine, 0, -10.0), 0);
    assert_eq!(eb_plain_view_page_at(engine, 0, chapter.height), pages - 1);
    assert_eq!(
        eb_plain_view_page_at(engine, 0, chapter.height + 500.0),
        pages - 1
    );
    assert_eq!(eb_plain_view_page_at(engine, 99, 0.0), u32::MAX);
    assert_eq!(
        eb_plain_view_page_at(std::ptr::null_mut(), 0, 0.0),
        u32::MAX
    );

    let y = chapter.height * 0.37;
    let before = eb_plain_view_chapter_progress(engine, 0, y);
    assert!((0.0..=1.0).contains(&before));
    assert!((eb_plain_view_chapter_progress(engine, 0, 0.0) - 0.0).abs() < 1.0e-6);
    assert!((eb_plain_view_chapter_progress(engine, 0, chapter.height) - 1.0).abs() < 1.0e-6);

    // 量别的章、甚至量整本书，也不能移动这一章同一 y 的刻度。
    assert!(eb_plain_view_chapter(engine, 1).ok == 1);
    assert_eq!(eb_plain_view_chapter_progress(engine, 0, y), before);
    for spine in 0..eb_plain_view_chapter_count(engine) {
        let _ = eb_plain_view_chapter(engine, spine);
    }
    assert_eq!(eb_plain_view_chapter_progress(engine, 0, y), before);
    assert_eq!(eb_plain_view_chapter_progress(engine, 99, y), -1.0);
    assert_eq!(
        eb_plain_view_chapter_progress(std::ptr::null_mut(), 0, y),
        -1.0
    );

    eb_plain_close(engine);
}

/// locator 直接做选区：结果必须与按 line/byte 调 `view_selection` 逐块相同。
#[test]
fn view_selection_from_locators_matches_line_byte_selection() {
    let _guard = serial();
    let Ok(bytes) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    )) else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"demo.epub".as_ptr()) };
    assert!(!engine.is_null());
    assert_eq!(
        view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        2
    );
    assert!(eb_plain_view_chapter(engine, 1).ok == 1);

    // 在两个不同的屏幕高度各取一个原文位置。
    let mut points = Vec::new();
    for viewport_y in [20.0f32, 80.0, 160.0, 240.0, 360.0] {
        let hit = eb_plain_view_hit(engine, EbViewPos { spine: 1, y: 0.0 }, 60.0, viewport_y);
        if hit.ok == 1 && !points.contains(&(hit.line, hit.byte)) {
            points.push((hit.line, hit.byte));
            if points.len() == 2 {
                break;
            }
        }
    }
    assert!(points.len() == 2, "需要两个不同的原文位置");
    let (a_line, a_byte) = points[0];
    let (b_line, b_byte) = points[1];
    let (a_line, a_byte, b_line, b_byte) = if (a_line, a_byte) <= (b_line, b_byte) {
        (a_line, a_byte, b_line, b_byte)
    } else {
        (b_line, b_byte, a_line, a_byte)
    };

    assert!(eb_plain_view_chapter(engine, 1).ok == 1);
    let range = eb_plain_locator_range(engine, 0, a_line, a_byte, 0, b_line, b_byte);
    assert!(!range.is_null());
    let range = unsafe { CStr::from_ptr(range) }
        .to_str()
        .unwrap()
        .to_owned();
    let mut parts = range.split('|');
    let a = parts.next().unwrap().to_owned();
    let b = parts.next().unwrap().to_owned();
    assert_eq!(parts.next(), None);

    let a_c = CString::new(a).unwrap();
    let b_c = CString::new(b).unwrap();
    let from_locator =
        unsafe { eb_plain_view_selection_locator(engine, 1, a_c.as_ptr(), b_c.as_ptr()) };
    let direct = eb_plain_view_selection(engine, 1, a_line, a_byte, b_line, b_byte);
    assert!(!from_locator.is_null(), "locator 选区为空");
    assert!(!direct.is_null(), "按行选区为空");
    let from_locator = unsafe { &*from_locator };
    let direct = unsafe { &*direct };
    assert_eq!(
        (from_locator.start.line, from_locator.start.byte),
        (direct.start.line, direct.start.byte)
    );
    assert_eq!(
        (from_locator.end.line, from_locator.end.byte),
        (direct.end.line, direct.end.byte)
    );
    assert_eq!(from_locator.rect_count, direct.rect_count);
    for index in 0..from_locator.rect_count as usize {
        let x = unsafe { &*from_locator.rects.add(index) };
        let y = unsafe { &*direct.rects.add(index) };
        assert_eq!(x.page, y.page);
        assert_eq!((x.x, x.y, x.w, x.h), (y.x, y.y, y.w, y.h));
    }
    let text = |selection: &EbSelection| {
        unsafe { CStr::from_ptr(selection.text) }
            .to_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(text(from_locator), text(direct));

    // 坏 locator：NULL，并把原因写进 last_error。
    let bad = unsafe {
        eb_plain_view_selection_locator(engine, 1, c"not-a-locator".as_ptr(), b_c.as_ptr())
    };
    assert!(bad.is_null());
    let error = unsafe { CStr::from_ptr(eb_plain_last_error()) };
    assert!(!error.to_bytes().is_empty(), "失败没有设置 last_error");

    // 先释放快照；文本/矩形都归快照。
    eb_plain_selection_free(from_locator as *const EbSelection as *mut EbSelection);
    eb_plain_selection_free(direct as *const EbSelection as *mut EbSelection);
    eb_plain_close(engine);
}

/// `view_prefetch` 是「先字后图」的第二步：把图解码进缓存，不画。
#[test]
fn view_prefetch_warms_the_pictures_without_drawing() {
    let _guard = serial();
    let Ok(bytes) = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/demo.epub"
    )) else {
        eprintln!("fixtures/demo.epub 不在，跳过");
        return;
    };
    let engine = unsafe { eb_plain_open(bytes.as_ptr(), bytes.len(), c"demo.epub".as_ptr()) };
    assert!(!engine.is_null());
    assert_eq!(
        view_begin(engine, 400.0, 700.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        2
    );
    let chapter = eb_plain_view_chapter(engine, 0);
    assert_eq!(chapter.ok, 1);
    assert!(
        eb_plain_view_prefetch(engine, EbViewPos { spine: 0, y: 0.0 }, chapter.height, 1.0) >= 0,
        "预热返回负值"
    );
    assert_eq!(
        eb_plain_view_prefetch(
            std::ptr::null_mut(),
            EbViewPos { spine: 0, y: 0.0 },
            100.0,
            1.0
        ),
        -1
    );
    eb_plain_close(engine);
}

/// 开始 view 的约定是「整框 + 四边距」：引擎自己减 top/bottom。两个等价
/// 的写法必须排出同一章、同一些页。
#[test]
fn view_begin_takes_the_full_box_and_its_margins() {
    let _guard = serial();
    let text = CString::new("第一段。\n第二段。\n第三段。\n第四段。\n第五段。").unwrap();
    let open = || {
        let engine = unsafe { eb_plain_new_book(c"整框".as_ptr()) };
        assert!(!engine.is_null());
        assert_eq!(
            eb_plain_append_chapter(engine, c"第一章".as_ptr(), text.as_ptr()),
            1
        );
        engine
    };

    let full = open();
    assert_eq!(
        view_begin(full, 400.0, 700.0, 50.0, 24.0, 70.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        1
    );
    let reduced = open();
    assert_eq!(
        view_begin(reduced, 400.0, 580.0, 0.0, 24.0, 0.0, 24.0, 1.0, 1.0, 0.0, 0.0, 0),
        1
    );

    let a = eb_plain_view_chapter(full, 0);
    let b = eb_plain_view_chapter(reduced, 0);
    assert_eq!(a.ok, 1);
    assert_eq!(b.ok, 1);
    assert!(
        (a.height - b.height).abs() < 0.01,
        "章高 {} vs {}",
        a.height,
        b.height
    );
    let a_pages = eb_plain_view_page_count(full, 0);
    let b_pages = eb_plain_view_page_count(reduced, 0);
    assert_eq!(a_pages, b_pages);
    for page in 0..a_pages {
        let a = eb_plain_view_page_info(full, 0, page);
        let b = eb_plain_view_page_info(reduced, 0, page);
        assert!((a.start - b.start).abs() < 0.01);
        assert!((a.height - b.height).abs() < 0.01);
    }

    eb_plain_close(full);
    eb_plain_close(reduced);
}
