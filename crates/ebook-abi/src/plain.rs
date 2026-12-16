//! C ABI 的唯一一面：给 Asuka / Swift / JNI 直接调用的入口。
//!
//! 每条能力一个函数，参数与结果都是标量、字符串、结构体；数据既可以写
//! 文件，也可以走 `_bytes` 直接返回内存。
//!
//! 书用不透明指针 `EbEngine *`：`eb_plain_open` / `eb_plain_new_book` 返回，
//! 失败 NULL；`eb_plain_close` 释放。关闭后不得再使用。
//!
//! 线程：句柄内部是 `Mutex<Engine>`，同一本书上的调用串行化；任意线程调用都
//! 安全。返回的字符串存在句柄自己的只增池里，A 线程取到、B 线程用也可以，
//! 直到句柄关闭。
//!
//! 选区是**调用方拥有的快照**：`eb_plain_view_select` 返回
//! `EbViewSelection *`，用完调 `eb_plain_view_selection_free`；链接解析把
//! fragment 直接放进 `EbLink`。句柄上只留封面解压缓存。
//!
//! 位图落盘格式（`eb_plain_view_page_raw`）：
//!
//! ```text
//! "EQP1" | u32 width | u32 height | width * height * 4 bytes RGBA（直通 alpha）
//! ```
//!
//! 平台侧只读它：iOS 包成 `CGImage`，GTK 包成 `GdkMemoryTexture`。
//!
//! 连续流（`eb_plain_view_begin`）：位置是 `(spine, y)` 的章内坐标；章高由
//! `eb_plain_view_chapter` 实测，全书总高只是滚动条用的估计值。跨章瓦片
//! （`eb_plain_view_tile` / `_tile_bytes`）、命中、行/锚点换算都由引擎给，
//! 宿主不用自己维护“章节 top 表”，也不用把位置存成全书 `y`。
//!
//! 所有出位图的入口都收 `ink` / `paper`，是 `0xRRGGBBAA`：`ink == 0` 不修正墨色，
//! `paper == 0` 是白纸。`ink != 0` 只替换**默认字色**（正文主导色，通常就是
//! 书的默认 `color`），书里显式写的链接色、强调色保留；否则夜间主题会把整页
//! 染成一种颜色。
//!
//! 落盘先写 `{path}.{pid}.{seq}.part` 再 `rename`：宿主在别的线程用「文件存在」
//! 判断可用，不能让它读到只写了一半的 `EQP1`。

use std::ffi::{c_char, CStr, CString};
use std::fs::File;
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use ebook_reader::{Cancel, EdgesF, Style, Viewport, WindowOptions};

use crate::EbEngine;

/// 位图的魔数，平台侧据此拒绝别的文件。
const RAW_MAGIC: &[u8; 4] = b"EQP1";

/// `eb_struct_size` 的 kind，与头文件里的 `EB_STRUCT_*` 一一对应。
pub const EB_STRUCT_PAGE_INFO: u32 = 1;
pub const EB_STRUCT_LOC: u32 = 2;
pub const EB_STRUCT_LINK: u32 = 4;
pub const EB_STRUCT_LAYOUT_OPTIONS: u32 = 9;
pub const EB_STRUCT_VIEW_POS: u32 = 5;
pub const EB_STRUCT_VIEW_CHAPTER: u32 = 6;
pub const EB_STRUCT_METADATA: u32 = 7;
pub const EB_STRUCT_IMAGE_INFO: u32 = 8;
pub const EB_STRUCT_VIEW_TILE_OPTIONS: u32 = 10;
pub const EB_STRUCT_VIEW_HIT: u32 = 12;
pub const EB_STRUCT_LOCATOR: u32 = 13;
pub const EB_STRUCT_LOCATOR_RANGE: u32 = 14;
pub const EB_STRUCT_VIEW_SELECTION_RECT: u32 = 15;
pub const EB_STRUCT_VIEW_SELECTION: u32 = 16;

pub const EB_CAP_EPUB: u32 = 1;
pub const EB_CAP_TXT: u32 = 2;
pub const EB_CAP_STREAM: u32 = 4;
pub const EB_CAP_IMAGES: u32 = 8;
pub const EB_CAP_FONTS: u32 = 16;

/// 一页的元数据（`extern struct`，按值回传）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbPageInfo {
    /// 1 有，0 没有。
    pub ok: i32,
    /// 本章总页数。
    pub count: u32,
    /// 页顶在章内流坐标里的位置。
    pub start: f32,
    /// 内容盒的宽高（点），不含留白。
    pub width: f32,
    pub height: f32,
    /// 本章内进度 0..1。
    pub progress: f32,
}

/// 稳定位置：章 + 文本节点 + 节点内字节偏移。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EbLocator {
    pub spine: u32,
    pub node: u32,
    pub offset: u32,
}

/// 稳定区间。`ok == 0` 表示两端没有都解出来。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EbLocatorRange {
    pub ok: i32,
    pub start: EbLocator,
    pub end: EbLocator,
}

/// 跨章选区的一段矩形：`spine` 指明贴到哪一章，坐标是该章的章内流坐标。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EbViewSelectionRect {
    pub spine: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// 跨章选区快照：两个稳定端点 + 扁平矩形 + 原文。调用方用
/// `eb_plain_view_selection_free` 释放。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EbViewSelection {
    pub ok: i32,
    pub start: EbLocator,
    pub end: EbLocator,
    pub rects: *mut EbViewSelectionRect,
    pub rect_count: u32,
    pub text: *mut c_char,
}

/// 文本位置（`extern struct`，按值回传）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbLoc {
    /// -1 没有。
    pub page: i32,
    pub line: u32,
    pub byte: u32,
    /// 全书进度 0..1（-1 未知）。
    pub progress: f32,
}

/// 链接解析结果（`extern struct`）。`fragment` 指向句柄字符串池，直到
/// `eb_plain_close` 前有效；没有 fragment 时是空串。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbLink {
    /// 1 有，0 没有（外部链接也算「有」：`external` 为 1）。
    pub ok: i32,
    /// 落在哪一项 spine 上（-1：不在阅读顺序里）。
    pub spine: i32,
    /// 1 外部链接，0 书内。
    pub external: i32,
    /// 不带 `#`。
    pub fragment: *const c_char,
}

/// 一次取齐的书目信息。所有字符串都指向句柄自己的池，在 `eb_plain_close`
/// 之前一直有效；`ok == 0` 表示句柄无效，其余指针都是空串。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbMetadata {
    pub ok: i32,
    /// 全部 `dc:creator` 的数量；`eb_plain_creator_at` 按 0..count 取。
    pub creator_count: u32,
    pub title: *const c_char,
    /// 第一作者，等价于 `eb_plain_creator_at(engine, 0)`。
    pub creator: *const c_char,
    pub language: *const c_char,
    pub publisher: *const c_char,
    pub identifier: *const c_char,
    pub date: *const c_char,
    pub description: *const c_char,
    pub cover_href: *const c_char,
}

/// 一次排版/view 会话的全部参数。`size` 由宿主填 `sizeof(EbLayoutOptions)`，
/// `version` 填 `EB_LAYOUT_OPTIONS_VERSION`；以后加字段只增大 `size`。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbLayoutOptions {
    pub size: u32,
    pub version: u32,
    pub spine: u32,
    pub width: f32,
    pub height: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
    pub font_scale: f32,
    pub line_scale: f32,
    pub letter_px: f32,
    pub word_px: f32,
    pub align: u32,
    /// 三个文本政策的三态位，每个两位：0 跟随原书、1 开、2 关。
    /// 位 0-1 标点挤压，2-3 行末标点悬挂，4-5 中西文自动间距。
    pub text_rules: u32,
    /// 版式档案：0 跟随本书、1 通用、2 简体中文。
    pub profile: u32,
}

pub const EB_LAYOUT_OPTIONS_VERSION: u32 = 2;

/// 连续滚动的位置：章 + 章内流坐标（点）。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EbViewPos {
    pub spine: u32,
    pub y: f32,
}

/// 连续滚动的一章。`estimated == 0` 时 `height` 是实测值。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbViewChapter {
    /// 1 这一章排好了；0 排不出来（`height` 按 0 计）。
    pub ok: i32,
    pub spine: u32,
    pub height: f32,
    /// 1 估计值，0 实测值。
    pub estimated: i32,
}

/// 连续滚动的命中。`ok == 0` 表示没有命中。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbViewHit {
    pub ok: i32,
    pub spine: u32,
    pub line: u32,
    pub byte: u32,
    /// 该行行盒顶边在章内流坐标里的位置。
    pub y: f32,
    /// 命中点的稳定 locator（`node` + `offset`）。
    pub node: u32,
    pub offset: u32,
}

/// 画一屏 view 的参数。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbViewTileOptions {
    pub size: u32,
    pub version: u32,
    /// 视口顶边在章内的位置。
    pub pos: EbViewPos,
    /// 视口高（点）。
    pub height: f32,
    /// 设备像素比。
    pub scale: f32,
    /// 0xRRGGBBAA；0 = 不修正。
    pub ink: u32,
    /// 0 = 白纸。
    pub paper: u32,
    pub bold: bool,
    /// 只画字，图片留纸色；用于“先字后图”。
    pub skip_images: bool,
}

pub const EB_VIEW_TILE_OPTIONS_VERSION: u32 = 1;

/// 一章的一张图片。`id` 就是 `eb_plain_view_image_full_write` / `_bytes` 的入参。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbImageInfo {
    pub ok: i32,
    pub id: u32,
    /// 固有尺寸；格式头读不出来时是 0。
    pub width: u32,
    pub height: u32,
    pub mime: *const c_char,
    /// 归档内路径，宿主按它取原始字节。
    pub src: *const c_char,
    pub alt: *const c_char,
}

/// 句柄上唯一不是「请求-响应」的状态：封面解压缓存。
#[derive(Default)]
pub(crate) struct Extras {
    cover: CoverState,
}

#[derive(Default)]
enum CoverState {
    #[default]
    Unknown,
    None,
    Some(Arc<Vec<u8>>, String),
}

/// 无效/空字符串统一返回这个静态指针，宿主不必判 null。
const EMPTY_STRING: &[u8] = b"\0";

fn empty_c_str() -> *const c_char {
    EMPTY_STRING.as_ptr() as *const c_char
}

/// 上手柄：空指针、panic 都在这里变成 none / 负数。
pub(crate) fn with_engine<T>(
    engine: *mut EbEngine,
    f: impl FnOnce(&mut ebook_reader::Engine) -> T,
) -> Option<T> {
    if engine.is_null() {
        return None;
    }
    // SAFETY: 句柄由 `eb_plain_open` / `eb_plain_new_book` 返回；宿主不得在
    // `eb_plain_close` 之后继续使用它。这是 C ABI 的标准生命周期约定。
    let engine = unsafe { &*engine };
    let mut guard = engine
        .inner
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    Some(f(&mut guard))
}

/// 同 [`with_engine`]，但把句柄上的换代计数交给闭包：长任务（画一块带子）
/// 带走开始时的计数，宿主中途 `eb_plain_view_cancel` 一下，它就能在解下一
/// 张图之前收工，锁不必替一块没人要的带子握到画完。
fn with_engine_cancellable<T>(
    engine: *mut EbEngine,
    f: impl FnOnce(&mut ebook_reader::Engine, Cancel<'_>) -> T,
) -> Option<T> {
    if engine.is_null() {
        return None;
    }
    // SAFETY: 同上。
    let engine = unsafe { &*engine };
    let cancel = Cancel::new(&engine.cancel);
    let mut guard = engine
        .inner
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    Some(f(&mut guard, cancel))
}

/// 在句柄自己的字符串池里存一个字符串。指针在 `eb_plain_close` 前一直有效。
fn intern(engine: *mut EbEngine, text: &str) -> *const c_char {
    if engine.is_null() {
        return empty_c_str();
    }
    unsafe { &*engine }.intern(text)
}

fn with_string(
    engine: *mut EbEngine,
    f: impl FnOnce(&mut ebook_reader::Engine) -> Option<String>,
) -> *const c_char {
    let value = with_engine(engine, f).flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

fn c_path(path: *const c_char) -> Option<String> {
    if path.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(path) }
        .to_str()
        .ok()
        .map(str::to_owned)
}

/// 跑一段可能 panic 的代码，失败 → -1。
pub(crate) fn guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        crate::set_last_error("内部 panic");
        -1
    })
}

/// 返回指针的入口用这个：panic 变成 null。
pub(crate) fn guard_ptr<T>(f: impl FnOnce() -> *mut T) -> *mut T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        crate::set_last_error("内部 panic");
        std::ptr::null_mut()
    })
}

/// 库版本（如 `ebook-abi 0.2.1`）。静态字符串，永不失效。
#[no_mangle]
pub extern "C" fn eb_plain_version() -> *const c_char {
    // 静态、含结尾 0、进程生命周期内有效。
    const BYTES: &[u8] = concat!("ebook-abi ", env!("CARGO_PKG_VERSION"), "\0").as_bytes();
    BYTES.as_ptr() as *const c_char
}

/// 结构布局版本；应与头文件里的 `EB_ABI_VERSION` 一致。
#[no_mangle]
pub extern "C" fn eb_plain_abi_version() -> u32 {
    crate::ABI_VERSION
}

/// 最近一次失败的原因（`""` 没有）。错误串只增不减，旧指针不会失效。
#[no_mangle]
pub extern "C" fn eb_plain_last_error() -> *const c_char {
    crate::last_error_ptr()
}

// ---------------------------------------------------------------- 书

/// 打开一本书（EPUB 或纯文本，按魔数识别）。失败返回 null，原因见
/// `eb_plain_last_error`。
///
/// # Safety
/// `data` 必须可读 `len` 字节；`name` 可以为 null。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_open(
    data: *const u8,
    len: usize,
    name: *const c_char,
) -> *mut EbEngine {
    guard_ptr(|| {
        if data.is_null() || len == 0 {
            crate::set_last_error("空的书籍数据");
            return std::ptr::null_mut();
        }
        let data = std::slice::from_raw_parts(data, len).to_vec();
        let name = if name.is_null() {
            String::new()
        } else {
            CStr::from_ptr(name).to_string_lossy().into_owned()
        };
        match ebook_reader::Engine::open(data, &name) {
            Ok(engine) => {
                crate::set_last_error("");
                Box::into_raw(Box::new(EbEngine::new(engine)))
            }
            Err(error) => {
                crate::set_last_error(format!("{error:?}"));
                std::ptr::null_mut()
            }
        }
    })
}

/// 新建一本空的书（宿主按章推送）。失败返回 null。
///
/// # Safety
/// `title` 可以为 null；否则必须是 NUL 结尾的可读字符串。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_new_book(title: *const c_char) -> *mut EbEngine {
    guard_ptr(|| {
        let title = if title.is_null() {
            String::new()
        } else {
            CStr::from_ptr(title).to_string_lossy().into_owned()
        };
        let engine = ebook_reader::Engine::new_book(&title);
        crate::set_last_error("");
        Box::into_raw(Box::new(EbEngine::new(engine)))
    })
}

/// 尾部追加一章纯文本。返回新的章数（>=1）；-1 句柄/参数错；
/// -2 不是流式书、空文本或超过单章上限。
#[no_mangle]
pub extern "C" fn eb_plain_append_chapter(
    engine: *mut EbEngine,
    title: *const c_char,
    text: *const c_char,
) -> i32 {
    guard(|| {
        let (Some(title), Some(text)) = (c_path(title), c_path(text)) else {
            crate::set_last_error("章节标题或正文为空");
            return -1;
        };
        match with_engine(engine, |engine| engine.append_chapter(&title, &text)) {
            None => -1,
            Some(Ok(count)) => count as i32,
            Some(Err(error)) => {
                crate::set_last_error(error.to_string());
                -2
            }
        }
    })
}

/// 替换一章。章数与其它章不变；0 成功，-1 句柄/参数错，-2 越界/空文本/超限。
#[no_mangle]
pub extern "C" fn eb_plain_replace_chapter(
    engine: *mut EbEngine,
    spine: u32,
    title: *const c_char,
    text: *const c_char,
) -> i32 {
    guard(|| {
        let (Some(title), Some(text)) = (c_path(title), c_path(text)) else {
            crate::set_last_error("章节标题或正文为空");
            return -1;
        };
        match with_engine(engine, |engine| {
            engine.replace_chapter(spine as usize, &title, &text)
        }) {
            None => -1,
            Some(Ok(())) => 0,
            Some(Err(error)) => {
                crate::set_last_error(error.to_string());
                -2
            }
        }
    })
}

/// 清空流式书的所有章节。0 成功；-1 句柄错；-2 不是流式书。
#[no_mangle]
pub extern "C" fn eb_plain_clear_chapters(engine: *mut EbEngine) -> i32 {
    guard(
        || match with_engine(engine, |engine| engine.clear_chapters()) {
            None => -1,
            Some(Ok(())) => 0,
            Some(Err(error)) => {
                crate::set_last_error(error.to_string());
                -2
            }
        },
    )
}

/// 该章内容版本：append/replace 后变化；0 表示没有这一章或不是流式书。
#[no_mangle]
pub extern "C" fn eb_plain_chapter_rev(engine: *mut EbEngine, spine: u32) -> u64 {
    with_engine(engine, |engine| {
        engine.chapter_rev(spine as usize).unwrap_or(0)
    })
    .unwrap_or(0)
}

/// 导出高度索引到 `path`。返回写入字节数；-1 没有 view 配置/句柄错，-3 写失败。
#[no_mangle]
pub extern "C" fn eb_plain_view_index_write(engine: *mut EbEngine, path: *const c_char) -> i32 {
    guard(|| {
        let Some(path) = c_path(path) else {
            return -1;
        };
        let bytes = with_engine(engine, |engine| engine.view_index_export().ok());
        let Some(Some(bytes)) = bytes else {
            crate::set_last_error("还没有 view 配置");
            return -1;
        };
        if let Err(error) = std::fs::write(&path, bytes.as_slice()) {
            crate::set_last_error(format!("{path}: {error}"));
            return -3;
        }
        bytes.len() as i32
    })
}

/// 从 `path` 导入高度索引。1 成功，0 键/章数不匹配或文件不可读，-1 句柄/参数错。
#[no_mangle]
pub extern "C" fn eb_plain_view_index_read(engine: *mut EbEngine, path: *const c_char) -> i32 {
    guard(|| {
        let Some(path) = c_path(path) else {
            return -1;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return 0;
        };
        match with_engine(engine, |engine| engine.view_index_import(&bytes)) {
            None => -1,
            Some(Ok(true)) => 1,
            Some(Ok(false)) => 0,
            Some(Err(_)) => 0,
        }
    })
}

/// 关掉一本书，释放它。0 好，-1 空句柄。关闭后不得再使用这个指针。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn eb_plain_close(engine: *mut EbEngine) -> i32 {
    if engine.is_null() {
        return -1;
    }
    // SAFETY: 调用方保证只关一次。
    unsafe { drop(Box::from_raw(engine)) };
    0
}

/// 书目字段的公共路径：把值放进句柄自己的字符串池。
fn meta(
    engine: *mut EbEngine,
    pick: impl FnOnce(&mut ebook_reader::Engine) -> Option<String>,
) -> *const c_char {
    with_string(engine, pick)
}

/// 书名。指针属于句柄，在 `eb_plain_close` 前一直有效。
#[no_mangle]
pub extern "C" fn eb_plain_title(engine: *mut EbEngine) -> *const c_char {
    meta(engine, |engine| engine.book().title.clone())
}

/// 语言（`dc:language`，没有时退回 `lang`）。
#[no_mangle]
pub extern "C" fn eb_plain_language(engine: *mut EbEngine) -> *const c_char {
    meta(engine, |engine| {
        let book = engine.book();
        book.lang.clone().or_else(|| book.language.clone())
    })
}

/// 一次取齐书目：书名、全部作者、语言、出版者、标识符、日期、简介、封面路径。
///
/// 字符串属于句柄，`eb_plain_close` 前一直有效。`ok == 0` 表示句柄无效。
#[no_mangle]
pub extern "C" fn eb_plain_metadata(engine: *mut EbEngine) -> EbMetadata {
    let Some((
        title,
        creator,
        creator_count,
        language,
        publisher,
        identifier,
        date,
        description,
        cover,
    )) = with_engine(engine, |core| {
        let book = core.book();
        let count = if book.creators.is_empty() {
            u32::from(book.creator.is_some())
        } else {
            book.creators.len() as u32
        };
        (
            book.title.clone(),
            book.creator.clone(),
            count,
            book.lang.clone().or_else(|| book.language.clone()),
            book.publisher.clone(),
            book.identifier.clone(),
            book.date.clone(),
            book.description.clone(),
            book.cover_href.clone(),
        )
    })
    else {
        let empty = empty_c_str();
        return EbMetadata {
            ok: 0,
            creator_count: 0,
            title: empty,
            creator: empty,
            language: empty,
            publisher: empty,
            identifier: empty,
            date: empty,
            description: empty,
            cover_href: empty,
        };
    };
    let text = |value: Option<String>| intern(engine, value.as_deref().unwrap_or(""));
    EbMetadata {
        ok: 1,
        creator_count,
        title: text(title),
        creator: text(creator),
        language: text(language),
        publisher: text(publisher),
        identifier: text(identifier),
        date: text(date),
        description: text(description),
        cover_href: text(cover),
    }
}

/// 作者（`dc:creator`，第一作者）。
#[no_mangle]
pub extern "C" fn eb_plain_creator(engine: *mut EbEngine) -> *const c_char {
    eb_plain_creator_at(engine, 0)
}

/// 作者数量。多个 `dc:creator` 全部保留，不再只取第一个。
#[no_mangle]
pub extern "C" fn eb_plain_creator_count(engine: *mut EbEngine) -> u32 {
    with_engine(engine, |core| {
        let book = core.book();
        if book.creators.is_empty() {
            u32::from(book.creator.is_some())
        } else {
            book.creators.len() as u32
        }
    })
    .unwrap_or(0)
}

/// 第 `index` 个作者；越界返回空串。`eb_plain_creator` 是它的 `index == 0`。
#[no_mangle]
pub extern "C" fn eb_plain_creator_at(engine: *mut EbEngine, index: u32) -> *const c_char {
    let value = with_engine(engine, |core| {
        let book = core.book();
        if let Some(creator) = book.creators.get(index as usize) {
            Some(creator.name.clone())
        } else if index == 0 {
            book.creator.clone()
        } else {
            None
        }
    })
    .flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

/// 出版者（`dc:publisher`）。
#[no_mangle]
pub extern "C" fn eb_plain_publisher(engine: *mut EbEngine) -> *const c_char {
    meta(engine, |engine| engine.book().publisher.clone())
}

/// 标识符（`dc:identifier`，通常是 ISBN/UUID）。
#[no_mangle]
pub extern "C" fn eb_plain_identifier(engine: *mut EbEngine) -> *const c_char {
    meta(engine, |engine| engine.book().identifier.clone())
}

/// 出版日期（`dc:date`，原始字符串，不做格式解析）。
#[no_mangle]
pub extern "C" fn eb_plain_date(engine: *mut EbEngine) -> *const c_char {
    meta(engine, |engine| engine.book().date.clone())
}

/// 简介（`dc:description`，可能含原始空白）。
#[no_mangle]
pub extern "C" fn eb_plain_description(engine: *mut EbEngine) -> *const c_char {
    meta(engine, |engine| engine.book().description.clone())
}

/// 封面在归档内的路径（`""` 没有）。图片本身用 `eb_plain_cover_write`。
#[no_mangle]
pub extern "C" fn eb_plain_cover_href(engine: *mut EbEngine) -> *const c_char {
    meta(engine, |engine| engine.book().cover_href.clone())
}

/// 封面只解压一次：MIME、长度、写入共用同一份字节。
fn cover_data(engine: *mut EbEngine) -> Option<(Arc<Vec<u8>>, String)> {
    if engine.is_null() {
        return None;
    }
    let handle = unsafe { &*engine };
    {
        let extras = handle
            .extras
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match &extras.cover {
            CoverState::Unknown => {}
            CoverState::None => return None,
            CoverState::Some(bytes, mime) => return Some((Arc::clone(bytes), mime.clone())),
        }
    }
    let loaded = with_engine(engine, |core| core.cover()).flatten();
    let mut extras = handle
        .extras
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    extras.cover = match loaded {
        Some((bytes, mime)) => CoverState::Some(Arc::new(bytes), mime),
        None => CoverState::None,
    };
    match &extras.cover {
        CoverState::Some(bytes, mime) => Some((Arc::clone(bytes), mime.clone())),
        _ => None,
    }
}

/// 封面的 MIME（`image/png`、`image/jpeg`；`""` 没有封面）。
#[no_mangle]
pub extern "C" fn eb_plain_cover_mime(engine: *mut EbEngine) -> *const c_char {
    let mime = cover_data(engine).map(|(_, mime)| mime);
    intern(engine, mime.as_deref().unwrap_or(""))
}

/// 封面字节数（0 没有封面）：宿主可据此决定要不要先缓存。
#[no_mangle]
pub extern "C" fn eb_plain_cover_len(engine: *mut EbEngine) -> usize {
    cover_data(engine).map_or(0, |(bytes, _)| bytes.len())
}

/// 把封面图片的原始字节写到 `path`（PNG/JPEG，扩展名由 `eb_plain_cover_mime` 定）。
/// 0 成功；-1 没有封面（或句柄无效）；-3 写文件失败。
#[no_mangle]
pub extern "C" fn eb_plain_cover_write(engine: *mut EbEngine, path: *const c_char) -> i32 {
    guard(|| {
        let Some(path) = c_path(path) else {
            crate::set_last_error("封面路径为空");
            return -1;
        };
        let Some((bytes, _)) = cover_data(engine) else {
            crate::set_last_error("这本书没有封面");
            return -1;
        };
        if let Err(error) = std::fs::write(&path, bytes.as_slice()) {
            crate::set_last_error(format!("{path}: {error}"));
            return -3;
        }
        0
    })
}

/// 阅读顺序（spine）的项数。
#[no_mangle]
pub extern "C" fn eb_plain_spine_count(engine: *mut EbEngine) -> u32 {
    with_engine(engine, |engine| engine.book().spine.len() as u32).unwrap_or(0)
}

/// spine 第 `index` 项的 href（归档内路径）。
#[no_mangle]
pub extern "C" fn eb_plain_spine_href(engine: *mut EbEngine, index: u32) -> *const c_char {
    spine_field(engine, index, |item| &item.href)
}

/// spine 第 `index` 项的 id（manifest 里的 id，宿主做锚点时常需要）。
#[no_mangle]
pub extern "C" fn eb_plain_spine_id(engine: *mut EbEngine, index: u32) -> *const c_char {
    spine_field(engine, index, |item| &item.id)
}

/// spine 第 `index` 项的 MIME（`application/xhtml+xml`、`text/plain` 等）。
#[no_mangle]
pub extern "C" fn eb_plain_spine_media_type(engine: *mut EbEngine, index: u32) -> *const c_char {
    spine_field(engine, index, |item| &item.media_type)
}

/// spine 第 `index` 项是否在阅读顺序里（1 是，0 不是/没有这一项）。
#[no_mangle]
pub extern "C" fn eb_plain_spine_linear(engine: *mut EbEngine, index: u32) -> i32 {
    with_engine(engine, |engine| {
        engine
            .book()
            .spine
            .get(index as usize)
            .map_or(0, |item| i32::from(item.linear))
    })
    .unwrap_or(0)
}

/// spine 项的公共路径：取一个字段并放进字符串池；越界给空串，不是 null。
fn spine_field(
    engine: *mut EbEngine,
    index: u32,
    pick: impl FnOnce(&ebook_format::SpineItem) -> &str,
) -> *const c_char {
    let value = with_engine(engine, |core| {
        core.book()
            .spine
            .get(index as usize)
            .map(|item| pick(item).to_string())
    })
    .flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

/// 目录项数。
#[no_mangle]
pub extern "C" fn eb_plain_toc_count(engine: *mut EbEngine) -> u32 {
    with_engine(engine, |engine| engine.toc().len() as u32).unwrap_or(0)
}

/// 目录项的标题。
#[no_mangle]
pub extern "C" fn eb_plain_toc_title(engine: *mut EbEngine, index: u32) -> *const c_char {
    let value = with_engine(engine, |core| {
        core.toc()
            .get(index as usize)
            .map(|entry| entry.label.clone())
    })
    .flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

/// 目录项落在哪一项 spine 上（-1：不在阅读顺序里）。
#[no_mangle]
pub extern "C" fn eb_plain_toc_spine(engine: *mut EbEngine, index: u32) -> i32 {
    with_engine(engine, |engine| {
        engine
            .toc()
            .get(index as usize)
            .map_or(-1, |entry| entry.spine as i32)
    })
    .unwrap_or(-1)
}

/// 目录项的层级（0 起算）。
#[no_mangle]
pub extern "C" fn eb_plain_toc_depth(engine: *mut EbEngine, index: u32) -> u32 {
    with_engine(engine, |engine| {
        engine
            .toc()
            .get(index as usize)
            .map_or(0, |entry| entry.depth as u32)
    })
    .unwrap_or(0)
}

/// 目录项的 href（归档内路径，不含 fragment）。
#[no_mangle]
pub extern "C" fn eb_plain_toc_href(engine: *mut EbEngine, index: u32) -> *const c_char {
    let value = with_engine(engine, |core| {
        core.toc()
            .get(index as usize)
            .map(|entry| entry.href.clone())
    })
    .flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

/// 目录项的 fragment（不带 `#`；`""` 没有）。
#[no_mangle]
pub extern "C" fn eb_plain_toc_fragment(engine: *mut EbEngine, index: u32) -> *const c_char {
    let value = with_engine(engine, |core| {
        core.toc()
            .get(index as usize)
            .and_then(|entry| entry.fragment.clone())
    })
    .flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

/// 注册一份字体（TTF/OTF/TTC 的第一个面）。返回字体 id（>=0），负数失败。
///
/// 排版前必须至少注册一个：没有字体时量出来的行是空的，位图上没有字。
///
/// # Safety
/// `bytes` 必须可读 `len` 字节。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_register_font(
    engine: *mut EbEngine,
    bytes: *const u8,
    len: usize,
) -> i32 {
    guard(|| {
        if bytes.is_null() || len == 0 {
            crate::set_last_error("字体数据为空");
            return -1;
        }
        let data = std::slice::from_raw_parts(bytes, len).to_vec();
        match with_engine(engine, |engine| engine.register_font(data)) {
            Some(Ok(font)) => font.0 as i32,
            Some(Err(message)) => {
                crate::set_last_error(message);
                -2
            }
            None => -1,
        }
    })
}

/// 注册字体集合（TTC/OTC）里的第 `index` 个面，先注册整份文件。
#[no_mangle]
pub extern "C" fn eb_plain_register_font_face(engine: *mut EbEngine, index: u32) -> i32 {
    guard(
        || match with_engine(engine, |engine| engine.register_font_face(index as usize)) {
            Some(Ok(font)) => font.0 as i32,
            Some(Err(message)) => {
                crate::set_last_error(message);
                -2
            }
            None => -1,
        },
    )
}

/// 已注册的字体数。
#[no_mangle]
pub extern "C" fn eb_plain_font_count(engine: *mut EbEngine) -> u32 {
    with_engine(engine, |engine| engine.font_count()).unwrap_or(0)
}

// ---------------------------------------------------------------- 连续滚动

pub(crate) fn layout_options<'a>(options: *const EbLayoutOptions) -> Option<&'a EbLayoutOptions> {
    if options.is_null() {
        crate::set_last_error("layout options 为空");
        return None;
    }
    let options = unsafe { &*options };
    if options.version != EB_LAYOUT_OPTIONS_VERSION
        || options.size < core::mem::size_of::<EbLayoutOptions>() as u32
    {
        crate::set_last_error("layout options 版本或大小不匹配");
        return None;
    }
    Some(options)
}

fn style_of(options: &EbLayoutOptions) -> Style {
    Style {
        font_scale: options.font_scale,
        line_scale: options.line_scale,
        letter_px: options.letter_px,
        word_px: options.word_px,
        align: options.align,
        text_rules: options.text_rules,
        profile: options.profile,
    }
}

pub(crate) fn viewport_style(options: &EbLayoutOptions) -> (Viewport, Style) {
    let mut viewport = Viewport::new(options.width, options.height);
    viewport.insets = EdgesF {
        top: options.top,
        right: options.right,
        bottom: options.bottom,
        left: options.left,
    };
    (viewport, style_of(options))
}

/// 开始/重设 view：设置 viewport/style，建立全章高度估计。不排版任何章。
///
/// `options.width`/`height` 是**整框**，`top`/`right`/`bottom`/`left` 是
/// 这个框里的四边距；引擎自己扣掉上下边距得到正文高度。宿主不要先减高度。
///
/// 返回章节数（>=1）；-1 句柄/参数错，-2 空书。
///
/// # Safety
/// `options` 必须可读至少 `size` 字节。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_view_begin(
    engine: *mut EbEngine,
    options: *const EbLayoutOptions,
) -> i32 {
    guard(|| {
        let Some(options) = layout_options(options) else {
            return -1;
        };
        let (viewport, style) = viewport_style(options);
        match with_engine(engine, |core| core.view_begin(viewport, style)) {
            Some(Ok(count)) => count as i32,
            Some(Err(error)) => {
                crate::set_last_error(format!("{error:?}"));
                -2
            }
            None => -1,
        }
    })
}

/// 书的章节数（view 的章下标范围就是它）。
#[no_mangle]
pub extern "C" fn eb_plain_view_chapter_count(engine: *mut EbEngine) -> u32 {
    with_engine(engine, |core| core.chapter_count() as u32).unwrap_or(0)
}

/// 这次 view 的排版输入指纹：字号/行距/字距/词距/对齐/禁则/档案、视口宽高、
/// 四边距、字体集合（含内容摘要）。同一个输入永远给同一个串；任何一个输入
/// 变了串就变。宿主直接把它拼进页/带子的文件名，代替自己手写的 layoutTag。
///
/// 串存在句柄的字符串池里（和 `eb_plain_last_error` 一样只增不减），在
/// `eb_plain_close` 前一直有效。还没 `eb_plain_view_begin` 时是空串。
#[no_mangle]
pub extern "C" fn eb_plain_view_fingerprint(engine: *mut EbEngine) -> *const c_char {
    with_string(engine, |core| core.view_fingerprint())
}

/// 实测一章的内容高度。会排版这一章。
#[no_mangle]
pub extern "C" fn eb_plain_view_chapter(engine: *mut EbEngine, spine: u32) -> EbViewChapter {
    let none = EbViewChapter {
        ok: 0,
        spine,
        height: 0.0,
        estimated: 0,
    };
    with_engine(engine, |core| core.view_chapter(spine as usize))
        .and_then(Result::ok)
        .map_or(none, |chapter| EbViewChapter {
            ok: chapter.ok as i32,
            spine: chapter.spine,
            height: chapter.height,
            estimated: chapter.estimated as i32,
        })
}

/// 一章的估计高度；不排版。
#[no_mangle]
pub extern "C" fn eb_plain_view_estimate(engine: *mut EbEngine, spine: u32) -> EbViewChapter {
    let none = EbViewChapter {
        ok: 0,
        spine,
        height: 0.0,
        estimated: 1,
    };
    with_engine(engine, |core| core.view_estimate(spine as usize))
        .and_then(Result::ok)
        .map_or(none, |chapter| EbViewChapter {
            ok: chapter.ok as i32,
            spine: chapter.spine,
            height: chapter.height,
            estimated: chapter.estimated as i32,
        })
}

/// 全书估计总高（滚动条 contentSize）。不排整本书。
#[no_mangle]
pub extern "C" fn eb_plain_view_total_estimate(engine: *mut EbEngine) -> f32 {
    with_engine(engine, |core| core.view_total_estimate())
        .and_then(Result::ok)
        .unwrap_or(-1.0)
}

/// 位置 + 步进（点）→ 新位置。宿主做跟手滑动时用。
#[no_mangle]
pub extern "C" fn eb_plain_view_advance(
    engine: *mut EbEngine,
    pos: EbViewPos,
    dy: f32,
) -> EbViewPos {
    let none = EbViewPos {
        spine: u32::MAX,
        y: -1.0,
    };
    with_engine(engine, |core| {
        core.view_advance(
            ebook_reader::ViewPos {
                spine: pos.spine,
                y: pos.y,
            },
            dy,
        )
    })
    .and_then(Result::ok)
    .map_or(none, |pos| EbViewPos {
        spine: pos.spine,
        y: pos.y,
    })
}

/// 行号 → 位置（行盒顶边）。没有这一行时 `spine == UINT32_MAX`。
#[no_mangle]
pub extern "C" fn eb_plain_view_line(engine: *mut EbEngine, spine: u32, line: u32) -> EbViewPos {
    let none = EbViewPos {
        spine: u32::MAX,
        y: -1.0,
    };
    with_engine(engine, |core| core.view_line(spine as usize, line))
        .and_then(Result::ok)
        .flatten()
        .map_or(none, |pos| EbViewPos {
            spine: pos.spine,
            y: pos.y,
        })
}

/// `#fragment` 锚点 → 位置。没有这个锚点时 `spine == UINT32_MAX`。
///
/// # Safety
/// `fragment` 必须是 NUL 结尾的可读字符串。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_view_anchor(
    engine: *mut EbEngine,
    spine: u32,
    fragment: *const c_char,
) -> EbViewPos {
    let none = EbViewPos {
        spine: u32::MAX,
        y: -1.0,
    };
    let Some(fragment) = c_path(fragment) else {
        return none;
    };
    with_engine(engine, |core| core.view_anchor(spine as usize, &fragment))
        .and_then(Result::ok)
        .flatten()
        .map_or(none, |pos| EbViewPos {
            spine: pos.spine,
            y: pos.y,
        })
}

/// `#fragment` 锚点 → 行号；没有这个锚点或行时返回 -1。
///
/// # Safety
/// `fragment` 必须是 NUL 结尾的可读字符串。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_view_fragment_line(
    engine: *mut EbEngine,
    spine: u32,
    fragment: *const c_char,
) -> i32 {
    let Some(fragment) = c_path(fragment) else {
        return -1;
    };
    with_engine(engine, |core| {
        core.view_fragment_line(spine as usize, &fragment)
    })
    .and_then(Result::ok)
    .flatten()
    .map_or(-1, |line| line as i32)
}

/// 位置 + 视口内点 → 原文位置。
#[no_mangle]
pub extern "C" fn eb_plain_view_hit(
    engine: *mut EbEngine,
    pos: EbViewPos,
    x: f32,
    viewport_y: f32,
) -> EbViewHit {
    let none = EbViewHit {
        ok: 0,
        spine: u32::MAX,
        line: 0,
        byte: 0,
        y: -1.0,
        node: 0,
        offset: 0,
    };
    with_engine(engine, |core| {
        core.view_hit(
            ebook_reader::ViewPos {
                spine: pos.spine,
                y: pos.y,
            },
            x,
            viewport_y,
        )
    })
    .and_then(Result::ok)
    .flatten()
    .map_or(none, |hit| EbViewHit {
        ok: 1,
        spine: hit.spine,
        line: hit.line,
        byte: hit.byte,
        y: hit.y,
        node: hit.locator.node,
        offset: hit.locator.offset,
    })
}

/// 位置 + 视口内点 → 链接地址（`""` 没有）。分页与滚动共用。
#[no_mangle]
pub extern "C" fn eb_plain_view_link_at(
    engine: *mut EbEngine,
    pos: EbViewPos,
    x: f32,
    viewport_y: f32,
) -> *const c_char {
    let value = with_engine(engine, |core| {
        core.view_link_at(
            ebook_reader::ViewPos {
                spine: pos.spine,
                y: pos.y,
            },
            x,
            viewport_y,
        )
    })
    .and_then(Result::ok)
    .flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

/// 一章在统一视口里的页数；`0` 表示句柄无效或没有这一章。
#[no_mangle]
pub extern "C" fn eb_plain_view_page_count(engine: *mut EbEngine, spine: u32) -> u32 {
    with_engine(engine, |core| core.view_page_count(spine as usize))
        .and_then(Result::ok)
        .unwrap_or(0)
}

/// 一章里一页的元数据（`start` 是页顶在章内流坐标里的位置）。
#[no_mangle]
pub extern "C" fn eb_plain_view_page_info(
    engine: *mut EbEngine,
    spine: u32,
    page: u32,
) -> EbPageInfo {
    let none = EbPageInfo {
        ok: 0,
        count: 0,
        start: 0.0,
        width: 0.0,
        height: 0.0,
        progress: -1.0,
    };
    with_engine(engine, |core| core.view_page_info(spine as usize, page))
        .and_then(Result::ok)
        .flatten()
        .map_or(none, |item| EbPageInfo {
            ok: 1,
            count: item.count,
            start: item.start,
            width: item.width,
            height: item.height,
            progress: item.progress,
        })
}

/// 章内流坐标 `y` 落在哪一页。`y < 0` 当 0；`y >= 章高` 当最后一页；
/// 页边界（`y == start`）属于该页。无章/失败返回 `UINT32_MAX`。
#[no_mangle]
pub extern "C" fn eb_plain_view_page_at(engine: *mut EbEngine, spine: u32, y: f32) -> u32 {
    with_engine(engine, |core| core.view_page_at(spine as usize, y))
        .and_then(Result::ok)
        .flatten()
        .unwrap_or(u32::MAX)
}

/// 一章里一页的位图，格式同 `eb_plain_view_page_raw` 的说明。
#[no_mangle]
pub extern "C" fn eb_plain_view_page_raw(
    engine: *mut EbEngine,
    spine: u32,
    page: u32,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
    path: *const c_char,
) -> i32 {
    guard(|| {
        let Some(path) = c_path(path) else {
            crate::set_last_error("位图路径为空");
            return -1;
        };
        let bitmap = match with_engine(engine, |core| {
            core.view_bitmap(spine as usize, page, scale, ink, paper, bold)
        }) {
            Some(Ok(bitmap)) => bitmap,
            Some(Err(error)) => {
                crate::set_last_error(format!("{error:?}"));
                return -2;
            }
            None => return -1,
        };
        write_raw(&path, &bitmap)
    })
}

/// 一章一页的像素尺寸；`ok == 0` 表示没有这一页。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbPagePixels {
    pub ok: i32,
    pub width: u32,
    pub height: u32,
}

/// 不画像素，只算一页占多少设备像素。`EbPageInfo` 给的是内容盒，这里把
/// 四边距加回去，和 `eb_plain_view_page_into` 的缓冲尺寸完全一致。
#[no_mangle]
pub extern "C" fn eb_plain_view_page_size(
    engine: *mut EbEngine,
    spine: u32,
    page: u32,
    scale: f32,
) -> EbPagePixels {
    let none = EbPagePixels {
        ok: 0,
        width: 0,
        height: 0,
    };
    with_engine(engine, |core| core.view_page_info(spine as usize, page))
        .and_then(Result::ok)
        .flatten()
        .map_or(none, |info| {
            let scale = if scale.is_finite() && scale > 0.0 {
                scale.clamp(0.25, 4.0)
            } else {
                1.0
            };
            let width = (info.width + info.inset.left + info.inset.right) * scale;
            let height = (info.height + info.inset.top + info.inset.bottom) * scale;
            EbPagePixels {
                ok: 1,
                width: width.round().max(1.0) as u32,
                height: height.round().max(1.0) as u32,
            }
        })
}

/// 一章一页的 RGBA 直接写进宿主的缓冲。`out_len` 是容量；成功时
/// `out_width`/`out_height` 是像素尺寸。返回 0 好，-1 句柄，-2 画不出来，
/// -3 缓冲太小。
///
/// # Safety
/// `out` 必须可写至少 `out_len` 字节；`out_width`/`out_height` 可写。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_view_page_into(
    engine: *mut EbEngine,
    spine: u32,
    page: u32,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
    out: *mut u8,
    out_len: usize,
    out_width: *mut u32,
    out_height: *mut u32,
) -> i32 {
    guard(|| {
        if out.is_null() || out_width.is_null() || out_height.is_null() {
            crate::set_last_error("page buffer 为空");
            return -1;
        }
        let bitmap = match with_engine(engine, |core| {
            core.view_bitmap(spine as usize, page, scale, ink, paper, bold)
        }) {
            Some(Ok(bitmap)) => bitmap,
            Some(Err(error)) => {
                crate::set_last_error(format!("{error:?}"));
                return -2;
            }
            None => return -1,
        };
        if bitmap.rgba.len() > out_len {
            crate::set_last_error("page buffer 太小");
            return -3;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bitmap.rgba.as_ptr(), out, bitmap.rgba.len());
            *out_width = bitmap.width;
            *out_height = bitmap.height;
        }
        0
    })
}

/// 行号 + 行内字节 → 稳定 locator。`spine == UINT32_MAX` 表示没有。
#[no_mangle]
pub extern "C" fn eb_plain_view_locator(
    engine: *mut EbEngine,
    spine: u32,
    line: u32,
    byte: u32,
) -> EbLocator {
    let none = EbLocator {
        spine: u32::MAX,
        node: 0,
        offset: 0,
    };
    with_engine(engine, |core| core.view_locator(spine as usize, line, byte))
        .and_then(Result::ok)
        .flatten()
        .map_or(none, |locator| EbLocator {
            spine: locator.spine,
            node: locator.node,
            offset: locator.offset,
        })
}

/// 稳定 locator → 当前排版里的行/字节。`page == -1` 表示解不出。
#[no_mangle]
pub extern "C" fn eb_plain_view_locate(engine: *mut EbEngine, locator: EbLocator) -> EbLoc {
    let none = EbLoc {
        page: -1,
        line: 0,
        byte: 0,
        progress: -1.0,
    };
    let locator = ebook_reader::Locator {
        spine: locator.spine,
        node: locator.node,
        offset: locator.offset,
    };
    with_engine(engine, |core| {
        core.view_locate(locator.spine as usize, &locator)
    })
    .and_then(Result::ok)
    .flatten()
    .map_or(none, |location| EbLoc {
        page: location.page as i32,
        line: location.line,
        byte: location.byte,
        progress: -1.0,
    })
}

/// 两个行内位置 → 稳定区间。`ok == 0` 表示端点解不出。
#[no_mangle]
pub extern "C" fn eb_plain_view_locator_range(
    engine: *mut EbEngine,
    spine: u32,
    a: EbLoc,
    b: EbLoc,
) -> EbLocatorRange {
    let none = EbLocatorRange {
        ok: 0,
        start: EbLocator {
            spine: u32::MAX,
            node: 0,
            offset: 0,
        },
        end: EbLocator {
            spine: u32::MAX,
            node: 0,
            offset: 0,
        },
    };
    let location = |loc: EbLoc| ebook_reader::Location {
        page: 0,
        line: loc.line,
        byte: loc.byte,
    };
    with_engine(engine, |core| {
        core.view_locator_range(spine as usize, location(a), location(b))
    })
    .and_then(Result::ok)
    .flatten()
    .map_or(none, |range| EbLocatorRange {
        ok: 1,
        start: EbLocator {
            spine: range.start.spine,
            node: range.start.node,
            offset: range.start.offset,
        },
        end: EbLocator {
            spine: range.end.spine,
            node: range.end.node,
            offset: range.end.offset,
        },
    })
}

/// 一行的原文；没有这一行时返回空串。指针属于句柄字符串池。
#[no_mangle]
pub extern "C" fn eb_plain_view_line_text(
    engine: *mut EbEngine,
    spine: u32,
    line: u32,
) -> *const c_char {
    let value = with_engine(engine, |core| core.view_line_text(spine as usize, line))
        .and_then(Result::ok)
        .flatten();
    intern(engine, value.as_deref().unwrap_or(""))
}

/// 两个稳定 locator → 跨章选区快照。返回 NULL 表示端点越界、选区为空或
/// 句柄无效；快照用 `eb_plain_view_selection_free` 释放。
#[no_mangle]
pub extern "C" fn eb_plain_view_select(
    engine: *mut EbEngine,
    a: EbLocator,
    b: EbLocator,
) -> *mut EbViewSelection {
    guard_ptr(|| {
        let a = ebook_reader::Locator {
            spine: a.spine,
            node: a.node,
            offset: a.offset,
        };
        let b = ebook_reader::Locator {
            spine: b.spine,
            node: b.node,
            offset: b.offset,
        };
        let selection = with_engine(engine, |core| core.view_select(&a, &b));
        let Some(selection) = selection else {
            crate::set_last_error("句柄无效");
            return std::ptr::null_mut();
        };
        let selection = match selection {
            Ok(Some(selection)) => selection,
            Ok(None) => {
                crate::set_last_error("端点越界或选区为空");
                return std::ptr::null_mut();
            }
            Err(error) => {
                crate::set_last_error(format!("{error:?}"));
                return std::ptr::null_mut();
            }
        };
        if selection.segments.is_empty() {
            crate::set_last_error("选区为空");
            return std::ptr::null_mut();
        }
        let mut rects: Vec<EbViewSelectionRect> = Vec::new();
        for segment in &selection.segments {
            for rect in &segment.rects {
                rects.push(EbViewSelectionRect {
                    spine: segment.spine,
                    x: rect.rect.x,
                    y: rect.rect.y,
                    w: rect.rect.w,
                    h: rect.rect.h,
                });
            }
        }
        let rect_count = rects.len() as u32;
        let rects = Box::into_raw(rects.into_boxed_slice()) as *mut EbViewSelectionRect;
        let text = CString::new(selection.text.replace('\0', " "))
            .unwrap_or_default()
            .into_raw();
        let locator = |value: ebook_reader::Locator| EbLocator {
            spine: value.spine,
            node: value.node,
            offset: value.offset,
        };
        Box::into_raw(Box::new(EbViewSelection {
            ok: 1,
            start: locator(selection.start),
            end: locator(selection.end),
            rects,
            rect_count,
            text,
        }))
    })
}

/// 释放 `eb_plain_view_select` 返回的快照。
///
/// # Safety
/// `selection` 必须是 `eb_plain_view_select` 返回的指针，且只释放一次。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_view_selection_free(selection: *mut EbViewSelection) {
    if selection.is_null() {
        return;
    }
    let selection = Box::from_raw(selection);
    if !selection.text.is_null() {
        drop(CString::from_raw(selection.text));
    }
    if !selection.rects.is_null() {
        let rects =
            std::ptr::slice_from_raw_parts_mut(selection.rects, selection.rect_count as usize);
        drop(Box::from_raw(rects));
    }
}

/// 位置 → 全书进度 0..=1。这是**全书估计值**：依赖未量章的估计高度，只给
/// 进度条/滚动条；章内刻度用 `eb_plain_view_chapter_progress`。
#[no_mangle]
pub extern "C" fn eb_plain_view_progress(engine: *mut EbEngine, pos: EbViewPos) -> f32 {
    with_engine(engine, |core| {
        core.view_progress(ebook_reader::ViewPos {
            spine: pos.spine,
            y: pos.y,
        })
    })
    .and_then(Result::ok)
    .unwrap_or(-1.0)
}

/// 章内进度 0..=1：只依赖这一章的排版，别的章量没量、量得准不准都不影响。
/// 用于章内刻度/页内滚动条；全书进度用 `eb_plain_view_progress`（估计值）。
///
/// **只用于显示**，不是可持久化的位置：排版/字号/边距一变它就会变。宿主
/// 保存阅读位置仍然只存 locator。
#[no_mangle]
pub extern "C" fn eb_plain_view_chapter_progress(engine: *mut EbEngine, spine: u32, y: f32) -> f32 {
    with_engine(engine, |core| core.view_chapter_progress(spine as usize, y))
        .and_then(Result::ok)
        .unwrap_or(-1.0)
}

/// 画一屏 view，写成 `EQP1`。返回 0 成功，-1 句柄/路径错，-2 画不出来，
/// [`EB_VIEW_CANCELLED`](crate::EB_VIEW_CANCELLED) 被取消（未落盘）。
///
/// # Safety
/// `options` 必须可读至少 `size` 字节。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_view_tile(
    engine: *mut EbEngine,
    options: *const EbViewTileOptions,
    path: *const c_char,
) -> i32 {
    guard(|| {
        let Some(path) = c_path(path) else {
            crate::set_last_error("位图路径为空");
            return -1;
        };
        let Some(options) = view_tile_options(options) else {
            return -2;
        };
        let drawn = draw_view_tile(engine, options);
        match drawn {
            Some(Ok(Some(bitmap))) => write_raw(&path, &bitmap),
            Some(Ok(None)) => crate::EB_VIEW_CANCELLED,
            Some(Err(error)) => {
                crate::set_last_error(format!("{error:?}"));
                -2
            }
            None => -1,
        }
    })
}

/// 同上，但把 `EQP1` 字节交给宿主；用 `eb_free(ptr, *out_len)` 释放。
///
/// # Safety
/// `options` 必须可读至少 `size` 字节；`out_len` 必须可写。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub unsafe extern "C" fn eb_plain_view_tile_bytes(
    engine: *mut EbEngine,
    options: *const EbViewTileOptions,
    out_len: *mut usize,
) -> *mut u8 {
    if out_len.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { *out_len = 0 };
    let Some(options) = view_tile_options(options) else {
        return std::ptr::null_mut();
    };
    let Some(Ok(bitmap)) = draw_view_tile(engine, options) else {
        return std::ptr::null_mut();
    };
    let Some(bitmap) = bitmap else {
        return std::ptr::null_mut();
    };
    let (ptr, len) = crate::into_raw(raw_bytes(&bitmap));
    unsafe { *out_len = len };
    ptr
}

/// 预热这一块里的图片：解码进缓存，不画。返回这次真解了几张，-1 句柄/参数错。
///
/// 宿主用它把"图"从"字"里分出来：先 `skip_images` 画字（几毫秒），再在
/// 读者要走到之前把这几个位置的图先解掉（一张几十毫秒），走到时那块就只剩 blit。
#[no_mangle]
pub extern "C" fn eb_plain_view_prefetch(
    engine: *mut EbEngine,
    pos: EbViewPos,
    height: f32,
    scale: f32,
) -> i32 {
    guard(|| {
        let warmed = with_engine(engine, |core| {
            core.view_prefetch(
                ebook_reader::ViewPos {
                    spine: pos.spine,
                    y: pos.y,
                },
                height,
                scale,
            )
        });
        match warmed {
            Some(Ok(count)) => count as i32,
            Some(Err(error)) => {
                crate::set_last_error(format!("{error:?}"));
                -1
            }
            None => -1,
        }
    })
}

/// 画面换代：正在画的那一块在解下一张图之前停下。不取引擎锁。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn eb_plain_view_cancel(engine: *mut EbEngine) {
    if engine.is_null() {
        return;
    }
    // SAFETY: 句柄由 open/new_book 返回；cancel 只读这个原子计数，不取引擎锁。
    unsafe { &*engine }.cancel.fetch_add(1, Ordering::Relaxed);
}

fn view_tile_options<'a>(options: *const EbViewTileOptions) -> Option<&'a EbViewTileOptions> {
    if options.is_null() {
        crate::set_last_error("view tile options 为空");
        return None;
    }
    let options = unsafe { &*options };
    if options.version != EB_VIEW_TILE_OPTIONS_VERSION
        || options.size < core::mem::size_of::<EbViewTileOptions>() as u32
    {
        crate::set_last_error("view tile options 版本或大小不匹配");
        return None;
    }
    Some(options)
}

/// 把一屏画到内存位图；外层 `None` = 句柄为空，内层 `Ok(None)` = 被取消。
fn draw_view_tile(
    engine: *mut EbEngine,
    options: &EbViewTileOptions,
) -> Option<Result<Option<ebook_reader::Bitmap>, ebook_reader::EngineError>> {
    with_engine_cancellable(engine, |core, cancel| {
        core.view_tile_with(
            ebook_reader::ViewPos {
                spine: options.pos.spine,
                y: options.pos.y,
            },
            options.height,
            options.scale,
            options.ink,
            options.paper,
            options.bold,
            WindowOptions {
                skip_images: options.skip_images,
                cancel: Some(cancel),
            },
        )
    })
}

// ---------------------------------------------------------------- 连续滚动

/// `EQP1` 字节：`"EQP1" | u32 width | u32 height | RGBA8`。
fn eqp1_bytes(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + rgba.len());
    out.extend_from_slice(RAW_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(rgba);
    out
}

fn raw_bytes(bitmap: &ebook_reader::Bitmap) -> Vec<u8> {
    eqp1_bytes(bitmap.width, bitmap.height, &bitmap.rgba)
}

/// 一章的图片数量。配合 `eb_plain_view_image_info` 枚举，`image_id` 就是下标。
#[no_mangle]
pub extern "C" fn eb_plain_view_image_count(engine: *mut EbEngine, spine: u32) -> u32 {
    let count = with_engine(engine, |core| {
        core.view_images(spine as usize)
            .map(|images| images.len() as u32)
    })
    .and_then(Result::ok);
    count.unwrap_or(0)
}

/// 一章第 `index` 张图片的元数据。`ok == 0` 表示越界、没有这一章或没排版。
#[no_mangle]
pub extern "C" fn eb_plain_view_image_info(
    engine: *mut EbEngine,
    spine: u32,
    index: u32,
) -> EbImageInfo {
    let empty = empty_c_str();
    let Some((width, height, mime, src, alt)) = with_engine(engine, |core| {
        let images = core.view_images(spine as usize).ok()?;
        let image = images.get(index as usize)?;
        Some((
            image.size.map_or(0, |size| size.w.max(0.0) as u32),
            image.size.map_or(0, |size| size.h.max(0.0) as u32),
            image.mime.clone(),
            image.src.clone(),
            image.alt.clone(),
        ))
    })
    .flatten() else {
        return EbImageInfo {
            ok: 0,
            id: index,
            width: 0,
            height: 0,
            mime: empty,
            src: empty,
            alt: empty,
        };
    };
    EbImageInfo {
        ok: 1,
        id: index,
        width,
        height,
        mime: intern(engine, mime.as_deref().unwrap_or("")),
        src: intern(engine, src.as_deref().unwrap_or("")),
        alt: intern(engine, alt.as_deref().unwrap_or("")),
    }
}

/// 一章的一张图片按原分辨率写成 `EQP1` 字节。宿主用 `eb_free` 释放。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn eb_plain_view_image_full_bytes(
    engine: *mut EbEngine,
    spine: u32,
    image_id: u32,
    out_len: *mut usize,
) -> *mut u8 {
    if out_len.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { *out_len = 0 };
    let Some(image) = with_engine(engine, |core| {
        core.view_image_full(spine as usize, image_id as u16)
    })
    .and_then(Result::ok)
    .flatten() else {
        return std::ptr::null_mut();
    };
    let (ptr, len) = crate::into_raw(eqp1_bytes(image.w, image.h, &image.rgba));
    unsafe { *out_len = len };
    ptr
}

/// 当前后端的能力位。宿主据此决定显示哪些入口，不用猜。
#[no_mangle]
pub extern "C" fn eb_plain_capabilities(engine: *mut EbEngine) -> u32 {
    with_engine(engine, |core| {
        let mut caps = match core.format() {
            "epub" => EB_CAP_EPUB,
            "stream" => EB_CAP_STREAM,
            _ => EB_CAP_TXT,
        };
        if !core.book().images.is_empty() {
            caps |= EB_CAP_IMAGES;
        }
        if !core.book().fonts.is_empty() {
            caps |= EB_CAP_FONTS;
        }
        caps
    })
    .unwrap_or(0)
}

/// 把一章的一张图片按原分辨率写成 `EQP1`（`"EQP1" | u32 w | u32 h | RGBA8`）。
///
/// 页面渲染走降采样缓存；这条路径只给“点击查看原图”用，不改变页面。
/// 0 好，-1 图片不存在，-3 写失败。
#[no_mangle]
pub extern "C" fn eb_plain_view_image_full_write(
    engine: *mut EbEngine,
    spine: u32,
    image_id: u32,
    path: *const c_char,
) -> i32 {
    let Some(path) = c_path(path) else {
        return -3;
    };
    let Some(image) = with_engine(engine, |engine| {
        engine.view_image_full(spine as usize, image_id as u16)
    })
    .and_then(Result::ok)
    .flatten() else {
        return -1;
    };
    write_image_raw(&path, image.w, image.h, &image.rgba)
}

fn write_image_raw(path: &str, width: u32, height: u32, rgba: &[u8]) -> i32 {
    write_atomic(path, &eqp1_bytes(width, height, rgba))
}

/// 把字节写到同目录唯一临时文件再 rename：宿主用「文件存在」判断可用，
/// 不能让它读到只写了一半的 EQP1。
fn write_atomic(path: &str, bytes: &[u8]) -> i32 {
    let tmp = format!("{path}.{}.{}.part", temp_tag(), next_seq());
    let result = File::create(&tmp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(error) = result {
        let _ = std::fs::remove_file(&tmp);
        crate::set_last_error(format!("{path}: {error}"));
        return -3;
    }
    0
}

fn next_seq() -> u64 {
    use std::sync::atomic::AtomicU64;

    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// 临时文件名里的那个号。有进程号就用它；wasm 上没有进程
/// （`std::process::id()` 在那里 panic：“no pids on this platform”），
/// 而一个页面本来也只有一个进程，给 0 就够区分同一路径的并发写了。
fn temp_tag() -> u32 {
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::process::id()
    }
}

/// 把位图写成 EQP1 文件：先写同目录下的唯一临时文件，再 rename 成目标路径。
///
/// 宿主用「文件存在」判断瓦片可用，直接 File::create(path) 会让它读到只写了
/// 一半的位图（魔数与宽高对、像素不够），平台侧解码失败就是一屏纸色。
fn write_raw(path: &str, bitmap: &ebook_reader::Bitmap) -> i32 {
    write_atomic(path, &raw_bytes(bitmap))
}

// ---------------------------------------------------------------- 链接与上限

/// 在 `spine` 章的上下文里解析书内链接（href 可以是相对路径或 `#fragment`）。
///
/// `ok == 0` 表示解不出（外部链接也算解出：`external == 1`，`spine == -1`）。
/// `fragment` 直接放在返回值里，不带 `#`，指向句柄字符串池。
#[no_mangle]
pub extern "C" fn eb_plain_view_resolve_link(
    engine: *mut EbEngine,
    spine: u32,
    href: *const c_char,
) -> EbLink {
    let none = EbLink {
        ok: 0,
        spine: -1,
        external: 0,
        fragment: empty_c_str(),
    };
    let Some(href) = c_path(href) else {
        crate::set_last_error("链接为空");
        return none;
    };
    let resolved = with_engine(engine, |core| core.view_resolve_link(spine as usize, &href));
    let Some(resolved) = resolved else {
        return none;
    };
    let Some(target) = resolved.ok().flatten() else {
        crate::set_last_error("这本书里没有这个链接");
        return none;
    };
    EbLink {
        ok: 1,
        // 外部链接在 reader 里 `spine` 是 0（相对当前章起算没意义），
        // 标量面统一说 -1，宿主不必再判 `external` 才能用 `spine`。
        spine: if target.external || target.spine == ebook_format::TocEntry::NO_SPINE {
            -1
        } else {
            target.spine as i32
        },
        external: i32::from(target.external),
        fragment: intern(engine, target.fragment.as_deref().unwrap_or("")),
    }
}

/// 释放可再生的缓存：跨章 IR、断行缓存、图片 RGBA、字体位图。
///
/// 当前页 IR 保留，调用后仍可继续绘制；适合 iOS/Android 的内存警告。
/// 0 好，-1 句柄无效。
#[no_mangle]
pub extern "C" fn eb_plain_trim_memory(engine: *mut EbEngine) -> i32 {
    guard(
        || match with_engine(engine, |engine| engine.trim_memory()) {
            Some(()) => 0,
            None => -1,
        },
    )
}

/// 当前缓存占用的近似字节数；0 表示句柄无效或没有缓存。
#[no_mangle]
pub extern "C" fn eb_plain_memory_bytes(engine: *mut EbEngine) -> u64 {
    with_engine(engine, |engine| engine.memory_usage().total_bytes as u64).unwrap_or(0)
}

/// 资源上限：单页像素与书级图片缓存（解码后的 RGBA 字节数）。0 好，-1 句柄无效。
///
/// 默认 `4096×4096` / 24 MiB（见 `ebook_reader::Limits`）；手机自己知道内存时
/// 传小一点，比事后再抓 OOM 强。
#[no_mangle]
pub extern "C" fn eb_plain_set_limits(
    engine: *mut EbEngine,
    max_page_pixels: u64,
    image_cache_bytes: u64,
) -> i32 {
    guard(|| {
        let limits = ebook_reader::Limits {
            max_page_pixels,
            image_cache_bytes: image_cache_bytes.min(usize::MAX as u64) as usize,
        };
        match with_engine(engine, |engine| engine.set_limits(limits)) {
            Some(()) => 0,
            None => -1,
        }
    })
}
