//! 平台无关的阅读器核心。
//!
//! 这一层只做三件事：持有书与字体、排版、在排版结果上做交互查询。
//! 它不知道宿主是浏览器、iOS App 还是命令行；没有 JSON、没有全局单例、
//! 不把整本书 `Box::leak` 出去。
//!
//! 适配层：
//! - `ebook-web`：wasm + JSON，保持原有 JS 宿主的行为不变；
//! - `ebook-abi`：C ABI 静态库，给 native（iOS/Android/桌面）用。
//!
//! Web 构建关闭 `native-render`，保留的 native 辅助字段/函数不会进入 wasm 导出，
//! 由链接器裁掉；只在编译期屏蔽它们在这条路径上的 dead_code/unused 提示。

#![cfg_attr(not(feature = "native-render"), allow(dead_code, unused_imports))]

mod engine;
mod fingerprint;
mod heights;
mod search;
#[cfg(feature = "native-render")]
mod session;
mod tile_cache;
mod types;

pub use engine::Engine;
#[cfg(feature = "native-render")]
pub use session::{Frame, FrameOptions, FrameTile, ViewSession};
pub use types::{
    Bitmap, EngineError, Limits, Locator, LocatorRange, MemoryUsage, PageBox, SearchHit,
    SearchResults, SelectionResult, SelectionSegment, Style, Tile, ViewChapter, ViewHit, ViewPos,
    ViewSelection, Viewport,
};

pub use ebook_format::TocEntry;
pub use ebook_ir::{default_text_color, Anchor, BlockBox, EdgesF, LayoutResult, Location, NodeId};
pub use ebook_layout::BlockWindow;
pub use ebook_layout::SelectionRect;
#[cfg(feature = "native-render")]
pub use ebook_render;
#[cfg(feature = "native-render")]
pub use ebook_render::{Cancel, WindowOptions};
