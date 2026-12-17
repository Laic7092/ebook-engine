use wasm_bindgen::prelude::*;

#[cfg(not(feature = "epub"))]
#[wasm_bindgen]
pub fn eb_layout(text: &str, width: f32, height: f32, margin: f32) -> Vec<u8> {
    crate::layout_text(text, width, height, margin)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_open(bytes: &[u8]) -> String {
    crate::open_book(bytes)
}

/// 打开宿主已经解码好的纯文本。`name` 只用于书名/扩展名展示。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_open_text(text: &str, name: &str) -> String {
    crate::open_text(text, name)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_font(bytes: &[u8]) -> u32 {
    crate::register_font(bytes)
}

/// 最近一次 `eb_layout` 失败的原因（成功时为空）。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_last_error() -> String {
    crate::last_error()
}

/// 最近一次 `eb_font` / `eb_font_face` 失败的原因（成功或重置后为空）。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_font_error() -> String {
    crate::font_error()
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_font_reset() {
    crate::reset_fonts()
}

/// 当前书第一章根节点的字号，宿主用它把“字号 18px”换算成缩放比例。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_base_font_size() -> f32 {
    crate::base_font_size()
}

#[cfg(feature = "epub")]
#[wasm_bindgen(js_name = "eb_layout_text")]
pub fn eb_layout_text_named(text: &str, width: f32, height: f32, margin: f32) -> Vec<u8> {
    crate::layout_text(text, width, height, margin)
}

#[wasm_bindgen]
pub fn eb_version() -> u32 {
    (ebook_ir::IR_VERSION.major as u32) << 16 | ebook_ir::IR_VERSION.minor as u32
}

// ---- 资源、目录与跳转 ------------------------------------------------------
// 与交互查询一样走 JSON（列表/结构体），只有图片字节走 Uint8Array。

/// 目录：`[{label,spine,fragment,depth}]`。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_toc() -> String {
    crate::toc_json()
}

/// 全书全文搜索：`{hits:[{spine,node,offset,end,chapter,before,text,after,...}],...}`。
/// `limit == 0` 用默认上限。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_search(query: &str, limit: u32) -> String {
    crate::search_json(query, limit)
}

/// 搜索命中（`node + offset`）→ 当前排版里的行号（`u32::MAX` = 定位不到）。
/// 调用前必须先排版命中所在的章。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_search_locate(spine: u32, node: u32, offset: u32) -> u32 {
    crate::search_locate(spine, node, offset)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_font_face(index: u32) -> u32 {
    crate::load_font_face(index as usize)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_font_face_count() -> u32 {
    crate::font_face_count()
}

// ---- 连续流 --------------------------------------------------------------
// 位置是 (spine, y) 的章内坐标；全书总高只给滚动条。与 C ABI 的
// `eb_plain_view_*` 是同一个 `Engine`，差别只在字符串/字节的传递方式。

#[cfg(feature = "epub")]
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn eb_view_begin(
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
    crate::view_begin(
        width, height, left, right, top, bottom, font_scale, line_scale, letter_px, align,
    )
}

/// `{spine,ok,height,estimated}`；排版失败时 `ok == false`。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_chapter(spine: u32) -> String {
    crate::view_chapter_json(spine)
}

/// 一章的分页元数据；格式见 `crate::view_page_meta`。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_page_meta(spine: u32) -> Vec<u8> {
    crate::view_page_meta(spine)
}

/// 一章的 layout IR（JSON `{ir, fonts}`），给 Canvas2D 无光栅渲染器用。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_ir(spine: u32) -> String {
    crate::view_ir_json(spine as usize)
}

/// 一章里一张图的 RGBA：`[w:u32, h:u32, rgba...]`。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_image(spine: u32, id: u16) -> Vec<u8> {
    crate::view_image(spine, id)
}

/// 内嵌字体元数据 `{family,weight,style}` 或 `null`。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_font_face_meta(index: u32) -> String {
    crate::font_face_meta_json(index as usize)
}

/// 内嵌字体的原始字节。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_font_face_bytes(index: u32) -> Vec<u8> {
    crate::font_face_bytes(index as usize)
}

/// 一章里一页的 RGBA：8 字节头（w,h）+ 像素。
#[cfg(feature = "epub")]
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn eb_view_bitmap(
    spine: u32,
    page: u32,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
) -> Vec<u8> {
    crate::view_bitmap(spine, page, scale, ink, paper, bold)
}

/// 全书估计总高（滚动条 contentSize）；-1 表示没有 view 会话。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_total_estimate() -> f32 {
    crate::view_total_estimate()
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_progress(spine: u32, y: f32) -> f32 {
    crate::view_progress(spine, y)
}

/// 连续流一屏：8 字节头（w,h）+ RGBA。
#[cfg(feature = "epub")]
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn eb_view_tile(
    spine: u32,
    y: f32,
    height: f32,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
) -> Vec<u8> {
    crate::view_tile(spine, y, height, scale, ink, paper, bold)
}

/// `{ok,spine,line,byte,y}` 或 `{ok:false}`。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_hit(spine: u32, y: f32, x: f32, viewport_y: f32) -> String {
    crate::view_hit_json(spine, y, x, viewport_y)
}

/// `{spine,y}`；失败时 `spine == u32::MAX`。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_normalize(spine: u32, y: f32) -> String {
    crate::view_normalize_json(spine, y)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_advance(spine: u32, y: f32, dy: f32) -> String {
    crate::view_advance_json(spine, y, dy)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_pos_at_offset(offset: f32) -> String {
    crate::view_pos_at_offset_json(offset)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_link_at(spine: u32, y: f32, x: f32, viewport_y: f32) -> String {
    crate::view_link_json(spine, y, x, viewport_y)
}

/// `{start,end,rects:[{page:0,x,y,w,h}],text}`；矩形是章内流坐标。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_selection(spine: u32, a_line: u32, a_byte: u32, b_line: u32, b_byte: u32) -> String {
    crate::view_selection_json(spine, a_line, a_byte, b_line, b_byte)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_line(spine: u32, line: u32) -> String {
    crate::view_line_json(spine, line)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_anchor(spine: u32, fragment: &str) -> String {
    crate::view_anchor_json(spine, fragment)
}

#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_prefetch(spine: u32, y: f32, height: f32, scale: f32) -> u32 {
    crate::view_prefetch(spine, y, height, scale)
}

/// 在 `spine` 章的上下文里解析链接。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_resolve_link(spine: u32, href: &str) -> String {
    crate::view_resolve_link_json(spine, href)
}

/// `#fragment` → 行号；`u32::MAX` 表示没有。
#[cfg(feature = "epub")]
#[wasm_bindgen]
pub fn eb_view_fragment_line(spine: u32, fragment: &str) -> u32 {
    crate::view_fragment_line(spine, fragment)
}
