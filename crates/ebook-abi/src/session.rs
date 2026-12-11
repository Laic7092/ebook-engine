//! 窗口会话的 C 面：列、滚动和帧。
//!
//! `EbSession` 只持有列/帧状态，不拥有书；每个调用把 `EbEngine *` 一起传进来。
//! 这样宿主仍然只有一个引擎句柄，会话是它旁边的一层，不需要把 `Engine`
//! 从 `EbEngine` 里搬走。
//!
//! 帧里的 `rgba` 指向会话缓存中的像素，**只在这一帧被 free 之前有效**。宿主
//! 要么当场画掉，要么自己拷走；下一次 `eb_plain_session_frame` 之后旧指针
//! 不再可靠。

#![allow(clippy::missing_safety_doc)]

use std::sync::{Arc, Mutex};

use ebook_reader::{Bitmap, FrameOptions, FrameTile, ViewPos, ViewSession};

use crate::plain::{guard, guard_ptr, layout_options, viewport_style, with_engine};
use crate::EbEngine;

/// 一帧里的一块瓦片。`rgba` 是 `width * height * 4` 字节，RGBA8。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EbSessionTile {
    /// 像素身份；换主题/字号/视口/正文后变。宿主用它判断“这块我拷过没有”。
    pub key: u64,
    pub spine: u32,
    /// 像素宽。
    pub width: u32,
    /// 像素高。
    pub height: u32,
    /// 章内坐标。
    pub y: f32,
    /// 列坐标。
    pub top: f32,
    /// 点高（`top + points_height` 是下一块的列坐标）。
    pub points_height: f32,
    pub rgba: *const u8,
    pub len: usize,
}

/// 一帧：视口顶边、列总高、瓦片数组。由 `eb_plain_session_frame` 分配，
/// 用完 `eb_plain_session_frame_free`。
#[repr(C)]
pub struct EbSessionFrame {
    pub offset: f32,
    pub content_height: f32,
    pub viewport_height: f32,
    pub generation: u64,
    pub revision: u64,
    pub tile_count: u32,
    pub tiles: *const EbSessionTile,
}

#[repr(C)]
struct FrameOwner {
    meta: EbSessionFrame,
    tiles: Box<[EbSessionTile]>,
    /// 让 `tiles[*].rgba` 指向的像素活到 free。
    pixels: Vec<Arc<Bitmap>>,
}

/// 不透明会话句柄。
pub struct EbSession {
    inner: Mutex<ViewSession>,
}

/// 建立一个窗口。`options` 的视口/样式在这里记下，第一次 open/frame 才
/// 调 `view_begin`。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_new(
    options: *const crate::plain::EbLayoutOptions,
) -> *mut EbSession {
    guard_ptr(|| {
        let Some(options) = layout_options(options) else {
            return std::ptr::null_mut();
        };
        let (viewport, style) = viewport_style(options);
        Box::into_raw(Box::new(EbSession {
            inner: Mutex::new(ViewSession::new(viewport, style)),
        }))
    })
}

/// 释放会话。不能和正在用它的调用并发。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_free(session: *mut EbSession) {
    if !session.is_null() {
        drop(Box::from_raw(session));
    }
}

fn with_session<T>(session: *mut EbSession, f: impl FnOnce(&mut ViewSession) -> T) -> Option<T> {
    if session.is_null() {
        return None;
    }
    let session = unsafe { &*session };
    let mut view = session
        .inner
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    Some(f(&mut view))
}

fn with_session_engine<T>(
    session: *mut EbSession,
    engine: *mut EbEngine,
    f: impl FnOnce(&mut ViewSession, &mut ebook_reader::Engine) -> T,
) -> Option<T> {
    if session.is_null() || engine.is_null() {
        return None;
    }
    let session = unsafe { &*session };
    let mut view = session
        .inner
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    with_engine(engine, |core| f(&mut view, core))
}

fn report(error: &ebook_reader::EngineError) -> i32 {
    crate::set_last_error(format!("{error:?}"));
    -1
}

/// 重开一列，把 `pos` 放在视口顶边。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_open(
    session: *mut EbSession,
    engine: *mut EbEngine,
    pos: crate::plain::EbViewPos,
) -> i32 {
    guard(|| {
        let result = with_session_engine(session, engine, |view, core| {
            view.open(
                core,
                ViewPos {
                    spine: pos.spine,
                    y: pos.y,
                },
            )
        });
        match result {
            Some(Ok(())) => 0,
            Some(Err(error)) => report(&error),
            None => -1,
        }
    })
}

/// 滚动到列坐标 `offset`。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_scroll_to(
    session: *mut EbSession,
    engine: *mut EbEngine,
    offset: f32,
) -> i32 {
    guard(|| {
        match with_session_engine(session, engine, |view, core| {
            view.scroll_to_offset(core, offset)
        }) {
            Some(Ok(())) => 0,
            Some(Err(error)) => report(&error),
            None => -1,
        }
    })
}

/// 手势增量（点）。向下为正。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_scroll_by(
    session: *mut EbSession,
    engine: *mut EbEngine,
    dy: f32,
) -> i32 {
    guard(
        || match with_session_engine(session, engine, |view, core| view.scroll_by(core, dy)) {
            Some(Ok(())) => 0,
            Some(Err(error)) => report(&error),
            None => -1,
        },
    )
}

/// 引擎里的正文变了：清像素和列，按当前位置重开。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_content_changed(
    session: *mut EbSession,
    engine: *mut EbEngine,
) -> i32 {
    guard(
        || match with_session_engine(session, engine, |view, core| view.content_changed(core)) {
            Some(Ok(())) => 0,
            Some(Err(error)) => report(&error),
            None => -1,
        },
    )
}

/// 换视口/样式；当前位置按同一段文字翻译过去。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_set_view(
    session: *mut EbSession,
    engine: *mut EbEngine,
    options: *const crate::plain::EbLayoutOptions,
) -> i32 {
    guard(|| {
        let Some(options) = layout_options(options) else {
            return -1;
        };
        let (viewport, style) = viewport_style(options);
        match with_session_engine(session, engine, |view, core| {
            view.set_view(core, viewport, style)
        }) {
            Some(Ok(())) => 0,
            Some(Err(error)) => report(&error),
            None => -1,
        }
    })
}

/// 换主题。`ink == 0` 不修正墨色，`paper == 0` 白纸。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_set_theme(
    session: *mut EbSession,
    ink: u32,
    paper: u32,
    bold: bool,
) -> i32 {
    guard(
        || match with_session(session, |view| view.set_theme(ink, paper, bold)) {
            Some(()) => 0,
            None => -1,
        },
    )
}

/// 设备像素比。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_set_scale(session: *mut EbSession, scale: f32) -> i32 {
    guard(
        || match with_session(session, |view| view.set_scale(scale)) {
            Some(()) => 0,
            None => -1,
        },
    )
}

/// 一块瓦片的目标高度（点）。默认约屏高三分之一，128..256。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_set_tile_height(
    session: *mut EbSession,
    height: f32,
) -> i32 {
    guard(
        || match with_session(session, |view| view.set_tile_height(height)) {
            Some(()) => 0,
            None => -1,
        },
    )
}

/// 会话缓存的字节上限。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_set_cache_limit(
    session: *mut EbSession,
    bytes: usize,
) -> i32 {
    guard(
        || match with_session(session, |view| view.set_cache_limit(bytes)) {
            Some(()) => 0,
            None => -1,
        },
    )
}

/// 当前视口顶边的章内位置；没有位置时 `spine` 是 `UINT32_MAX`。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_position(
    session: *mut EbSession,
) -> crate::plain::EbViewPos {
    let none = crate::plain::EbViewPos {
        spine: u32::MAX,
        y: 0.0,
    };
    with_session(session, |view| view.position())
        .flatten()
        .map_or(none, |pos| crate::plain::EbViewPos {
            spine: pos.spine,
            y: pos.y,
        })
}

#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_offset(session: *mut EbSession) -> f32 {
    with_session(session, |view| view.offset()).unwrap_or(0.0)
}

#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_content_height(session: *mut EbSession) -> f32 {
    with_session(session, |view| view.content_height()).unwrap_or(0.0)
}

#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_viewport_height(session: *mut EbSession) -> f32 {
    with_session(session, |view| view.viewport_height()).unwrap_or(0.0)
}

/// 一章在已挂载列里的顶边；没挂载返回 -1。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_chapter_top(session: *mut EbSession, spine: u32) -> f32 {
    with_session(session, |view| view.chapter_top(spine))
        .flatten()
        .unwrap_or(-1.0)
}

/// 一章在已挂载列里的实测高度；没挂载返回 -1。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_chapter_height(
    session: *mut EbSession,
    spine: u32,
) -> f32 {
    with_session(session, |view| view.chapter_height(spine))
        .flatten()
        .unwrap_or(-1.0)
}

/// 列里最后一章的 spine；还没开列返回 UINT32_MAX。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_last_spine(session: *mut EbSession) -> u32 {
    with_session(session, |view| view.last_spine())
        .flatten()
        .unwrap_or(u32::MAX)
}

/// 画一帧。`skip_images` 时图片位置留纸色。失败返回 NULL，原因见
/// `eb_plain_last_error`；成功返回的帧用 `eb_plain_session_frame_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_frame(
    session: *mut EbSession,
    engine: *mut EbEngine,
    skip_images: bool,
) -> *mut EbSessionFrame {
    guard_ptr(|| {
        let frame = with_session_engine(session, engine, |view, core| {
            view.frame_with(core, FrameOptions { skip_images })
        });
        let frame = match frame {
            Some(Ok(frame)) => frame,
            Some(Err(error)) => {
                crate::set_last_error(format!("{error:?}"));
                return std::ptr::null_mut();
            }
            None => {
                crate::set_last_error("窗口或引擎为空");
                return std::ptr::null_mut();
            }
        };
        frame_owner(frame)
    })
}

/// 画一眼 `offset` 处的帧，不动会话的位置：宿主拿它预取手指还没走到的块。
/// 返回的帧和 `eb_plain_session_frame` 的一样，用 `eb_plain_session_frame_free`
/// 释放；`offset` 只是这次的临时位置，列可能为此挂上新的章。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_frame_at(
    session: *mut EbSession,
    engine: *mut EbEngine,
    offset: f32,
    skip_images: bool,
) -> *mut EbSessionFrame {
    guard_ptr(|| {
        let frame = with_session_engine(session, engine, |view, core| {
            view.frame_at(core, offset, FrameOptions { skip_images })
        });
        let frame = match frame {
            Some(Ok(frame)) => frame,
            Some(Err(error)) => {
                crate::set_last_error(format!("{error:?}"));
                return std::ptr::null_mut();
            }
            None => {
                crate::set_last_error("窗口或引擎为空");
                return std::ptr::null_mut();
            }
        };
        frame_owner(frame)
    })
}

fn frame_owner(frame: ebook_reader::Frame) -> *mut EbSessionFrame {
    let tiles: Vec<EbSessionTile> = frame.tiles.iter().map(tile_meta).collect();
    let pixels: Vec<Arc<Bitmap>> = frame.tiles.iter().map(|tile| tile.bitmap.clone()).collect();
    let mut owner = Box::new(FrameOwner {
        meta: EbSessionFrame {
            offset: frame.offset,
            content_height: frame.content_height,
            viewport_height: frame.viewport_height,
            generation: frame.generation,
            revision: frame.revision,
            tile_count: tiles.len() as u32,
            tiles: std::ptr::null(),
        },
        tiles: tiles.into_boxed_slice(),
        pixels,
    });
    owner.meta.tiles = owner.tiles.as_ptr();
    // `meta` 是 `FrameOwner` 的第一个字段（repr C），所以这个指针就是 owner。
    Box::into_raw(owner) as *mut EbSessionFrame
}

fn tile_meta(tile: &FrameTile) -> EbSessionTile {
    EbSessionTile {
        key: tile.key,
        spine: tile.spine,
        width: tile.bitmap.width,
        height: tile.bitmap.height,
        y: tile.y,
        top: tile.top,
        points_height: tile.height,
        rgba: tile.bitmap.rgba.as_ptr(),
        len: tile.bitmap.rgba.len(),
    }
}

/// 释放 `eb_plain_session_frame` 的帧。帧里的像素指针随之失效。
#[no_mangle]
pub unsafe extern "C" fn eb_plain_session_frame_free(frame: *mut EbSessionFrame) {
    if !frame.is_null() {
        drop(Box::from_raw(frame as *mut FrameOwner));
    }
}
