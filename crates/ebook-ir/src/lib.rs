#![cfg_attr(not(test), no_std)]
extern crate alloc;
// `perf` 是本地/CI 的性能构建专用：打开后阶段计时需要 `std::time`。
#[cfg(feature = "perf")]
extern crate std;

pub mod codec;
pub mod doc;
pub mod font;
pub mod geom;
pub mod layout;
pub mod perf;
pub mod render;
pub mod store;

pub use codec::{decode, encode, hash_of, read_header, to_bytes, CodecError, MAGIC};
pub use doc::{
    default_text_color, Anchor, Border, Break, BreakPolicy, ComputedStyle, Dir, Display, DocMeta,
    FontSpec, ImageId, ImageMeta, Len, LineHeight, ListStyle, Node, NodeId, NodeKind, Span,
    StyledDoc, Tag, TextAlign, TextRules, TextStyle, TextTransform, VerticalAlign, WhiteSpace,
    WordBreak, WritingMode,
};
pub use font::{FontData, FontDesc, FontFamilies, FontFamily, FontId, FontSet, FontStyle};
pub use geom::{EdgesF, PointF, RectF, Rgba8, Sided, Sides, SidesF, SizeF};
pub use layout::{
    AnchorRange, BlockBox, BorderBox, DirtyBlock, DisplayList, Fit, Glyph, GlyphRun, IrVersion,
    Issue, IssueCode, LayoutResult, LayoutStats, Limits, LineBox, Location, Op, Page, PageShift,
    Rotate, RunMap, Unresolved, UnresolvedReason, IR_VERSION,
};
pub use render::{GlyphBitmap, ImageData, NoResources, RenderError, Renderer, Resources, Surface};
pub use store::{namespace, NoStore, Store, NS_GLYPH, NS_LAYOUT};
