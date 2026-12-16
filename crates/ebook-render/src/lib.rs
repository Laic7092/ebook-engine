#![cfg_attr(not(test), no_std)]
extern crate alloc;

pub mod paint;
pub mod scale;
pub mod svg;

pub use paint::{paint, paint_flow_band, paint_window, prefetch_window, Cancel, WindowOptions};
pub use scale::ScaledSurface;
pub use svg::{SvgRenderer, SvgSurface};
