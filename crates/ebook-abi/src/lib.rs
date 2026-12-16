//! C ABI：给 cgo / Swift / JNI 用的最小面。
//!
//! 头文件是 `include/ebook_abi.h`（`tests/header.rs` 保证它与这里的
//! `pub extern "C" fn` 及 `repr(C)` 结构逐一对得上）。
//!
//! 只有一套标量面（`eb_plain_*`）：参数与结果都是标量、字符串、结构体，
//! 像素与封面既可以写文件，也可以走 `_bytes` 直接拿内存。曾经并行的
//! postcard `Request`/`Response` 面已删除：同一批能力维护两遍编码、两套
//! 测试、两份文档，收益只有“宿主能不能读缓冲区”。
//!
//! 设计原则：
//! - **有状态但只关于书**：`eb_plain_open` 返回不透明句柄，内部是
//!   `Mutex<Engine>`；viewport/style 跟着请求走。
//! - **缓冲区归调用方**：`_bytes` 返回的指针必须用 `eb_free` 释放。
//! - **panic 不出边界**：所有入口都 `catch_unwind`，panic 变成错误码或
//!   null，而不是让整个 App abort。这条依赖 native profile 里的
//!   `panic = "unwind"`。

pub mod plain;
pub mod session;

use std::collections::HashMap;
use std::ffi::{c_char, CString};
use std::sync::atomic::AtomicU64;
use std::sync::{LazyLock, Mutex};

use ebook_reader::Engine;

/// `repr(C)` 结构体与函数签名的布局版本。
///
/// 改任何 `#[repr(C)]` 结构、返回值形状或既有函数参数/删除导出就 +1；
/// 头文件里的 `EB_ABI_VERSION` 必须与之一致。宿主在启动时比对
/// `eb_plain_abi_version()`，不一致就别调，而不是把字段读串。
pub const ABI_VERSION: u32 = 9;

/// 一块 view 画到一半，宿主换了代（`eb_plain_view_cancel`）：没人要它了，
/// 不落盘。宿主不必当成错误，也不要重试同一块。
pub const EB_VIEW_CANCELLED: i32 = -3;

/// 不透明句柄。所有状态都挂在书上：书、返回字符串、封面缓存。
///
/// 字符串是**只增不减**的 arena：同一个字符串只分配一次，指针在
/// `eb_plain_close` 之前一直有效。这样宿主不需要“取完马上拷走”，也不会被
/// 另一本书的查询挤掉。
pub struct EbEngine {
    pub(crate) inner: Mutex<Engine>,
    pub(crate) strings: Mutex<StringArena>,
    pub(crate) extras: Mutex<plain::Extras>,
    /// 画面换代：宿主开始画别的一块时加一，正在画的那一块在解下一张图之前
    /// 退出（见 `eb_plain_view_cancel`）。**不取引擎锁**：它的意义正是要能在
    /// 锁被别人握着的时候把它松开。
    pub(crate) cancel: AtomicU64,
}

impl EbEngine {
    pub(crate) fn new(engine: Engine) -> Self {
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
/// 仍然是进程级（`eb_plain_open` 失败时还没有句柄），但并发下不再有
/// use-after-free。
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

// ---------------------------------------------------------------- 缓冲区

/// 释放 `_bytes` 返回的缓冲区。
///
/// # Safety
/// `ptr` 必须来自本库的 `_bytes` 入口，且 `len` 与当初一致。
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

/// `repr(C)` 结构体的字节数，供宿主校验头文件与本库同源。`kind` 见头文件；
/// 未知返回 0。
#[no_mangle]
pub extern "C" fn eb_struct_size(kind: u32) -> usize {
    match kind {
        plain::EB_STRUCT_PAGE_INFO => std::mem::size_of::<plain::EbPageInfo>(),
        plain::EB_STRUCT_LOC => std::mem::size_of::<plain::EbLoc>(),
        plain::EB_STRUCT_LINK => std::mem::size_of::<plain::EbLink>(),
        plain::EB_STRUCT_VIEW_POS => std::mem::size_of::<plain::EbViewPos>(),
        plain::EB_STRUCT_VIEW_CHAPTER => std::mem::size_of::<plain::EbViewChapter>(),
        plain::EB_STRUCT_METADATA => std::mem::size_of::<plain::EbMetadata>(),
        plain::EB_STRUCT_IMAGE_INFO => std::mem::size_of::<plain::EbImageInfo>(),
        plain::EB_STRUCT_LAYOUT_OPTIONS => std::mem::size_of::<plain::EbLayoutOptions>(),
        plain::EB_STRUCT_VIEW_TILE_OPTIONS => std::mem::size_of::<plain::EbViewTileOptions>(),
        plain::EB_STRUCT_VIEW_HIT => std::mem::size_of::<plain::EbViewHit>(),
        plain::EB_STRUCT_LOCATOR => std::mem::size_of::<plain::EbLocator>(),
        plain::EB_STRUCT_LOCATOR_RANGE => std::mem::size_of::<plain::EbLocatorRange>(),
        plain::EB_STRUCT_VIEW_SELECTION_RECT => std::mem::size_of::<plain::EbViewSelectionRect>(),
        plain::EB_STRUCT_VIEW_SELECTION => std::mem::size_of::<plain::EbViewSelection>(),
        _ => 0,
    }
}
