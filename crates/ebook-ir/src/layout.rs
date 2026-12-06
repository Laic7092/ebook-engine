use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::doc::{Anchor, Dir, ImageId, NodeId, Span, StyledDoc};
use crate::font::{FontId, FontStyle};
use crate::geom::{EdgesF, PointF, RectF, Rgba8, SidesF, SizeF};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrVersion {
    pub major: u16,
    pub minor: u16,
}

pub const IR_VERSION: IrVersion = IrVersion { major: 2, minor: 0 };

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rotate {
    #[default]
    None,
    Cw90,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fit {
    #[default]
    Contain,
    Cover,
    Fill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnresolvedReason {
    #[default]
    ImagePending,
    FontMissing,
    SizeFromContent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unresolved {
    pub node: NodeId,
    pub rect: RectF,
    pub reason: UnresolvedReason,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BorderBox {
    pub rect: RectF,
    pub width: SidesF,
    pub color: Rgba8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Glyph {
    pub gid: u16,
    pub dx: f32,
    pub dy: f32,
    /// 该字形在所属行 `LineBox.src` 文本内的字节偏移（簇首字符）。
    /// 选区与命中测试靠它把 x 坐标换回原文位置。
    pub ch: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlyphRun {
    pub font: FontId,
    pub size: f32,
    pub color: Rgba8,
    pub origin: PointF,
    pub glyphs: Span,
    pub text: String,
    pub dir: Dir,
    pub rotate: Rotate,
    /// 文字粗细。即使宿主没有装载字体，也能用系统字体合成 bold。
    #[serde(default = "default_weight")]
    pub weight: u16,
    /// 斜体；与 `weight` 同理，不依赖 FontBook 是否命中。
    #[serde(default)]
    pub style: FontStyle,
    /// 是否在字形下方画下划线。
    #[serde(default)]
    pub underline: bool,
}

fn default_weight() -> u16 {
    400
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Op {
    GlyphRun(GlyphRun),
    Rect {
        rect: RectF,
        color: Rgba8,
    },
    Border(BorderBox),
    Image {
        id: ImageId,
        rect: RectF,
        fit: Fit,
    },
    Unresolved(Unresolved),
    Clip {
        rect: RectF,
        ops: Vec<Op>,
    },
    /// 链接热区。`rect` 是排版流坐标（与行盒矩形同形），`href` 是原文的属性值。
    Link {
        rect: RectF,
        href: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayList {
    pub ops: Vec<Op>,
    pub glyphs: Vec<Glyph>,
}

impl DisplayList {
    /// 页的 op 切片。越界/溢出的 span 返回空切片，而不是 panic：
    /// `LayoutResult` 可以来自 `codec::decode`（缓存、跨线程字节），那里的
    /// span 不是排版层亲手写的，坏数据不能变成进程级 abort。
    pub fn op_slice(&self, span: Span) -> &[Op] {
        self.ops.get(span.as_range()).unwrap_or(&[])
    }

    /// 行/run 的字形切片。越界时返回空切片，理由同 [`Self::op_slice`]。
    pub fn glyph_slice(&self, span: Span) -> &[Glyph] {
        self.glyphs.get(span.as_range()).unwrap_or(&[])
    }
}

/// 一页的切点与视图变换。内容本身只有一份：`LayoutResult.display` /
/// `runs` 永远是章内流坐标；`Page` 只记录这一页从流的哪里开始、盖住多高，
/// 以及页底齐平需要的额外位移。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageShift {
    /// 流坐标。从这条内容开始，页内坐标要额外下移 `dy`。
    pub y: f32,
    pub dy: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub index: u32,
    /// 页顶在章内流坐标里的位置。分页视图用它做窗口起点。
    pub origin: PointF,
    pub size: SizeF,
    pub inset: EdgesF,
    /// 本页覆盖的全局行区间。流视图忽略它，分页视图只画这一区间。
    pub lines: Span,
    /// 页底齐平的位移表（`PageShift` 的区间）；空区间表示不拉伸。
    pub shifts: Span,
    pub anchor: Option<Anchor>,
}

impl Page {
    pub fn box_size(&self) -> SizeF {
        SizeF::new(
            self.size.w + self.inset.horizontal(),
            self.size.h + self.inset.vertical(),
        )
    }

    pub fn content_origin(&self) -> PointF {
        PointF::new(self.inset.left, self.inset.top)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LineBox {
    pub rect: RectF,
    pub baseline: f32,
    pub dir: Dir,
    pub src: Span,
    pub anchor: Option<Anchor>,
    /// 本行字形在 `DisplayList.glyphs` 里的区间。
    pub glyphs: Span,
    /// 本行属于哪个文本节点（链接定位与选区回写用）。
    pub node: NodeId,
}

/// 原文位置：页号 + 行号 + 该行 `LineBox.src` 内的字节偏移。
///
/// 行号是 `RunMap.lines` 的全局下标，不是页内下标。跨行选择 = 两个 `Location`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub page: u32,
    pub line: u32,
    pub byte: u32,
}

/// 不依赖像素的原文区间：两端都是 [`Anchor`]（章 + DOM 路径 + 字节偏移）。
///
/// `start == end` 时可以当点定位用；`start` 在前、`end` 在后。重排、换字号、
/// 换页高都不改变它，只有章节内容变化才会失效（宿主用 `chapter_rev` 作废）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorRange {
    pub start: Anchor,
    pub end: Anchor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueCode {
    #[default]
    Other,
    MissingFont,
    MissingGlyph,
    MissingImage,
    SizeFromContent,
    UnsupportedCss,
    LimitExceeded,
}

/// 排版过程中记录的一条可恢复问题。本轮只记录，不做拦截。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub node: NodeId,
    pub code: IssueCode,
    pub detail: Option<String>,
}

/// 单次布局的硬上限。字段为 0 表示使用 `Default` 里的值（与 layx 的 `Limits` 对齐）。
/// 本轮只定义类型，拦截由 wave-2 的缓存/限额任务接入。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_nodes: u32,
    pub max_depth: u16,
    pub max_text_bytes: u32,
    pub max_pages: u32,
    pub max_lines: u32,
    pub max_image_pixels: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_nodes: 1_048_576,
            max_depth: 256,
            max_text_bytes: 20_000_000,
            max_pages: 100_000,
            max_lines: 2_000_000,
            max_image_pixels: 67_108_864,
        }
    }
}

impl Limits {
    /// 把零值字段替换成默认值。拦截逻辑接入时统一走这里，避免每个调用点各写一份。
    pub fn resolved(self) -> Self {
        let d = Self::default();
        Self {
            max_nodes: if self.max_nodes == 0 {
                d.max_nodes
            } else {
                self.max_nodes
            },
            max_depth: if self.max_depth == 0 {
                d.max_depth
            } else {
                self.max_depth
            },
            max_text_bytes: if self.max_text_bytes == 0 {
                d.max_text_bytes
            } else {
                self.max_text_bytes
            },
            max_pages: if self.max_pages == 0 {
                d.max_pages
            } else {
                self.max_pages
            },
            max_lines: if self.max_lines == 0 {
                d.max_lines
            } else {
                self.max_lines
            },
            max_image_pixels: if self.max_image_pixels == 0 {
                d.max_image_pixels
            } else {
                self.max_image_pixels
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunMap {
    pub lines: Vec<LineBox>,
}

impl RunMap {
    /// 按**排版流坐标**命中行盒，不是页内坐标。
    ///
    /// 流坐标 = 页内坐标 + `Page.origin` - `Page.inset`（与渲染层的平移互逆）。
    /// 手里只有页内坐标时请用 `LayoutResult::hit_test`，它负责这次换算。
    pub fn line_at(&self, p: PointF) -> Option<&LineBox> {
        self.lines.iter().find(|l| l.rect.contains(p))
    }
}

/// 一个块级排版单元：稳定节点 id、它在这次流里的矩形、行数与首行锚点。
///
/// `node` 是文档节点 id（同一次解析内稳定），不是像素坐标；窗口排版、
/// 块级缓存和“跳到某一块”都用它。`rect.y` 是排版流坐标。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockBox {
    pub node: NodeId,
    /// 块边框盒，`rect.y` 是流坐标；窗口排版里会被归一化到 0 附近。
    pub rect: RectF,
    /// 块内第一行/节点锚点；空块为 `None`。
    pub anchor: Option<Anchor>,
    /// 这个块子树里排出的行数（不含容器外的兄弟）。
    pub lines: u32,
    /// 嵌套深度（根为 0），用于同一 y 上的父子排序。
    pub depth: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DirtyBlock {
    pub node: NodeId,
    pub rect: RectF,
    pub reason: UnresolvedReason,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutResult {
    pub version: IrVersion,
    pub spine: u32,
    /// 章内连续流的总高。连续滚动/视口定位只认它，不看分页页盒。
    pub content_height: f32,
    /// 页切点。连续流视图可以不看；分页视图用它吸附与裁剪。
    pub pages: Vec<Page>,
    /// 页底齐平的全局位移表，由 `Page.shifts` 引用。
    pub shifts: Vec<PageShift>,
    /// 页切点是否因为 `max_pages` 被截断。注意：内容本身仍完整，连续流
    /// 视图可以继续显示截断点之后的内容。
    pub pages_truncated: bool,
    pub display: DisplayList,
    pub runs: RunMap,
    /// 块级排版单元表，按 `rect.y` 排序（同 y 父块在前）。
    pub blocks: Vec<BlockBox>,
    pub dirty: Vec<DirtyBlock>,
    /// 排版过程中发现的可恢复问题（缺字、缺图、...）。本轮只收集，不拦截。
    pub issues: Vec<Issue>,
    /// 是否因为 `Limits` 截断过。为真时结果仍是合法 IR（页覆盖、行不越界），
    /// 只是内容不完整：调用方应把它当作“这份输入超出了本次预算”的信号。
    pub truncated: bool,
}

/// 一份排版结果的规模快照。
///
/// `layout_bytes` 是**估算**：`size_of` 加上各个向量的容量，再加上 op / issue
/// 里堆字符串的长度。它不精确，只用于预算与诊断，不参与任何序列化。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutStats {
    /// 文档节点数。`LayoutResult` 不持有文档，只有配合 `StyledDoc` 才有值。
    pub nodes: usize,
    /// 文档文本字节数。同上。
    pub text_bytes: usize,
    pub lines: usize,
    pub pages: usize,
    pub ops: usize,
    pub glyphs: usize,
    pub layout_bytes: usize,
}

impl LayoutResult {
    pub fn page(&self, index: u32) -> Option<&Page> {
        self.pages.get(index as usize)
    }

    /// 本次排版结果的规模。`nodes` / `text_bytes` 为 0：IR 不含文档本体，
    /// 需要这两个字段时用 [`LayoutResult::stats_with_doc`]。
    pub fn stats(&self) -> LayoutStats {
        self.collect_stats(0, 0)
    }

    /// 连同文档规模一起统计。`ebook-cli --stats` 走这里。
    pub fn stats_with_doc(&self, doc: &StyledDoc) -> LayoutStats {
        self.collect_stats(doc.nodes.len(), doc.text.len())
    }

    fn collect_stats(&self, nodes: usize, text_bytes: usize) -> LayoutStats {
        LayoutStats {
            nodes,
            text_bytes,
            lines: self.runs.lines.len(),
            pages: self.pages.len(),
            ops: self.display.ops.len(),
            glyphs: self.display.glyphs.len(),
            layout_bytes: self.estimate_bytes(),
        }
    }

    /// 见 [`LayoutStats::layout_bytes`]：容量 × `size_of` 的估算，不是精确分配量。
    fn estimate_bytes(&self) -> usize {
        let mut bytes = core::mem::size_of::<Self>();
        bytes += self.pages.capacity() * core::mem::size_of::<Page>();
        bytes += self.display.ops.capacity() * core::mem::size_of::<Op>();
        bytes += self.display.glyphs.capacity() * core::mem::size_of::<Glyph>();
        bytes += self.runs.lines.capacity() * core::mem::size_of::<LineBox>();
        bytes += self.blocks.capacity() * core::mem::size_of::<BlockBox>();
        bytes += self.dirty.capacity() * core::mem::size_of::<DirtyBlock>();
        bytes += self.issues.capacity() * core::mem::size_of::<Issue>();
        for op in &self.display.ops {
            bytes += op_heap_bytes(op);
        }
        for issue in &self.issues {
            bytes += issue.detail.as_ref().map_or(0, String::len);
        }
        for line in &self.runs.lines {
            if let Some(anchor) = &line.anchor {
                bytes += anchor.path.capacity() * core::mem::size_of::<u16>();
            }
        }
        bytes
    }

    pub fn page_of_line(&self, line: u32) -> Option<&Page> {
        self.pages
            .iter()
            .find(|p| line >= p.lines.start && line < p.lines.end())
    }

    /// 一页的累计位移：流坐标 `y` 在页内被下移多少。
    pub fn page_shift(&self, page: u32, y: f32) -> f32 {
        let Some(page) = self.page(page) else {
            return 0.0;
        };
        let shifts = self.shifts.get(page.shifts.as_range()).unwrap_or(&[]);
        let mut dy = 0.0;
        for shift in shifts {
            if shift.y > y + 0.001 {
                break;
            }
            dy = shift.dy;
        }
        dy
    }

    /// 全局行号 → 行盒。越界返回 `None`。
    pub fn line(&self, index: u32) -> Option<&LineBox> {
        self.runs.lines.get(index as usize)
    }

    /// 一页里的所有行盒（按行号顺序）。页越界时返回空切片。
    pub fn page_lines(&self, page: u32) -> &[LineBox] {
        self.page(page)
            .and_then(|p| self.runs.lines.get(p.lines.as_range()))
            .unwrap_or(&[])
    }

    /// 页内坐标命中行盒，再在行内找最近的字形，返回原文位置。
    ///
    /// 字形区间用 `Glyph.dx` 累计：点落在某个字形的前进宽度内就算命中该字形，
    /// 否则取左右最近的边界（左边界优先，保证结果确定）。
    pub fn hit_test(&self, page: u32, p: PointF) -> Option<Location> {
        let page_ref = self.page(page)?;
        let flow_x = p.x + page_ref.origin.x - page_ref.inset.left;
        let start = page_ref.lines.start as usize;
        let end = page_ref.lines.end() as usize;
        let lines = self.runs.lines.get(start..end)?;
        let (offset, line) = lines.iter().enumerate().find(|(_, line)| {
            let top = line.rect.y + self.page_shift(page_ref.index, line.rect.y)
                - page_ref.origin.y
                + page_ref.inset.top;
            let left = line.rect.x - page_ref.origin.x + page_ref.inset.left;
            p.x >= left && p.x <= left + line.rect.w && p.y >= top && p.y <= top + line.rect.h
        })?;
        let index = start + offset;
        let byte = self.nearest_byte(line, flow_x);
        Some(Location {
            page: page_ref.index,
            line: index as u32,
            byte,
        })
    }

    /// 行内离 `x` 最近的字形在本行 `src` 文本里的字节偏移。
    fn nearest_byte(&self, line: &LineBox, x: f32) -> u32 {
        let mut best: Option<(f32, u32)> = None;
        for op in &self.display.ops {
            let Op::GlyphRun(run) = op else { continue };
            if run.glyphs.start < line.glyphs.start || run.glyphs.end() > line.glyphs.end() {
                continue;
            }
            let mut pen = run.origin.x;
            for glyph in self.display.glyph_slice(run.glyphs) {
                let distance = if x < pen {
                    pen - x
                } else if x > pen + glyph.dx {
                    x - pen - glyph.dx
                } else {
                    0.0
                };
                let better = best.is_none_or(|(current, _)| distance < current);
                if better {
                    best = Some((distance, glyph.ch));
                }
                pen += glyph.dx;
                if distance == 0.0 {
                    break;
                }
            }
        }
        best.map(|(_, ch)| ch).unwrap_or(0)
    }

    /// 流坐标 → 链接地址。连续滚动/统一视口用它。
    pub fn link_at_flow(&self, p: PointF) -> Option<&str> {
        for op in &self.display.ops {
            if let Op::Link { rect, href } = op {
                if rect.contains(p) {
                    return Some(href.as_str());
                }
            }
        }
        None
    }

    /// 流坐标 → 原文位置。连续滚动/统一视口用它；分页视图仍用
    /// [`Self::hit_test`]（它负责页内偏移与页底齐平变换）。
    pub fn hit_flow(&self, p: PointF) -> Option<Location> {
        let (index, line) = self
            .runs
            .lines
            .iter()
            .enumerate()
            .find(|(_, line)| line.rect.contains(p))
            .or_else(|| {
                self.runs.lines.iter().enumerate().min_by(|(_, a), (_, b)| {
                    let da = rect_distance(a.rect, p);
                    let db = rect_distance(b.rect, p);
                    da.total_cmp(&db)
                })
            })?;
        let page = self.page_of_line(index as u32)?;
        let byte = self.nearest_byte(line, p.x);
        Some(Location {
            page: page.index,
            line: index as u32,
            byte,
        })
    }

    /// 原文锚点 → 页/行/字节位置。
    ///
    /// 行盒的 `anchor` 记的是该行首字符的锚点（offset 相对文本节点起点），
    /// 所以同一 `spine + path` 下用 offset 落在哪一行的 `src` 长度内来判断。
    pub fn location_of(&self, a: &Anchor) -> Option<Location> {
        let mut last: Option<(u32, u32)> = None;
        // 行锚点只记住行首节点；同一行的第二个文本节点（`hello <em>world</em>`
        // 的 `world`）路径不同，但绝对字节偏移仍落在这一行的 src 区间里。
        // 搜索结果、宿主书签都可能给出这种锚点，所以这里补一条按偏移的回退。
        let mut by_offset: Option<(u32, u32)> = None;
        for (index, line) in self.runs.lines.iter().enumerate() {
            let Some(anchor) = line.anchor.as_ref() else {
                continue;
            };
            if anchor.spine != a.spine {
                continue;
            }
            if anchor.path == a.path {
                let byte = a.offset.saturating_sub(anchor.offset);
                if byte <= line.src.len {
                    let page = self.page_of_line(index as u32)?;
                    return Some(Location {
                        page: page.index,
                        line: index as u32,
                        byte,
                    });
                }
                last = Some((index as u32, line.src.len));
                continue;
            }
            if by_offset.is_none()
                && a.offset >= anchor.offset
                && a.offset < anchor.offset.saturating_add(line.src.len)
            {
                by_offset = Some((index as u32, a.offset - anchor.offset));
            }
        }
        let (line, byte) = by_offset.or(last)?;
        let page = self.page_of_line(line)?;
        Some(Location {
            page: page.index,
            line,
            byte,
        })
    }

    /// 页内坐标 → 原文锚点。字节偏移会累加进锚点，所以能和 `location_of` 往返。    ///
    /// 跨多个文本节点的行只保留首节点路径；这是本轮的最小实现，多节点选区留给后续任务。
    pub fn anchor_at(&self, page: u32, p: PointF) -> Option<Anchor> {
        let location = self.hit_test(page, p)?;
        let line = self.runs.lines.get(location.line as usize)?;
        let anchor = line.anchor.as_ref()?;
        Some(anchor.with_offset(anchor.offset.saturating_add(location.byte)))
    }

    /// 两个页内位置 → 一个稳定区间。端点的字节偏移按行锚点累加，
    /// 所以和 [`Self::location_of`] 往返一致。
    pub fn anchor_range(&self, a: Location, b: Location) -> Option<AnchorRange> {
        let start = self.anchor_of_location(a)?;
        let end = self.anchor_of_location(b)?;
        Some(AnchorRange { start, end })
    }

    fn anchor_of_location(&self, location: Location) -> Option<Anchor> {
        let line = self.runs.lines.get(location.line as usize)?;
        let anchor = line.anchor.as_ref()?;
        Some(anchor.with_offset(anchor.offset.saturating_add(location.byte)))
    }

    /// 命中行所属的块单元（最近一个 `rect` 包含该行顶边的块）。
    /// 同一块有父子嵌套时取最内层（`depth` 最大）。
    pub fn block_at_line(&self, line: u32) -> Option<&BlockBox> {
        let line = self.runs.lines.get(line as usize)?;
        self.blocks
            .iter()
            .filter(|block| {
                block.rect.y <= line.rect.y + 0.001 && line.rect.y < block.rect.bottom() + 0.001
            })
            .max_by_key(|block| block.depth)
    }
}

fn rect_distance(r: RectF, p: PointF) -> f32 {
    let dx = if p.x < r.x {
        r.x - p.x
    } else if p.x > r.right() {
        p.x - r.right()
    } else {
        0.0
    };
    let dy = if p.y < r.y {
        r.y - p.y
    } else if p.y > r.bottom() {
        p.y - r.bottom()
    } else {
        0.0
    };
    dx * dx + dy * dy
}

/// op 内部的堆数据长度（`String` 的 text / href、嵌套 `Clip` 的子 op）。
/// 只统计文字本身；`Vec` 的容量单独按 `size_of` 估。
fn op_heap_bytes(op: &Op) -> usize {
    match op {
        Op::GlyphRun(run) => run.text.len(),
        Op::Link { href, .. } => href.len(),
        Op::Clip { ops, .. } => ops
            .iter()
            .map(op_heap_bytes)
            .sum::<usize>()
            .saturating_add(ops.capacity() * core::mem::size_of::<Op>()),
        Op::Rect { .. } | Op::Border(_) | Op::Image { .. } | Op::Unresolved(_) => 0,
    }
}
