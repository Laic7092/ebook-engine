//! C ABI：给 cgo / Swift / JNI 用的最小面。
//!
//! 头文件是 `include/ebook_abi.h`（`tests/header.rs` 保证它与这里的
//! `pub extern "C" fn` 及 `repr(C)` 结构逐一对得上）。
//!
//! 设计原则：
//! - **有状态但只关于书**：`eb_open` 返回一个不透明句柄，句柄内部是
//!   `Mutex<Engine>`；viewport/style 这类宿主设置不进 ABI，跟着请求走。
//! - **一条通用入口**：`eb_request` 收发 postcard 编码的 `Request`/`Response`。
//!   新增能力只改 `protocol.rs`，不用再往 C 面上加函数。
//! - **缓冲区归调用方**：`eb_request` 返回的指针必须用 `eb_free` 释放。
//! - **panic 不出边界**：所有入口都 `catch_unwind`，panic 变成 `Error` 响应，
//!   而不是让整个 App abort。这条依赖 native profile 里的 `panic = "unwind"`。

pub mod plain;
pub mod protocol;

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::AtomicU64;
use std::sync::{LazyLock, Mutex};

use ebook_reader::EdgesF;
use ebook_reader::{Engine, Limits, Location, SelectionRect as CoreRect, Style, Viewport};

use protocol::{
    Creator, FontFace, Insets, Link, Loc, Metadata, Page, Request, Response, Selection,
    SelectionRect, SpineItem, TocEntry,
};

/// `repr(C)` 结构体与函数签名的布局版本。
///
/// 改任何 `#[repr(C)]` 结构、返回值形状或既有函数参数就 +1；头文件里的
/// `EB_ABI_VERSION` 必须与之一致。宿主在启动时比对 `eb_abi_version()`，
/// 不一致就别调，而不是把字段读串。
///
/// 只加新函数、新枚举变体不算破坏（句柄、缓冲区契约不变），但结构体加字段
/// 一定算：C 是按偏移读的。
pub const ABI_VERSION: u32 = 5;

/// 一块 flow 画到一半，宿主换了代（`eb_plain_flow_cancel`）：没人要它了，
/// 不落盘。宿主不必当成错误，也不要重试同一块。
pub const EB_FLOW_CANCELLED: i32 = -3;

/// 不透明句柄。所有状态都挂在书上：书、返回字符串、封面缓存。
///
/// 字符串是**只增不减**的 arena：同一个字符串只分配一次，指针在 `eb_close`
/// 之前一直有效。这样宿主不需要“取完马上拷走”，也不会被另一本书的查询挤掉。
pub struct EbEngine {
    pub(crate) inner: Mutex<Engine>,
    pub(crate) strings: Mutex<StringArena>,
    pub(crate) extras: Mutex<plain::Extras>,
    /// 画面换代：宿主开始画别的一块时加一，正在画的那一块在解下一张图之前
    /// 退出（见 `eb_plain_flow_cancel`）。**不取引擎锁**：它的意义正是要能在
    /// 锁被别人握着的时候把它松开。
    pub(crate) cancel: AtomicU64,
}

impl EbEngine {
    fn new(engine: Engine) -> Self {
        Self {
            inner: Mutex::new(engine),
            strings: Mutex::new(StringArena::default()),
            extras: Mutex::new(plain::Extras::default()),
            cancel: AtomicU64::new(0),
        }
    }

    pub(crate) fn intern(&self, text: &str) -> *const c_char {
        let mut strings = self
            .strings
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        strings.intern(text)
    }
}

/// 句柄内的字符串池。`HashMap` 只移动 `CString` 结构体，不移动堆上的字节，
/// 所以已经返回的指针在扩容后仍然有效。
#[derive(Default)]
pub(crate) struct StringArena {
    strings: HashMap<String, CString>,
}

impl StringArena {
    pub(crate) fn intern(&mut self, text: &str) -> *const c_char {
        let clean = if text.contains('\0') {
            text.replace('\0', " ")
        } else {
            text.to_string()
        };
        if let Some(value) = self.strings.get(&clean) {
            return value.as_ptr();
        }
        let value = CString::new(clean.clone()).unwrap_or_default();
        let ptr = value.as_ptr();
        self.strings.insert(clean, value);
        ptr
    }
}

/// 最后一个错误的细节。只增不减：旧指针永远不失效，新错误也不会覆盖旧内存。
/// 仍然是进程级（`eb_open` 失败时还没有句柄），但并发下不再有 use-after-free。
struct ErrorLog {
    history: Vec<CString>,
    last: usize,
}

static LAST_ERROR: LazyLock<Mutex<ErrorLog>> = LazyLock::new(|| {
    Mutex::new(ErrorLog {
        history: vec![CString::default()],
        last: 0,
    })
});

pub(crate) fn set_last_error(message: impl AsRef<str>) {
    let text = message.as_ref().replace('\0', " ");
    let mut log = LAST_ERROR
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if log.history[log.last].as_bytes() == text.as_bytes() {
        return;
    }
    log.history.push(CString::new(text).unwrap_or_default());
    log.last = log.history.len() - 1;
}

/// 错误串的裸指针（含结尾 0）。历史只增不减，返回后一直有效。
pub(crate) fn last_error_ptr() -> *const c_char {
    let log = LAST_ERROR
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    log.history[log.last].as_ptr()
}

/// 同上，外加不含结尾 0 的长度，一次加锁取齐。
pub(crate) fn last_error_with_len() -> (*const c_char, usize) {
    let log = LAST_ERROR
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let value = &log.history[log.last];
    (value.as_ptr(), value.as_bytes().len())
}

// ---------------------------------------------------------------- 缓冲区

/// 分配 `len` 字节交给宿主写入请求。
#[no_mangle]
pub extern "C" fn eb_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    let boxed = vec![0u8; len].into_boxed_slice();
    Box::into_raw(boxed) as *mut u8
}

/// 释放 `eb_alloc` / `eb_request` 返回的缓冲区。
///
/// # Safety
/// `ptr` 必须来自本库的 `eb_alloc` 或 `eb_request`，且 `len` 与当初一致。
#[no_mangle]
pub unsafe extern "C" fn eb_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)));
}

pub(crate) fn into_raw(bytes: Vec<u8>) -> (*mut u8, usize) {
    if bytes.is_empty() {
        return (std::ptr::null_mut(), 0);
    }
    let len = bytes.len();
    let boxed = bytes.into_boxed_slice();
    (Box::into_raw(boxed) as *mut u8, len)
}

// ---------------------------------------------------------------- 生命周期

#[no_mangle]
pub extern "C" fn eb_version() -> *const c_char {
    // 静态、含结尾 0、进程生命周期内有效。
    const BYTES: &[u8] = concat!("ebook-abi ", env!("CARGO_PKG_VERSION"), "\0").as_bytes();
    BYTES.as_ptr() as *const c_char
}

/// 结构布局版本，见 [`ABI_VERSION`]。宿主应与头文件里的 `EB_ABI_VERSION` 比对。
#[no_mangle]
pub extern "C" fn eb_abi_version() -> u32 {
    ABI_VERSION
}

/// `repr(C)` 结构体的字节数，供宿主校验头文件与本库同源。`kind` 见头文件
/// （1..11）；未知返回 0。
#[no_mangle]
pub extern "C" fn eb_struct_size(kind: u32) -> usize {
    match kind {
        plain::EB_STRUCT_PAGE_INFO => std::mem::size_of::<plain::EbPageInfo>(),
        plain::EB_STRUCT_LOC => std::mem::size_of::<plain::EbLoc>(),
        plain::EB_STRUCT_SELECTION_RECT => std::mem::size_of::<plain::EbSelectionRect>(),
        plain::EB_STRUCT_LINK => std::mem::size_of::<plain::EbLink>(),
        plain::EB_STRUCT_FLOW_POS => std::mem::size_of::<plain::EbFlowPos>(),
        plain::EB_STRUCT_FLOW_CHAPTER => std::mem::size_of::<plain::EbFlowChapter>(),
        plain::EB_STRUCT_METADATA => std::mem::size_of::<plain::EbMetadata>(),
        plain::EB_STRUCT_IMAGE_INFO => std::mem::size_of::<plain::EbImageInfo>(),
        plain::EB_STRUCT_LAYOUT_OPTIONS => std::mem::size_of::<plain::EbLayoutOptions>(),
        plain::EB_STRUCT_FLOW_TILE_OPTIONS => std::mem::size_of::<plain::EbFlowTileOptions>(),
        plain::EB_STRUCT_SELECTION => std::mem::size_of::<plain::EbSelection>(),
        plain::EB_STRUCT_FLOW_HIT => std::mem::size_of::<plain::EbFlowHit>(),
        _ => 0,
    }
}

/// 打开一本书（EPUB 或文本，按魔数识别）。失败返回 null，细节见 `eb_last_error`。
///
/// # Safety
/// `bytes` 必须指向 `len` 字节可读内存；`name` 可以为 null。
#[no_mangle]
pub unsafe extern "C" fn eb_open(
    bytes: *const u8,
    len: usize,
    name: *const c_char,
) -> *mut EbEngine {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if bytes.is_null() || len == 0 {
            return Err("空的书籍数据".to_string());
        }
        let data = std::slice::from_raw_parts(bytes, len).to_vec();
        let name = if name.is_null() {
            String::new()
        } else {
            CStr::from_ptr(name).to_string_lossy().into_owned()
        };
        Engine::open(data, &name).map_err(|error| format!("{error:?}"))
    }));

    match result {
        Ok(Ok(engine)) => {
            set_last_error("");
            Box::into_raw(Box::new(EbEngine::new(engine)))
        }
        Ok(Err(message)) => {
            set_last_error(message);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("eb_open 内部 panic");
            std::ptr::null_mut()
        }
    }
}

/// 新建一本空书（流式章节）。与 `eb_open` 返回同一种句柄；失败返回 null。
///
/// 章节用 postcard `Request::AppendChapter` / `ReplaceChapter` 或标量面
/// `eb_plain_append_chapter` 推入。
///
/// # Safety
/// `title` 可以为 null；否则必须是 NUL 结尾的可读字符串。
#[no_mangle]
pub unsafe extern "C" fn eb_engine_new_book(title: *const c_char) -> *mut EbEngine {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let title = if title.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(title) }
                .to_string_lossy()
                .into_owned()
        };
        Engine::new_book(&title)
    }));
    match result {
        Ok(engine) => {
            set_last_error("");
            Box::into_raw(Box::new(EbEngine::new(engine)))
        }
        Err(_) => {
            set_last_error("eb_engine_new_book 内部 panic");
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `engine` 必须是 `eb_open` 的返回值，且只能关闭一次。
#[no_mangle]
pub unsafe extern "C" fn eb_close(engine: *mut EbEngine) {
    if engine.is_null() {
        return;
    }
    drop(Box::from_raw(engine));
}

/// 上次失败（`eb_open` 等拿不到 `Response` 的入口）的细节，UTF-8、不带结尾 0。
/// 空串表示没有错误。
///
/// `len` 由 C 调用方给出：本函数写它，调用方保证可写（clippy 只能看到裸指针）。
/// 错误串只增不减，返回后一直有效；不归调用方释放。
/// 需要 `C string` 的宿主用 `eb_plain_last_error`（同一块内存，带结尾 0）。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn eb_last_error(len: *mut usize) -> *const u8 {
    let (ptr, size) = last_error_with_len();
    if !len.is_null() {
        // 不含结尾 0：`size` 已经把 NUL 减掉了。
        unsafe { *len = size };
    }
    ptr as *const u8
}

// ---------------------------------------------------------------- 调用

/// 收一个 postcard `Request`，回一个 postcard `Response`。
///
/// 返回值用 `eb_free` 释放；`out_len` 为 0 时返回 null（只有请求本身解码失败
/// 才会发生，因为错误也会编码成 `Response::Error`）。
///
/// # Safety
/// `engine` 必须是 `eb_open` 的返回值；`req` 必须可读 `len` 字节；
/// `out_len` 不能为 null。
#[no_mangle]
pub unsafe extern "C" fn eb_request(
    engine: *mut EbEngine,
    req: *const u8,
    len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    if out_len.is_null() {
        return std::ptr::null_mut();
    }
    *out_len = 0;
    if engine.is_null() || (req.is_null() && len != 0) {
        return std::ptr::null_mut();
    }

    let response = catch_unwind(AssertUnwindSafe(|| {
        let bytes = if len == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(req, len)
        };
        let request: Request = match postcard::from_bytes(bytes) {
            Ok(request) => request,
            Err(error) => return Response::Error(format!("解码请求失败: {error}")),
        };
        let engine = &*engine;
        let mut guard = engine
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatch(&mut guard, request)
    }))
    .unwrap_or_else(|_| Response::Error("引擎内部 panic".to_string()));

    let encoded = postcard::to_allocvec(&response).unwrap_or_default();
    let (ptr, size) = into_raw(encoded);
    *out_len = size;
    ptr
}

fn dispatch(engine: &mut Engine, request: Request) -> Response {
    match request {
        Request::Layout {
            spine,
            viewport,
            style,
        } => {
            let viewport = viewport_core(viewport);
            let style = style_core(style);
            match engine.layout(spine as usize, viewport, style) {
                Ok(()) => Response::Pages(engine.pages().into_iter().map(page_wire).collect()),
                Err(error) => Response::Error(error.to_string()),
            }
        }
        Request::Bitmap {
            page,
            scale,
            ink,
            paper,
            bold,
        } => match engine.bitmap(page, scale, ink, paper, bold) {
            Ok(bitmap) => Response::Bitmap {
                width: bitmap.width,
                height: bitmap.height,
                rgba: bitmap.rgba,
            },
            Err(error) => Response::Error(error.to_string()),
        },
        Request::Hit { page, x, y } => Response::Hit(engine.hit(page, x, y).map(loc_wire)),
        Request::AnchorAt { page, x, y } => Response::Anchor(engine.anchor_at(page, x, y)),
        Request::Locate { anchor } => Response::Hit(engine.locate(&anchor).map(loc_wire)),
        Request::AnchorRange { a, b } => {
            Response::AnchorRange(engine.anchor_range(loc_core(a), loc_core(b)))
        }
        Request::Blocks => Response::Blocks(engine.blocks().to_vec()),
        Request::BlockWindow {
            spine,
            from,
            to,
            viewport,
            style,
        } => {
            let viewport = viewport_core(viewport);
            let style = style_core(style);
            match engine.layout_block_window(spine as usize, from, to, viewport, style) {
                Ok(()) => Response::Pages(engine.pages().into_iter().map(page_wire).collect()),
                Err(error) => Response::Error(error.to_string()),
            }
        }
        Request::LinkAt { page, x, y } => {
            Response::Link(engine.link_at(page, x, y).map(str::to_string))
        }
        Request::Selection { a, b } => Response::Selection(
            engine
                .selection(loc_core(a), loc_core(b))
                .map(|sel| Selection {
                    start: loc_wire(sel.start),
                    end: loc_wire(sel.end),
                    rects: sel.rects.iter().map(rect_wire).collect(),
                    text: sel.text,
                }),
        ),
        Request::Progress { loc } => Response::Progress(engine.progress(loc_core(loc))),
        Request::FragmentLine { fragment } => Response::Line(engine.fragment_line(&fragment)),
        Request::ResolveLink { href } => {
            Response::Target(engine.resolve_link(&href).map(|link| Link {
                spine: link.spine as i32,
                fragment: link.fragment,
                external: link.external,
            }))
        }
        Request::FlowBegin { viewport, style } => {
            let viewport = viewport_core(viewport);
            let style = style_core(style);
            match engine.flow_begin(viewport, style) {
                // 不在这里量全书：估计表立即可用，滚到哪章再实测哪章。
                Ok(_) => match engine.flow_chapters_estimated() {
                    Ok(chapters) => Response::FlowChapters(
                        chapters.into_iter().map(flow_chapter_wire).collect(),
                    ),
                    Err(error) => Response::Error(error.to_string()),
                },
                Err(error) => Response::Error(error.to_string()),
            }
        }
        Request::FlowChapters => match engine.flow_chapters() {
            Ok(chapters) => {
                Response::FlowChapters(chapters.into_iter().map(flow_chapter_wire).collect())
            }
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowChaptersEstimated => match engine.flow_chapters_estimated() {
            Ok(chapters) => {
                Response::FlowChapters(chapters.into_iter().map(flow_chapter_wire).collect())
            }
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowMetrics => match engine.flow_metrics() {
            Ok(metrics) => Response::FlowMetrics(protocol::FlowMetrics {
                total_estimate: metrics.total_estimate,
                measured: metrics.measured,
                count: metrics.count,
            }),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowIndexExport => match engine.flow_index_export() {
            Ok(bytes) => Response::Index(bytes),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowIndexImport { bytes } => match engine.flow_index_import(&bytes) {
            Ok(imported) => Response::Flag(imported),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowChapter { index } => match engine.flow_chapter(index as usize) {
            Ok(chapter) => Response::FlowChapter(Some(flow_chapter_wire(chapter))),
            Err(ebook_reader::EngineError::ChapterOutOfRange(_)) => Response::FlowChapter(None),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowEstimate { index } => match engine.flow_estimate(index as usize) {
            Ok(chapter) => Response::FlowChapter(Some(flow_chapter_wire(chapter))),
            Err(ebook_reader::EngineError::ChapterOutOfRange(_)) => Response::FlowChapter(None),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowTotalEstimate => match engine.flow_total_estimate() {
            Ok(height) => Response::Number(height),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowAdvance { pos, dy } => match engine.flow_advance(flow_pos_core(pos), dy) {
            Ok(pos) => Response::FlowPosition(Some(flow_pos_wire(pos))),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowTile {
            pos,
            height,
            scale,
            ink,
            paper,
            bold,
            skip_images,
        } => match engine.flow_tile_with(
            flow_pos_core(pos),
            height,
            scale,
            ink,
            paper,
            bold,
            ebook_reader::WindowOptions {
                skip_images,
                cancel: None,
            },
        ) {
            Ok(Some(bitmap)) => Response::Bitmap {
                width: bitmap.width,
                height: bitmap.height,
                rgba: bitmap.rgba,
            },
            Ok(None) => Response::Error(String::from("flow tile cancelled")),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowHit { pos, x, y } => match engine.flow_hit(flow_pos_core(pos), x, y) {
            Ok(hit) => Response::FlowHit(hit.map(flow_hit_wire)),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowLine { spine, line } => match engine.flow_line(spine as usize, line) {
            Ok(pos) => Response::FlowPosition(pos.map(flow_pos_wire)),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::FlowAnchor { spine, fragment } => {
            match engine.flow_anchor(spine as usize, &fragment) {
                Ok(pos) => Response::FlowPosition(pos.map(flow_pos_wire)),
                Err(error) => Response::Error(error.to_string()),
            }
        }
        Request::FlowProgress { pos } => match engine.flow_progress(flow_pos_core(pos)) {
            Ok(progress) => Response::Number(progress),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::AppendChapter { title, text } => match engine.append_chapter(&title, &text) {
            Ok(count) => Response::Count(count as u32),
            Err(error) => Response::Error(error.to_string()),
        },
        Request::ReplaceChapter { spine, title, text } => {
            match engine.replace_chapter(spine as usize, &title, &text) {
                Ok(()) => Response::Ok,
                Err(error) => Response::Error(error.to_string()),
            }
        }
        Request::ClearChapters => match engine.clear_chapters() {
            Ok(()) => Response::Ok,
            Err(error) => Response::Error(error.to_string()),
        },
        Request::ChapterRev { spine } => {
            Response::Rev(engine.chapter_rev(spine as usize).unwrap_or(0))
        }
        Request::RegisterFont { bytes } => match engine.register_font(bytes) {
            Ok(id) => Response::Font(id.0 as u32),
            Err(message) => Response::Error(message),
        },
        Request::RegisterFontFace { index } => match engine.register_font_face(index as usize) {
            Ok(id) => Response::Font(id.0 as u32),
            Err(message) => Response::Error(message),
        },
        Request::Search { query, limit } => {
            let results = engine.search(&query, limit);
            Response::Search(protocol::SearchResults {
                hits: results
                    .hits
                    .into_iter()
                    .map(|hit| protocol::SearchHit {
                        spine: hit.spine as u32,
                        node: hit.range.start.node,
                        offset: hit.range.start.offset,
                        end: hit.range.end.offset,
                        chapter: hit.chapter,
                        before: hit.before,
                        text: hit.text,
                        after: hit.after,
                        ellipsis_before: hit.ellipsis_before,
                        ellipsis_after: hit.ellipsis_after,
                    })
                    .collect(),
                truncated: results.truncated,
                scanned: results.scanned,
                skipped: results.skipped,
            })
        }
        Request::BaseFontSize => Response::Number(engine.base_font_size()),
        Request::Metadata => Response::Metadata(metadata_wire(engine)),
        Request::Spine => Response::Spine(spine_wire(engine)),
        Request::Fonts => Response::Fonts(fonts_wire(engine)),
        Request::Toc => Response::Toc(engine.toc().iter().map(toc_wire).collect()),
        Request::Pages => {
            // 排版结果没变时，宿主随时可以重新要页列表（例如换了窗口大小前的兜底）。
            Response::Pages(engine.pages().into_iter().map(page_wire).collect())
        }
        Request::Limits {
            max_page_pixels,
            image_cache_bytes,
        } => {
            engine.set_limits(Limits {
                max_page_pixels,
                image_cache_bytes: image_cache_bytes as usize,
            });
            Response::Ok
        }
        Request::Ping => Response::Pong,
    }
}

fn viewport_core(viewport: protocol::Viewport) -> Viewport {
    Viewport {
        width: viewport.width,
        height: viewport.height,
        insets: EdgesF {
            top: viewport.insets.top,
            right: viewport.insets.right,
            bottom: viewport.insets.bottom,
            left: viewport.insets.left,
        },
    }
}

fn style_core(style: protocol::Style) -> Style {
    Style {
        font_scale: style.font_scale,
        line_scale: style.line_scale,
        letter_px: style.letter_px,
        word_px: style.word_px,
        align: style.align,
        // postcard 面还没有这两个字段：那是另一条线格式，加字段要升它的版本。
        text_rules: 0,
        profile: 0,
    }
}

fn flow_chapter_wire(chapter: ebook_reader::FlowChapter) -> protocol::FlowChapter {
    protocol::FlowChapter {
        spine: chapter.spine,
        height: chapter.height,
        ok: chapter.ok,
        estimated: chapter.estimated,
    }
}

fn flow_pos_core(pos: protocol::FlowPos) -> ebook_reader::FlowPos {
    ebook_reader::FlowPos {
        spine: pos.spine,
        y: pos.y,
    }
}

fn flow_pos_wire(pos: ebook_reader::FlowPos) -> protocol::FlowPos {
    protocol::FlowPos {
        spine: pos.spine,
        y: pos.y,
    }
}

fn flow_hit_wire(hit: ebook_reader::FlowHit) -> protocol::FlowHit {
    protocol::FlowHit {
        spine: hit.spine,
        line: hit.line,
        byte: hit.byte,
        y: hit.y,
    }
}

fn loc_core(loc: Loc) -> Location {
    Location {
        page: loc.page,
        line: loc.line,
        byte: loc.byte,
    }
}

fn loc_wire(loc: Location) -> Loc {
    Loc {
        page: loc.page,
        line: loc.line,
        byte: loc.byte,
    }
}

fn page_wire(page: ebook_reader::PageBox) -> Page {
    Page {
        index: page.index,
        width: page.width,
        height: page.height,
        insets: Insets {
            top: page.inset.top,
            right: page.inset.right,
            bottom: page.inset.bottom,
            left: page.inset.left,
        },
        line_from: page.line_from,
        line_len: page.line_len,
        progress: page.progress,
    }
}

fn rect_wire(rect: &CoreRect) -> SelectionRect {
    SelectionRect {
        page: rect.page,
        x: rect.rect.x,
        y: rect.rect.y,
        w: rect.rect.w,
        h: rect.rect.h,
    }
}

fn toc_wire(entry: &ebook_reader::TocEntry) -> TocEntry {
    TocEntry {
        label: entry.label.clone(),
        spine: if entry.spine == ebook_reader::TocEntry::NO_SPINE {
            -1
        } else {
            entry.spine as i32
        },
        fragment: entry.fragment.clone(),
        depth: entry.depth,
    }
}

fn metadata_wire(engine: &Engine) -> Metadata {
    let book = engine.book();
    Metadata {
        title: book.title.clone(),
        language: book.lang.clone(),
        creator: book.creator.clone(),
        creators: book
            .creators
            .iter()
            .map(|creator| Creator {
                name: creator.name.clone(),
                role: creator.role.clone(),
                file_as: creator.file_as.clone(),
            })
            .collect(),
        publisher: book.publisher.clone(),
        identifier: book.identifier.clone(),
        date: book.date.clone(),
        description: book.description.clone(),
        cover: book.cover_href.clone(),
    }
}

fn spine_wire(engine: &Engine) -> Vec<SpineItem> {
    engine
        .book()
        .spine
        .iter()
        .enumerate()
        .map(|(index, item)| SpineItem {
            index: index as u32,
            id: item.id.clone(),
            href: item.href.clone(),
            media_type: item.media_type.clone(),
            linear: item.linear,
        })
        .collect()
}

fn fonts_wire(engine: &Engine) -> Vec<FontFace> {
    engine
        .book()
        .fonts()
        .iter()
        .map(|face| FontFace {
            family: face.family.clone(),
            weight: face.weight,
            href: face.href.clone(),
        })
        .collect()
}
