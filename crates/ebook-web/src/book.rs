//! `Engine` 支持的 wasm API：开书、排版、分页、连续流、搜索与交互。
//!
//! 只在 `epub` feature 下编译；lean wasm 只保留纯排版入口。

use std::fmt::Write as _;
use std::sync::Mutex;

use ebook_format::Book;
use ebook_ir::{codec, EdgesF, Location};
use ebook_reader::{Engine, Locator, Style, ViewPos, Viewport};

/// 当前打开的书。wasm 只在 worker 里跑，`Mutex` 只是为了让 `&mut` 调用
/// 与 wasm-bindgen 的共享全局兼容；没有跨线程争用。
static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

fn with_engine<T>(read: impl FnOnce(&Engine) -> T) -> Option<T> {
    ENGINE.lock().unwrap().as_ref().map(read)
}

fn with_engine_mut<T>(write: impl FnOnce(&mut Engine) -> T) -> Option<T> {
    ENGINE.lock().unwrap().as_mut().map(write)
}

pub fn last_error() -> String {
    with_engine(|engine| engine.last_error().unwrap_or("").to_string()).unwrap_or_default()
}

pub fn font_error() -> String {
    with_engine(|engine| engine.font_error().unwrap_or("").to_string()).unwrap_or_default()
}

fn install(engine: Engine) -> String {
    let json = book_json(engine.book());
    *ENGINE.lock().unwrap() = Some(engine);
    json
}

/// 打开一本 EPUB。书字节由 `Engine` 持有；换书时旧引擎直接 drop，不泄漏。
pub fn open_book(bytes: &[u8]) -> String {
    // `eb_open` 明确是“打开 EPUB”：非 ZIP 不能悄悄降级成 TXT，否则损坏/
    // 伪装的文件会进书架。自动识别走 `open_file`。
    if !bytes.starts_with(b"PK") {
        return error_json("open: not an EPUB (missing ZIP magic)");
    }
    match Engine::open(bytes.to_vec(), "book.epub") {
        Ok(engine) => install(engine),
        Err(error) => error_json(&format!("open: {error:?}")),
    }
}

pub fn close_book() {
    *ENGINE.lock().unwrap() = None;
}

/// 打开已经由宿主解码好的纯文本。
pub fn open_text(text: &str, name: &str) -> String {
    match Engine::open(text.as_bytes().to_vec(), name) {
        Ok(engine) => install(engine),
        Err(error) => error_json(&format!("open: {error:?}")),
    }
}

/// 按魔数自动识别 EPUB / TXT。
pub fn open_file(bytes: &[u8], name: &str) -> String {
    match Engine::open(bytes.to_vec(), name) {
        Ok(engine) => install(engine),
        Err(error) => error_json(&format!("open: {error:?}")),
    }
}

/// 注册一个字体（sfnt/woff/woff2）。返回 `u32::MAX` 表示失败。
pub fn register_font(bytes: &[u8]) -> u32 {
    with_engine_mut(|engine| engine.register_font(bytes.to_vec()))
        .and_then(Result::ok)
        .map(|id| id.0 as u32)
        .unwrap_or(u32::MAX)
}

/// 丢掉全部已注册字体；下一次排版回到“系统无字体”的占位状态。
pub fn reset_fonts() {
    with_engine_mut(Engine::reset_fonts);
}

pub fn font_count() -> u32 {
    with_engine(Engine::font_count).unwrap_or(0)
}

pub fn font_face_count() -> u32 {
    with_engine(Engine::font_face_count).unwrap_or(0)
}

pub fn load_font_face(index: usize) -> u32 {
    with_engine_mut(|engine| engine.register_font_face(index))
        .and_then(Result::ok)
        .map(|id| id.0 as u32)
        .unwrap_or(u32::MAX)
}

pub fn base_font_size() -> f32 {
    with_engine(Engine::base_font_size).unwrap_or(16.0)
}

fn style(font_scale: f32, line_scale: f32, letter_px: f32, align: u32) -> Style {
    Style {
        font_scale,
        line_scale,
        letter_px,
        word_px: 0.0,
        align,
        text_rules: 0,
        profile: 0,
    }
}

fn layout_bytes(engine: &mut Engine, spine: usize, viewport: Viewport, style: Style) -> Vec<u8> {
    if engine.layout(spine, viewport, style).is_err() {
        return Vec::new();
    }
    engine
        .ir()
        .map(|ir| codec::to_bytes(ir).unwrap_or_default())
        .unwrap_or_default()
}

pub fn layout_cached(spine: u32, width: f32, height: f32, margin: f32) -> Vec<u8> {
    layout_cached_style(
        spine, width, height, margin, margin, margin, margin, 1.0, 1.0, 0.0, 0,
    )
}

/// 四边可不同的排版入口。网页阅读器让正文避开顶部/底部工具栏，同时保持
/// 页面本身铺满视口；工具栏显隐只改变覆盖层，不触发布局。
#[allow(clippy::too_many_arguments)]
pub fn layout_cached_insets(
    spine: u32,
    width: f32,
    height: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    font_scale: f32,
) -> Vec<u8> {
    layout_cached_style(
        spine, width, height, left, right, top, bottom, font_scale, 1.0, 0.0, 0,
    )
}

/// 在四边页边距之上，再独立设置行距、字距和对齐。
/// `align`: 0=保留原书，1=左/起始，2=居中，3=右/末尾，4=两端对齐。
#[allow(clippy::too_many_arguments)]
pub fn layout_cached_style(
    spine: u32,
    width: f32,
    height: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    font_scale: f32,
    line_scale: f32,
    letter_px: f32,
    align: u32,
) -> Vec<u8> {
    let viewport = Viewport {
        width,
        height,
        insets: EdgesF {
            top,
            right,
            bottom,
            left,
        },
    };
    with_engine_mut(|engine| {
        layout_bytes(
            engine,
            spine as usize,
            viewport,
            style(font_scale, line_scale, letter_px, align),
        )
    })
    .unwrap_or_default()
}

/// 一页 RGBA：`[w:u32, h:u32, rgba...]`。页号越界/未排版返回空数组。
pub fn page_bitmap(page: u32, scale: f32, ink: u32, paper: u32, bold: bool) -> Vec<u8> {
    let Some(Some(bitmap)) =
        with_engine_mut(|engine| engine.bitmap(page, scale, ink, paper, bold).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(8 + bitmap.rgba.len());
    out.extend_from_slice(&bitmap.width.to_le_bytes());
    out.extend_from_slice(&bitmap.height.to_le_bytes());
    out.extend_from_slice(&bitmap.rgba);
    out
}

/// 页级元数据：`[count: u32]` + 每页 9 个 f32
/// （`w, h, left, right, top, bottom, line_start, line_len, progress`）。
pub fn page_meta() -> Vec<u8> {
    let pages = with_engine(Engine::pages).unwrap_or_default();
    let mut out = Vec::with_capacity(4 + pages.len() * 40);
    out.extend_from_slice(&(pages.len() as u32).to_le_bytes());
    for page in &pages {
        for value in [
            page.start,
            page.width,
            page.height,
            page.inset.left,
            page.inset.right,
            page.inset.top,
            page.inset.bottom,
            page.line_from as f32,
            page.line_len as f32,
            page.progress,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

/// 当前章 `#fragment` 的行号（`u32::MAX` = 没有）。
pub fn fragment_line(fragment: &str) -> u32 {
    with_engine(|engine| engine.fragment_line(fragment))
        .flatten()
        .unwrap_or(u32::MAX)
}

/// 目录：`[{"label","spine","fragment","depth"}]`。
pub fn toc_json() -> String {
    let Some(toc) = with_engine(|engine| engine.toc().to_vec()) else {
        return String::from("[]");
    };
    let mut out = String::from("[");
    for (index, entry) in toc.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"label\":");
        push_json_str(&mut out, &entry.label);
        out.push_str(",\"spine\":");
        if entry.in_spine() {
            let _ = write!(out, "{}", entry.spine);
        } else {
            out.push_str("null");
        }
        out.push_str(",\"fragment\":");
        push_json_opt(&mut out, entry.fragment.as_deref());
        out.push_str(",\"depth\":");
        let _ = write!(out, "{}", entry.depth);
        out.push('}');
    }
    out.push(']');
    out
}

/// 在当前章上下文里解析书内链接。
pub fn resolve_link_json(href: &str) -> String {
    let target = with_engine(|engine| engine.resolve_link(href));
    let mut out = String::from("{\"target\":");
    match target.flatten() {
        Some(target) => {
            out.push_str("{\"spine\":");
            let _ = write!(out, "{}", target.spine);
            out.push_str(",\"fragment\":");
            push_json_opt(&mut out, target.fragment.as_deref());
            out.push_str(",\"external\":");
            out.push_str(if target.external { "true" } else { "false" });
            out.push('}');
        }
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// 页内坐标 → 原文位置。
pub fn hit_json(page: u32, x: f32, y: f32) -> String {
    let hit = with_engine(|engine| engine.hit(page, x, y)).flatten();
    let mut out = String::from("{\"location\":");
    match hit {
        Some(loc) => push_location(&mut out, loc),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// 页内坐标 → 链接地址。
pub fn link_at_json(page: u32, x: f32, y: f32) -> String {
    let href =
        with_engine(|engine| engine.link_at(page, x, y).map(|href| href.to_string())).flatten();
    let mut out = String::from("{\"href\":");
    match href {
        Some(href) => push_json_str(&mut out, &href),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// 两个 `Location` → 选区矩形 + 原文。
pub fn selection_json(
    a_page: u32,
    a_line: u32,
    a_byte: u32,
    b_page: u32,
    b_line: u32,
    b_byte: u32,
) -> String {
    let selection = with_engine(|engine| {
        engine.selection(
            Location {
                page: a_page,
                line: a_line,
                byte: a_byte,
            },
            Location {
                page: b_page,
                line: b_line,
                byte: b_byte,
            },
        )
    })
    .flatten();
    let Some(selection) = selection else {
        return String::from("{\"rects\":[],\"text\":\"\"}");
    };
    let mut out = String::from("{\"start\":");
    push_location(&mut out, selection.start);
    out.push_str(",\"end\":");
    push_location(&mut out, selection.end);
    out.push_str(",\"rects\":[");
    for (index, item) in selection.rects.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"page\":{},\"x\":", item.page);
        push_f32(&mut out, item.rect.x);
        out.push_str(",\"y\":");
        push_f32(&mut out, item.rect.y);
        out.push_str(",\"w\":");
        push_f32(&mut out, item.rect.w);
        out.push_str(",\"h\":");
        push_f32(&mut out, item.rect.h);
        out.push('}');
    }
    out.push_str("],\"text\":");
    push_json_str(&mut out, &selection.text);
    out.push('}');
    out
}

/// 全书进度，0..=1。
pub fn progress_json(page: u32, line: u32, byte: u32) -> String {
    let progress = with_engine(|engine| engine.progress(Location { page, line, byte }))
        .flatten()
        .unwrap_or(0.0);
    let mut out = String::from("{\"progress\":");
    push_f32(&mut out, progress);
    out.push('}');
    out
}

/// 全书全文搜索。
pub fn search_json(query: &str, limit: u32) -> String {
    let Some(result) = with_engine_mut(|engine| engine.search(query, limit)) else {
        return String::from("{\"hits\":[],\"truncated\":false,\"scanned\":0,\"skipped\":0}");
    };
    let mut out = String::from("{\"hits\":[");
    for (index, hit) in result.hits.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"spine\":");
        let _ = write!(out, "{}", hit.spine);
        out.push_str(",\"node\":");
        let _ = write!(out, "{}", hit.range.start.node);
        out.push_str(",\"offset\":");
        let _ = write!(out, "{}", hit.range.start.offset);
        out.push_str(",\"end\":");
        let _ = write!(out, "{}", hit.range.end.offset);
        out.push_str(",\"chapter\":");
        push_json_opt(&mut out, hit.chapter.as_deref());
        out.push_str(",\"before\":");
        push_json_str(&mut out, &hit.before);
        out.push_str(",\"text\":");
        push_json_str(&mut out, &hit.text);
        out.push_str(",\"after\":");
        push_json_str(&mut out, &hit.after);
        out.push_str(",\"ellipsis_before\":");
        out.push_str(if hit.ellipsis_before { "true" } else { "false" });
        out.push_str(",\"ellipsis_after\":");
        out.push_str(if hit.ellipsis_after { "true" } else { "false" });
        out.push('}');
    }
    out.push_str("],\"truncated\":");
    out.push_str(if result.truncated { "true" } else { "false" });
    out.push_str(",\"scanned\":");
    let _ = write!(out, "{}", result.scanned);
    out.push_str(",\"skipped\":");
    let _ = write!(out, "{}", result.skipped);
    out.push('}');
    out
}

/// 搜索命中（spine + node + offset）→ 当前排版里的行号。
pub fn search_locate(spine: u32, node: u32, offset: u32) -> u32 {
    with_engine(|engine| {
        engine
            .locate_locator(&Locator {
                spine,
                node,
                offset,
            })
            .map(|location| location.line)
    })
    .flatten()
    .unwrap_or(u32::MAX)
}

// ---------------------------------------------------------------- 连续流

fn view_style(font_scale: f32, line_scale: f32, letter_px: f32, align: u32) -> Style {
    style(font_scale, line_scale, letter_px, align)
}

fn view_viewport(
    width: f32,
    height: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
) -> Viewport {
    Viewport {
        width,
        height,
        insets: EdgesF {
            top,
            right,
            bottom,
            left,
        },
    }
}

/// 建立连续流会话。返回章数；-1 表示没有书/参数错。
#[allow(clippy::too_many_arguments)]
pub fn view_begin(
    width: f32,
    height: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    font_scale: f32,
    line_scale: f32,
    letter_px: f32,
    align: u32,
) -> i32 {
    with_engine_mut(|engine| {
        engine
            .view_begin(
                view_viewport(width, height, left, right, top, bottom),
                view_style(font_scale, line_scale, letter_px, align),
            )
            .map(|count| count as i32)
            .unwrap_or(-1)
    })
    .unwrap_or(-1)
}

/// 一章的实测高度；不排版时 `estimated == true`。
pub fn view_chapter_json(spine: u32) -> String {
    let chapter = with_engine_mut(|engine| engine.view_chapter(spine as usize));
    let mut out = String::from("{\"spine\":");
    let _ = write!(out, "{spine}");
    match chapter {
        Some(Ok(chapter)) => {
            out.push_str(",\"ok\":");
            out.push_str(if chapter.ok { "true" } else { "false" });
            out.push_str(",\"height\":");
            push_f32(&mut out, chapter.height);
            out.push_str(",\"estimated\":");
            out.push_str(if chapter.estimated { "true" } else { "false" });
        }
        _ => {
            out.push_str(",\"ok\":false,\"height\":0,\"estimated\":true");
        }
    }
    out.push('}');
    out
}

/// 最近一次排版的章内内容总高。
pub fn content_height() -> f32 {
    with_engine(Engine::content_height).unwrap_or(0.0)
}

/// 全书估计总高（滚动条 contentSize）；-1 表示没有 view 会话。
pub fn view_total_estimate() -> f32 {
    with_engine_mut(Engine::view_total_estimate)
        .and_then(Result::ok)
        .unwrap_or(-1.0)
}

/// 位置 → 全书进度 0..=1；-1 表示没有 view 会话。
pub fn view_progress(spine: u32, y: f32) -> f32 {
    with_engine_mut(|engine| engine.view_progress(ViewPos { spine, y }))
        .and_then(Result::ok)
        .unwrap_or(-1.0)
}

/// 位置规范化：`{spine,y}`；失败时 `spine == u32::MAX`。
pub fn view_normalize_json(spine: u32, y: f32) -> String {
    let pos = with_engine_mut(|engine| engine.view_normalize(ViewPos { spine, y }));
    match pos {
        Some(Ok(pos)) => format!("{{\"spine\":{},\"y\":{}}}", pos.spine, pos.y),
        _ => String::from("{\"spine\":4294967295,\"y\":0}"),
    }
}

/// 全书偏移（估计总高坐标系）→ `(spine, y)`。
pub fn view_pos_at_offset_json(offset: f32) -> String {
    let pos = with_engine_mut(|engine| engine.view_pos_at_offset(offset));
    match pos {
        Some(Ok(pos)) => format!("{{\"spine\":{},\"y\":{}}}", pos.spine, pos.y),
        _ => String::from("{\"spine\":4294967295,\"y\":0}"),
    }
}

/// 从位置步进 `dy` 点。
pub fn view_advance_json(spine: u32, y: f32, dy: f32) -> String {
    let pos = with_engine_mut(|engine| engine.view_advance(ViewPos { spine, y }, dy));
    match pos {
        Some(Ok(pos)) => format!("{{\"spine\":{},\"y\":{}}}", pos.spine, pos.y),
        _ => String::from("{\"spine\":4294967295,\"y\":0}"),
    }
}

/// 行号 → 位置；没有时 `spine == u32::MAX`。
pub fn view_line_json(spine: u32, line: u32) -> String {
    let pos = with_engine_mut(|engine| engine.view_line(spine as usize, line));
    match pos {
        Some(Ok(Some(pos))) => format!("{{\"spine\":{},\"y\":{}}}", pos.spine, pos.y),
        _ => String::from("{\"spine\":4294967295,\"y\":0}"),
    }
}

/// `#fragment` → 位置；没有时 `spine == u32::MAX`。
pub fn view_anchor_json(spine: u32, fragment: &str) -> String {
    let pos = with_engine_mut(|engine| engine.view_anchor(spine as usize, fragment));
    match pos {
        Some(Ok(Some(pos))) => format!("{{\"spine\":{},\"y\":{}}}", pos.spine, pos.y),
        _ => String::from("{\"spine\":4294967295,\"y\":0}"),
    }
}

/// 位置 + 视口内点 → 命中；`ok == false` 表示没有命中。
pub fn view_hit_json(spine: u32, y: f32, x: f32, viewport_y: f32) -> String {
    let hit = with_engine_mut(|engine| engine.view_hit(ViewPos { spine, y }, x, viewport_y));
    match hit {
        Some(Ok(Some(hit))) => format!(
            "{{\"ok\":true,\"spine\":{},\"line\":{},\"byte\":{},\"y\":{}}}",
            hit.spine, hit.line, hit.byte, hit.y
        ),
        _ => String::from("{\"ok\":false}"),
    }
}

/// 位置 + 视口内点 → 链接地址。
pub fn view_link_json(spine: u32, y: f32, x: f32, viewport_y: f32) -> String {
    let href = with_engine_mut(|engine| engine.view_link_at(ViewPos { spine, y }, x, viewport_y))
        .and_then(Result::ok)
        .flatten();
    let mut out = String::from("{\"href\":");
    match href {
        Some(href) => push_json_str(&mut out, &href),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// 两个原文位置 → 选区；矩形是章内流坐标（`page` 固定 0）。
pub fn view_selection_json(
    spine: u32,
    a_line: u32,
    a_byte: u32,
    b_line: u32,
    b_byte: u32,
) -> String {
    let selection = with_engine_mut(|engine| {
        engine.view_selection(
            spine as usize,
            Location {
                page: 0,
                line: a_line,
                byte: a_byte,
            },
            Location {
                page: 0,
                line: b_line,
                byte: b_byte,
            },
        )
    })
    .and_then(Result::ok)
    .flatten();
    let Some(selection) = selection else {
        return String::from("{\"rects\":[],\"text\":\"\"}");
    };
    let mut out = String::from("{\"start\":");
    push_location(&mut out, selection.start);
    out.push_str(",\"end\":");
    push_location(&mut out, selection.end);
    out.push_str(",\"rects\":[");
    for (index, item) in selection.rects.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"page\":0,\"x\":");
        push_f32(&mut out, item.rect.x);
        out.push_str(",\"y\":");
        push_f32(&mut out, item.rect.y);
        out.push_str(",\"w\":");
        push_f32(&mut out, item.rect.w);
        out.push_str(",\"h\":");
        push_f32(&mut out, item.rect.h);
        out.push('}');
    }
    out.push_str("],\"text\":");
    push_json_str(&mut out, &selection.text);
    out.push('}');
    out
}

/// 画一屏连续流：`[w:u32, h:u32, rgba...]`。
#[allow(clippy::too_many_arguments)]
pub fn view_tile(
    spine: u32,
    y: f32,
    height: f32,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
) -> Vec<u8> {
    let Some(Ok(bitmap)) = with_engine_mut(|engine| {
        engine.view_tile(ViewPos { spine, y }, height, scale, ink, paper, bold)
    }) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(8 + bitmap.rgba.len());
    out.extend_from_slice(&bitmap.width.to_le_bytes());
    out.extend_from_slice(&bitmap.height.to_le_bytes());
    out.extend_from_slice(&bitmap.rgba);
    out
}

/// 预热一屏里的图片；返回这次真解了几张。
pub fn view_prefetch(spine: u32, y: f32, height: f32, scale: f32) -> u32 {
    with_engine_mut(|engine| engine.view_prefetch(ViewPos { spine, y }, height, scale))
        .and_then(Result::ok)
        .unwrap_or(0) as u32
}

pub fn layout_text(text: &str, width: f32, height: f32, margin: f32) -> Vec<u8> {
    let Ok(mut engine) = Engine::open(text.as_bytes().to_vec(), "text") else {
        return Vec::new();
    };
    let bytes = layout_bytes(
        &mut engine,
        0,
        Viewport::new(width, height).with_margin(margin),
        Style::default(),
    );
    *ENGINE.lock().unwrap() = Some(engine);
    bytes
}

/// 直接排一本书里的一章，不改变当前打开的 `Engine`。
pub fn layout_chapter(
    source: &[u8],
    name: &str,
    spine: usize,
    width: f32,
    height: f32,
    margin: f32,
) -> Vec<u8> {
    let Ok(mut engine) = Engine::open(source.to_vec(), name) else {
        return Vec::new();
    };
    layout_bytes(
        &mut engine,
        spine,
        Viewport::new(width, height).with_margin(margin),
        Style::default(),
    )
}

fn push_location(out: &mut String, loc: Location) {
    let _ = write!(
        out,
        "{{\"page\":{},\"line\":{},\"byte\":{}}}",
        loc.page, loc.line, loc.byte
    );
}

fn push_f32(out: &mut String, value: f32) {
    if value.is_finite() {
        let _ = write!(out, "{value}");
    } else {
        out.push('0');
    }
}

fn error_json(message: &str) -> String {
    let mut out = String::from("{\"error\":");
    push_json_str(&mut out, message);
    out.push('}');
    out
}

fn book_json(book: &Book) -> String {
    let mut out = String::from("{\"title\":");
    push_json_opt(&mut out, book.title.as_deref());
    out.push_str(",\"language\":");
    push_json_opt(&mut out, book.lang.as_deref());
    out.push_str(",\"lang\":");
    push_json_opt(&mut out, book.lang.as_deref());
    out.push_str(",\"creator\":");
    push_json_opt(&mut out, book.creator.as_deref());
    out.push_str(",\"creators\":[");
    for (index, creator) in book.creators.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        push_json_str(&mut out, &creator.name);
        out.push_str(",\"role\":");
        push_json_opt(&mut out, creator.role.as_deref());
        out.push_str(",\"fileAs\":");
        push_json_opt(&mut out, creator.file_as.as_deref());
        out.push('}');
    }
    out.push(']');
    out.push_str(",\"publisher\":");
    push_json_opt(&mut out, book.publisher.as_deref());
    out.push_str(",\"identifier\":");
    push_json_opt(&mut out, book.identifier.as_deref());
    out.push_str(",\"date\":");
    push_json_opt(&mut out, book.date.as_deref());
    out.push_str(",\"description\":");
    push_json_opt(&mut out, book.description.as_deref());
    out.push_str(",\"cover\":");
    push_json_opt(&mut out, book.cover_href.as_deref());
    out.push_str(",\"spine\":[");
    for (index, item) in book.spine.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"index\":");
        let _ = write!(out, "{index}");
        out.push_str(",\"id\":");
        push_json_str(&mut out, &item.id);
        out.push_str(",\"href\":");
        push_json_str(&mut out, &item.href);
        out.push_str(",\"mediaType\":");
        push_json_str(&mut out, &item.media_type);
        out.push_str(",\"media\":");
        push_json_str(&mut out, &item.media_type);
        out.push_str(",\"linear\":");
        out.push_str(if item.linear { "true" } else { "false" });
        out.push('}');
    }
    out.push_str("],\"fonts\":[");
    for (index, face) in book.fonts().iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"family\":");
        push_json_str(&mut out, &face.family);
        out.push_str(",\"weight\":");
        let _ = write!(out, "{}", face.weight);
        out.push_str(",\"style\":");
        push_json_str(&mut out, font_style_name(face.style));
        out.push_str(",\"href\":");
        push_json_str(&mut out, &face.href);
        out.push('}');
    }
    out.push_str("]}");
    out
}

fn push_json_opt(out: &mut String, value: Option<&str>) {
    match value {
        Some(value) => push_json_str(out, value),
        None => out.push_str("null"),
    }
}

fn font_style_name(style: ebook_ir::FontStyle) -> &'static str {
    match style {
        ebook_ir::FontStyle::Normal => "normal",
        ebook_ir::FontStyle::Italic => "italic",
        ebook_ir::FontStyle::Oblique => "oblique",
    }
}

fn push_json_str(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use ebook_ir::LayoutResult;

    #[test]
    fn interaction_json_shapes() {
        let bytes = layout_text("hello world hello world", 520.0, 300.0, 40.0);
        assert!(!bytes.is_empty());
        let ir: LayoutResult = ebook_ir::decode(&bytes).unwrap();
        let first = &ir.runs.lines[0];

        let hit = hit_json(0, 41.0, 41.0);
        assert_eq!(hit, "{\"location\":{\"page\":0,\"line\":0,\"byte\":0}}");
        assert_eq!(hit_json(99, 0.0, 0.0), "{\"location\":null}");
        assert!(first.rect.w > 0.0);
        assert_eq!(link_at_json(0, 41.0, 41.0), "{\"href\":null}");

        let sel = selection_json(0, 0, 0, 0, 0, 2);
        assert!(sel.contains(",\"text\":\"he\""), "{sel}");
        assert!(sel.contains("\"rects\":[{\"page\":0,"), "{sel}");
        assert!(
            sel.contains("\"start\":{\"page\":0,\"line\":0,\"byte\":0}"),
            "{sel}"
        );

        let reversed = selection_json(0, 0, 2, 0, 0, 0);
        assert!(reversed.contains(",\"text\":\"he\""), "{reversed}");
        assert!(
            reversed.contains("\"start\":{\"page\":0,\"line\":0,\"byte\":0}"),
            "{reversed}"
        );

        assert_eq!(progress_json(0, 0, 0), "{\"progress\":0}");
        let last = ir.runs.lines.len() as u32 - 1;
        let byte = ir.runs.lines[last as usize].src.len;
        assert_eq!(progress_json(0, last, byte), "{\"progress\":1}");
        assert_eq!(progress_json(9, 99, 99), "{\"progress\":1}");

        let opened = open_text("第一章 一\n\n正文。\n\n第二章 二\n\n正文。\n", "demo.txt");
        assert!(opened.contains("\"title\":\"demo\""), "{opened}");
        assert!(opened.contains("\"spine\":["), "{opened}");
        assert!(toc_json().contains("第二章"), "{}", toc_json());
        let chapter = layout_cached(1, 520.0, 300.0, 40.0);
        assert!(!chapter.is_empty());
        let ir: LayoutResult = ebook_ir::decode(&chapter).unwrap();
        assert_eq!(ir.spine, 1);
        assert_eq!(ir.runs.lines[0].anchor.as_ref().unwrap().spine, 1);

        let found = search_json("正文", 10);
        assert!(found.contains("\"hits\":["), "{found}");
        assert!(found.contains("\"spine\":0"), "{found}");
        assert!(found.contains("\"spine\":1"), "{found}");
        assert!(found.contains("\"chapter\":\"第一章 一\""), "{found}");
        assert!(!found.contains("\"truncated\":true"), "{found}");
        assert_eq!(
            search_json("不存在的词", 10),
            "{\"hits\":[],\"truncated\":false,\"scanned\":2,\"skipped\":0}"
        );
        assert_eq!(search_locate(0, u32::MAX, 0), u32::MAX);

        let inset = layout_cached_insets(0, 520.0, 300.0, 30.0, 40.0, 80.0, 50.0, 1.0);
        let ir: LayoutResult = ebook_ir::decode(&inset).unwrap();
        let page = &ir.pages[0];
        assert_eq!(page.inset.left, 30.0);
        assert_eq!(page.inset.right, 40.0);
        assert_eq!(page.inset.top, 80.0);
        assert_eq!(page.inset.bottom, 50.0);
        assert_eq!(page.box_size().w, 520.0);
        assert_eq!(page.box_size().h, 300.0);

        let styled = layout_cached_style(0, 520.0, 300.0, 30.0, 40.0, 80.0, 50.0, 1.0, 1.8, 1.0, 2);
        let ir: LayoutResult = ebook_ir::decode(&styled).unwrap();
        let page = &ir.pages[0];
        assert_eq!(page.box_size().w, 520.0);
        assert_eq!(page.box_size().h, 300.0);
    }
}
