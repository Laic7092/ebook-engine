//! 浏览器阅读器的 wasm 边界。
//!
//! 完整阅读路径（开书、字体、排版、连续流、搜索、交互）在 [`book`] 里，
//! 由同一个 `ebook_reader::Engine` 提供；lean wasm 只保留纯文本排版，
//! 供 `eb_layout` / parity 使用。

pub mod protocol;

#[cfg(target_arch = "wasm32")]
mod glue;

#[cfg(feature = "epub")]
mod book;

#[cfg(feature = "epub")]
pub use book::*;

#[cfg(not(feature = "epub"))]
use ebook_ir::{codec, EdgesF};
#[cfg(not(feature = "epub"))]
use ebook_layout::{Layout, LayoutEnv, NoImageSizes, PageConstraint, StubMeasurer};

/// 纯文本排版，不打开书、不注册字体。lean wasm 的 parity/contract 用它；
/// 完整阅读路径用 [`book::layout_text`]（同一个 `Engine`）。
#[cfg(not(feature = "epub"))]
pub fn layout_text(text: &str, width: f32, height: f32, margin: f32) -> Vec<u8> {
    let doc = ebook_format::txt::build(text.as_bytes());
    let env = LayoutEnv {
        measurer: &StubMeasurer,
        resources: &NoImageSizes,
    };
    let constraint = PageConstraint::new(width, height).with_margin(EdgesF::all(margin));
    let ir = Layout::new().layout(&doc, &env, &constraint);
    codec::to_bytes(&ir).unwrap_or_default()
}
