//! 一个进程里可以有多个 `Engine`，每个引擎一本会话。
//!
//! 与 `ebook-web` 的区别只有"状态归谁"：
//! - 这里的状态在结构体里，`&mut self` 就是全部同步；
//! - 书字节由引擎自己持有（`Box<[u8]>`），不再 `Box::leak`；
//! - 返回类型是结构体，不是 JSON 字符串。
//!
//! 排版本身仍然是纯函数（`Layout` 不碰 I/O、时钟、随机数），所以同一份书
//! + 同样的设置在任何平台上都必须给出逐字节相同的 IR。

use ebook_font::FontBook;
use ebook_format::epub::EpubReader;
use ebook_format::txt::{StreamBook, TxtReader};
use ebook_format::{Book, ChapterAnchor, FormatError, LinkTarget, TocEntry};
use std::sync::Arc;

use ebook_ir::{
    codec, Anchor, EdgesF, FontId, GlyphBitmap, ImageData, ImageId, LayoutResult, Location, NodeId,
    PointF, RectF, Resources, Rgba8, SizeF, Store, StyledDoc, Surface, IR_VERSION, NS_LAYOUT,
};
use ebook_layout::{
    BlockWindow, BreakCache, Layout, LayoutEnv, LayoutOptions, NoImageSizes, PageConstraint,
    Profile, Reader, StubMeasurer,
};
use ebook_raster::{RgbaSurface, Tone};
use ebook_render::{ScaledSurface, WindowOptions};
use ebook_search::{SearchCache, SearchOptions, SearchText};

use crate::heights::{estimate_height, index_key, HeightIndex};
use crate::tile_cache::{self, Key as TileKey, TileCache};
use crate::types::{
    Bitmap, EngineError, Limits, Locator, LocatorRange, MemoryUsage, PageBox, SearchHit,
    SearchResults, SelectionResult, SelectionSegment, Style, Tile, ViewChapter, ViewHit,
    ViewMetrics, ViewPos, ViewSelection, Viewport,
};

/// 像素的字节视图：`Rgba8` 是 `repr(C)` 的四个 `u8`。
fn pixels_as_bytes(pixels: &[ebook_ir::Rgba8]) -> &[u8] {
    // SAFETY: `Rgba8` 无填充、对齐要求 1，`&[Rgba8]` 与 `&[u8]` 布局相同。
    unsafe { core::slice::from_raw_parts(pixels.as_ptr() as *const u8, pixels.len() * 4) }
}

/// 最近一次排版的产物。交互查询（命中/选区/进度/锚点）只认这一份。
struct LastLayout {
    spine: usize,
    viewport: Viewport,
    style: Style,
    font_rev: u32,
    limits: Limits,
    ir: LayoutResult,
    doc: StyledDoc,
    /// 正文默认字色（按文本字节数取主导色）。主题墨色只换它。
    text_color: Rgba8,
    anchors: Vec<ChapterAnchor>,
    /// 这份 IR 是哪一块窗口排出来的；`None` 是整章。
    window: Option<BlockWindow>,
    /// 流坐标覆盖到哪里。整章是 `INFINITY`；首屏前缀是实际排到的高度。
    /// 只有 `INFINITY` 的条目能进 `chapters`/持久化缓存。
    covered: f32,
}

/// `focus_tile` 把结果放在哪个槽：整章进 `last`，首屏前缀进 `tile`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TileSlot {
    Full,
    Tile,
}

/// The line an anchor names: its own text when it has one, else the first
/// line below it (a `<p id>` sits above its text nodes), else the last line
/// that starts there (a byte offset inside one text node).
fn line_of_anchor(ir: &LayoutResult, anchor: &Anchor) -> Option<u32> {
    let mut fallback = None;
    for (index, line) in ir.runs.lines.iter().enumerate() {
        let Some(line_anchor) = line.anchor.as_ref() else {
            continue;
        };
        if line_anchor.spine != anchor.spine || !line_anchor.path.starts_with(&anchor.path) {
            continue;
        }
        if line_anchor.path.len() > anchor.path.len() {
            return Some(index as u32);
        }
        if anchor.offset >= line_anchor.offset && anchor.offset - line_anchor.offset <= line.src.len
        {
            return Some(index as u32);
        }
        fallback = Some(index as u32);
    }
    fallback
}

/// The first text node with words after `anchor` in document order: nodes are
/// pushed in that order, so the node with the anchor's path, then the next
/// text, is it. Whitespace between blocks is a text node too, and is skipped:
/// it has no line to land on.
fn next_text_after(doc: &StyledDoc, anchor: &Anchor) -> Option<u32> {
    let mut seen = false;
    for node in &doc.nodes {
        let Some(src) = node.src.as_ref() else {
            continue;
        };
        if src.spine != anchor.spine {
            continue;
        }
        if !seen {
            if src.path == anchor.path {
                seen = true;
            }
            continue;
        }
        if let ebook_ir::NodeKind::Text(span) = node.kind {
            // The newline between two block elements is a text node too. It
            // is not the text the anchor names, and it has no line to land on.
            if !doc.text_of(span).trim().is_empty() {
                return Some(span.start);
            }
        }
    }
    None
}

/// The absolute source offset of the first text with words inside a node.
///
/// An id often sits on an inline element (`<a id="noteref_1">[1]</a>`): that
/// element has no line of its own, but the text inside it does.
fn text_position(doc: &StyledDoc, id: NodeId) -> Option<u32> {
    let node = doc.node(id);
    if let ebook_ir::NodeKind::Text(span) = node.kind {
        if doc.text_of(span).trim().is_empty() {
            return None;
        }
        return Some(span.start);
    }
    for &child in doc.kids(id) {
        if let Some(position) = text_position(doc, child) {
            return Some(position);
        }
    }
    None
}

/// The line whose source range contains `position`.
///
/// Line boxes store their source as an absolute byte range, so this works for
/// an anchor inside inline text, where the line starts at an earlier sibling
/// and no line anchor has the anchor's path.
fn line_at_source(ir: &LayoutResult, position: u32) -> Option<u32> {
    let mut before: Option<(u32, u32)> = None;
    for (index, line) in ir.runs.lines.iter().enumerate() {
        let start = line.src.start;
        let end = start.saturating_add(line.src.len);
        if position >= start && position < end {
            return Some(index as u32);
        }
        if start <= position && before.is_none_or(|(best, _)| start > best) {
            before = Some((start, index as u32));
        }
    }
    before.map(|(_, index)| index)
}

/// The last line of the block an empty anchor sits in: its parent's lines.
fn last_line_in_block(ir: &LayoutResult, anchor: &Anchor) -> Option<u32> {
    if anchor.path.len() < 2 {
        return None;
    }
    let parent = &anchor.path[..anchor.path.len() - 1];
    let mut fallback = None;
    for (index, line) in ir.runs.lines.iter().enumerate() {
        let Some(line_anchor) = line.anchor.as_ref() else {
            continue;
        };
        if line_anchor.spine == anchor.spine && line_anchor.path.starts_with(parent) {
            fallback = Some(index as u32);
        }
    }
    fallback
}

fn fragment_line_in(layout: &LastLayout, fragment: &str) -> Option<u32> {
    let anchor = layout
        .anchors
        .iter()
        .find(|entry| entry.id == fragment)
        .map(|entry| &entry.anchor)?;
    if let Some(line) = line_of_anchor(&layout.ir, anchor) {
        return Some(line);
    }
    // 锚点自己带字（`<a id="noteref_1">[1]</a>`）：它没有独立行，行锚点在
    // 同一行更早的文本节点上，路径前缀匹配不到；按原文位置找所在行。
    if let Some(id) = layout.doc.node_by_path(&anchor.path) {
        if let Some(position) = text_position(&layout.doc, id) {
            if let Some(line) = line_at_source(&layout.ir, position) {
                return Some(line);
            }
        }
    }
    // 空的内联锚点（`<a id="m1"></a>`，Calibre 的脚注就是这样）自己不成
    // 行：它的位置是它后面第一个文本节点。锚点在块尾时，后面那块的第一行
    // 才是它命名的位置——退回本块最后一行会把读者放在脚注引用那一行，
    // 分页时常常正好差一页。只有这一章后面再没有字时，才退回本块末行。
    if let Some(position) = next_text_after(&layout.doc, anchor) {
        if let Some(line) = line_at_source(&layout.ir, position) {
            return Some(line);
        }
    }
    last_line_in_block(&layout.ir, anchor)
}

fn op_bytes(ops: &[ebook_ir::Op]) -> usize {
    use core::mem::size_of;
    ops.iter()
        .map(|op| match op {
            ebook_ir::Op::GlyphRun(run) => size_of::<ebook_ir::Op>() + run.text.len(),
            ebook_ir::Op::Link { href, .. } => size_of::<ebook_ir::Op>() + href.len(),
            ebook_ir::Op::Clip { ops, .. } => size_of::<ebook_ir::Op>() + op_bytes(ops),
            _ => size_of::<ebook_ir::Op>(),
        })
        .sum()
}

impl LastLayout {
    fn reader(&self) -> Reader<'_> {
        Reader::new(&self.ir)
    }

    /// 粗略字节数：只用于缓存淘汰，不需要精确到分配器粒度。
    ///
    /// 这里必须把 `Vec`/`String` 的堆分配算进去：只数结构体本身会让 8 MB
    /// 的预算实际留下几倍的内存。`Op` 里的 run 文本、链接、嵌套 clip，
    /// 以及锚点路径，都是实打实的堆数据。
    fn approx_bytes(&self) -> usize {
        use core::mem::size_of;
        let nodes = self.doc.nodes.len() * size_of::<ebook_ir::Node>();
        let links = self
            .doc
            .nodes
            .iter()
            .map(|node| {
                node.link.as_ref().map_or(0, String::len)
                    + node
                        .src
                        .as_ref()
                        .map_or(0, |anchor| anchor.path.len() * size_of::<u16>())
            })
            .sum::<usize>();
        let images = self
            .doc
            .images
            .iter()
            .map(|image| {
                size_of::<ebook_ir::ImageMeta>()
                    + image.mime.as_ref().map_or(0, String::len)
                    + image.alt.as_ref().map_or(0, String::len)
                    + image.src.as_ref().map_or(0, String::len)
            })
            .sum::<usize>();
        let ops = op_bytes(&self.ir.display.ops);
        let lines = self
            .ir
            .runs
            .lines
            .iter()
            .map(|line| {
                size_of::<ebook_ir::LineBox>()
                    + line
                        .anchor
                        .as_ref()
                        .map_or(0, |anchor| anchor.path.len() * size_of::<u16>())
            })
            .sum::<usize>();
        let issues = self
            .ir
            .issues
            .iter()
            .map(|issue| {
                size_of::<ebook_ir::Issue>() + issue.detail.as_ref().map_or(0, String::len)
            })
            .sum::<usize>();
        self.doc.text.len()
            + self.doc.children.len() * size_of::<NodeId>()
            + nodes
            + links
            + images
            + ops
            + self.ir.display.glyphs.len() * size_of::<ebook_ir::Glyph>()
            + lines
            + self.ir.blocks.len() * size_of::<ebook_ir::BlockBox>()
            + self.anchors.len() * size_of::<ChapterAnchor>()
            + issues
    }

    /// 这份排版结果是不是这些输入排出来的。
    #[allow(clippy::too_many_arguments)]
    fn matches(
        &self,
        spine: usize,
        viewport: Viewport,
        style: Style,
        font_rev: u32,
        limits: Limits,
        window: Option<BlockWindow>,
    ) -> bool {
        self.spine == spine
            && self.viewport == viewport
            && self.style == style
            && self.font_rev == font_rev
            && self.limits == limits
            && self.window == window
    }

    /// 整章都排完了（首屏前缀不是）。
    fn full(&self) -> bool {
        self.covered.is_infinite()
    }

    /// 这份结果能画到流坐标 `need` 吗。
    fn covers(&self, need: f32) -> bool {
        self.covered.is_infinite() || need <= self.covered + 0.01
    }
}

/// 排版结果缓存的字节预算。滚动时当前章 + 前后各一章通常就够；按字节而不是
/// 按章数淘汰，小章节可以多留几份，大章节不会把四份整章 IR 同时留在内存里。
const CHAPTER_CACHE_BYTES: usize = 8 * 1024 * 1024;
/// 至少保留这么多份，保证跨章瓦片不用反复重排。
const CHAPTER_CACHE_MIN: usize = 2;
/// 全文搜索索引的字节预算。搜索会扫全书；小的章保留下来，
/// 重复搜索同一个词时不必重新解析。超出预算按 FIFO 淘汰。
const SEARCH_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// 首屏前缀在请求高度之外多排的像素。断行/孤字修复会多看一行，留一点余量
/// 保证画带子时最后一行一定是完整的。
const TILE_SLACK: f32 = 96.0;
/// 排版结果持久化的策略版本。改了排版语义/IR 的含义就加一，旧宿主的缓存
/// 自然失效（键里也有 `IR_VERSION`）。
const POLICY_REV: u32 = 2;

/// 整章 IR 的持久化键：文档（含样式）+ 字体集合 + 页约束 + 模式 + 档案 + 版本。
///
/// `fingerprint_with_fonts` 已经覆盖了文档结构的全部字段与正文字节；
/// 模式与版式档案不在 `PageConstraint` 里，所以单独混进策略版本。
fn layout_key(
    doc: &StyledDoc,
    fonts: Option<u64>,
    c: &PageConstraint,
    profile: Option<Profile>,
) -> u64 {
    // 档案会改变断行/均排，但不进文档指纹（它是 `LayoutOptions`）。
    let profile = match profile {
        None => 0u32,
        Some(Profile::Generic) => 1,
        Some(Profile::ZhHans) => 2,
    };
    let policy = POLICY_REV
        ^ ((IR_VERSION.major as u32) << 16)
        ^ ((IR_VERSION.minor as u32) << 24)
        ^ profile.wrapping_mul(0x9e37_79b1);
    let key = ebook_cache::fingerprint_with_fonts(doc, fonts, c, policy);
    ebook_ir::namespace(NS_LAYOUT, key.value())
}

/// 首屏前缀的持久化键：整章键再混进「这一屏要多高」（按 64 px 分档）。
///
/// 命名空间换成 `NS_LAYOUT ^ 前缀标签`，而 `ebook_ir::namespace` 会把命名空间
/// 混满 64 位，所以前缀记录和整章记录不会撞在同一个键上——这是「值必须是不
/// 截断的整章」这条不变量的地基。
fn prefix_key(base: u64, need: f32) -> u64 {
    let bucket = if need.is_finite() && need > 0.0 {
        (need / 64.0).ceil() as u64
    } else {
        0
    };
    // 分档：视口高差几个像素还是同一个键，多排的那点高度由 `TILE_SLACK`
    // 付账（前缀总是排到 `need + TILE_SLACK`）。
    let mixed = base ^ bucket.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ebook_ir::namespace(NS_LAYOUT ^ 0x5052_4546, mixed)
}

/// 一份 IR 覆盖到流坐标的哪里。整章是 `INFINITY`。
fn covered_of(ir: &LayoutResult) -> f32 {
    if ir.truncated {
        ir.content_height
    } else {
        f32::INFINITY
    }
}

/// 连续滚动的配置与高度缓存。
///
/// 这里**没有位置**：位置是 `ViewPos`，由宿主保存。高度表只服务滚动条/进度
/// 条，估计值不会被用来定位内容。
struct ViewState {
    viewport: Viewport,
    style: Style,
    font_rev: u32,
    heights: HeightIndex,
}

impl ViewState {
    fn new(viewport: Viewport, style: Style, font_rev: u32, heights: HeightIndex) -> Self {
        Self {
            viewport,
            style,
            font_rev,
            heights,
        }
    }

    fn count(&self) -> usize {
        self.heights.len()
    }

    fn matches(&self, viewport: Viewport, style: Style, font_rev: u32, count: usize) -> bool {
        self.viewport == viewport
            && self.style == style
            && self.font_rev == font_rev
            && self.heights.len() == count
    }

    fn chapter(&self, index: usize) -> ViewChapter {
        ViewChapter {
            spine: index as u32,
            height: self.heights.height(index),
            ok: self.heights.error(index).is_none(),
            estimated: !self.heights.is_measured(index),
        }
    }
}

/// 一屏里的一段：哪一章的哪一段画到视口的哪个位置。
#[derive(Clone, Copy, Debug)]
struct FlowSegment {
    spine: usize,
    src_y: f32,
    dst_y: f32,
    height: f32,
}

/// 已打开的书。两种格式共用排版、字体、交互查询，只在"章从哪来、资产怎么取、
/// 链接怎么解析"上分叉。
enum Backend {
    Epub(EpubReader<'static>),
    Txt(TxtReader),
    /// 宿主按章推送（在线书源）。没有整本字节，章节可以 append/replace。
    Stream(StreamBook),
}

impl Backend {
    fn book(&self) -> &Book {
        match self {
            Backend::Epub(reader) => reader.book(),
            Backend::Txt(reader) => reader.book(),
            Backend::Stream(reader) => reader.book(),
        }
    }

    fn chapter(&self, index: usize) -> Result<(StyledDoc, Vec<ChapterAnchor>), FormatError> {
        match self {
            Backend::Epub(reader) => reader
                .chapter_with_anchors(index)
                .map(|(doc, _links, anchors)| (doc, anchors)),
            Backend::Txt(reader) => reader
                .chapter_with_anchors(index)
                .map(|(doc, _links, anchors)| (doc, anchors)),
            Backend::Stream(reader) => reader
                .chapter_with_anchors(index)
                .map(|(doc, _links, anchors)| (doc, anchors)),
        }
    }

    /// 拥有字节的资产读取：读完就把压缩字节丢掉，只留解码后的图片缓存。
    fn asset_owned(&self, href: &str) -> Option<(Vec<u8>, String)> {
        match self {
            Backend::Epub(reader) => reader.asset_owned(href),
            Backend::Txt(_) => None,
            Backend::Stream(_) => None,
        }
    }

    fn resolve_link_from(&self, spine: usize, href: &str) -> Option<LinkTarget> {
        match self {
            Backend::Epub(reader) => reader.resolve_link_from(spine, href),
            Backend::Txt(reader) => reader.resolve_link_from(spine, href),
            Backend::Stream(reader) => reader.resolve_link_from(spine, href),
        }
    }

    /// 一章的原始字节数。高度估计只需要它，不需要先解析正文。
    fn chapter_size(&self, index: usize) -> Option<u64> {
        match self {
            Backend::Epub(reader) => reader.chapter_size(index),
            Backend::Txt(reader) => reader.chapter_size(index),
            Backend::Stream(reader) => reader.chapter_size(index),
        }
    }

    /// 内嵌字体的字节。惰性打开的书在这里才真正解压字体。
    fn font_bytes(&self, index: usize) -> Option<Vec<u8>> {
        match self {
            Backend::Epub(reader) => reader.font_bytes(index),
            Backend::Txt(_) => None,
            Backend::Stream(_) => None,
        }
    }

    /// 章节内容版本；只有流式书才有。EPUB/TXT 的内容不会变，返回 `None`。
    fn chapter_rev(&self, index: usize) -> Option<u64> {
        match self {
            Backend::Stream(reader) => reader.chapter_rev(index),
            _ => None,
        }
    }
}

/// 一本书的会话：书目、字体、最近一次排版、图片缓存。
pub struct Engine {
    // 字段顺序即析构顺序：`backend` 借用了 `bytes`，必须先释放。
    backend: Backend,
    /// `EpubReader<'static>` 的借用来源。
    ///
    /// 堆上的字节不会因为 `Box` 本身搬家而移动，所以这里拿到的 `'static`
    /// 切片在 `Engine` 存活期间始终有效；析构顺序见上面的注释。
    bytes: Box<[u8]>,
    name: String,
    /// 书内容指纹：高度索引跨会话复用的键。扫首尾各 8KB，不哈希整本书。
    fingerprint: u64,
    font: Option<FontBook>,
    last: Option<LastLayout>,
    /// 已经排过、暂时不在 `last` 里的章（flow 会话跨章用，LRU）。
    chapters: Vec<LastLayout>,
    /// 连续滚动配置与高度缓存；`None` 表示还没开始 flow 会话。
    flow: Option<ViewState>,
    last_error: Option<String>,
    font_error: Option<String>,
    images: ImageCache,
    limits: Limits,
    /// 每次成功注册字体就加一；排版缓存靠它失效。
    font_rev: u32,
    /// 排版前段（盒树 + 断行 + 整形）的缓存。分页依赖页高，断行只依赖宽度，
    /// 所以地址栏收起、旋屏这类「同宽不同高」的重排只需重跑分页。
    break_cache: BreakCache,
    /// 传给 `layout_cached` 的版本号：`(spine, style, font_rev)` 变了就加一。
    break_rev: u64,
    /// 上一次用过的版本号输入。用它判断要不要递增 `break_rev`，比手写哈希稳。
    break_inputs: Option<(usize, Style, u32)>,
    /// 按章缓存的纯文本索引；不参与排版，只给搜索用。
    search_cache: SearchCache,
    /// 首屏前缀：只有 `view_tile` 画带子时用。它不顶替 `last`，所以
    /// `blocks()` / `hit()` / `selection()` 看到的永远不是半章。
    tile: Option<LastLayout>,
    /// 上一帧画出来的整块像素：滚动只挪整数像素时整行搬（见 `tile_cache`）。
    tiles: TileCache,
    /// 不进缓存的帧（只画字 / 半路收工）的像素放这里，好把切片借出去。
    scratch: Vec<ebook_ir::Rgba8>,
    /// 从 `store` 读记录时复用的缓冲。
    ///
    /// 整章 IR 动辄几 MB、解析结果几百 KB：每次都新开一个 `Vec` 就每次都
    /// 向系统要一遍页（超过 mmap 阈值的分配是 mmap + munmap），而这份缓冲
    /// 的寿命和引擎一样长，留着容量就能省掉那笔系统调用与缺页。
    store_buf: Vec<u8>,
    /// 关掉脏矩形复用。宿主要逐字节对照「每帧都重画」时用。
    tile_reuse: bool,
    /// 宿主提供的持久化缝（整章 IR + 字形位图）。`None` = 不持久化。
    store: Option<Arc<dyn Store>>,
    /// 持久化命中/未命中次数，宿主可观测。
    store_hits: u64,
    store_misses: u64,
}

impl Engine {
    /// 按魔数识别格式：ZIP 走 EPUB，其余按文本解码（UTF-8/UTF-16/GBK/Big5…）。
    ///
    /// 书字节由引擎持有，宿主可以立刻丢掉自己那份。换书直接 `drop` 这个
    /// `Engine`，不会像 web 端那样把整本书泄漏到进程结束。
    pub fn open(bytes: Vec<u8>, name: &str) -> Result<Self, FormatError> {
        let boxed = bytes.into_boxed_slice();
        // SAFETY: `boxed` 是堆分配，移动 `Box` 不会移动堆上的字节；切片只在
        // `Engine` 存活期间使用，`bytes` 的析构在 `backend` 之后（字段顺序）。
        let raw: &'static [u8] = unsafe { std::slice::from_raw_parts(boxed.as_ptr(), boxed.len()) };

        let backend = if boxed.starts_with(b"PK") {
            // 字体字节懒加载：打开带几 MB 内嵌字体的书不再先付一遍字体内存。
            Backend::Epub(EpubReader::open_lazy(raw)?)
        } else {
            let text = ebook_format::decode_text(&boxed);
            Backend::Txt(TxtReader::from_text(&text, Some(name)))
        };
        let fingerprint = fingerprint_of(&boxed, name);

        Ok(Self {
            backend,
            bytes: boxed,
            name: name.to_string(),
            fingerprint,
            font: None,
            last: None,
            chapters: Vec::new(),
            flow: None,
            last_error: None,
            font_error: None,
            images: ImageCache::default(),
            limits: Limits::default(),
            font_rev: 0,
            break_cache: BreakCache::new(),
            break_rev: 0,
            break_inputs: None,
            search_cache: SearchCache::new(SEARCH_CACHE_BYTES),
            tile: None,
            tiles: TileCache::new(),
            scratch: Vec::new(),
            store_buf: Vec::new(),
            tile_reuse: true,
            store: None,
            store_hits: 0,
            store_misses: 0,
        })
    }

    /// 新建一本空的书。章节由宿主用 [`Engine::append_chapter`] 推入；
    /// 没有整本字节，打开不扫描任何正文。
    pub fn new_book(title: &str) -> Self {
        let stream = StreamBook::new(title);
        let fingerprint = stream.fingerprint();
        Self {
            backend: Backend::Stream(stream),
            bytes: Box::default(),
            name: title.to_string(),
            fingerprint,
            font: None,
            last: None,
            chapters: Vec::new(),
            flow: None,
            last_error: None,
            font_error: None,
            images: ImageCache::default(),
            limits: Limits::default(),
            font_rev: 0,
            break_cache: BreakCache::new(),
            break_rev: 0,
            break_inputs: None,
            search_cache: SearchCache::new(SEARCH_CACHE_BYTES),
            tile: None,
            tiles: TileCache::new(),
            scratch: Vec::new(),
            store_buf: Vec::new(),
            tile_reuse: true,
            store: None,
            store_hits: 0,
            store_misses: 0,
        }
    }

    /// 尾部追加一章纯文本，返回新的章数。`title` 由宿主给（显示在目录/章节头）。
    ///
    /// `text` 每行一段，不跑“第 N 章”分章规则；单章受 `max_text_bytes` 限制。
    /// 只在流式书（[`Engine::new_book`]）上可用。
    pub fn append_chapter(&mut self, title: &str, text: &str) -> Result<usize, EngineError> {
        const MAX_CHAPTER_BYTES: usize = 20_000_000;
        if text.is_empty() {
            return Err(EngineError::Chapter(String::from("empty chapter")));
        }
        if text.len() > MAX_CHAPTER_BYTES {
            return Err(EngineError::Chapter(format!(
                "chapter is {} bytes, limit is {MAX_CHAPTER_BYTES}",
                text.len()
            )));
        }
        let (count, fingerprint) = match &mut self.backend {
            Backend::Stream(reader) => {
                let count = reader.append(title, text);
                (count, reader.fingerprint())
            }
            _ => {
                return Err(EngineError::Chapter(String::from(
                    "append_chapter is only available on a stream book",
                )))
            }
        };
        self.fingerprint = fingerprint;
        self.invalidate_stream_caches(None);
        if let Some(flow) = self.flow.as_ref() {
            let viewport = flow.viewport;
            let style = flow.style;
            let estimate = estimate_height(
                self.backend.chapter_size(count - 1),
                viewport,
                style,
                viewport.height,
            );
            let key = self.height_key(viewport, style);
            if let Some(flow) = self.flow.as_mut() {
                flow.heights.push_estimate(estimate);
                flow.heights.set_key(key);
            }
        }
        Ok(count)
    }

    /// 替换一章。章数与其它章不变；该章 `rev` 变、它的排版/高度缓存失效。
    pub fn replace_chapter(
        &mut self,
        index: usize,
        title: &str,
        text: &str,
    ) -> Result<(), EngineError> {
        const MAX_CHAPTER_BYTES: usize = 20_000_000;
        if text.is_empty() {
            return Err(EngineError::Chapter(String::from("empty chapter")));
        }
        if text.len() > MAX_CHAPTER_BYTES {
            return Err(EngineError::Chapter(format!(
                "chapter is {} bytes, limit is {MAX_CHAPTER_BYTES}",
                text.len()
            )));
        }
        let fingerprint = match &mut self.backend {
            Backend::Stream(reader) => {
                if index >= reader.count() {
                    return Err(EngineError::ChapterOutOfRange(index as u32));
                }
                if !reader.replace(index, title, text) {
                    return Err(EngineError::ChapterOutOfRange(index as u32));
                }
                reader.fingerprint()
            }
            _ => {
                return Err(EngineError::Chapter(String::from(
                    "replace_chapter is only available on a stream book",
                )))
            }
        };
        self.fingerprint = fingerprint;
        self.invalidate_stream_caches(Some(index));
        if let Some(flow) = self.flow.as_ref() {
            let viewport = flow.viewport;
            let style = flow.style;
            let estimate = estimate_height(
                self.backend.chapter_size(index),
                viewport,
                style,
                viewport.height,
            );
            let key = self.height_key(viewport, style);
            if let Some(flow) = self.flow.as_mut() {
                flow.heights.invalidate(index, estimate);
                flow.heights.set_key(key);
            }
        }
        Ok(())
    }

    /// 清空流式书的全部章节。EPUB/TXT 不支持。
    pub fn clear_chapters(&mut self) -> Result<(), EngineError> {
        let (fingerprint, is_empty) = match &mut self.backend {
            Backend::Stream(reader) => {
                reader.clear();
                (reader.fingerprint(), reader.count() == 0)
            }
            _ => {
                return Err(EngineError::Chapter(String::from(
                    "clear_chapters is only available on a stream book",
                )))
            }
        };
        self.fingerprint = fingerprint;
        self.flow = None;
        self.invalidate_stream_caches(None);
        let _ = is_empty;
        Ok(())
    }

    /// 该章内容版本。流式书每次 append/replace 后变化，宿主用它做页位图的键；
    /// EPUB/TXT 内容不会变，返回 `None`。
    pub fn chapter_rev(&self, index: usize) -> Option<u64> {
        self.backend.chapter_rev(index)
    }

    fn invalidate_stream_caches(&mut self, spine: Option<usize>) {
        self.break_cache.clear();
        self.break_inputs = None;
        match spine {
            Some(index) => self.search_cache.invalidate(index as u32),
            None => self.search_cache.clear(),
        }
        if self
            .tile
            .as_ref()
            .is_some_and(|tile| spine.is_none_or(|index| tile.spine == index))
        {
            self.tile = None;
        }
        match spine {
            Some(index) => {
                if self.last.as_ref().is_some_and(|last| last.spine == index) {
                    self.last = None;
                }
                self.chapters.retain(|entry| entry.spine != index);
            }
            None => {
                self.last = None;
                self.chapters.clear();
            }
        }
    }

    /// 资源上限：native 与 wasm 的预算不同，由宿主决定。
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// 书的原始字节（宿主可能要算 hash 或取封面）。
    pub fn source(&self) -> &[u8] {
        &self.bytes
    }

    pub fn book(&self) -> &Book {
        self.backend.book()
    }

    /// 当前后端：`"epub"` / `"txt"` / `"stream"`。只给适配层做能力查询。
    pub fn format(&self) -> &'static str {
        match self.backend {
            Backend::Epub(_) => "epub",
            Backend::Txt(_) => "txt",
            Backend::Stream(_) => "stream",
        }
    }

    pub fn toc(&self) -> &[TocEntry] {
        self.backend.book().toc()
    }

    /// 封面图片的字节与媒体类型（EPUB 的 `cover-image`，或 EPUB2 的
    /// `meta name="cover"`）；没有封面时 `None`。TXT 永远没有。
    ///
    /// 返回拥有值：封面只读一次，没有必要为了一个 `&[u8]` 把压缩字节常驻。
    pub fn cover(&self) -> Option<(Vec<u8>, String)> {
        let href = self.backend.book().cover_href.as_deref()?;
        self.backend.asset_owned(href)
    }

    pub fn chapter_count(&self) -> usize {
        self.backend.book().spine.len()
    }

    /// 最近一次排版失败的原因，给宿主显示用；成功排版后清空。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn font_error(&self) -> Option<&str> {
        self.font_error.as_deref()
    }

    /// 把 `spine` 章按这些输入排版的结果放进 `last`。
    ///
    /// 排版是纯函数：`last` 就是它、或者缓存里有同一份输入的结果时直接复用，
    /// 所以滚动一屏取多个瓦片、或来回滚到邻章，都只排一次。
    fn focus(&mut self, spine: usize, viewport: Viewport, style: Style) -> Result<(), EngineError> {
        let font_rev = self.font_rev;
        let limits = self.limits;
        if self
            .last
            .as_ref()
            .is_some_and(|last| last.matches(spine, viewport, style, font_rev, limits, None))
        {
            return Ok(());
        }
        if let Some(index) = self
            .chapters
            .iter()
            .position(|entry| entry.matches(spine, viewport, style, font_rev, limits, None))
        {
            let layout = self.chapters.remove(index);
            if let Some(previous) = self.last.replace(layout) {
                self.remember(previous);
            }
            return Ok(());
        }
        let layout = self.build_layout(spine, viewport, style, None, None)?;
        // 整章排完后首屏前缀就没有价值了，直接释放。
        self.tile = None;
        if let Some(previous) = self.last.replace(layout) {
            self.remember(previous);
        }
        Ok(())
    }

    /// 按 `spine` 取一份整章排版：`last` 只当缓存，只有它正好是这一章才
    /// 直接复用；否则去跨章缓存找，最后才重新排。页、进度、选区、位图都
    /// 走这里，所以调用顺序不影响结果——先量了哪一章、上次画了哪一章都不
    /// 参与判断。
    ///
    /// 调用方拿到的是拥有值；读完用 [`Self::put_chapter_layout`] 放回 `last`。
    fn take_chapter_layout(&mut self, spine: usize) -> Result<LastLayout, EngineError> {
        self.view_check()?;
        let count = self.chapter_count();
        if spine >= count {
            return Err(EngineError::ChapterOutOfRange(spine as u32));
        }
        let (viewport, style) = self.view_config()?;
        let font_rev = self.font_rev;
        let limits = self.limits;
        let matches =
            |layout: &LastLayout| layout.matches(spine, viewport, style, font_rev, limits, None);
        let layout = if self.last.as_ref().is_some_and(&matches) {
            self.last.take().expect("checked above")
        } else if let Some(index) = self.chapters.iter().position(&matches) {
            self.chapters.remove(index)
        } else {
            self.build_layout(spine, viewport, style, None, None)?
        };
        // 页/选区查询以前经 `view_chapter` 顺带量了这一章；保留这个副作用，
        // 否则问过页之后 `view_total_estimate` 仍把这一章当估计值。
        if let Some(flow) = self.flow.as_mut() {
            if !flow.heights.is_measured(spine) {
                flow.heights.set_measured(spine, layout.ir.content_height);
            }
        }
        Ok(layout)
    }

    /// 把 [`Self::take_chapter_layout`] 拿走的整章排版放回 `last`，并让旧的
    /// 那一章进跨章缓存。只负责缓存，不改变这一章已经量过的高度。
    fn put_chapter_layout(&mut self, layout: LastLayout) {
        if let Some(previous) = self.last.replace(layout) {
            self.remember(previous);
        }
    }

    /// 首屏专用：只排到流坐标 `need` 为止。
    ///
    /// 与 [`Self::focus`] 的区别是它接受**前缀**：长章的首帧不必等整章排完。
    /// 前缀放进独立的 `tile` 槽，`last` 保持原样，所以 `blocks()` / 命中 /
    /// 选区不会看到半章。下一次要更远的带子、或任何整章查询，都会退回
    /// [`Self::focus`] 排完整章（一次），之后一直命中。
    ///
    /// 什么时候不排前缀：需要的带子已经覆盖了整章估计高度的一大块——那点
    /// 前缀省不下什么，反而要再排一次整章。
    fn focus_tile(
        &mut self,
        spine: usize,
        viewport: Viewport,
        style: Style,
        need: f32,
    ) -> Result<TileSlot, EngineError> {
        let font_rev = self.font_rev;
        let limits = self.limits;
        let matches =
            |layout: &LastLayout| layout.matches(spine, viewport, style, font_rev, limits, None);
        if self.last.as_ref().is_some_and(&matches) {
            return Ok(TileSlot::Full);
        }
        if let Some(index) = self.chapters.iter().position(&matches) {
            let layout = self.chapters.remove(index);
            self.tile = None;
            if let Some(previous) = self.last.replace(layout) {
                self.remember(previous);
            }
            return Ok(TileSlot::Full);
        }
        let stale_tile = self.tile.as_ref().is_some_and(&matches);
        if stale_tile && self.tile.as_ref().is_some_and(|tile| tile.covers(need)) {
            return Ok(TileSlot::Tile);
        }

        let estimated = match self.flow.as_ref() {
            Some(flow) => flow.heights.height(spine),
            None => f32::INFINITY,
        };
        // 多排一点：断行/孤字修复可能要多看一行，画带子时最后一行不能缺。
        let budget = need + TILE_SLACK;
        // 前缀只排一次。已经有一个不够用的前缀时直接排整章，否则每次滚动
        // 都从头再排一遍，累起来是 O(n²)。
        let bounded =
            !stale_tile && budget.is_finite() && estimated.is_finite() && budget * 4.0 < estimated;
        let layout = self.build_layout(spine, viewport, style, None, bounded.then_some(budget))?;
        if layout.full() {
            self.tile = None;
            if let Some(previous) = self.last.replace(layout) {
                self.remember(previous);
            }
            Ok(TileSlot::Full)
        } else {
            self.tile = Some(layout);
            Ok(TileSlot::Tile)
        }
    }

    fn remember(&mut self, layout: LastLayout) {
        // 首屏前缀不能进整章缓存：它会被当成整章复用，滚动到后面就缺内容。
        if !layout.full() {
            return;
        }
        self.chapters.push(layout);
        // 按字节预算淘汰最旧的整章 IR；小章节能多留几份，大章节不会把四份
        // 几十 MB 的结果同时留在内存里。
        let mut total: usize = self.chapters.iter().map(LastLayout::approx_bytes).sum();
        while self.chapters.len() > CHAPTER_CACHE_MIN && total > CHAPTER_CACHE_BYTES {
            let dropped = self.chapters.remove(0);
            total = total.saturating_sub(dropped.approx_bytes());
        }
    }

    fn build_layout(
        &mut self,
        spine: usize,
        viewport: Viewport,
        style: Style,
        window: Option<BlockWindow>,
        budget: Option<f32>,
    ) -> Result<LastLayout, EngineError> {
        let (mut doc, anchors) = self.backend.chapter(spine).map_err(|error| {
            let message = format!("{error:?}");
            self.last_error = Some(message.clone());
            EngineError::Chapter(message)
        })?;
        // 样式是排版参数，不是文档的一部分：缓存里存的是「解析完」的样子，
        // 换主题只需要重新 `apply`，不必重新解析。
        style.apply(&mut doc);
        self.last_error = None;

        // 语言是排版入参：要在 shape 之前注入，`locl` 之类才会生效。
        if let Some(font) = self.font.as_mut() {
            font.set_language(doc.meta.lang.as_deref());
        }
        // 断行的输入只有「文档 + 字体 + 可用宽度 + 行数预算」。`spine`、`style`、
        // `font_rev` 一变，文档字节就变，所以它们是这里唯一的版本号来源；
        // **页高与 `mode` 故意不在里面**：它们只影响分页。
        let inputs = (spine, style, self.font_rev);
        if self.break_inputs != Some(inputs) {
            self.break_inputs = Some(inputs);
            self.break_rev = self.break_rev.wrapping_add(1);
        }
        let break_rev = self.break_rev;
        let constraint =
            PageConstraint::new(viewport.width, viewport.height).with_margin(viewport.insets);
        let options = LayoutOptions {
            window,
            profile: style.profile(),
            ..LayoutOptions::default()
        };

        // 持久化两种记录：
        //  - 整章（没有窗口、没有预算）：值必须是不截断的整章；
        //  - 首屏前缀（有预算）：键里混进这一屏要多高，值必须是截断的、而且
        //    真的盖住了这一次要的高度。
        //
        // 窗口排版的坐标是独立的（平移到 0 附近），和整章/前缀都不是一回事，
        // 所以窗口不落盘。
        let store_key = match (self.store.as_ref(), window) {
            (Some(_), None) => {
                let fonts = self.font.as_ref().map(FontBook::fingerprint);
                let base = layout_key(&doc, fonts, &constraint, style.profile());
                Some(match budget {
                    None => (base, None),
                    Some(budget) => {
                        // `focus_tile` 传进来的预算是 `need + TILE_SLACK`。
                        let need = (budget - TILE_SLACK).max(0.0);
                        (prefix_key(base, need), Some(need))
                    }
                })
            }
            _ => None,
        };
        let mut cached = None;
        let mut from_store = false;
        if let (Some(store), Some((key, want))) = (self.store.as_deref(), store_key) {
            let Engine { store_buf, .. } = self;
            store_buf.clear();
            if store.get(key, store_buf) {
                match codec::decode::<LayoutResult>(store_buf) {
                    Ok(ir) if ir.spine == doc.meta.spine => {
                        let covered = covered_of(&ir);
                        let fits = match want {
                            None => !ir.truncated,
                            Some(need) => ir.truncated && covered >= need,
                        };
                        if fits {
                            self.store_hits += 1;
                            from_store = true;
                            cached = Some(ir);
                        } else {
                            self.store_misses += 1;
                        }
                    }
                    _ => self.store_misses += 1,
                }
            } else {
                self.store_misses += 1;
            }
        }

        let ir = match cached {
            Some(ir) => ir,
            None => {
                // 拆借用：`env.measurer` 借的是 `self.font`，缓存借的是另一个字段。
                let Engine {
                    font, break_cache, ..
                } = self;
                let env = match font.as_ref() {
                    Some(font) => LayoutEnv {
                        measurer: font,
                        resources: &NoImageSizes,
                    },
                    None => LayoutEnv {
                        measurer: &StubMeasurer,
                        resources: &NoImageSizes,
                    },
                };
                match budget {
                    // 首屏前缀不问 BreakCache：缓存键不含预算，前缀不能当整章。
                    Some(budget) => {
                        Layout::new().layout_bounded(&doc, &env, &constraint, &options, budget)
                    }
                    None => Layout::new().layout_cached(
                        &doc,
                        &env,
                        &constraint,
                        &options,
                        break_cache,
                        break_rev,
                    ),
                }
            }
        };
        // 有界排版到预算就收手：`pages[0].size.h` 是真正覆盖到的高度。
        // 预算比整章还大时 `truncated` 为假，这份就是整章。
        let covered = covered_of(&ir);
        // 只落「拿得出手」的结果：整章要不截断，前缀要真盖住这一屏。不够高
        // 的前缀落下去，下一次重开会读到它、发现不够、再白排一遍。
        if !from_store {
            let fits = match store_key.map(|(_, want)| want) {
                Some(Some(need)) => ir.truncated && covered >= need,
                Some(None) => !ir.truncated,
                None => false,
            };
            if let (Some(store), Some((key, _))) = (self.store.as_deref(), store_key) {
                if fits {
                    if let Ok(bytes) = codec::to_bytes(&ir) {
                        store.put(key, &bytes);
                    }
                }
            }
        }
        let text_color = ebook_ir::default_text_color(&doc);

        Ok(LastLayout {
            spine,
            viewport,
            style,
            font_rev: self.font_rev,
            limits: self.limits,
            ir,
            doc,
            text_color,
            anchors,
            window,
            covered,
        })
    }

    /// 前段缓存的命中/未命中次数。宿主可以据此观察「换页高」有没有真的省下断行。
    pub fn layout_cache_stats(&self) -> (u64, u64) {
        (self.break_cache.hits(), self.break_cache.misses())
    }

    /// 接上宿主的持久化存储（整章 IR + 字形位图）。`None` 关闭。
    ///
    /// 内核不做 I/O；这里只是传一个「u64 键 → 字节」的实现。键里已经包含
    /// 书内容、字体、页宽、样式和策略版本，所以宿主不需要失效逻辑：换书、
    /// 换字体、改设置都会自然落到新键。写入失败不影响阅读。
    ///
    /// 同一个 `Engine` 里已有的缓存不受影响；换存储后新排版会按新存储读写。
    pub fn set_store(&mut self, store: Option<Arc<dyn Store>>) {
        self.store = store;
        self.store_hits = 0;
        self.store_misses = 0;
    }

    /// 脏矩形复用的命中/未命中次数（按帧算）。
    pub fn tile_cache_stats(&self) -> (u64, u64) {
        self.tiles.stats()
    }

    /// 关掉滚动帧的脏矩形复用：每一帧都整块重画。
    ///
    /// 结果逐字节相同（`tests/tile_reuse.rs` 就是这么比的），只有速度不一样。
    /// 调试像素、或者宿主自己做逐帧合成时用得上。
    pub fn set_tile_reuse(&mut self, on: bool) {
        self.tile_reuse = on;
        if !on {
            self.tiles.clear();
        }
    }

    /// 排版 IR 的持久化命中/未命中次数（整章与首屏前缀）。
    ///
    /// 字形位图由 `FontBook` 内部记账，解析结果见 [`Engine::doc_store_stats`]。
    pub fn store_stats(&self) -> (u64, u64) {
        (self.store_hits, self.store_misses)
    }

    /// 当前 `last` 里的 flow IR 是整章吗（`false` = 还没排过整章）。
    ///
    /// `view_tile` 的首屏可能只排了前缀，但前缀放在独立的 `tile` 槽里，
    /// 不会顶替 `last`：`blocks()`、命中、选区看到的永远是整章或上一章。
    pub fn view_complete(&self) -> bool {
        // 有前缀在用，就说明当前屏不是整章（`tile` 只服务正在画的这一章）。
        if self.tile.as_ref().is_some_and(|tile| !tile.full()) {
            return false;
        }
        self.last.as_ref().is_some_and(|last| last.full())
    }

    /// 当前缓存的近似内存占用。用于宿主内存警告时的决策，不要求逐字节精确。
    pub fn memory_usage(&self) -> MemoryUsage {
        // 首屏前缀也算「当前排版产物」：它可能是一大章的头部，必须进预算。
        let layout_bytes = self.last.as_ref().map_or(0, LastLayout::approx_bytes)
            + self.tile.as_ref().map_or(0, LastLayout::approx_bytes);
        let chapters_bytes = self.chapters.iter().map(LastLayout::approx_bytes).sum();
        let flow_bytes = self.break_cache.bytes();
        let image_bytes = self.images.bytes();
        let search_bytes = self.search_cache.bytes();
        let font_bytes = self.font.as_ref().map_or(0, FontBook::cache_bytes);
        let tile_bytes = self.tiles.bytes();
        MemoryUsage {
            layout_bytes,
            chapters_bytes,
            flow_bytes,
            image_bytes,
            search_bytes,
            font_bytes,
            tile_bytes,
            total_bytes: layout_bytes
                .saturating_add(chapters_bytes)
                .saturating_add(flow_bytes)
                .saturating_add(image_bytes)
                .saturating_add(search_bytes)
                .saturating_add(font_bytes)
                .saturating_add(tile_bytes),
        }
    }

    /// 丢掉可再生的缓存，保留当前页 IR。
    ///
    /// 适合 iOS/Android 的内存警告：跨章 IR、断行缓存、图片 RGBA、字体位图
    /// 全部释放；当前页仍能继续画。宿主若还需要更多，可以重新
    /// [`layout`](Self::layout) 或直接 drop `Engine`。
    pub fn trim_memory(&mut self) {
        self.tile = None;
        self.tiles.clear();
        self.chapters.clear();
        self.break_cache.clear();
        self.search_cache.clear();
        self.images.clear();
        if let Some(font) = self.font.as_ref() {
            font.clear_caches();
        }
    }

    /// 一章的图片表。`image_id` 就是这里的下标；不读「上次排了哪章」。
    pub fn view_images(&mut self, spine: usize) -> Result<&[ebook_ir::ImageMeta], EngineError> {
        let (viewport, style) = self.view_config()?;
        let count = self.chapter_count();
        if spine >= count {
            return Err(EngineError::ChapterOutOfRange(spine as u32));
        }
        self.focus(spine, viewport, style)?;
        Ok(self
            .last
            .as_ref()
            .map_or(&[], |layout| layout.doc.images.as_slice()))
    }

    /// 全分辨率预览一章里的一张图。页面渲染走降采样缓存，这条路径给宿主
    /// 的“点击查看原图”用；两者缓存键不同，互不污染。
    pub fn view_image_full(
        &mut self,
        spine: usize,
        id: ImageId,
    ) -> Result<Option<Arc<ImageData>>, EngineError> {
        let src = match self
            .view_images(spine)?
            .get(id as usize)
            .and_then(|img| img.src.clone())
        {
            Some(src) => src,
            None => return Ok(None),
        };
        if let Some(hit) = self.images.get(&src, 0, 0) {
            return Ok(Some(hit));
        }
        let decoded = self
            .backend
            .asset_owned(&src)
            .and_then(|(bytes, _)| ebook_format::image::decode_image(&bytes))
            .map(Arc::new);
        let hit = decoded.clone();
        self.images
            .insert(src, 0, 0, decoded, self.limits.image_cache_bytes);
        Ok(hit)
    }

    // ------------------------------------------------------- 连续滚动

    /// 设置 flow 的视口/样式并建立高度估计。**不排版任何章，也不保存位置**。
    ///
    /// 位置由宿主保存为 [`ViewPos`]。这里只做两件事：记住 viewport/style，
    /// 为每章算一个估计高度（只给滚动条）。
    ///
    /// `viewport` 是**整框**：`width`/`height` 是滚动容器的完整尺寸，
    /// `insets` 是这个框里的四边距。引擎自己用 `height - top - bottom` 得到
    /// 正文高度；宿主不要把上下边距先减掉再把 `top`/`bottom` 传 0。
    ///
    /// 同样的视口/样式/字体再调一次不会丢失已实测的高度；字体换了会把实测值
    /// 退回估计值（旧高度属于旧字体），但保留配置。
    pub fn view_begin(&mut self, viewport: Viewport, style: Style) -> Result<usize, EngineError> {
        let count = self.chapter_count();
        if count == 0 {
            return Err(EngineError::NoBook);
        }
        let keep = self
            .flow
            .as_ref()
            .is_some_and(|flow| flow.matches(viewport, style, self.font_rev, count));
        if !keep {
            self.tile = None;
            let estimates = self.estimates(viewport, style);
            let key = self.height_key(viewport, style);
            let reuse = self.flow.as_ref().is_some_and(|flow| {
                flow.viewport == viewport && flow.style == style && flow.count() == count
            });
            if reuse {
                // 只有字体版本变了：保留章数/视口，实测高度作废、退回估计。
                let flow = self.flow.as_mut().expect("checked above");
                flow.font_rev = self.font_rev;
                flow.heights = HeightIndex::with_estimates(estimates, key);
            } else {
                self.flow = Some(ViewState::new(
                    viewport,
                    style,
                    self.font_rev,
                    HeightIndex::with_estimates(estimates, key),
                ));
            }
        }
        // 章节缓存可以跨会话复用；参数变了的条目留着只占内存。
        self.chapters.retain(|entry| {
            entry.viewport == viewport && entry.style == style && entry.font_rev == self.font_rev
        });
        Ok(count)
    }

    /// 实测一章的内容高度。只排这一章；失败按 0 高记录，`ok` 会说明。
    pub fn view_chapter(&mut self, index: usize) -> Result<ViewChapter, EngineError> {
        self.view_check()?;
        let count = self.chapter_count();
        if index >= count {
            return Err(EngineError::ChapterOutOfRange(index as u32));
        }
        self.view_measure(index)?;
        // A measured chapter is not necessarily the focused one: another
        // `view_chapter` may have run since. Page/hit/link/selection calls
        // answer for `last`, so measuring a chapter also makes it current.
        let (viewport, style) = self.view_config()?;
        self.focus(index, viewport, style)?;
        self.flow
            .as_ref()
            .map(|flow| flow.chapter(index))
            .ok_or(EngineError::NoFlow)
    }

    /// 一章的估计高度，不排版。
    pub fn view_estimate(&mut self, index: usize) -> Result<ViewChapter, EngineError> {
        self.view_check()?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        if index >= flow.count() {
            return Err(EngineError::ChapterOutOfRange(index as u32));
        }
        Ok(flow.chapter(index))
    }

    /// 全书章节表，会实测每一章。
    pub fn view_chapters(&mut self) -> Result<Vec<ViewChapter>, EngineError> {
        self.view_check()?;
        let count = self.chapter_count();
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            self.view_measure(index)?;
            let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
            out.push(flow.chapter(index));
        }
        Ok(out)
    }

    /// 全书章节表，但不排版：未实测的章用估计高度。
    pub fn view_chapters_estimated(&mut self) -> Result<Vec<ViewChapter>, EngineError> {
        self.view_check()?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok((0..flow.count()).map(|index| flow.chapter(index)).collect())
    }

    /// 高度索引的当前状态：估计总高、已实测章数、总章数。
    pub fn view_metrics(&mut self) -> Result<ViewMetrics, EngineError> {
        self.view_check()?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok(ViewMetrics {
            total_estimate: flow.heights.total(),
            measured: flow.heights.measured_count() as u32,
            count: flow.count() as u32,
        })
    }

    /// 全书估计总高（滚动条 contentSize）。**不排整本书**。
    pub fn view_total_estimate(&mut self) -> Result<f32, EngineError> {
        self.view_check()?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok(flow.heights.total())
    }

    /// 导出已实测的高度表。键含书指纹/视口/样式/字体版本。
    pub fn view_index_export(&mut self) -> Result<Vec<u8>, EngineError> {
        self.view_check()?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok(flow.heights.export())
    }

    /// 导入高度表。键或章数不匹配时返回 `false`，不部分应用。
    pub fn view_index_import(&mut self, bytes: &[u8]) -> Result<bool, EngineError> {
        self.view_check()?;
        let flow = self.flow.as_mut().ok_or(EngineError::NoFlow)?;
        Ok(flow.heights.import(bytes))
    }

    /// 位置规范化：把 `y` 折回 `[0, height)`。只测相邻章。
    pub fn view_normalize(&mut self, pos: ViewPos) -> Result<ViewPos, EngineError> {
        self.view_check()?;
        let count = self.chapter_count();
        if count == 0 {
            return Err(EngineError::NoBook);
        }
        let mut spine = pos.spine as usize;
        if spine >= count {
            spine = count - 1;
        }
        let mut y = if pos.y.is_finite() { pos.y } else { 0.0 };

        // 向前走：y < 0 时用上一章的高度补。
        let mut steps = 0usize;
        while y < 0.0 && spine > 0 {
            spine -= 1;
            let h = self.view_exact_height(spine)?;
            y += h;
            steps += 1;
            if steps > count {
                break;
            }
        }
        if y < 0.0 {
            y = 0.0;
        }

        // 向后走：y >= 本章高度时减去本章，进入下一章。
        let mut steps = 0usize;
        loop {
            // 只要 `y` 还没超过当前估计高度，就不必实测：首屏不该为滚动条
            // 的精确高度付一次整章排版。越过了才量。
            let h = self.view_span_height(spine, y + 1.0)?;
            if h <= 0.0 {
                if spine + 1 < count {
                    spine += 1;
                    steps += 1;
                    if steps > count {
                        break;
                    }
                    continue;
                }
                break;
            }
            if y < h {
                break;
            }
            if spine + 1 >= count {
                y = h;
                break;
            }
            y -= h;
            spine += 1;
            steps += 1;
            if steps > count {
                break;
            }
        }

        Ok(ViewPos {
            spine: spine as u32,
            y,
        })
    }

    /// 从 `pos` 步进 `dy` 点。宿主自己做手势/跟手滑动时用它；跨章会测相邻章。
    pub fn view_advance(&mut self, pos: ViewPos, dy: f32) -> Result<ViewPos, EngineError> {
        let pos = self.view_normalize(pos)?;
        let count = self.chapter_count();
        let mut spine = pos.spine as usize;
        let mut y = pos.y;
        if !dy.is_finite() || dy == 0.0 {
            return Ok(ViewPos {
                spine: spine as u32,
                y,
            });
        }
        if dy > 0.0 {
            y += dy;
            let mut steps = 0usize;
            loop {
                let h = self.view_span_height(spine, y + 1.0)?;
                if y < h || spine + 1 >= count {
                    break;
                }
                y -= h;
                spine += 1;
                steps += 1;
                if steps > count {
                    break;
                }
            }
            let h = self.view_span_height(spine, y + 1.0)?;
            if y > h {
                y = h;
            }
        } else {
            y += dy;
            while y < 0.0 && spine > 0 {
                spine -= 1;
                y += self.view_exact_height(spine)?;
            }
            if y < 0.0 {
                y = 0.0;
            }
        }
        Ok(ViewPos {
            spine: spine as u32,
            y,
        })
    }

    /// 位置 → 估计全书偏移。只给滚动条/进度条，不参与内容定位。
    pub fn view_offset(&mut self, pos: ViewPos) -> Result<f32, EngineError> {
        let pos = self.view_normalize(pos)?;
        self.view_check()?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok(flow.heights.top(pos.spine as usize) + pos.y)
    }

    /// 估计全书偏移 → 位置。只给滚动条拖拽；未实测的章用估计值。
    pub fn view_pos_at_offset(&mut self, offset: f32) -> Result<ViewPos, EngineError> {
        self.view_check()?;
        let count = self.chapter_count();
        if count == 0 {
            return Err(EngineError::NoBook);
        }
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        let total = flow.heights.total();
        let offset = if offset.is_finite() {
            offset.clamp(0.0, total.max(0.0))
        } else {
            0.0
        };
        let Some(spine) = flow.heights.locate(offset) else {
            let last = count - 1;
            return Ok(ViewPos {
                spine: last as u32,
                y: flow.heights.height(last),
            });
        };
        let top = flow.heights.top(spine);
        Ok(ViewPos {
            spine: spine as u32,
            y: (offset - top).max(0.0),
        })
    }

    /// 一屏由哪几段组成。段按 `dst_y` 连续；只向后走。
    fn view_window(&mut self, pos: ViewPos, height: f32) -> Result<Vec<FlowSegment>, EngineError> {
        if !height.is_finite() || height <= 0.0 {
            return Err(EngineError::Render(format!(
                "flow window height is not a box: {height}"
            )));
        }
        let pos = self.view_normalize(pos)?;
        let count = self.chapter_count();
        let mut segments = Vec::new();
        let mut spine = pos.spine as usize;
        let mut src_y = pos.y.max(0.0);
        let mut dst_y = 0.0f32;
        let mut remaining = height;
        while remaining > 0.0 && spine < count {
            // 请求的带子落在估计高度以内时用估计值：段的 `src_y`/`height`
            // 与章高无关，只有“是否跨到下一章”需要知道章高。
            let h = self.view_span_height(spine, src_y + remaining)?;
            let take = (h - src_y).max(0.0).min(remaining);
            if take > 0.0 {
                segments.push(FlowSegment {
                    spine,
                    src_y,
                    dst_y,
                    height: take,
                });
                dst_y += take;
                remaining -= take;
            }
            spine += 1;
            src_y = 0.0;
        }
        Ok(segments)
    }

    /// 位置 + 视口内点 → 原文位置。`viewport_y` 以视口顶边为 0。
    pub fn view_hit(
        &mut self,
        pos: ViewPos,
        x: f32,
        viewport_y: f32,
    ) -> Result<Option<ViewHit>, EngineError> {
        let (viewport, style) = self.view_config()?;
        let height = viewport.height;
        let segments = self.view_window(pos, height)?;
        let viewport_y = if viewport_y.is_finite() {
            viewport_y.max(0.0)
        } else {
            0.0
        };
        let Some(segment) = segments.iter().find(|segment| {
            viewport_y >= segment.dst_y && viewport_y < segment.dst_y + segment.height
        }) else {
            return Ok(None);
        };
        let local_y = segment.src_y + (viewport_y - segment.dst_y);
        // 只排到命中点所在的行：首屏刚上屏就点一下，不该为整章排版付钱。
        // 前缀够用就用前缀，不够时 `focus_tile` 会退回整章。
        let slot = self.focus_tile(segment.spine, viewport, style, local_y + 1.0)?;
        let layout = match slot {
            TileSlot::Full => self.last.take(),
            TileSlot::Tile => self.tile.take(),
        }
        .ok_or(EngineError::NoLayout)?;
        let hit = Reader::new(&layout.ir).hit_flow(PointF::new(x, local_y));
        let line_y = hit
            .as_ref()
            .and_then(|hit| line_y_of(&layout.ir, 0, hit.line))
            .unwrap_or(local_y);
        let locator = hit.as_ref().and_then(|hit| {
            locator_in(
                &layout,
                Location {
                    page: 0,
                    line: hit.line,
                    byte: hit.byte,
                },
            )
        });
        match slot {
            TileSlot::Full => self.last = Some(layout),
            TileSlot::Tile => self.tile = Some(layout),
        }
        let Some(hit) = hit else {
            return Ok(None);
        };
        let Some(locator) = locator else {
            return Ok(None);
        };
        Ok(Some(ViewHit {
            spine: segment.spine as u32,
            line: hit.line,
            byte: hit.byte,
            y: line_y,
            locator,
        }))
    }

    /// 位置 + 视口内点 → 链接地址。分页/滚动共用。
    pub fn view_link_at(
        &mut self,
        pos: ViewPos,
        x: f32,
        viewport_y: f32,
    ) -> Result<Option<String>, EngineError> {
        let (viewport, style) = self.view_config()?;
        let segments = self.view_window(pos, viewport.height)?;
        let viewport_y = if viewport_y.is_finite() {
            viewport_y.max(0.0)
        } else {
            0.0
        };
        let Some(segment) = segments.iter().find(|segment| {
            viewport_y >= segment.dst_y && viewport_y < segment.dst_y + segment.height
        }) else {
            return Ok(None);
        };
        let local_y = segment.src_y + (viewport_y - segment.dst_y);
        let slot = self.focus_tile(segment.spine, viewport, style, local_y + 1.0)?;
        let layout = match slot {
            TileSlot::Full => self.last.take(),
            TileSlot::Tile => self.tile.take(),
        }
        .ok_or(EngineError::NoLayout)?;
        let href = Reader::new(&layout.ir)
            .link_at_flow(PointF::new(x, local_y))
            .map(str::to_string);
        match slot {
            TileSlot::Full => self.last = Some(layout),
            TileSlot::Tile => self.tile = Some(layout),
        }
        Ok(href)
    }

    /// 稳定 locator → 当前排版里的行/字节位置。显式带 `spine`，不读 `last`。
    pub fn view_locate(
        &mut self,
        spine: usize,
        locator: &Locator,
    ) -> Result<Option<Location>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let location = locate_in(&layout, locator);
        self.put_chapter_layout(layout);
        Ok(location)
    }

    /// 行号 + 行内字节 → 稳定 locator。显式带 `spine`，不读 `last`。
    pub fn view_locator(
        &mut self,
        spine: usize,
        line: u32,
        byte: u32,
    ) -> Result<Option<Locator>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let locator = locator_in(
            &layout,
            Location {
                page: 0,
                line,
                byte,
            },
        );
        self.put_chapter_layout(layout);
        Ok(locator)
    }

    /// 两个行内位置 → 稳定区间。显式带 `spine`，不读 `last`。
    pub fn view_locator_range(
        &mut self,
        spine: usize,
        a: Location,
        b: Location,
    ) -> Result<Option<LocatorRange>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let start = locator_in(&layout, a);
        let end = locator_in(&layout, b);
        self.put_chapter_layout(layout);
        Ok(match (start, end) {
            (Some(start), Some(end)) => Some(LocatorRange { start, end }),
            _ => None,
        })
    }

    /// 一行的原文。长按选词用它，显式带 `spine`，不读 `last`。
    pub fn view_line_text(
        &mut self,
        spine: usize,
        line: u32,
    ) -> Result<Option<String>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let text = layout.ir.line(line).and_then(|item| {
            selection_in(
                &layout,
                Location {
                    page: 0,
                    line,
                    byte: 0,
                },
                Location {
                    page: 0,
                    line,
                    byte: item.src.len,
                },
            )
            .map(|selection| selection.text)
            .filter(|text| !text.is_empty())
        });
        self.put_chapter_layout(layout);
        Ok(text)
    }

    /// 两个稳定 locator → 选区。端点可以在不同章；每一章返回一段。
    ///
    /// 矩形是各章的**章内流坐标**，宿主按 `segment.spine` 贴到对应章。
    /// 这是滚动模式跨章选择的唯一入口；不再要求“先排版某一章”。
    pub fn view_select(
        &mut self,
        a: &Locator,
        b: &Locator,
    ) -> Result<Option<ViewSelection>, EngineError> {
        let (start, end) = if (a.spine, a.node, a.offset) <= (b.spine, b.node, b.offset) {
            (*a, *b)
        } else {
            (*b, *a)
        };
        let count = self.chapter_count();
        if start.spine as usize >= count || end.spine as usize >= count {
            return Ok(None);
        }

        let mut segments = Vec::new();
        for spine in start.spine..=end.spine {
            let layout = self.take_chapter_layout(spine as usize)?;
            let first = Location {
                page: 0,
                line: 0,
                byte: 0,
            };
            let last_line = layout.ir.runs.lines.len().saturating_sub(1);
            let last_byte = layout
                .ir
                .line(last_line as u32)
                .map_or(0, |line| line.src.len);
            let last = Location {
                page: 0,
                line: last_line as u32,
                byte: last_byte,
            };
            let a_loc = if spine == start.spine {
                locate_in(&layout, &start)
            } else {
                Some(first)
            };
            let b_loc = if spine == end.spine {
                locate_in(&layout, &end)
            } else {
                Some(last)
            };
            let segment = match (a_loc, b_loc) {
                (Some(a_loc), Some(b_loc)) => {
                    selection_in(&layout, a_loc, b_loc).and_then(|selection| {
                        let start_fallback = (spine == start.spine).then_some(start);
                        let end_fallback = (spine == end.spine).then_some(end);
                        Some(SelectionSegment {
                            spine,
                            start: locator_in(&layout, selection.start).or(start_fallback)?,
                            end: locator_in(&layout, selection.end).or(end_fallback)?,
                            rects: selection.rects,
                            text: selection.text,
                        })
                    })
                }
                _ => None,
            };
            self.put_chapter_layout(layout);
            let Some(segment) = segment else {
                return Ok(None);
            };
            if !segment.text.is_empty() || !segment.rects.is_empty() {
                segments.push(segment);
            }
        }

        let text = segments
            .iter()
            .map(|segment| segment.text.trim_end_matches('\n'))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Some(ViewSelection {
            start,
            end,
            segments,
            text,
        }))
    }

    /// 行号 → 位置（行盒顶边）。目录/链接跳转用它。
    pub fn view_line(&mut self, spine: usize, line: u32) -> Result<Option<ViewPos>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let y = line_y_of(&layout.ir, 0, line);
        self.put_chapter_layout(layout);
        Ok(y.map(|y| ViewPos {
            spine: spine as u32,
            y,
        }))
    }

    /// `#fragment` 锚点 → 行号。这一章没有这个锚点时返回 `None`。
    pub fn view_fragment_line(
        &mut self,
        spine: usize,
        fragment: &str,
    ) -> Result<Option<u32>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let line = fragment_line_in(&layout, fragment);
        self.put_chapter_layout(layout);
        Ok(line)
    }

    /// `#fragment` 锚点 → 位置（行盒顶边）。这一章没有这个锚点时返回 `None`。
    pub fn view_anchor(
        &mut self,
        spine: usize,
        fragment: &str,
    ) -> Result<Option<ViewPos>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let y = fragment_line_in(&layout, fragment).and_then(|line| line_y_of(&layout.ir, 0, line));
        self.put_chapter_layout(layout);
        Ok(y.map(|y| ViewPos {
            spine: spine as u32,
            y,
        }))
    }

    /// 一章的页数。按 `spine` 取/建排版，不看 `last` 是哪一章。
    pub fn view_page_count(&mut self, spine: usize) -> Result<u32, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let count = layout.ir.pages.len() as u32;
        self.put_chapter_layout(layout);
        Ok(count)
    }

    /// 一章里一页的元数据。页号越界或没有这一章时 `None`。
    pub fn view_page_info(
        &mut self,
        spine: usize,
        page: u32,
    ) -> Result<Option<PageBox>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let info = layout
            .ir
            .pages
            .get(page as usize)
            .filter(|item| item.index == page)
            .map(|item| PageBox {
                index: item.index,
                count: layout.ir.pages.len() as u32,
                start: item.origin.y,
                width: item.size.w,
                height: item.size.h,
                inset: item.inset,
                line_from: item.lines.start,
                line_len: item.lines.len,
                progress: layout.reader().progress(Location {
                    page: item.index,
                    line: item.lines.start,
                    byte: 0,
                }),
            });
        self.put_chapter_layout(layout);
        Ok(info)
    }

    /// 章内流坐标 `y` 落在哪一页。`y < 0` 当 0；`y >= 章高` 当最后一页。
    /// 页边界（`y == start`）属于该页。没有这一章或没有页时 `None`。
    pub fn view_page_at(&mut self, spine: usize, y: f32) -> Result<Option<u32>, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let page = page_at_in(&layout.ir, y);
        self.put_chapter_layout(layout);
        Ok(page)
    }

    /// 章内进度 0..=1：只看这一章自己的排版，不依赖其它章量过没有。
    ///
    /// **只用于显示**，不是可持久化的位置：排版、字号、边距一变它就会变。
    /// 宿主保存阅读位置仍然只存 locator。
    pub fn view_chapter_progress(&mut self, spine: usize, y: f32) -> Result<f32, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let height = layout.ir.content_height;
        let progress = if height > 0.0 && height.is_finite() {
            let y = if y.is_finite() { y } else { 0.0 };
            (y / height).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.put_chapter_layout(layout);
        Ok(progress)
    }

    /// 位置 → 全书进度 0..=1。这是**全书估计值**：分子/分母都来自高度索引，
    /// 未量过的章还是估计高度。只给进度条/滚动条；章内刻度和页定位用
    /// [`Self::view_chapter_progress`] / [`Self::view_page_at`]。
    pub fn view_progress(&mut self, pos: ViewPos) -> Result<f32, EngineError> {
        let pos = self.view_normalize(pos)?;
        self.view_check()?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        let total = flow.heights.total();
        if total <= 0.0 {
            return Ok(0.0);
        }
        let count = flow.count();
        if pos.spine as usize + 1 == count && pos.y >= flow.heights.height(count - 1) {
            // 书尾就是 1，不因为前面几章还是估计值而差一点。
            return Ok(1.0);
        }
        let offset = flow.heights.top(pos.spine as usize) + pos.y;
        Ok((offset / total).clamp(0.0, 1.0))
    }

    /// 一屏的时间顺序由这一章的排版决定；`view_fingerprint` 把这些输入压成
    /// 一个短串，宿主可以直接拼进页/带子的文件名。
    pub fn view_fingerprint(&self) -> Option<String> {
        let flow = self.flow.as_ref()?;
        let font = self.font.as_ref().map(FontBook::fingerprint).unwrap_or(0);
        Some(format!(
            "v1-{:016x}",
            view_fingerprint_hash(flow.viewport, flow.style, font)
        ))
    }

    /// 画一屏。`pos` 是视口顶边，`height` 是视口高（点）。
    ///
    /// 像素是复制出来的一份。滚动时每一帧都调它，等于每帧多拷一遍整屏
    /// （1.5 MB 起步）；宿主能直接用引擎持有的那块缓冲就改用
    /// [`Engine::view_tile_view`]，要自己给画布就改用 [`Engine::view_tile_into`]。
    #[allow(clippy::too_many_arguments)]
    pub fn view_tile(
        &mut self,
        pos: ViewPos,
        height: f32,
        scale: f32,
        ink: u32,
        paper: u32,
        bold: bool,
    ) -> Result<Bitmap, EngineError> {
        Ok(self
            .view_tile_with(
                pos,
                height,
                scale,
                ink,
                paper,
                bold,
                WindowOptions::default(),
            )?
            .expect("an uncancelled window draws"))
    }

    /// 同 [`Engine::view_tile`]，但可以“只画字”或者中途收工。
    #[allow(clippy::too_many_arguments)]
    pub fn view_tile_with(
        &mut self,
        pos: ViewPos,
        height: f32,
        scale: f32,
        ink: u32,
        paper: u32,
        bold: bool,
        opts: WindowOptions<'_>,
    ) -> Result<Option<Bitmap>, EngineError> {
        Ok(self
            .view_tile_view(pos, height, scale, ink, paper, bold, opts)?
            .map(|tile| Bitmap {
                width: tile.width,
                height: tile.height,
                rgba: tile.rgba.to_vec(),
            }))
    }

    /// 一屏在 `scale` 下占多少设备像素：`view_tile_into` 要的缓冲是
    /// `width * height * 4` 字节。
    pub fn view_tile_size(&self, height: f32, scale: f32) -> (u32, u32) {
        let (viewport, _) = match self.view_config() {
            Ok(config) => config,
            Err(_) => (Viewport::new(0.0, height), Style::default()),
        };
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.25, 4.0)
        } else {
            1.0
        };
        let width = (viewport.width * scale).round().max(1.0) as u32;
        let rows = (height * scale).round().max(1.0) as u32;
        (width, rows)
    }

    /// 画一屏到宿主的画布（`view_tile_size` 给的尺寸，`width * height * 4` 字节）。
    ///
    /// 省掉的是每帧一次整屏分配和一次整屏拷贝；像素与 [`Engine::view_tile`]
    /// 逐字节相同。返回 `false` 表示这一帧被取消了（`opts.cancel`），画布内容
    /// 未定义。
    #[allow(clippy::too_many_arguments)]
    pub fn view_tile_into(
        &mut self,
        pos: ViewPos,
        height: f32,
        scale: f32,
        ink: u32,
        paper: u32,
        bold: bool,
        opts: WindowOptions<'_>,
        canvas: &mut [u8],
    ) -> Result<bool, EngineError> {
        let Some(tile) = self.view_tile_view(pos, height, scale, ink, paper, bold, opts)? else {
            return Ok(false);
        };
        if canvas.len() < tile.rgba.len() {
            return Err(EngineError::Render(format!(
                "flow tile needs {} bytes, canvas has {}",
                tile.rgba.len(),
                canvas.len()
            )));
        }
        canvas[..tile.rgba.len()].copy_from_slice(tile.rgba);
        Ok(true)
    }

    /// 画一屏，像素借给调用方：**零拷贝**，缓冲由引擎持有，下一次画同一块
    /// 瓦片时整块复用（滚动时不再铺纸、不再留底，也不搬第二块缓冲）。
    ///
    /// 借出的切片只在下一次调用 `Engine` 的绘制/排版方法之前有效。
    #[allow(clippy::too_many_arguments)]
    pub fn view_tile_view(
        &mut self,
        pos: ViewPos,
        height: f32,
        scale: f32,
        ink: u32,
        paper: u32,
        bold: bool,
        opts: WindowOptions<'_>,
    ) -> Result<Option<Tile<'_>>, EngineError> {
        if !height.is_finite() || height <= 0.0 {
            return Err(EngineError::Render(format!(
                "flow window height is not a box: {height}"
            )));
        }
        let (viewport, style) = self.view_config()?;
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.25, 4.0)
        } else {
            1.0
        };
        // 视口顶边对齐到设备像素：相邻瓦片的字形亚像素相位相同。
        let pos = self.view_normalize(pos)?;
        let pos = ViewPos {
            spine: pos.spine,
            y: (pos.y * scale).round() / scale,
        };
        let mut segments = self.view_window(pos, height)?;
        // 段高用的是估计高度时，可能高估本章：带子里本该接着画下一章。
        // 画之前先确认每一段都被真的排到了；不够就实测这一章再重算段。
        // 估计偏低的情况在 `view_span_height` 里已经处理（会实测）。
        let mut retried = 0;
        loop {
            let mut short = None;
            for segment in &segments {
                let slot = self.focus_tile(
                    segment.spine,
                    viewport,
                    style,
                    segment.src_y + segment.height,
                )?;
                let covered = match slot {
                    TileSlot::Full => self.last.as_ref().map_or(0.0, |last| last.covered),
                    TileSlot::Tile => self.tile.as_ref().map_or(0.0, |tile| tile.covered),
                };
                // 覆盖不到段底有两种原因：估计高度高估了这一章，或者
                // 超长段落被字符上限截短了。两种情况都只能实测整章；
                // 短章节本来也要排，长的只会在真的不够时付一次。
                if covered + 0.01 < segment.src_y + segment.height {
                    short = Some(segment.spine);
                    break;
                }
            }
            let Some(spine) = short else {
                break;
            };
            self.view_measure(spine)?;
            segments = self.view_window(pos, height)?;
            retried += 1;
            if retried > 4 {
                break;
            }
        }
        let width = (viewport.width * scale).round().max(1.0) as u32;
        let rows = (height * scale).round().max(1.0) as u32;
        if (width as u64) * (rows as u64) > self.limits.max_page_pixels {
            return Err(EngineError::TooLarge {
                width,
                height: rows,
            });
        }

        let paper_key = paper;
        let paper = if paper == 0 {
            Rgba8::WHITE
        } else {
            unpack_rgba(paper)
        };
        // 上一帧的瓦片还能不能用：视口、样式、字体版本、内容指纹、这屏由哪几段
        // 拼成，全都一样、位置又只差整数个设备像素时才搬行（见 `tile_cache`）。
        let key = TileKey {
            width,
            rows,
            scale,
            ink,
            paper: paper_key,
            bold,
            spine: pos.spine as usize,
            y_dev: (pos.y as f64 * scale as f64).round() as i64,
            viewport,
            style,
            font_rev: self.font_rev,
            limits: self.limits,
            content: self.fingerprint,
            cuts: match self.flow.as_ref() {
                Some(flow) => segments
                    .iter()
                    .map(|segment| (segment.spine, flow.heights.top(segment.spine).to_bits()))
                    .collect(),
                None => Vec::new(),
            },
        };
        // 只画字的那一版和半路收工的帧都是临时的，不进缓存也不复用。
        let reusable = self.tile_reuse && !opts.skip_images && opts.cancel.is_none();
        // 整屏重画：没有可搬的行，从头铺纸。
        let mut plan = tile_cache::Plan {
            skip: 0,
            paint: [Some((0, rows)), None],
        };
        // 上一帧的像素连同它的缓冲一起拿回来：同一块内存上原地搬行、原地画，
        // 不用第二块缓冲，也不用重新分配。
        let mut reused_from = None;
        let mut pixels = None;
        match self.tiles.take() {
            Some((prev, previous)) => {
                if reusable {
                    match tile_cache::plan(&prev, &key) {
                        Some(reuse) => {
                            self.tiles.hit();
                            plan = reuse;
                            reused_from = Some(previous);
                        }
                        None => {
                            self.tiles.miss();
                            // 形状一样时连这块缓冲也不扔：整屏重画照样省一次分配。
                            if previous.len() == width as usize * rows as usize {
                                pixels = Some(previous);
                            }
                        }
                    }
                }
            }
            None => self.tiles.miss(),
        }

        // 拿回来的是上一帧的缓冲（尺寸一样就还能用），否则新分配一块白纸。
        let (mut surface, recycled) = match pixels.or_else(|| reused_from.take()) {
            Some(pixels) => (RgbaSurface::from_pixels(width, rows, pixels, paper), true),
            None => (RgbaSurface::new(width, rows), false),
        };
        if ink != 0 {
            surface.set_tone(Some(Tone::text(unpack_rgba(ink))));
        }
        let reuse_hit = plan.paint.iter().any(|band| band.is_none());
        if reuse_hit {
            // 先把没动的行整块挪上去，再把新露出来的那一条铺成纸。
            // 顺序不能反：搬的源区和新露的带子是重叠的。
            surface.shift_rows(plan.skip);
            for (first, last) in plan.paint.into_iter().flatten() {
                surface.clear_rows(first, last, paper);
            }
        } else if recycled || paper != Rgba8::WHITE {
            // 复用来的缓冲里还是上一帧的像素，必须整屏铺纸；新缓冲本来就是白纸。
            surface.clear(paper);
        }

        // 图没解开时画的是占位虚线：那是「暂时」的样子，画过它的瓦片不留缓存，
        // 否则下一帧会把虚线整行搬到已经解好图的一屏上。
        let mut placeholder = 0usize;
        for (first, last) in plan.paint.into_iter().flatten() {
            if last <= first {
                continue;
            }
            if opts.cancel.is_some_and(|cancel| cancel.is_cancelled()) {
                self.tiles.clear();
                return Ok(None);
            }
            // 设备行 → 这一屏里的流坐标，两头都放宽一像素：op 的选择宁宽勿窄，
            // 真正的边界是下面这个设备像素上的 clip。
            let screen_top = first as f32 / scale - 1.0;
            let screen_bottom = last as f32 / scale + 1.0;
            surface.push_clip(RectF::new(
                0.0,
                first as f32,
                width as f32,
                (last - first) as f32,
            ));
            for segment in &segments {
                // 每一段在屏幕上的起点是 `dst_y`，所以同样的设备行落在它自己章内的
                // 坐标要减掉这一段之前的高度。拿首段的 `pos.y` 去夹，跨缝的带子
                // 后半截就一条 op 也选不中（整截空白）。
                let local_top = segment.src_y + screen_top - segment.dst_y;
                let local_bottom = segment.src_y + screen_bottom - segment.dst_y;
                let top = local_top.max(segment.src_y);
                let bottom = local_bottom.min(segment.src_y + segment.height);
                if bottom <= top {
                    continue;
                }
                // 首屏可能只排到这一带子的底边；前缀放在 `tile` 槽里。
                let slot = self.focus_tile(
                    segment.spine,
                    viewport,
                    style,
                    segment.src_y + segment.height,
                )?;
                let layout = match slot {
                    TileSlot::Full => self.last.take(),
                    TileSlot::Tile => self.tile.take(),
                }
                .ok_or(EngineError::NoLayout)?;
                if ink != 0 {
                    surface.set_ink_replacing(Some(unpack_rgba(ink)), layout.text_color);
                }
                {
                    let mut res = PageResources {
                        font: self.font.as_mut(),
                        bold,
                        book: &self.backend,
                        images: &layout.doc.images,
                        srcs: Vec::new(),
                        cache: &mut self.images,
                        budget: self.limits.image_cache_bytes,
                        decoded: 0,
                        failed: 0,
                        store: self.store.as_deref(),
                    };
                    let mut scaled = ScaledSurface::new(&mut surface, scale);
                    // 平移量取整段的值（`src_y - dst_y`），不是这一条带子的：
                    // 同一块位置整段画和分带画才有逐位相同的落点。
                    ebook_render::paint_flow_band(
                        &layout.ir,
                        0,
                        segment.src_y - segment.dst_y,
                        (top, bottom),
                        &mut scaled,
                        &mut res,
                        opts,
                    )
                    .map_err(|_| EngineError::Render(format!("flow spine {}", segment.spine)))?;
                    placeholder += res.failed;
                }
                match slot {
                    TileSlot::Full => self.last = Some(layout),
                    TileSlot::Tile => self.tile = Some(layout),
                }
            }
            surface.pop_clip();
        }
        surface.finish();
        if reusable && placeholder == 0 {
            self.tiles.store(key, surface.into_pixels());
            let tile = pixels_as_bytes(self.tiles.pixels());
            Ok(Some(Tile {
                width,
                height: rows,
                rgba: tile,
            }))
        } else {
            // 临时版本（只画字 / 半路收工），或者这一屏的图只画得出占位虚线：
            // 不留缓存，免得下一帧把「暂时」的样子整行搬到别处。像素放在
            // scratch 里借出去，下一次调用即可覆盖。
            self.scratch = surface.into_pixels();
            Ok(Some(Tile {
                width,
                height: rows,
                rgba: pixels_as_bytes(&self.scratch),
            }))
        }
    }

    /// 预热一屏里的图片：解码进缓存，不画。返回这次真解了几张。
    pub fn view_prefetch(
        &mut self,
        pos: ViewPos,
        height: f32,
        scale: f32,
    ) -> Result<usize, EngineError> {
        let (viewport, style) = self.view_config()?;
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.25, 4.0)
        } else {
            1.0
        };
        let pos = self.view_normalize(pos)?;
        let pos = ViewPos {
            spine: pos.spine,
            y: (pos.y * scale).round() / scale,
        };
        let segments = self.view_window(pos, height)?;
        let mut warmed = 0;
        for segment in segments {
            self.focus(segment.spine, viewport, style)?;
            let layout = self.last.take().ok_or(EngineError::NoLayout)?;
            let part = prefetch_bitmap(
                &layout,
                &self.backend,
                &mut self.images,
                self.limits,
                0,
                segment.src_y,
                segment.height,
                scale,
            );
            self.last = Some(layout);
            warmed += part?;
        }
        Ok(warmed)
    }

    /// flow 配置是否还在（字体换过之后会自动退回估计值，不会丢弃配置）。
    pub fn has_flow(&self) -> bool {
        self.flow.is_some()
    }

    fn view_config(&self) -> Result<(Viewport, Style), EngineError> {
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok((flow.viewport, flow.style))
    }

    fn view_check(&mut self) -> Result<(), EngineError> {
        let Some(flow) = self.flow.as_ref() else {
            return Err(EngineError::NoFlow);
        };
        if flow.font_rev == self.font_rev {
            return Ok(());
        }
        // 字体变了：实测高度不可信，但配置还在。退回估计值，重新量。
        let viewport = flow.viewport;
        let style = flow.style;
        let estimates = self.estimates(viewport, style);
        let key = self.height_key(viewport, style);
        self.tile = None;
        if let Some(flow) = self.flow.as_mut() {
            flow.font_rev = self.font_rev;
            flow.heights = HeightIndex::with_estimates(estimates, key);
        }
        Ok(())
    }

    /// 实测一章。只排这一章；失败按 0 高记录，不向调用方传播（`ok` 会说明）。
    fn view_measure(&mut self, index: usize) -> Result<(), EngineError> {
        self.view_check()?;
        let count = self.chapter_count();
        if index >= count {
            return Err(EngineError::ChapterOutOfRange(index as u32));
        }
        let (viewport, style, measured) = {
            let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
            (flow.viewport, flow.style, flow.heights.is_measured(index))
        };
        if measured {
            return Ok(());
        }
        let height = match self.focus(index, viewport, style) {
            Ok(()) => self
                .last
                .as_ref()
                .map_or(0.0, |last| last.ir.content_height),
            Err(error) => {
                if let Some(flow) = self.flow.as_mut() {
                    flow.heights.set_error(index, error.to_string());
                }
                return Ok(());
            }
        };
        if let Some(flow) = self.flow.as_mut() {
            flow.heights.set_measured(index, height);
        }
        Ok(())
    }

    /// 当前高度，够 `need` 就不实测。
    ///
    /// 估计值只在“带子会不会越出本章”这件事上参与判断；越出了就必须
    /// 实测，因为下一章的起点只能由真实章高决定。首屏/带内滚动因此不必
    /// 为整章排版付钱。
    fn view_span_height(&mut self, index: usize, need: f32) -> Result<f32, EngineError> {
        self.view_check()?;
        let (height, measured) = {
            let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
            (flow.heights.height(index), flow.heights.is_measured(index))
        };
        if measured || (need.is_finite() && need <= height) {
            return Ok(height);
        }
        self.view_measure(index)?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok(flow.heights.height(index))
    }

    fn view_exact_height(&mut self, index: usize) -> Result<f32, EngineError> {
        self.view_measure(index)?;
        let flow = self.flow.as_ref().ok_or(EngineError::NoFlow)?;
        Ok(flow.heights.height(index))
    }

    /// 为全书每一章算一个初始高度。只看章节字节数 + 视口 + 样式，不解压正文。
    fn estimates(&self, viewport: Viewport, style: Style) -> Vec<f32> {
        let count = self.chapter_count();
        let sizes: Vec<Option<u64>> = (0..count)
            .map(|index| self.backend.chapter_size(index))
            .collect();
        let sample = sizes.iter().flatten().copied().next().unwrap_or(16 * 1024);
        let fallback = estimate_height(Some(sample), viewport, style, viewport.height);
        sizes
            .into_iter()
            .map(|size| estimate_height(size.or(Some(sample)), viewport, style, fallback))
            .collect()
    }

    fn height_key(&self, viewport: Viewport, style: Style) -> u64 {
        index_key(self.fingerprint, viewport, style, self.font_rev)
    }

    /// 光栅化 `spine` 章的一页。按 `spine` 取/建排版，不读「上次排了哪章」。
    #[allow(clippy::too_many_arguments)]
    pub fn view_bitmap(
        &mut self,
        spine: usize,
        page: u32,
        scale: f32,
        ink: u32,
        paper: u32,
        bold: bool,
    ) -> Result<Bitmap, EngineError> {
        let layout = self.take_chapter_layout(spine)?;
        let result = render_bitmap(
            &layout,
            &mut self.font,
            &self.backend,
            &mut self.images,
            self.limits,
            page,
            scale,
            ink,
            paper,
            bold,
            self.store.as_deref(),
        );
        self.put_chapter_layout(layout);
        result
    }

    /// 在 `spine` 章的上下文里解析书内链接。显式带章，不读 `last`。
    pub fn view_resolve_link(
        &mut self,
        spine: usize,
        href: &str,
    ) -> Result<Option<LinkTarget>, EngineError> {
        let count = self.chapter_count();
        if spine >= count {
            return Err(EngineError::ChapterOutOfRange(spine as u32));
        }
        Ok(self.backend.resolve_link_from(spine, href))
    }

    /// 全书全文搜索。默认大小写不敏感、按 Unicode 小写比较；中文按子串，
    /// 英文/数字查询要求词边界（`the` 不会命中 `theatre`）。
    ///
    /// 索引按章缓存，`(spine, rev)` 是键：流式书 `replace_chapter` 后只失效
    /// 那一章。解析失败的章计入 `skipped`，不中断其余章。`max_hits == 0`
    /// 时用 `ebook_search::DEFAULT_MAX_HITS`。
    ///
    /// 命中是 `LocatorRange`，和字号、页高、滚动位置无关；宿主对目标章调用
    /// [`Engine::view_begin`] + [`Engine::view_locate`] 换算行/字节。
    pub fn search(&mut self, query: &str, max_hits: u32) -> SearchResults {
        let count = self.chapter_count();
        let max_hits = if max_hits == 0 {
            ebook_search::DEFAULT_MAX_HITS
        } else {
            max_hits
        };
        let mut out = SearchResults::default();
        if count == 0 || query.trim().is_empty() {
            return out;
        }
        let titles: Vec<Option<String>> = (0..count)
            .map(|spine| {
                self.toc()
                    .iter()
                    .find(|entry| entry.spine == spine)
                    .map(|entry| entry.label.clone())
            })
            .collect();

        for (spine, title) in titles.iter().enumerate() {
            out.scanned = out.scanned.saturating_add(1);
            let rev = self.backend.chapter_rev(spine).unwrap_or(0);
            if self.search_cache.get(spine as u32, rev).is_none() {
                match self.backend.chapter(spine) {
                    Ok((doc, _)) => {
                        let text = SearchText::build(&doc);
                        self.search_cache.insert(spine as u32, rev, text);
                    }
                    Err(_) => {
                        out.skipped = out.skipped.saturating_add(1);
                        continue;
                    }
                }
            }
            let remaining = max_hits.saturating_sub(out.hits.len() as u32);
            if remaining == 0 {
                out.truncated = true;
                break;
            }
            let options = SearchOptions {
                max_hits: remaining,
                ..SearchOptions::default()
            };
            let mut found = Vec::new();
            let truncated = match self.search_cache.get(spine as u32, rev) {
                Some(index) => index.find(query, &options, &mut found),
                None => false,
            };
            for hit in found {
                out.hits.push(SearchHit {
                    range: LocatorRange {
                        start: Locator {
                            spine: spine as u32,
                            node: hit.node,
                            offset: hit.source_start,
                        },
                        end: Locator {
                            spine: spine as u32,
                            node: hit.node,
                            offset: hit.source_end,
                        },
                    },
                    spine,
                    chapter: title.clone(),
                    before: hit.before,
                    text: hit.text,
                    after: hit.after,
                    ellipsis_before: hit.ellipsis_before,
                    ellipsis_after: hit.ellipsis_after,
                });
            }
            if truncated {
                out.truncated = true;
                break;
            }
        }
        out
    }

    /// 注册一个字体（sfnt/woff/woff2）。
    pub fn register_font(&mut self, bytes: Vec<u8>) -> Result<FontId, String> {
        let font = self.font.get_or_insert_with(FontBook::new);
        match font.try_add(bytes) {
            Ok(id) => {
                self.font_error = None;
                self.font_rev = self.font_rev.wrapping_add(1);
                Ok(id)
            }
            Err(error) => {
                self.font_error = Some(error.to_string());
                Err(error.to_string())
            }
        }
    }

    /// 丢掉所有已注册字体，回到“没有字体”的排版状态。
    ///
    /// 字体变了，旧 IR/断行/高度都不可复用；调用方随后重新注册字体并重排。
    pub fn reset_fonts(&mut self) {
        self.font = None;
        self.font_error = None;
        self.font_rev = self.font_rev.wrapping_add(1);
        self.last = None;
        self.tile = None;
        self.chapters.clear();
        self.break_cache.clear();
        self.break_inputs = None;
    }

    /// 把书里第 `index` 个内嵌字体按 `@font-face` 的 family/weight/style 装进来。
    ///
    /// 惰性打开的书在这里才解压字体字节：宿主没用到这个字体就不付内存。
    pub fn register_font_face(&mut self, index: usize) -> Result<FontId, String> {
        let Some(face) = self.backend.book().fonts().get(index) else {
            let message = format!("没有第 {index} 个内嵌字体");
            self.font_error = Some(message.clone());
            return Err(message);
        };
        let family = face.family.clone();
        let weight = face.weight;
        let style = face.style;
        let href = face.href.clone();
        let Some(bytes) = self.backend.font_bytes(index) else {
            let message = format!("{href}: 字体字节读不出来");
            self.font_error = Some(message.clone());
            return Err(message);
        };
        let font = self.font.get_or_insert_with(FontBook::new);
        match font.try_add_styled(&family, weight, style, bytes) {
            Ok(id) => {
                self.font_error = None;
                self.font_rev = self.font_rev.wrapping_add(1);
                Ok(id)
            }
            Err(error) => {
                let message = format!("{href}: {error}");
                self.font_error = Some(message.clone());
                Err(message)
            }
        }
    }

    pub fn font_count(&self) -> u32 {
        self.font
            .as_ref()
            .map(|font| font.len() as u32)
            .unwrap_or(0)
    }

    /// 书里声明了多少个 `@font-face`。
    pub fn font_face_count(&self) -> u32 {
        self.backend.book().fonts().len() as u32
    }

    /// 当前书第一章正文的基准字号。宿主拿它把"用户选的 px"换算成缩放比例。
    pub fn base_font_size(&self) -> f32 {
        let Ok((doc, _)) = self.backend.chapter(0) else {
            return 16.0;
        };
        // 正文通常不是根节点的字号：取文本节点里最常见的字号当基准。
        let mut sizes: Vec<(f32, usize)> = Vec::new();
        for node in &doc.nodes {
            let ebook_ir::NodeKind::Text(span) = node.kind else {
                continue;
            };
            if doc.text_of(span).trim().is_empty() {
                continue;
            }
            let size = node.style.font.size;
            if !size.is_finite() || size <= 0.0 {
                continue;
            }
            match sizes
                .iter_mut()
                .find(|(known, _)| (*known - size).abs() < 0.05)
            {
                Some((_, count)) => *count += 1,
                None => sizes.push((size, 1)),
            }
        }
        sizes
            .into_iter()
            .max_by_key(|(_, count)| *count)
            .map(|(size, _)| size)
            .or_else(|| {
                doc.nodes
                    .get(doc.root as usize)
                    .map(|node| node.style.font.size)
                    .filter(|size| *size > 0.0)
            })
            .unwrap_or(16.0)
    }
}

/// 书内容指纹：长度 + 名字 + 首尾各 8KB。不哈希整本书，几十 MB 的书也
/// 只在打开时付一次很小的常数成本。
fn fingerprint_of(bytes: &[u8], name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |chunk: &[u8]| {
        for &byte in chunk {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    eat(b"ebook-book-fingerprint-v1");
    eat(&(bytes.len() as u64).to_le_bytes());
    eat(name.as_bytes());
    let head = &bytes[..bytes.len().min(8192)];
    let tail = &bytes[bytes.len().saturating_sub(8192)..];
    eat(head);
    if tail.len() > head.len() || bytes.len() > 8192 {
        eat(tail);
    }
    hash
}

fn unpack_rgba(value: u32) -> Rgba8 {
    Rgba8::new(
        (value >> 24) as u8,
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    )
}

/// 光栅化一份已经排好的章的一页。
///
/// 不碰 `Engine` 的其它状态；连续流不经过这里，直接走 `paint_flow_part`。
#[allow(clippy::too_many_arguments)]
fn render_bitmap(
    layout: &LastLayout,
    font: &mut Option<FontBook>,
    backend: &Backend,
    images: &mut ImageCache,
    limits: Limits,
    page: u32,
    scale: f32,
    ink: u32,
    paper: u32,
    bold: bool,
    store: Option<&dyn Store>,
) -> Result<Bitmap, EngineError> {
    let info = layout
        .ir
        .page(page)
        .ok_or(EngineError::PageOutOfRange(page))?;
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let box_size = info.box_size();
    let width = (box_size.w * scale).round().max(1.0) as u32;
    let height = (box_size.h * scale).round().max(1.0) as u32;
    if (width as u64) * (height as u64) > limits.max_page_pixels {
        return Err(EngineError::TooLarge { width, height });
    }

    let mut surface = RgbaSurface::new(width, height);
    if ink != 0 {
        // 墨色既是对比度的依据，也是默认字形的颜色：夜里是浅色字，不是黑字。
        // 只换「默认字色」（正文主导色），作者显式写的链接色/强调色保留，
        // 否则夜间主题会把整页染成一种颜色。
        let ink = unpack_rgba(ink);
        let base = layout.text_color;
        surface.set_tone(Some(Tone::text(ink)));
        surface.set_ink_replacing(Some(ink), base);
    }
    surface.clear(if paper == 0 {
        Rgba8::WHITE
    } else {
        unpack_rgba(paper)
    });
    {
        let mut res = PageResources {
            font: font.as_mut(),
            bold,
            book: backend,
            images: &layout.doc.images,
            srcs: Vec::new(),
            cache: images,
            budget: limits.image_cache_bytes,
            decoded: 0,
            failed: 0,
            store,
        };
        let mut scaled = ScaledSurface::new(&mut surface, scale);
        if ebook_render::paint(&layout.ir, page, &mut scaled, &mut res).is_err() {
            return Err(EngineError::Render(format!("page {page}")));
        }
    }

    Ok(Bitmap {
        width,
        height,
        rgba: surface.into_rgba(),
    })
}

/// 章内流坐标 → 页下标。页按 `origin.y` 递增；边界属于它开始的那一页。
fn page_at_in(ir: &LayoutResult, y: f32) -> Option<u32> {
    let last = ir.pages.len().checked_sub(1)?;
    let y = if y.is_finite() { y.max(0.0) } else { 0.0 };
    if y >= ir.content_height {
        return Some(last as u32);
    }
    let next = ir.pages.partition_point(|page| page.origin.y <= y);
    Some(next.saturating_sub(1).min(last) as u32)
}

/// 章内 `Location` → 稳定 locator。行没有锚点（图片/替换元素）时返回 `None`。
fn locator_in(layout: &LastLayout, location: Location) -> Option<Locator> {
    let line = layout.ir.line(location.line)?;
    let anchor = line.anchor.as_ref()?;
    Some(Locator {
        spine: layout.spine as u32,
        node: line.node,
        offset: anchor
            .offset
            .saturating_add(location.byte.min(line.src.len)),
    })
}

/// `Locator` → 当前排版里的 `Location`。只认这一章的排版。
fn locate_in(layout: &LastLayout, locator: &Locator) -> Option<Location> {
    if locator.spine as usize != layout.spine {
        return None;
    }
    let anchor = layout.doc.anchor_of(locator.node)?;
    layout.ir.location_of(&anchor.with_offset(locator.offset))
}

/// 两个 `Location` → 选区。调用方已经拿着那一章的排版，所以这里不碰
/// `self.last`，也不依赖是哪一章被量过。
fn selection_in(layout: &LastLayout, a: Location, b: Location) -> Option<SelectionResult> {
    let reader = layout.reader();
    let selection = reader.selection(a, b);
    let (start, end) = selection.normalize();
    Some(SelectionResult {
        start,
        end,
        rects: reader
            .selection_flow_rects(&selection)
            .into_iter()
            .map(|rect| ebook_layout::SelectionRect { page: 0, rect })
            .collect(),
        text: reader.selection_text(&layout.doc, &selection),
    })
}

/// view 的排版输入指纹。所有浮点按 bit 入哈希，`-0.0`/`0.0` 也分开；
/// 字体用 `FontBook::fingerprint`（face 摘要 + 描述），不是字体 id。
fn view_fingerprint_hash(viewport: Viewport, style: Style, font: u64) -> u64 {
    fn mix(hash: &mut u64, value: u64) {
        *hash ^= value;
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    fn text(hash: &mut u64, value: &str) {
        for &byte in value.as_bytes() {
            mix(hash, byte as u64);
        }
    }
    fn f32_bits(hash: &mut u64, value: f32) {
        mix(hash, value.to_bits() as u64);
    }

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    text(&mut hash, "ebook-view-fingerprint-v1");
    mix(&mut hash, POLICY_REV as u64);
    mix(&mut hash, IR_VERSION.major as u64);
    mix(&mut hash, IR_VERSION.minor as u64);
    mix(&mut hash, font);
    f32_bits(&mut hash, viewport.width);
    f32_bits(&mut hash, viewport.height);
    f32_bits(&mut hash, viewport.insets.top);
    f32_bits(&mut hash, viewport.insets.right);
    f32_bits(&mut hash, viewport.insets.bottom);
    f32_bits(&mut hash, viewport.insets.left);
    f32_bits(&mut hash, style.font_scale);
    f32_bits(&mut hash, style.line_scale);
    f32_bits(&mut hash, style.letter_px);
    f32_bits(&mut hash, style.word_px);
    mix(&mut hash, style.align as u64);
    mix(&mut hash, style.text_rules as u64);
    mix(&mut hash, style.profile as u64);
    hash
}

/// 页内行号 → 流坐标（行盒顶边）。首屏前缀和整章共用这一份换算。
fn line_y_of(ir: &LayoutResult, _page: u32, line: u32) -> Option<f32> {
    ir.line(line).map(|line| line.rect.y)
}

/// 预热一块带子里的图片：和 `render_bitmap` 用同一份资源视图（同一个缓存键、
/// 同一份预算），只是没有 surface —— 一个像素都不画。
#[allow(clippy::too_many_arguments)]
fn prefetch_bitmap(
    layout: &LastLayout,
    backend: &Backend,
    images: &mut ImageCache,
    limits: Limits,
    page: u32,
    top: f32,
    height: f32,
    scale: f32,
) -> Result<usize, EngineError> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let mut res = PageResources {
        font: None,
        bold: false,
        book: backend,
        images: &layout.doc.images,
        srcs: Vec::new(),
        cache: images,
        budget: limits.image_cache_bytes,
        decoded: 0,
        failed: 0,
        store: None,
    };
    let _touched = ebook_render::prefetch_window(&layout.ir, page, top, height, scale, &mut res)
        .map_err(|_| EngineError::Render(format!("page {page}")))?;
    // 真解了几张：缓存里已经有的不算 —— 宿主想知道的是这一问值不值得。
    Ok(res.decoded)
}

/// 一页的资源视图：字形来自 `FontBook`，图片来自当前书的归档。
struct PageResources<'a> {
    font: Option<&'a mut FontBook>,
    bold: bool,
    book: &'a Backend,
    images: &'a [ebook_ir::ImageMeta],
    /// 本页用到的 `id → src`，避免每画一次都重新取元信息。
    srcs: Vec<(ImageId, Option<String>)>,
    cache: &'a mut ImageCache,
    budget: usize,
    /// How many pictures this view has decoded (a band that is drawn and a band
    /// that is only warmed share the code; the warm pass reports this).
    decoded: usize,
    /// 解不出来的图有几张：画了占位虚线的瓦片不进脏矩形缓存。
    failed: usize,
    /// 宿主持久化缝：字形位图命中/回填。`None` = 只用内存缓存。
    store: Option<&'a dyn Store>,
}

impl PageResources<'_> {
    fn src_of(&mut self, id: ImageId) -> Option<String> {
        if let Some((_, hit)) = self.srcs.iter().find(|(cached, _)| *cached == id) {
            return hit.clone();
        }
        let src = self
            .images
            .get(id as usize)
            .and_then(|meta| meta.src.clone());
        self.srcs.push((id, src.clone()));
        src
    }
}

impl Resources for PageResources<'_> {
    fn glyph_alpha(&mut self, font: FontId, gid: u16, px: f32) -> Option<Arc<GlyphBitmap>> {
        self.glyph_alpha_at(font, gid, px, 0.0, 0.0)
    }

    fn glyph_alpha_at(
        &mut self,
        font: FontId,
        gid: u16,
        px: f32,
        dx: f32,
        dy: f32,
    ) -> Option<Arc<GlyphBitmap>> {
        let book = self.font.as_mut()?;
        // 全局加粗只影响取哪张 face，不改 IR：同一份 IR 可以按开关重画。
        let face = if self.bold {
            book.bold_face(font)
        } else {
            font
        };
        book.rasterize_at_stored(face, gid, px, dx, dy, self.store)
    }

    fn image(&mut self, id: ImageId, target: SizeF) -> Option<Arc<ImageData>> {
        let src = self.src_of(id)?;
        let (tw, th) = target_pixels(target);
        if let Some(hit) = self.cache.get(&src, tw, th) {
            return Some(hit);
        }
        self.decoded += 1;
        let decoded = self
            .book
            .asset_owned(&src)
            .and_then(|(bytes, _)| ebook_format::image::decode_image_scaled(&bytes, tw, th))
            .map(Arc::new);
        if decoded.is_none() {
            self.failed += 1;
        }
        let hit = decoded.clone();
        self.cache.insert(src, tw, th, decoded, self.budget);
        hit
    }
}

fn target_pixels(target: SizeF) -> (u32, u32) {
    let side = |value: f32| -> u32 {
        if value.is_finite() && value > 0.0 {
            value.ceil().min(16_384.0) as u32
        } else {
            0
        }
    };
    (side(target.w), side(target.h))
}

/// 解码后的图片按 `(归档路径, 目标像素)` 缓存。同一张图在页面和
/// “点击看原图”下会各有一份，互不覆盖。
///
/// 用 `Vec` 而不是哈希表：一页涉及的图很少，线性查找更省内存，
/// 也与“IR 里禁止哈希容器”的取向一致。
#[derive(Default)]
struct ImageCache {
    entries: Vec<ImageEntry>,
    bytes: usize,
}

struct ImageEntry {
    src: String,
    w: u32,
    h: u32,
    data: Option<Arc<ImageData>>,
}

impl ImageCache {
    fn get(&mut self, src: &str, w: u32, h: u32) -> Option<Arc<ImageData>> {
        self.entries
            .iter()
            .find(|entry| entry.src == src && entry.w == w && entry.h == h)
            .and_then(|entry| entry.data.clone())
    }

    fn insert(&mut self, src: String, w: u32, h: u32, data: Option<Arc<ImageData>>, budget: usize) {
        let entry_bytes = |entry: &ImageEntry| -> usize {
            core::mem::size_of::<ImageEntry>()
                + entry.src.len()
                + entry.data.as_ref().map_or(0, |image| image.rgba.len())
        };
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.src == src && entry.w == w && entry.h == h)
        {
            let old = self.entries.remove(index);
            self.bytes = self.bytes.saturating_sub(entry_bytes(&old));
        }
        let entry = ImageEntry { src, w, h, data };
        self.bytes = self.bytes.saturating_add(entry_bytes(&entry));
        self.entries.push(entry);
        // 超预算就丢最旧的条目，直到回到预算内（至少留一条，避免反复解码同一张）。
        while self.bytes > budget && self.entries.len() > 1 {
            let dropped = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(entry_bytes(&dropped));
        }
    }

    fn bytes(&self) -> usize {
        self.bytes
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

/// 四边内边距的便捷构造。
pub fn insets(top: f32, right: f32, bottom: f32, left: f32) -> EdgesF {
    EdgesF {
        top,
        right,
        bottom,
        left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ebook_format::xhtml::{build_document, NoAssets};
    use ebook_layout::{Layout, LayoutEnv, NoImageSizes, PageConstraint, StubMeasurer};

    fn layout_of(xml: &str) -> LastLayout {
        let mut assets = NoAssets;
        let built = build_document(xml, 0, &mut assets).expect("xhtml");
        let env = LayoutEnv {
            measurer: &StubMeasurer,
            resources: &NoImageSizes,
        };
        let constraint = PageConstraint::new(400.0, 700.0).with_margin(EdgesF::all(8.0));
        let ir = Layout::new().layout(&built.doc, &env, &constraint);
        LastLayout {
            spine: 0,
            viewport: Viewport::new(400.0, 700.0),
            style: Style::default(),
            font_rev: 0,
            limits: Limits::default(),
            ir,
            doc: built.doc,
            text_color: Rgba8::BLACK,
            anchors: built.anchors,
            window: None,
            covered: f32::INFINITY,
        }
    }

    fn line_text(layout: &LastLayout, line: u32) -> &str {
        layout.doc.text_of(layout.ir.line(line).expect("line").src)
    }

    #[test]
    fn an_empty_anchor_at_a_block_end_names_the_next_block() {
        // A footnote marker after the last word of a paragraph: the target is
        // the note below it, not the paragraph line the marker sits on.
        let layout = layout_of(concat!(
            "<html><body style=\"margin:0\">",
            "<p>reference paragraph<a id=\"n1\"></a></p>",
            "<p>footnote body</p>",
            "</body></html>"
        ));
        let line = fragment_line_in(&layout, "n1").expect("n1 anchor");
        let text = line_text(&layout, line);
        assert!(text.contains("footnote body"), "anchor line: {text}");
    }

    #[test]
    fn an_anchor_inside_inline_text_names_its_own_line() {
        // The reverse link of a footnote (`<a id="noteref_1">[1]</a>`) sits in
        // the middle of a line. Its line anchor starts at an earlier sibling,
        // so matching the anchor path alone finds nothing.
        let layout = layout_of(concat!(
            "<html><body style=\"margin:0\">",
            "<p>the marker <a id=\"m1\">[1]</a> is on this line</p>",
            "<p>the note below it</p>",
            "</body></html>"
        ));
        let line = fragment_line_in(&layout, "m1").expect("m1 anchor");
        let text = line_text(&layout, line);
        assert!(text.contains("the marker"), "anchor line: {text}");
    }
}
