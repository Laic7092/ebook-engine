//! `Engine` 支持的 wasm API：开书、排版、分页、连续流、搜索与交互。
//!
//! 只在 `epub` feature 下编译；lean wasm 只保留纯排版入口。

use std::fmt::Write as _;
use std::sync::Mutex;

use ebook_format::Book;
use ebook_ir::EdgesF;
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

fn install(mut engine: Engine) -> String {
    let json = book_json(engine.book());
    crate::browser_font::install_measurer(&mut engine);
    *ENGINE.lock().unwrap() = Some(engine);
    json
}

/// 打开一本 EPUB。书字节由 `Engine` 持有；换书时旧引擎直接 drop，不泄漏。
pub fn open_book(bytes: &[u8]) -> String {
    // `eb_open` 明确是“打开 EPUB”：非 ZIP 不能悄悄降级成 TXT，否则损坏/
    // 伪装的文件会进书架。
    if !bytes.starts_with(b"PK") {
        return error_json("open: not an EPUB (missing ZIP magic)");
    }
    match Engine::open(bytes.to_vec(), "book.epub") {
        Ok(engine) => install(engine),
        Err(error) => error_json(&format!("open: {error:?}")),
    }
}

/// 打开已经由宿主解码好的纯文本。
pub fn open_text(text: &str, name: &str) -> String {
    match Engine::open(text.as_bytes().to_vec(), name) {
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

/// 内嵌字体的元数据（不包含字节）：`{family,weight,style}`。
pub fn font_face_meta_json(index: usize) -> String {
    let Some(Some((family, weight, style, _))) = with_engine(|engine| engine.font_face_data(index))
    else {
        return String::from("null");
    };
    let mut out = String::from("{\"family\":");
    push_json_str(&mut out, &family);
    let _ = write!(out, ",\"weight\":{weight},\"style\":");
    push_json_str(&mut out, font_style_name(style));
    out.push('}');
    out
}

/// 内嵌字体的原始字节（浏览器用 `FontFace` 注册）。
pub fn font_face_bytes(index: usize) -> Vec<u8> {
    with_engine(|engine| engine.font_face_data(index))
        .flatten()
        .map(|(_, _, _, bytes)| bytes)
        .unwrap_or_default()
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
    with_engine_mut(|engine| {
        engine
            .view_locate(
                spine as usize,
                &Locator {
                    spine,
                    node,
                    offset,
                },
            )
            .ok()
            .flatten()
            .map(|location| location.line)
    })
    .flatten()
    .unwrap_or(u32::MAX)
}

// ---------------------------------------------------------------- 连续流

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

/// 一章的页元数据：`[count: u32]` + 每页 10 个 f32
/// （`start, w, h, left, right, top, bottom, line_start, line_len, progress`）。
///
/// 这是分页 UI 的投影；位置本身仍是 `(spine, y)`，页只是 `y` 的切点。
pub fn view_page_meta(spine: u32) -> Vec<u8> {
    let pages = with_engine_mut(|engine| {
        let count = engine.view_page_count(spine as usize).ok()?;
        let mut pages = Vec::with_capacity(count as usize);
        for index in 0..count {
            if let Ok(Some(page)) = engine.view_page_info(spine as usize, index) {
                pages.push(page);
            }
        }
        Some(pages)
    })
    .flatten()
    .unwrap_or_default();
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

/// 一章的排版 IR（JSON）：`{ir, fonts}`。无光栅渲染器直接读它画 Canvas2D。
pub fn view_ir_json(spine: usize) -> String {
    let ir = with_engine_mut(|engine| {
        engine
            .view_ir_with(spine, |ir| serde_json::to_string(ir).unwrap_or_default())
            .ok()
    })
    .flatten()
    .unwrap_or_default();
    if ir.is_empty() {
        return String::from("{\"ir\":null,\"fonts\":[]}");
    }
    let fonts = crate::browser_font::fonts_json();
    format!("{{\"ir\":{ir},\"fonts\":{fonts}}}")
}

/// 一章里一张图的 RGBA：`[w:u32, h:u32, rgba...]`。
pub fn view_image(spine: u32, id: u16) -> Vec<u8> {
    let Some(Ok(Some(image))) =
        with_engine_mut(|engine| engine.view_image_data(spine as usize, id))
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(8 + image.rgba.len());
    out.extend_from_slice(&image.w.to_le_bytes());
    out.extend_from_slice(&image.h.to_le_bytes());
    out.extend_from_slice(&image.rgba);
    out
}

/// 一章里一页的 RGBA：`[w:u32, h:u32, rgba...]`。
pub fn view_bitmap(spine: u32, page: u32, scale: f32, ink: u32, paper: u32, bold: bool) -> Vec<u8> {
    let Some(Ok(bitmap)) =
        with_engine_mut(|engine| engine.view_bitmap(spine as usize, page, scale, ink, paper, bold))
    else {
        return Vec::new();
    };
    bitmap_bytes(&bitmap)
}

fn bitmap_bytes(bitmap: &ebook_reader::Bitmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + bitmap.rgba.len());
    out.extend_from_slice(&bitmap.width.to_le_bytes());
    out.extend_from_slice(&bitmap.height.to_le_bytes());
    out.extend_from_slice(&bitmap.rgba);
    out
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
                style(font_scale, line_scale, letter_px, align),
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

fn view_pos_json(pos: Option<ViewPos>) -> String {
    match pos {
        Some(pos) => format!("{{\"spine\":{},\"y\":{}}}", pos.spine, pos.y),
        None => String::from("{\"spine\":4294967295,\"y\":0}"),
    }
}

/// 位置规范化；失败时 spine 为 u32::MAX。
pub fn view_normalize_json(spine: u32, y: f32) -> String {
    let pos =
        with_engine_mut(|engine| engine.view_normalize(ViewPos { spine, y })).and_then(Result::ok);
    view_pos_json(pos)
}

/// 全书偏移（估计总高坐标系）→ (spine, y)。
pub fn view_pos_at_offset_json(offset: f32) -> String {
    let pos = with_engine_mut(|engine| engine.view_pos_at_offset(offset)).and_then(Result::ok);
    view_pos_json(pos)
}

/// 从位置步进 dy 点。
pub fn view_advance_json(spine: u32, y: f32, dy: f32) -> String {
    let pos = with_engine_mut(|engine| engine.view_advance(ViewPos { spine, y }, dy))
        .and_then(Result::ok);
    view_pos_json(pos)
}

/// 行号 → 位置；没有时 spine 为 u32::MAX。
pub fn view_line_json(spine: u32, line: u32) -> String {
    let pos = with_engine_mut(|engine| engine.view_line(spine as usize, line))
        .and_then(Result::ok)
        .flatten();
    view_pos_json(pos)
}

/// fragment → 位置；没有时 spine 为 u32::MAX。
pub fn view_anchor_json(spine: u32, fragment: &str) -> String {
    let pos = with_engine_mut(|engine| engine.view_anchor(spine as usize, fragment))
        .and_then(Result::ok)
        .flatten();
    view_pos_json(pos)
}

/// 在 `spine` 章的上下文里解析书内链接。
pub fn view_resolve_link_json(spine: u32, href: &str) -> String {
    let target = with_engine_mut(|engine| engine.view_resolve_link(spine as usize, href))
        .and_then(Result::ok)
        .flatten();
    let mut out = String::from("{\"target\":");
    match target {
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

/// `#fragment` → 行号；`u32::MAX` 表示没有。
pub fn view_fragment_line(spine: u32, fragment: &str) -> u32 {
    with_engine_mut(|engine| engine.view_fragment_line(spine as usize, fragment))
        .and_then(Result::ok)
        .flatten()
        .unwrap_or(u32::MAX)
}

/// 位置 + 视口内点 → 命中；`ok == false` 表示没有命中。
pub fn view_hit_json(spine: u32, y: f32, x: f32, viewport_y: f32) -> String {
    let hit = with_engine_mut(|engine| engine.view_hit(ViewPos { spine, y }, x, viewport_y));
    match hit {
        Some(Ok(Some(hit))) => format!(
            "{{\"ok\":true,\"spine\":{},\"line\":{},\"byte\":{},\"y\":{},\"node\":{},\"offset\":{}}}",
            hit.spine, hit.line, hit.byte, hit.y, hit.locator.node, hit.locator.offset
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

/// 两个行内位置 → 跨章选区；矩形是章内流坐标，每块带 `spine`。
pub fn view_selection_json(
    spine: u32,
    a_line: u32,
    a_byte: u32,
    b_line: u32,
    b_byte: u32,
) -> String {
    let a = with_engine_mut(|engine| engine.view_locator(spine as usize, a_line, a_byte))
        .and_then(Result::ok)
        .flatten();
    let b = with_engine_mut(|engine| engine.view_locator(spine as usize, b_line, b_byte))
        .and_then(Result::ok)
        .flatten();
    let (Some(a), Some(b)) = (a, b) else {
        return String::from("{\"rects\":[],\"text\":\"\"}");
    };
    let selection = with_engine_mut(|engine| engine.view_select(&a, &b))
        .and_then(Result::ok)
        .flatten();
    let Some(selection) = selection else {
        return String::from("{\"rects\":[],\"text\":\"\"}");
    };
    let mut out = String::from("{\"start\":");
    push_locator(&mut out, &selection.start);
    out.push_str(",\"end\":");
    push_locator(&mut out, &selection.end);
    out.push_str(",\"rects\":[");
    let mut first = true;
    for segment in &selection.segments {
        for item in &segment.rects {
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(out, "{{\"spine\":{},\"x\":", segment.spine);
            push_f32(&mut out, item.rect.x);
            out.push_str(",\"y\":");
            push_f32(&mut out, item.rect.y);
            out.push_str(",\"w\":");
            push_f32(&mut out, item.rect.w);
            out.push_str(",\"h\":");
            push_f32(&mut out, item.rect.h);
            out.push('}');
        }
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
    bitmap_bytes(&bitmap)
}

/// 预热一屏里的图片；返回这次真解了几张。
pub fn view_prefetch(spine: u32, y: f32, height: f32, scale: f32) -> u32 {
    with_engine_mut(|engine| engine.view_prefetch(ViewPos { spine, y }, height, scale))
        .and_then(Result::ok)
        .unwrap_or(0) as u32
}

fn push_f32(out: &mut String, value: f32) {
    if value.is_finite() {
        let _ = write!(out, "{value}");
    } else {
        out.push('0');
    }
}

fn push_locator(out: &mut String, locator: &Locator) {
    let _ = write!(
        out,
        "{{\"spine\":{},\"node\":{},\"offset\":{}}}",
        locator.spine, locator.node, locator.offset
    );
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
